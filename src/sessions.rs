use crate::models::ProviderKind;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::SystemTime,
};
use tokio::process::Command;

#[derive(Debug, Default)]
struct RunTracker {
    running: HashMap<String, bool>,
    pids: HashMap<String, u32>,
    cancelled: HashMap<String, bool>,
    last_error: HashMap<String, String>,
}

fn run_tracker() -> &'static Mutex<RunTracker> {
    static TRACKER: OnceLock<Mutex<RunTracker>> = OnceLock::new();
    TRACKER.get_or_init(|| Mutex::new(RunTracker::default()))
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
    pub status: String, // "active" (<3m) | "recent" (<30m) | "idle"
    pub message_count: usize,
    pub model: Option<String>,
    pub native_app: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_label: Option<String>,
    /// True for headless CLI workers, nested subagents, or ephemeral pings
    /// (excluded from session-done notifications so parallel swarms never spam alerts).
    #[serde(default)]
    pub is_background_worker: bool,
    /// True ONLY when the transcript visibly reached a clean terminal completion with ZERO
    /// pending background subagents/tasks and NOT a timeout, abort, or recurring cron wakeup.
    #[serde(default)]
    pub turn_completed: bool,
    /// True when the provider's CLI can resume this conversation directly (false for
    /// Antigravity Desktop-only conversations whose trajectory does not exist in `agy` CLI).
    #[serde(default = "default_true")]
    pub cli_resumable: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionMessage {
    pub role: String, // "user" | "assistant"
    pub text: String,
    pub timestamp: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionDetail {
    pub summary: SessionSummary,
    pub messages: Vec<SessionMessage>,
    pub active_run: bool,
    pub last_run_error: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SendSessionPromptReq {
    pub provider: ProviderKind,
    pub session_id: String,
    #[serde(default)]
    pub resume_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    pub prompt: String,
    #[allow(dead_code)]
    #[serde(default = "default_true")]
    pub auto_send: bool,
}

#[derive(Debug, Serialize)]
pub struct SendSessionPromptResp {
    pub ok: bool,
    pub mode: String, // "native_cli" | "native_app"
    pub target: String,
    pub auto_sent: bool,
    pub hint: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct StopSessionRunReq {
    pub provider: ProviderKind,
    pub session_id: String,
}

#[derive(Debug, Serialize)]
pub struct StopSessionRunResp {
    pub ok: bool,
    pub stopped: bool,
}

#[derive(Debug, Deserialize)]
pub struct StartNewSessionReq {
    pub provider: ProviderKind,
    #[serde(default)]
    pub cwd: Option<String>,
    pub prompt: String,
}

#[derive(Debug, Serialize)]
pub struct StartNewSessionResp {
    pub ok: bool,
    pub provider: ProviderKind,
    pub cwd: String,
    pub hint: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct OpenNativeAppReq {
    pub provider: ProviderKind,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub app_override: Option<String>,
    #[serde(default)]
    pub resume_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default = "default_true")]
    pub auto_paste: bool,
    #[serde(default = "default_true")]
    pub auto_send: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize)]
pub struct OpenNativeAppResp {
    pub ok: bool,
    pub app_opened: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_pid: Option<u32>,
    pub deep_linked: bool,
    pub copied_prompt: bool,
    pub auto_pasted: bool,
    pub auto_sent: bool,
    pub paste_hint: Option<String>,
}

#[cfg(test)]
thread_local! {
    static TRANSCRIPT_OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn open_transcript(path: &Path) -> io::Result<File> {
    #[cfg(test)]
    TRANSCRIPT_OPENS.with(|count| count.set(count.get() + 1));
    File::open(path)
}

/// Fast streaming line visitor:
/// - In `full_scan` mode (or files <= head + tail), streams every line with a reusable 64KB BufReader
///   and runs a cheap pre-filter before any JSON parsing (handles 80MB files in ~15ms).
/// - In summary mode on huge files (> 4MB), reads head + tail windows to stay ultra-fast.
fn visit_matching_lines<F, P>(
    path: &Path,
    full_scan: bool,
    head_bytes: usize,
    tail_bytes: usize,
    mut predicate: P,
    mut on_line: F,
) -> io::Result<()>
where
    P: FnMut(&str) -> bool,
    F: FnMut(&str),
{
    let mut file = open_transcript(path)?;
    let len = file.metadata()?.len();
    if full_scan || len <= (head_bytes + tail_bytes) as u64 {
        let mut reader = BufReader::with_capacity(64 * 1024, file);
        let mut line = String::new();
        let mut offset = 0;
        loop {
            line.clear();
            let n = match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                    // Preserve the lossy decoding of older transcripts on malformed UTF-8.
                    reader.seek(SeekFrom::Start(offset))?;
                    let mut bytes = Vec::new();
                    let n = reader.read_until(b'\n', &mut bytes)?;
                    line = String::from_utf8_lossy(&bytes).into_owned();
                    n
                }
                Err(e) => return Err(e),
            };
            offset += n as u64;
            if predicate(&line) {
                on_line(&line);
            }
        }
    } else {
        let mut bytes = vec![0; head_bytes];
        file.read_exact(&mut bytes)?;
        let head = String::from_utf8_lossy(&bytes);
        let mut lines = head.lines();
        lines.next_back(); // potentially partial trailing line
        for line in lines.filter(|line| predicate(line)) {
            on_line(line);
        }
        file.seek(SeekFrom::Start(len - tail_bytes as u64))?;
        bytes.clear();
        file.take(tail_bytes as u64).read_to_end(&mut bytes)?;
        for line in String::from_utf8_lossy(&bytes)
            .lines()
            .skip(1)
            .filter(|line| predicate(line))
        {
            on_line(line);
        }
    }
    Ok(())
}

fn system_time_to_utc(t: SystemTime) -> DateTime<Utc> {
    DateTime::<Utc>::from(t)
}

fn last_message_timestamp(messages: &[SessionMessage], fallback: SystemTime) -> DateTime<Utc> {
    for msg in messages.iter().rev() {
        if let Some(ts) = msg.timestamp.as_deref()
            && let Ok(dt) = DateTime::parse_from_rfc3339(ts)
        {
            return dt.with_timezone(&Utc);
        }
    }
    system_time_to_utc(fallback)
}

fn read_turn_tail(path: &Path) -> io::Result<String> {
    let mut file = open_transcript(path)?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(1024 * 1024);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity((len - start) as usize);
    file.take(len - start).read_to_end(&mut bytes)?;
    let tail = String::from_utf8_lossy(&bytes);
    Ok(if start == 0 {
        tail.into_owned()
    } else {
        tail.split_once('\n')
            .map_or("", |(_, rest)| rest)
            .to_owned()
    })
}

fn event_time(obj: &Value, fallback: DateTime<Utc>) -> DateTime<Utc> {
    obj.get("timestamp")
        .or_else(|| obj.get("created_at"))
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map_or(fallback, |t| t.to_utc())
}

const LIVE_ACTIVITY_SECS: i64 = 240;
const PENDING_TASK_MAX_SECS: i64 = 1800;
const CHILD_REFERENCE_SECS: i64 = 7200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SessionTurnState {
    is_live: bool,
    turn_completed: bool,
}

fn claude_extract_xml_tag<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let rest = &text[start..];
    let end = rest.find(&close)?;
    let val = rest[..end].trim();
    (!val.is_empty()).then_some(val)
}

fn claude_observe_task_notifications(
    value: &Value,
    pending_ids: &mut HashMap<String, DateTime<Utc>>,
) {
    match value {
        Value::String(text) => {
            if !text.contains("<task-notification>") {
                return;
            }
            for block in text.split("<task-notification>").skip(1) {
                let block = block.split("</task-notification>").next().unwrap_or(block);
                if let Some(id) = claude_extract_xml_tag(block, "task-id") {
                    let status =
                        claude_extract_xml_tag(block, "status").map(|s| s.to_ascii_lowercase());
                    let still_running = matches!(
                        status.as_deref(),
                        Some("running" | "in_progress" | "pending" | "started")
                    );
                    if !still_running {
                        pending_ids.remove(id);
                    }
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                claude_observe_task_notifications(item, pending_ids);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                if matches!(k.as_str(), "content" | "text" | "message") {
                    claude_observe_task_notifications(v, pending_ids);
                }
            }
        }
        _ => {}
    }
}

fn claude_has_recent_subagent_file(path: &Path, now: DateTime<Utc>) -> bool {
    let subagents_dir = path.with_extension("").join("subagents");
    let Ok(entries) = fs::read_dir(&subagents_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        if fs::metadata(&p)
            .and_then(|m| m.modified())
            .is_ok_and(|mt| (now - system_time_to_utc(mt)).num_seconds() <= LIVE_ACTIVITY_SECS)
        {
            return true;
        }
    }
    false
}

/// Inspects Claude Code async Agent subagents (`toolUseResult.isAsync`/`agentId`), background Bash
/// commands (`toolUseResult.backgroundTaskId`/`backgroundOutputPath`), `<task-notification>`
/// completions, and live `<session-dir>/subagents/agent-*.jsonl` files.
#[derive(Default)]
struct ClaudeWork {
    newest_pending: Option<DateTime<Utc>>,
    output_paths: Vec<PathBuf>,
}

fn parse_claude_work(tail: &str, mtime: DateTime<Utc>) -> ClaudeWork {
    let mut pending_ids = HashMap::new();
    let mut output_paths = Vec::new();
    for line in tail.lines() {
        if !line.contains("toolUseResult")
            && !line.contains("<task-notification>")
            && !line.contains("backgroundTaskId")
            && !line.contains("async_launched")
        {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let timestamp = event_time(&obj, mtime);
        if let Some(tur) = obj.get("toolUseResult").and_then(Value::as_object) {
            let is_async = tur.get("isAsync").and_then(Value::as_bool) == Some(true)
                || tur.get("status").and_then(Value::as_str) == Some("async_launched");
            if is_async {
                if let Some(id) = tur
                    .get("agentId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    pending_ids.insert(id.to_owned(), timestamp);
                }
                if let Some(out) = tur
                    .get("outputFile")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    output_paths.push(PathBuf::from(out));
                }
            }
            if let Some(bg_id) = tur
                .get("backgroundTaskId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                pending_ids.insert(bg_id.to_owned(), timestamp);
            }
            if let Some(out) = tur
                .get("backgroundOutputPath")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                output_paths.push(PathBuf::from(out));
            }
        }
        claude_observe_task_notifications(&obj, &mut pending_ids);
    }

    ClaudeWork {
        newest_pending: pending_ids.into_values().max(),
        output_paths,
    }
}

fn claude_pending_state(
    work: &ClaudeWork,
    recent_subagent: bool,
    now: DateTime<Utc>,
    mtime_age_secs: i64,
) -> (bool, bool) {
    let recent_bg_output = work.output_paths.iter().any(|p| {
        fs::metadata(p)
            .and_then(|m| m.modified())
            .is_ok_and(|mt| (now - system_time_to_utc(mt)).num_seconds() <= LIVE_ACTIVITY_SECS)
    });
    let has_recent_pending = work
        .newest_pending
        .is_some_and(|launch| (now - launch).num_seconds() <= PENDING_TASK_MAX_SECS);
    let has_unclosed = has_recent_pending || recent_subagent || recent_bg_output;
    let has_live = recent_subagent
        || recent_bg_output
        || (has_recent_pending && mtime_age_secs <= PENDING_TASK_MAX_SECS);
    (has_live, has_unclosed)
}

#[cfg(test)]
fn detect_is_live(
    provider: ProviderKind,
    path: &Path,
    mtime: SystemTime,
    _last_msg_at: DateTime<Utc>,
    active_run: bool,
) -> bool {
    detect_turn_state_at(provider, path, mtime, Utc::now(), active_run).is_live
}

#[cfg(test)]
fn detect_is_live_at(
    provider: ProviderKind,
    path: &Path,
    mtime: SystemTime,
    now: DateTime<Utc>,
    active_run: bool,
) -> bool {
    detect_turn_state_at(provider, path, mtime, now, active_run).is_live
}

#[cfg(test)]
fn detect_turn_state_at(
    provider: ProviderKind,
    path: &Path,
    mtime: SystemTime,
    now: DateTime<Utc>,
    active_run: bool,
) -> SessionTurnState {
    TurnFacts::read(provider, path, mtime)
        .unwrap()
        .evaluate(path, mtime, now, active_run)
}

#[derive(Default)]
struct TurnEvent {
    activity: Option<(DateTime<Utc>, i64)>,
    completed: bool,
}

enum PendingWork {
    Codex,
    Claude(ClaudeWork),
    Antigravity(AntigravityWork),
}

struct TurnFacts {
    event: TurnEvent,
    pending: PendingWork,
}

impl TurnFacts {
    fn read(provider: ProviderKind, path: &Path, mtime: SystemTime) -> io::Result<Self> {
        let tail = read_turn_tail(path)?;
        let mtime = system_time_to_utc(mtime);
        let pending = match provider {
            ProviderKind::Codex => PendingWork::Codex,
            ProviderKind::Claude => PendingWork::Claude(parse_claude_work(&tail, mtime)),
            ProviderKind::Antigravity => {
                PendingWork::Antigravity(parse_antigravity_work(&tail, mtime))
            }
        };
        let mut event = tail
            .lines()
            .rev()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find_map(|obj| latest_turn_event(provider, &obj, mtime))
            .unwrap_or_default();
        if provider == ProviderKind::Antigravity
            && event.completed
            && antigravity_is_cron_turn(&tail)
        {
            event.completed = false;
        }
        Ok(Self { event, pending })
    }

    fn evaluate(
        &self,
        path: &Path,
        mtime: SystemTime,
        now: DateTime<Utc>,
        active_run: bool,
    ) -> SessionTurnState {
        if active_run {
            return SessionTurnState {
                is_live: true,
                turn_completed: false,
            };
        }
        let age = (now - system_time_to_utc(mtime)).num_seconds();
        let inactive = SessionTurnState {
            is_live: false,
            turn_completed: false,
        };
        let (pending, unclosed) = match &self.pending {
            PendingWork::Codex if age > LIVE_ACTIVITY_SECS => return inactive,
            PendingWork::Codex => (false, false),
            PendingWork::Claude(work) => {
                let recent = claude_has_recent_subagent_file(path, now);
                if age > PENDING_TASK_MAX_SECS && !recent {
                    return inactive;
                }
                claude_pending_state(work, recent, now, age)
            }
            PendingWork::Antigravity(work) => {
                if self.event.activity.is_none()
                    || (age > CHILD_REFERENCE_SECS
                        && !path
                            .parent()
                            .and_then(Path::parent)
                            .is_some_and(|dir| dir.join("tasks").is_dir()))
                {
                    return inactive;
                }
                antigravity_pending_state(work, path, now, age)
            }
        };
        let active_event = self
            .event
            .activity
            .is_some_and(|(ts, window)| age <= window && (now - ts).num_seconds() <= window);
        SessionTurnState {
            is_live: pending || active_event,
            turn_completed: self.event.completed && !pending && !unclosed,
        }
    }
}

fn latest_turn_event(
    provider: ProviderKind,
    obj: &Value,
    mtime: DateTime<Utc>,
) -> Option<TurnEvent> {
    let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
    let mut completed = false;
    let window = match provider {
        ProviderKind::Claude => match kind {
            "system"
                if matches!(
                    obj.get("subtype").and_then(Value::as_str),
                    Some("stop_hook_summary" | "turn_duration")
                ) =>
            {
                completed = true;
                None
            }
            "assistant" => {
                let thinking_only = obj
                    .pointer("/message/content")
                    .and_then(Value::as_array)
                    .is_some_and(|items| {
                        !items.is_empty()
                            && items.iter().all(|item| {
                                item.get("type").and_then(Value::as_str) == Some("thinking")
                            })
                    });
                completed = !thinking_only
                    && matches!(
                        obj.pointer("/message/stop_reason").and_then(Value::as_str),
                        Some("end_turn" | "stop_sequence" | "max_tokens")
                    );
                (!completed).then_some(LIVE_ACTIVITY_SECS)
            }
            "api-request" | "user" | "progress" => Some(LIVE_ACTIVITY_SECS),
            _ => return None,
        },
        ProviderKind::Codex => {
            let payload = obj
                .pointer("/payload/type")
                .and_then(Value::as_str)
                .unwrap_or("");
            if matches!(kind, "token_usage_record" | "turn_context" | "session_meta")
                || matches!(
                    payload,
                    "token_count" | "thread_settings_applied" | "rate_limits"
                )
            {
                return None;
            }
            completed = matches!(payload, "task_complete" | "final_answer")
                || (matches!(
                    (kind, payload),
                    ("response_item", "message") | ("event_msg", "agent_message")
                ) && obj.pointer("/payload/phase").and_then(Value::as_str)
                    == Some("final_answer"));
            (!completed && payload != "turn_aborted").then_some(LIVE_ACTIVITY_SECS)
        }
        ProviderKind::Antigravity => match kind {
            "" => return None,
            "ERROR_MESSAGE" => None,
            "PLANNER_RESPONSE" => {
                let has_tools = obj
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .is_some_and(|calls| !calls.is_empty());
                completed = !has_tools
                    && obj
                        .get("content")
                        .and_then(|c| extract_content_text(c, false))
                        .is_some();
                Some(if completed { 15 } else { LIVE_ACTIVITY_SECS })
            }
            "GENERIC" => Some(LIVE_ACTIVITY_SECS),
            _ if obj.get("status").and_then(Value::as_str).is_some_and(|s| {
                s.eq_ignore_ascii_case("RUNNING") || s.eq_ignore_ascii_case("PENDING")
            }) =>
            {
                Some(LIVE_ACTIVITY_SECS)
            }
            "USER_INPUT" => Some(20),
            _ => return None,
        },
    };
    Some(TurnEvent {
        activity: window.map(|w| (event_time(obj, mtime), w)),
        completed,
    })
}

fn compute_status(updated_at: DateTime<Utc>, is_live: bool, now: DateTime<Utc>) -> String {
    if is_live {
        return "active".into();
    }
    let mins = (now - updated_at).num_minutes();
    if mins <= 30 {
        "recent".into()
    } else {
        "idle".into()
    }
}

fn clean_snippet(raw: &str, max_chars: usize) -> String {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        let mut s: String = trimmed.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}

fn is_boilerplate_user_text(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return true;
    }
    t.starts_with("# AGENTS.md instructions")
        || t.starts_with("<environment_context>")
        || t.starts_with("<permissions instructions>")
        || t.starts_with("<INSTRUCTIONS>")
        || t.starts_with("<CONTEXT_SUMMARY>")
        || t.starts_with("<local-command-caveat>")
        || t.starts_with("<local-command-stdout>")
        || t.starts_with("<command-name>")
        || t.starts_with("<command-message>")
        || t.starts_with("<system-reminder>")
        || t.starts_with("<task-notification>")
        || t.starts_with("<send_user_message_question_reply>")
        || t.starts_with("<codex_internal_context")
        || t.starts_with("<external_codex_apps_open_page")
        || t.starts_with("<recommended_plugins")
        || t.starts_with("Base directory for this skill:")
        || t.starts_with("The following is a <SYSTEM_MESSAGE>")
        || t.starts_with("The following is an <EPHEMERAL_MESSAGE>")
        || t.starts_with("<EPHEMERAL_MESSAGE>")
        || t.starts_with("<USER_SETTINGS_CHANGE>")
        || t.starts_with("<message sender=")
}

fn strip_tag_block(input: &str, open_prefix: &str, close_tag: &str) -> String {
    let mut s = input.to_owned();
    while let Some(start) = s.find(open_prefix) {
        if let Some(rel_end) = s[start..].find(close_tag) {
            let end = start + rel_end + close_tag.len();
            s.replace_range(start..end, " ");
        } else {
            s.truncate(start);
            break;
        }
    }
    s
}

fn strip_user_request_tags(raw: &str) -> String {
    let mut s = raw.trim().to_owned();
    if let Some(start) = s.find("<USER_REQUEST>") {
        let after = &s[start + "<USER_REQUEST>".len()..];
        if let Some(end) = after.find("</USER_REQUEST>") {
            s = after[..end].trim().to_owned();
        } else {
            s = after.trim().to_owned();
        }
    }
    if let Some(idx) = s.find("<ADDITIONAL_METADATA>") {
        s = s[..idx].trim().to_owned();
    }
    // Strip Codex / Claude injected XML blocks
    s = strip_tag_block(
        &s,
        "<external_codex_apps_open_page",
        "</external_codex_apps_open_page>",
    );
    s = strip_tag_block(&s, "<recommended_plugins", "</recommended_plugins>");
    s = strip_tag_block(&s, "<system-reminder>", "</system-reminder>");
    s = strip_tag_block(&s, "<command-message>", "</command-message>");
    s = strip_tag_block(&s, "<command-name>", "</command-name>");
    // Strip Antigravity injected blocks. The ephemeral preamble names its own tag, so it goes
    // together with the block it introduces before any bare block is matched.
    s = strip_tag_block(
        &s,
        "The following is an <EPHEMERAL_MESSAGE>",
        "</EPHEMERAL_MESSAGE>",
    );
    s = strip_tag_block(&s, "<EPHEMERAL_MESSAGE>", "</EPHEMERAL_MESSAGE>");
    s = strip_tag_block(&s, "<USER_SETTINGS_CHANGE>", "</USER_SETTINGS_CHANGE>");
    s = strip_tag_block(&s, "<message sender=", "</message>");
    // Unwrap <pasted_content ...>...</pasted_content> keeping the real user text inside
    while let Some(start) = s.find("<pasted_content") {
        if let Some(gt) = s[start..].find('>') {
            s.replace_range(start..start + gt + 1, "");
        } else {
            break;
        }
    }
    s = s.replace("</pasted_content>", "");
    s.trim().to_owned()
}

fn project_basename(cwd: Option<&str>) -> Option<String> {
    project_basename_in(cwd, dirs::home_dir().as_deref())
}

/// Composes decomposed Hangul jamo into precomposed syllables (the Hangul part of Unicode NFC).
/// macOS hands out the same Korean folder name in either form depending on the API a tool used,
/// so without this one folder yields two project labels that look identical but compare unequal.
pub(crate) fn compose_hangul(s: &str) -> String {
    const S_BASE: u32 = 0xAC00;
    const L_BASE: u32 = 0x1100;
    const V_BASE: u32 = 0x1161;
    const T_BASE: u32 = 0x11A7;
    const L_COUNT: u32 = 19;
    const V_COUNT: u32 = 21;
    const T_COUNT: u32 = 28;
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        let c = ch as u32;
        let composed = out.chars().next_back().map(|p| p as u32).and_then(|prev| {
            if (L_BASE..L_BASE + L_COUNT).contains(&prev) && (V_BASE..V_BASE + V_COUNT).contains(&c)
            {
                Some(S_BASE + ((prev - L_BASE) * V_COUNT + (c - V_BASE)) * T_COUNT)
            } else if (S_BASE..S_BASE + L_COUNT * V_COUNT * T_COUNT).contains(&prev)
                && (prev - S_BASE).is_multiple_of(T_COUNT)
                && (T_BASE + 1..T_BASE + T_COUNT).contains(&c)
            {
                Some(prev + (c - T_BASE))
            } else {
                None
            }
        });
        match composed.and_then(char::from_u32) {
            Some(syllable) => {
                out.pop();
                out.push(syllable);
            }
            None => out.push(ch),
        }
    }
    out
}

/// Human-friendly project label for a working directory. Agent worktrees are named after
/// throwaway branches (`<repo>/.claude/worktrees/sample-worktree`), so they are attributed to
/// the repository they belong to instead of the worktree folder.
fn project_basename_in(cwd: Option<&str>, home: Option<&Path>) -> Option<String> {
    let raw = cwd?.trim();
    let c = match raw.trim_end_matches('/') {
        "" if raw.starts_with('/') => "/",
        trimmed => trimmed,
    };
    if c.is_empty() {
        return None;
    }
    if c.contains("/scratch-workspaces/") {
        return Some("Claude Scratch".to_owned());
    }
    let basename = |p: &str| {
        Path::new(p)
            .file_name()
            .and_then(|n| n.to_str())
            .map(compose_hangul)
    };
    if let Some((repo, _)) = agent_worktree(c)
        && let Some(name) = basename(repo)
    {
        return Some(name);
    }
    // `~/.codex/worktrees/<id>/<repo>[/sub/dir]` -> `<repo>`
    if let Some((_, rest)) = c.split_once("/.codex/worktrees/")
        && let Some(repo) = rest.split('/').filter(|part| !part.is_empty()).nth(1)
    {
        return Some(compose_hangul(repo));
    }
    if home.is_some_and(|h| Path::new(c) == h) {
        return Some("Home".to_owned());
    }
    basename(c)
}

/// The owning repository and checkout root of a path inside an agent worktree.
fn agent_worktree(cwd: &str) -> Option<(&str, &Path)> {
    let path = Path::new(cwd.trim());
    for root in path.ancestors() {
        let parent = root.parent()?;
        let repo = if parent.ends_with(".nocap-worktrees") {
            parent.parent()?
        } else if parent.ends_with(".claude/worktrees") {
            parent.parent()?.parent()?
        } else {
            continue;
        };
        return Some((repo.to_str()?, root));
    }
    None
}

/// Recover the owning repository only after the checkout itself has disappeared.
fn deleted_worktree_repo(cwd: &str) -> Option<String> {
    let (repo, worktree) = agent_worktree(cwd)?;
    (matches!(worktree.try_exists(), Ok(false)) && Path::new(repo).is_dir())
        .then(|| repo.to_owned())
}

/// Decodes `%XX` escapes to raw bytes and reads the result as UTF-8 (lossy on invalid
/// sequences). Malformed escapes are kept verbatim, and `+` stays a literal plus because this
/// is used for `file://` URI paths, not form-encoded query strings.
fn percent_decode_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(hi << 4 | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Inverse of [`percent_decode_path`]: escapes everything except unreserved characters and `/`.
fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for &b in path.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `file:///Users/me/My%20Repo/` -> `/Users/me/My Repo`. Non-local or non-file URIs yield `None`.
fn file_uri_to_path(uri: &str) -> Option<String> {
    let rest = uri.trim().strip_prefix("file://")?;
    let (host, path) = rest.split_at(rest.find('/')?);
    if !(host.is_empty() || host.eq_ignore_ascii_case("localhost")) {
        return None;
    }
    let decoded = percent_decode_path(path);
    if decoded.chars().any(char::is_control) {
        return None;
    }
    let trimmed = decoded.trim_end_matches('/');
    Some(if trimmed.is_empty() { "/" } else { trimmed }.to_owned())
}

/// First local folder of an Antigravity `workspace_uris` JSON array.
fn antigravity_workspace_path(workspace_uris: &str) -> Option<String> {
    serde_json::from_str::<Value>(workspace_uris.trim())
        .ok()?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .find_map(file_uri_to_path)
}

fn extract_content_text(val: &Value, is_user: bool) -> Option<String> {
    if let Some(s) = val.as_str() {
        let cleaned = if is_user {
            strip_user_request_tags(s)
        } else {
            s.trim().to_owned()
        };
        if cleaned.is_empty() || (is_user && is_boilerplate_user_text(&cleaned)) {
            return None;
        }
        return Some(cleaned);
    }
    if let Some(arr) = val.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if matches!(item_type, "tool_use" | "tool_result" | "thinking") {
                continue;
            }
            if let Some(txt) = item.get("text").and_then(|v| v.as_str()) {
                let cleaned = if is_user {
                    strip_user_request_tags(txt)
                } else {
                    txt.trim().to_owned()
                };
                if cleaned.is_empty() {
                    continue;
                }
                if is_user && is_boilerplate_user_text(&cleaned) {
                    continue;
                }
                parts.push(cleaned);
            }
        }
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileVersion {
    modified: SystemTime,
    len: u64,
}

impl FileVersion {
    fn from_metadata(meta: fs::Metadata) -> io::Result<Self> {
        Ok(Self {
            modified: meta.modified()?,
            len: meta.len(),
        })
    }
}

struct TranscriptFile {
    path: PathBuf,
    version: FileVersion,
}

struct SummaryFacts {
    base: SessionSummary,
    // A foreground run overrides the SDK-origin heuristic, but never the sidechain flag.
    sdk_worker: bool,
}

struct ParsedTranscript {
    facts: SummaryFacts,
    messages: Vec<SessionMessage>,
}

struct CacheEntry {
    version: FileVersion,
    subagent: OnceLock<bool>,
    background: OnceLock<bool>,
    summary: OnceLock<Option<(SummaryFacts, TurnFacts)>>,
    loading: Mutex<()>,
}

// Only the path lookup and eviction hold the global lock. In-flight readers retain their
// own version via Arc, so an older scan cannot publish data into a newer version's slots.
fn cache_entry(file: &TranscriptFile) -> Arc<CacheEntry> {
    type Entries = HashMap<PathBuf, (std::time::Instant, Arc<CacheEntry>)>;
    static CACHE: OnceLock<Mutex<Entries>> = OnceLock::new();
    // Foreground-only listings look past hundreds of headless worker transcripts per provider
    // (see the *_SCAN_* caps), so every candidate must stay cached between polls.
    const CAPACITY: usize = 2048;
    let mut entries = CACHE
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    if let Some((used, entry)) = entries.get_mut(&file.path)
        && entry.version == file.version
    {
        *used = now;
        return Arc::clone(entry);
    }
    if entries.len() >= CAPACITY
        && !entries.contains_key(&file.path)
        && let Some(oldest) = entries
            .iter()
            .min_by_key(|(_, (used, _))| *used)
            .map(|(path, _)| path.clone())
    {
        entries.remove(&oldest);
    }
    let entry = Arc::new(CacheEntry {
        version: file.version,
        subagent: OnceLock::new(),
        background: OnceLock::new(),
        summary: OnceLock::new(),
        loading: Mutex::new(()),
    });
    entries.insert(file.path.clone(), (now, Arc::clone(&entry)));
    entry
}

// Transient open/read failures must be retried even if the file's version stays the same.
impl CacheEntry {
    fn read<'a, T>(
        &self,
        slot: &'a OnceLock<T>,
        read: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<&'a T> {
        if let Some(value) = slot.get() {
            return Ok(value);
        }
        let _guard = self.loading.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(value) = slot.get() {
            return Ok(value);
        }
        let value = read()?;
        Ok(slot.get_or_init(|| value))
    }
}

// ============================================================
// 1. OpenAI Codex (~/.codex/sessions/YYYY/MM/DD/*.jsonl)
// ============================================================

/// `session_meta` payload from the first line of a Codex rollout, if that is what the line holds.
fn codex_session_meta_payload(path: &Path) -> io::Result<Option<Value>> {
    let mut reader = BufReader::new(open_transcript(path)?);
    let mut first_line = Vec::new();
    reader.read_until(b'\n', &mut first_line)?;
    let Ok(mut obj) = serde_json::from_slice::<Value>(&first_line) else {
        return Ok(None);
    };
    if obj.get("type").and_then(|v| v.as_str()) != Some("session_meta") {
        return Ok(None);
    }
    Ok(obj.get_mut("payload").map(Value::take))
}

fn codex_payload_is_subagent(payload: &Value) -> bool {
    payload.get("thread_source").and_then(|v| v.as_str()) == Some("subagent")
        || payload
            .get("source")
            .and_then(|v| v.as_object())
            .is_some_and(|m| m.contains_key("subagent"))
}

/// Headless `codex exec` runs and spawned subagents, as recorded in a `session_meta` payload.
fn codex_payload_is_headless(payload: &Value) -> bool {
    let is_subagent_label = |s: &str| s.to_ascii_lowercase().contains("subagent");
    payload.get("source").is_some_and(|src| {
        src.as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("exec") || is_subagent_label(s))
            || src.as_object().is_some_and(|m| m.contains_key("subagent"))
    }) || payload
        .get("originator")
        .and_then(|v| v.as_str())
        .is_some_and(|o| o.eq_ignore_ascii_case("codex_exec") || is_subagent_label(o))
}

/// Fast 1-line peek to exclude Codex internal subagent worker rollouts (thread_source == "subagent")
fn is_codex_subagent_file(path: &Path) -> io::Result<bool> {
    Ok(codex_session_meta_payload(path)?.is_some_and(|p| codex_payload_is_subagent(&p)))
}

/// Fast 1-line peek for any Codex background rollout: subagents plus headless `codex exec`
/// swarm workers. Lets foreground-only listings skip them without parsing the transcript.
fn is_codex_background_file(path: &Path) -> io::Result<bool> {
    Ok(codex_session_meta_payload(path)?
        .is_some_and(|p| codex_payload_is_subagent(&p) || codex_payload_is_headless(&p)))
}

/// Every Codex rollout, most recently modified first.
fn sorted_codex_files(home: &Path) -> Vec<TranscriptFile> {
    let mut files = Vec::new();
    collect_jsonl_recursive(&home.join(".codex/sessions"), 4, &mut files);
    files.sort_by_key(|f| std::cmp::Reverse(f.version.modified));
    files
}

fn is_cached_codex_subagent(file: &TranscriptFile) -> bool {
    let entry = cache_entry(file);
    entry
        .read(&entry.subagent, || is_codex_subagent_file(&file.path))
        .copied()
        .unwrap_or(false)
}

fn is_cached_codex_background(file: &TranscriptFile) -> bool {
    let entry = cache_entry(file);
    entry
        .read(&entry.background, || is_codex_background_file(&file.path))
        .copied()
        .unwrap_or(false)
}

fn collect_codex_files(home: &Path, limit: usize) -> Vec<TranscriptFile> {
    sorted_codex_files(home)
        .into_iter()
        .filter(|file| !is_cached_codex_subagent(file))
        .take(limit)
        .collect()
}

fn collect_jsonl_recursive(dir: &Path, depth: usize, out: &mut Vec<TranscriptFile>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            collect_jsonl_recursive(&path, depth - 1, out);
        } else if path.extension().is_some_and(|e| e == "jsonl")
            && let Ok(version) = FileVersion::from_metadata(meta)
        {
            out.push(TranscriptFile { path, version });
        }
    }
}

fn codex_session_id_from_path(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_owned()
}

type IndexCache<T> = OnceLock<Mutex<(Option<std::time::Instant>, Arc<HashMap<String, T>>)>>;

/// Shared 15s cache for the read-only `sqlite3` indexes so `/api/sessions` polling never spawns
/// `sqlite3` in a loop. A failed query keeps serving the previous snapshot and retries shortly,
/// so a briefly locked database cannot make archived chats or subagents reappear.
fn cached_sqlite_index<T>(
    cache: &'static IndexCache<T>,
    load: impl FnOnce() -> Option<HashMap<String, T>>,
) -> Arc<HashMap<String, T>> {
    const TTL: std::time::Duration = std::time::Duration::from_secs(15);
    const RETRY: std::time::Duration = std::time::Duration::from_secs(2);
    let mut cache = cache
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(valid_until) = cache.0
        && std::time::Instant::now() < valid_until
    {
        return Arc::clone(&cache.1);
    }
    let now = std::time::Instant::now();
    match load() {
        Some(map) => *cache = (Some(now + TTL), Arc::new(map)),
        None => cache.0 = Some(now + RETRY),
    }
    Arc::clone(&cache.1)
}

/// Runs one read-only query through the system `sqlite3` and returns tab-separated rows.
/// `Some(String::new())` when the database does not exist; `None` when the query failed.
fn query_sqlite_readonly(db: &Path, sql: &str) -> Option<String> {
    if !db.is_file() {
        return Some(String::new());
    }
    let run = |target: &std::ffi::OsStr| {
        let out = std::process::Command::new("/usr/bin/sqlite3")
            .args(["-readonly", "-separator", "\t"])
            .arg(target)
            .arg(sql)
            .stdin(std::process::Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    // A WAL-mode database cannot be opened read-only once its owner has closed it and removed
    // the `-wal`/`-shm` files (apps do this between writes, not only on quit). Reading the main
    // file as immutable needs neither, and never creates files next to the app's data.
    run(db.as_os_str()).or_else(|| {
        let uri = format!("file:{}?immutable=1", percent_encode_path(db.to_str()?));
        run(uri.as_ref())
    })
}

/// SQL expression flattening a text column to one bounded line, so it survives the
/// tab/newline-delimited `sqlite3` output.
fn sql_one_line(column: &str) -> String {
    format!(
        "substr(replace(replace(replace(coalesce({column}, ''), char(13), ' '), char(10), ' '), char(9), ' '), 1, 400)"
    )
}

/// Normalize a filesystem path for exact map lookups across NFD/NFC Hangul and trailing slashes.
fn normalize_lookup_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        if raw.trim().starts_with('/') {
            "/".to_owned()
        } else {
            String::new()
        }
    } else {
        compose_hangul(trimmed)
    }
}

fn project_name_for_cwd<'a>(roots: &'a HashMap<String, String>, cwd: &str) -> Option<&'a String> {
    if let Some((repo, _)) = agent_worktree(cwd)
        && let Some(name) = roots.get(&normalize_lookup_path(repo))
    {
        return Some(name);
    }
    roots.get(&normalize_lookup_path(cwd))
}

/// Codex Desktop's own record of a thread (`threads` in `~/.codex/state_5.sqlite`).
#[derive(Debug, Clone, Default, PartialEq)]
struct CodexDesktopMeta {
    /// Official sidebar title: the user-visible `name`, else Codex's auto `title`.
    title: Option<String>,
    archived: bool,
    cwd: Option<String>,
    /// Official renamed project label from `projects.name` (when configured in Codex Desktop).
    project_name: Option<String>,
}

/// Rows of `id \t name \t title \t archived \t cwd [\t project_name]`.
fn parse_codex_threads(rows: &str) -> HashMap<String, CodexDesktopMeta> {
    let mut map = HashMap::new();
    for line in rows.lines() {
        let mut cols = line.split('\t');
        let (Some(id), Some(name), Some(title), Some(archived), Some(cwd)) = (
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
        ) else {
            continue;
        };
        let project_name = cols
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(compose_hangul);
        let id = id.trim();
        if id.is_empty() {
            continue;
        }
        let name = clean_snippet(name, 72);
        // An unnamed thread's `title` is its raw first prompt, so it gets the same cleanup as
        // prompts read from the transcript.
        let title = Some(name).filter(|n| !n.is_empty()).or_else(|| {
            let prompt = strip_user_request_tags(title);
            (!is_boilerplate_user_text(&prompt))
                .then(|| clean_snippet(&prompt, 72))
                .filter(|t| !t.is_empty())
        });
        let cwd = cwd.trim();
        map.insert(
            id.to_owned(),
            CodexDesktopMeta {
                title,
                archived: archived.trim().parse::<i64>().is_ok_and(|v| v != 0),
                cwd: (!cwd.is_empty()).then(|| cwd.to_owned()),
                project_name,
            },
        );
    }
    map
}

fn parse_codex_project_roots(rows: &str) -> HashMap<String, String> {
    let mut roots = HashMap::new();
    for line in rows.lines() {
        let Some((path, name)) = line.split_once('\t') else {
            continue;
        };
        let key = normalize_lookup_path(path);
        let label = compose_hangul(name.trim());
        if !key.is_empty() && !label.is_empty() {
            roots.insert(key, label);
        }
    }
    roots
}

fn read_codex_project_roots(db: &Path) -> Option<HashMap<String, String>> {
    let sql = format!(
        "SELECT {}, {} FROM project_roots r JOIN projects p ON p.id = r.project_id WHERE length(trim(p.name)) > 0;",
        sql_one_line("r.path"),
        sql_one_line("p.name"),
    );
    Some(
        query_sqlite_readonly(db, &sql)
            .map(|rows| parse_codex_project_roots(&rows))
            .unwrap_or_default(),
    )
}

fn read_codex_desktop_index(db: &Path) -> Option<HashMap<String, CodexDesktopMeta>> {
    let query_with_projects = format!(
        "SELECT t.id, {}, {}, t.archived, {}, {} FROM threads t LEFT JOIN projects p ON p.id = t.project_id;",
        sql_one_line("t.name"),
        sql_one_line("t.title"),
        sql_one_line("t.cwd"),
        sql_one_line("p.name"),
    );
    let legacy_query = |name: &str| {
        format!(
            "SELECT id, {}, {}, archived, {} FROM threads;",
            sql_one_line(name),
            sql_one_line("title"),
            sql_one_line("cwd"),
        )
    };
    // Older Codex builds have no `projects`/`project_id` or `name` column; fall back gracefully.
    let mut map = query_sqlite_readonly(db, &query_with_projects)
        .or_else(|| query_sqlite_readonly(db, &legacy_query("name")))
        .or_else(|| query_sqlite_readonly(db, &legacy_query("NULL")))
        .map(|rows| parse_codex_threads(&rows))?;
    // Fill renamed project labels for threads whose project_id was null by matching cwd against project_roots.
    if let Some(roots) = read_codex_project_roots(db)
        && !roots.is_empty()
    {
        for meta in map.values_mut() {
            if meta.project_name.is_none()
                && let Some(cwd) = meta.cwd.as_deref()
                && let Some(name) = project_name_for_cwd(&roots, cwd)
            {
                meta.project_name = Some(name.clone());
            }
        }
    }
    Some(map)
}

/// Fast read-only index of Codex Desktop threads (official title, archived flag, cwd, renamed project).
fn load_codex_desktop_index() -> Arc<HashMap<String, CodexDesktopMeta>> {
    static CACHE: IndexCache<CodexDesktopMeta> = OnceLock::new();
    cached_sqlite_index(&CACHE, || {
        read_codex_desktop_index(&dirs::home_dir()?.join(".codex/state_5.sqlite"))
    })
}

/// Fast read-only index of Codex Desktop renamed project roots (`normalized_cwd -> project_name`).
fn load_codex_project_roots() -> Arc<HashMap<String, String>> {
    static CACHE: IndexCache<String> = OnceLock::new();
    cached_sqlite_index(&CACHE, || {
        read_codex_project_roots(&dirs::home_dir()?.join(".codex/state_5.sqlite"))
    })
}

/// Antigravity's own record of a conversation (`conversation_summaries` in
/// `~/.gemini/antigravity/conversation_summaries.db`).
#[derive(Debug, Clone, Default, PartialEq)]
struct AntigravityMeta {
    /// Official sidebar title, when Antigravity has generated one.
    title: Option<String>,
    /// First local workspace folder of the conversation.
    cwd: Option<String>,
    /// Official renamed project name from `~/.gemini/config/projects/*.json` or `conversations_fts`.
    project_name: Option<String>,
    /// Spawned by another conversation, or an internal conversation Antigravity killed.
    is_background: bool,
}

/// Read Antigravity's authoritative project definitions (`~/.gemini/config/projects/*.json`)
/// into `(project_id -> display_name, normalized_folder_path -> display_name)`.
fn read_antigravity_project_names(
    projects_dir: &Path,
) -> (HashMap<String, String>, HashMap<String, String>) {
    let mut by_id = HashMap::new();
    let mut by_path = HashMap::new();
    let Ok(entries) = fs::read_dir(projects_dir) else {
        return (by_id, by_path);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(obj) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(name) = obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(compose_hangul)
        else {
            continue;
        };
        if let Some(id) = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            by_id.insert(id.to_owned(), name.clone());
        }
        if let Some(resources) = obj
            .pointer("/projectResources/resources")
            .and_then(Value::as_array)
        {
            for res in resources {
                let uri = res
                    .get("folderUri")
                    .or_else(|| res.pointer("/gitFolder/folderUri"))
                    .and_then(Value::as_str);
                if let Some(uri) = uri
                    && let Some(local) = file_uri_to_path(uri)
                {
                    let key = normalize_lookup_path(&local);
                    if !key.is_empty() {
                        by_path.insert(key, name.clone());
                    }
                }
            }
        }
    }
    (by_id, by_path)
}

/// Rows of `conversation_id \t title \t workspace_uris \t parent_conversation_id \t nesting_depth \t killed [\t project_id]`.
fn parse_antigravity_summaries_with_projects(
    rows: &str,
    by_id: &HashMap<String, String>,
    by_path: &HashMap<String, String>,
) -> HashMap<String, AntigravityMeta> {
    let mut map = HashMap::new();
    for line in rows.lines() {
        let mut cols = line.split('\t');
        let (Some(id), Some(title), Some(uris), Some(parent), Some(depth), Some(killed)) = (
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
        ) else {
            continue;
        };
        let project_id = cols.next().map(str::trim).filter(|s| !s.is_empty());
        let id = id.trim();
        if id.is_empty() {
            continue;
        }
        let flag = |raw: &str| {
            let raw = raw.trim();
            raw.parse::<i64>().is_ok_and(|v| v != 0) || raw.eq_ignore_ascii_case("true")
        };
        let title = clean_snippet(title, 72);
        let cwd = antigravity_workspace_path(uris);
        let project_name = project_id
            .and_then(|pid| by_id.get(pid).cloned())
            .or_else(|| {
                cwd.as_deref()
                    .and_then(|c| project_name_for_cwd(by_path, c).cloned())
            });
        map.insert(
            id.to_owned(),
            AntigravityMeta {
                title: (!title.is_empty()).then_some(title),
                cwd,
                project_name,
                is_background: depth.trim().parse::<i64>().is_ok_and(|d| d > 0)
                    || !parent.trim().is_empty()
                    || flag(killed),
            },
        );
    }
    map
}

/// Rows of `conversation_id \t title \t workspace_uris \t parent_conversation_id \t nesting_depth \t killed`.
#[cfg_attr(not(test), allow(dead_code))]
fn parse_antigravity_summaries(rows: &str) -> HashMap<String, AntigravityMeta> {
    parse_antigravity_summaries_with_projects(rows, &HashMap::new(), &HashMap::new())
}

/// Rows of `conversation_id \t parent_id` from `conversation_parents`: spawned conversations
/// that may have no `conversation_summaries` row of their own. They inherit the parent's folder.
fn apply_antigravity_parents(map: &mut HashMap<String, AntigravityMeta>, rows: &str) {
    for line in rows.lines() {
        let Some((child, parent)) = line.split_once('\t') else {
            continue;
        };
        let (child, parent) = (child.trim(), parent.trim());
        if child.is_empty() || parent.is_empty() {
            continue;
        }
        let parent_cwd = map.get(parent).and_then(|m| m.cwd.clone());
        let parent_project = map.get(parent).and_then(|m| m.project_name.clone());
        let meta = map.entry(child.to_owned()).or_default();
        meta.is_background = true;
        if meta.cwd.is_none() {
            meta.cwd = parent_cwd;
        }
        if meta.project_name.is_none() {
            meta.project_name = parent_project;
        }
    }
}

fn read_antigravity_index_with_projects(
    db: &Path,
    projects_dir: Option<&Path>,
) -> Option<HashMap<String, AntigravityMeta>> {
    let (by_id, by_path) = projects_dir
        .map(read_antigravity_project_names)
        .unwrap_or_default();
    let sql_with_project = format!(
        "SELECT conversation_id, {}, {}, {}, nesting_depth, killed, {} FROM conversation_summaries;",
        sql_one_line("title"),
        "replace(replace(replace(coalesce(workspace_uris, ''), char(13), ''), char(10), ''), char(9), '')",
        sql_one_line("parent_conversation_id"),
        sql_one_line("project_id"),
    );
    let legacy_sql = format!(
        "SELECT conversation_id, {}, {}, {}, nesting_depth, killed FROM conversation_summaries;",
        sql_one_line("title"),
        "replace(replace(replace(coalesce(workspace_uris, ''), char(13), ''), char(10), ''), char(9), '')",
        sql_one_line("parent_conversation_id"),
    );
    let rows = query_sqlite_readonly(db, &sql_with_project)
        .or_else(|| query_sqlite_readonly(db, &legacy_sql))?;
    let mut map = parse_antigravity_summaries_with_projects(&rows, &by_id, &by_path);
    // Secondary fallback: `conversations_fts` also stores Antigravity's resolved project display name.
    if let Some(fts_rows) = query_sqlite_readonly(
        db,
        &format!(
            "SELECT DISTINCT conversation_id, {} FROM conversations_fts WHERE project IS NOT NULL AND length(trim(project)) > 0;",
            sql_one_line("project"),
        ),
    ) {
        for line in fts_rows.lines() {
            let Some((cid, proj)) = line.split_once('\t') else {
                continue;
            };
            let proj = compose_hangul(proj.trim());
            if !proj.is_empty()
                && let Some(meta) = map.get_mut(cid.trim())
                && meta.project_name.is_none()
            {
                meta.project_name = Some(proj);
            }
        }
    }
    // Optional table: absent in older Antigravity builds.
    if let Some(rows) = query_sqlite_readonly(
        db,
        "SELECT conversation_id, parent_id FROM conversation_parents;",
    ) {
        apply_antigravity_parents(&mut map, &rows);
    }
    Some(map)
}

#[cfg_attr(not(test), allow(dead_code))]
fn read_antigravity_index(db: &Path) -> Option<HashMap<String, AntigravityMeta>> {
    read_antigravity_index_with_projects(db, None)
}

/// Antigravity keeps one store per client under `~/.gemini`: `antigravity-cli` for the `agy` CLI
/// (what nocap's own chats use, and the only kind `agy` can resume) and `antigravity` for the
/// Desktop app. Both use the same layout. CLI comes first: it wins when both hold a conversation.
const ANTIGRAVITY_STORES: [&str; 2] = ["antigravity-cli", "antigravity"];
const ANTIGRAVITY_TRANSCRIPT: &str = ".system_generated/logs/transcript.jsonl";

/// Lays the CLI index over the Desktop one. A conversation known to both keeps the CLI record,
/// with any field the CLI left empty filled from Desktop.
fn merge_antigravity_indexes(
    desktop: HashMap<String, AntigravityMeta>,
    cli: HashMap<String, AntigravityMeta>,
) -> HashMap<String, AntigravityMeta> {
    let mut merged = desktop;
    for (id, mut meta) in cli {
        if let Some(desktop) = merged.remove(&id) {
            meta.title = meta.title.or(desktop.title);
            meta.cwd = meta.cwd.or(desktop.cwd);
            meta.project_name = meta.project_name.or(desktop.project_name);
            meta.is_background |= desktop.is_background;
        }
        merged.insert(id, meta);
    }
    merged
}

/// Desktop and CLI `conversation_summaries.db` under `home`, merged. A Desktop failure is
/// reported as `None` so the caller keeps its previous snapshot; an unreadable CLI database only
/// costs the CLI rows, so it can never take the Desktop index down with it.
fn read_antigravity_indexes(home: &Path) -> Option<HashMap<String, AntigravityMeta>> {
    let projects = home.join(".gemini/config/projects");
    let read = |store: &str| {
        read_antigravity_index_with_projects(
            &home
                .join(".gemini")
                .join(store)
                .join("conversation_summaries.db"),
            Some(&projects),
        )
    };
    let desktop = read("antigravity")?;
    Some(merge_antigravity_indexes(
        desktop,
        read("antigravity-cli").unwrap_or_default(),
    ))
}

/// Fast read-only index of Antigravity conversations (official title, workspace, renamed project,
/// subagent flags) across the Desktop and CLI stores.
fn load_antigravity_index() -> Arc<HashMap<String, AntigravityMeta>> {
    static CACHE: IndexCache<AntigravityMeta> = OnceLock::new();
    cached_sqlite_index(&CACHE, || read_antigravity_indexes(&dirs::home_dir()?))
}

/// True when `agy` itself owns this conversation (`antigravity-cli/conversations/<id>.db`), the
/// same file the harness checks before it passes `--conversation`. Desktop-only chats have none.
///
/// The `.gemini` directory is taken from the transcript's own location
/// (`<.gemini>/<store>/brain/<id>/.system_generated/logs/transcript.jsonl`) so the answer always
/// describes the store the transcript came from.
fn antigravity_cli_resumable(transcript: &Path, id: &str) -> bool {
    if !is_valid_session_id(id) {
        return false;
    }
    let has_db = |gemini: &Path| {
        gemini
            .join("antigravity-cli/conversations")
            .join(format!("{id}.db"))
            .is_file()
    };
    match transcript.ancestors().nth(6) {
        Some(gemini) if gemini.file_name().is_some_and(|n| n == ".gemini") => has_db(gemini),
        _ => dirs::home_dir().is_some_and(|home| has_db(&home.join(".gemini"))),
    }
}

fn parse_codex_file(
    path: &Path,
    mtime: SystemTime,
    detail_mode: bool,
) -> io::Result<Option<ParsedTranscript>> {
    let mut cwd: Option<String> = None;
    let mut resume_id: Option<String> = None;
    let mut originator: Option<String> = None;
    let mut model: Option<String> = None;
    let mut is_background_worker = false;
    let mut messages: Vec<SessionMessage> = Vec::new();

    visit_matching_lines(
        path,
        detail_mode,
        256 * 1024,
        3 * 1024 * 1024,
        |line| {
            line.contains("\"session_meta\"")
                || (line.contains("\"response_item\"")
                    && (line.contains("\"user\"") || line.contains("\"assistant\"")))
                || line.contains("\"user_message\"")
                || line.contains("\"turn_context\"")
        },
        |line| {
            let Ok(obj) = serde_json::from_str::<Value>(line) else {
                return;
            };
            let kind = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let ts = obj
                .get("timestamp")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            let Some(payload) = obj.get("payload") else {
                return;
            };

            if kind == "session_meta" {
                if cwd.is_none() {
                    cwd = payload
                        .get("cwd")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned);
                }
                if resume_id.is_none() {
                    resume_id = payload
                        .get("id")
                        .or_else(|| payload.get("session_id"))
                        .and_then(|v| v.as_str())
                        .map(str::to_owned);
                }
                if originator.is_none() {
                    originator = payload
                        .get("originator")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned);
                }
                is_background_worker |= codex_payload_is_headless(payload);
            } else if kind == "turn_context" {
                // Written once per turn; the last one is the model the chat is on now.
                if let Some(m) = payload
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                {
                    model = Some(m.to_owned());
                }
            } else if kind == "response_item"
                && payload.get("type").and_then(|v| v.as_str()) == Some("message")
            {
                let role = payload.get("role").and_then(|v| v.as_str()).unwrap_or("");
                if role != "user" && role != "assistant" {
                    return;
                }
                let is_user = role == "user";
                if let Some(content) = payload
                    .get("content")
                    .and_then(|c| extract_content_text(c, is_user))
                {
                    messages.push(SessionMessage {
                        role: role.to_owned(),
                        text: content,
                        timestamp: ts,
                        model: if is_user { None } else { model.clone() },
                    });
                }
            } else if kind == "event_msg"
                && payload.get("type").and_then(|v| v.as_str()) == Some("user_message")
                && let Some(raw) = payload.get("message").and_then(|v| v.as_str())
            {
                let cleaned = strip_user_request_tags(raw);
                if !cleaned.is_empty() && !is_boilerplate_user_text(&cleaned) {
                    // Avoid duplicate if same user message was already emitted as response_item
                    let is_dup = messages
                        .last()
                        .is_some_and(|m| m.role == "user" && m.text == cleaned);
                    if !is_dup {
                        messages.push(SessionMessage {
                            role: "user".into(),
                            text: cleaned,
                            timestamp: ts,
                            model: None,
                        });
                    }
                }
            }
        },
    )?;

    // Skip sessions with zero real human prompts
    let has_user = messages.iter().any(|m| m.role == "user");
    if messages.is_empty() || !has_user {
        return Ok(None);
    }

    let first_user = messages
        .iter()
        .find(|m| m.role == "user")
        .map(|m| m.text.as_str());
    let last_user = messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .map(|m| clean_snippet(&m.text, 140));
    let last_assistant = messages
        .iter()
        .rev()
        .find(|m| m.role == "assistant")
        .map(|m| clean_snippet(&m.text, 160));

    let project = project_basename(cwd.as_deref());
    let title = first_user
        .map(|s| clean_snippet(s, 72))
        .or_else(|| project.clone())
        .unwrap_or_else(|| "Codex Session".into());

    let updated_at = last_message_timestamp(&messages, mtime);
    let native_app = if originator
        .as_deref()
        .is_some_and(|o| o.to_lowercase().contains("desktop"))
    {
        "Codex / ChatGPT".into()
    } else {
        "Codex CLI / Terminal".into()
    };

    let msg_count = messages.len();
    if detail_mode && messages.len() > 80 {
        messages = messages.split_off(messages.len() - 80);
    }

    let file_id = codex_session_id_from_path(path);
    // `session_meta` can be missing or cut off (its line outgrows the head window); the rollout
    // file name still ends in the thread UUID, which is all `codex resume` needs.
    let resume_id = resume_id.or_else(|| extract_codex_thread_uuid(&file_id));
    Ok(Some(ParsedTranscript {
        facts: SummaryFacts {
            sdk_worker: false,
            base: SessionSummary {
                id: file_id,
                resume_id,
                provider: ProviderKind::Codex,
                provider_name: "OpenAI Codex".into(),
                title,
                project,
                cwd,
                last_user_message: last_user,
                last_assistant_message: last_assistant,
                updated_at,
                status: String::new(),
                message_count: msg_count,
                model,
                native_app,
                profile_label: None,
                is_background_worker,
                turn_completed: false,
                cli_resumable: true,
            },
        },
        messages,
    }))
}

// ============================================================
// 2. Claude Code (~/.claude/projects/<dir>/*.jsonl)
// ============================================================

#[derive(Debug, Clone)]
struct ClaudeDesktopMeta {
    desktop_session_id: String, // e.g. "local_048cfbc8-..."
    title: Option<String>,
    is_archived: bool,
    last_activity_at: i64,
    profile_dir: Option<PathBuf>,
    profile_owner: Option<String>,
}

impl ClaudeDesktopMeta {
    // Compare all remaining observable fields on ties, independently of read_dir order.
    fn priority(&self) -> impl Ord + '_ {
        (
            !self.is_archived,
            self.last_activity_at,
            &self.profile_dir,
            &self.desktop_session_id,
            &self.title,
            &self.profile_owner,
        )
    }
}

fn real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

fn real_dir_entries(path: &Path) -> impl Iterator<Item = fs::DirEntry> + use<> {
    let entries = if real_dir(path) { fs::read_dir(path).ok() } else { None };
    entries.into_iter().flatten().filter_map(Result::ok)
}

fn is_safe_owner_display_char(c: char) -> bool {
    !c.is_control()
        && !matches!(
            c,
            '\u{200E}' | '\u{200F}' | '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )
}

fn claude_profile_owner(profile: &Path) -> Option<String> {
    let path = profile.join(".nocap-owner");
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > 256 {
        return None;
    }
    let mut owner = String::new();
    File::open(path)
        .ok()?
        .take(257)
        .read_to_string(&mut owner)
        .ok()?;
    let trimmed = owner.trim();
    (owner.len() <= 256
        && !trimmed.is_empty()
        && trimmed.chars().all(is_safe_owner_display_char))
    .then(|| trimmed.to_owned())
}

fn scan_claude_desktop_profile(
    root: &Path,
    isolated: bool,
    map: &mut HashMap<String, ClaudeDesktopMeta>,
) {
    if !real_dir(root) {
        return;
    }
    let profile_dir = isolated.then(|| root.to_owned());
    let profile_owner = profile_dir.as_deref().and_then(claude_profile_owner);
    let entries = real_dir_entries(&root.join("claude-code-sessions"))
        .flat_map(|org| real_dir_entries(&org.path()))
        .flat_map(|space| real_dir_entries(&space.path()));
    for entry in entries {
        let path = entry.path();
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !stem.starts_with("local_")
            || path.extension().is_none_or(|s| s != "json")
            || !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
        {
            continue;
        }
        let Some(obj) = fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        else {
            continue;
        };
        let desktop_id = obj["sessionId"]
            .as_str()
            .map(str::trim)
            .filter(|s| s.starts_with("local_") && is_valid_session_id(s))
            .unwrap_or(stem);
        let cli_id = obj["cliSessionId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let meta = ClaudeDesktopMeta {
            desktop_session_id: desktop_id.to_owned(),
            title: obj["title"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| clean_snippet(s, 72)),
            is_archived: obj["isArchived"].as_bool().unwrap_or(false),
            last_activity_at: obj["lastActivityAt"].as_i64().unwrap_or(0),
            profile_dir: profile_dir.clone(),
            profile_owner: profile_owner.clone(),
        };
        // A local_ ID identifies a specific desktop thread even if another profile
        // wins the CLI-ID conflict or before a CLI session ID is recorded.
        for id in cli_id.into_iter().chain(std::iter::once(desktop_id)) {
            if map
                .get(id)
                .is_none_or(|previous| meta.priority() > previous.priority())
            {
                map.insert(id.to_owned(), meta.clone());
            }
        }
    }
}

fn scan_claude_desktop_roots(home: &Path, data_dir: &Path) -> HashMap<String, ClaudeDesktopMeta> {
    let mut map = HashMap::new();
    let library = home.join("Library");
    let support = library.join("Application Support");
    let home_support_exists = real_dir(&library) && real_dir(&support);
    if home_support_exists {
        scan_claude_desktop_profile(&support.join("Claude"), false, &mut map);
    }
    let mut seen = HashSet::new();
    for data in [data_dir, &support] {
        if (data == support && !home_support_exists)
            || !real_dir(data)
            || !real_dir(&data.join("nocap"))
        {
            continue;
        }
        let profiles = data.join("nocap/claude-profiles");
        if !real_dir(&profiles)
            || !seen.insert(profiles.canonicalize().unwrap_or_else(|_| profiles.clone()))
        {
            continue;
        }
        for profile in real_dir_entries(&profiles) {
            scan_claude_desktop_profile(&profile.path(), true, &mut map);
        }
    }
    map
}

fn load_claude_desktop_index() -> HashMap<String, ClaudeDesktopMeta> {
    load_claude_desktop_index_inner(false)
}

fn load_claude_desktop_index_inner(force_refresh: bool) -> HashMap<String, ClaudeDesktopMeta> {
    static CACHE: OnceLock<Mutex<(Option<std::time::Instant>, HashMap<String, ClaudeDesktopMeta>)>> =
        OnceLock::new();
    let mut cache = CACHE
        .get_or_init(|| Mutex::new((None, HashMap::new())))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !force_refresh
        && let Some(refreshed_at) = cache.0
        && refreshed_at.elapsed() < std::time::Duration::from_secs(10)
    {
        return cache.1.clone();
    }
    let Some(home) = dirs::home_dir() else {
        return HashMap::new();
    };
    let data = dirs::data_local_dir().unwrap_or_else(|| home.join("Library/Application Support"));
    let map = scan_claude_desktop_roots(&home, &data);
    *cache = (Some(std::time::Instant::now()), map.clone());
    map
}

fn is_claude_runtime_status_live(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "busy" | "running" | "working" | "streaming" | "thinking"
    )
}

/// Read authoritative live session statuses from `~/.claude/sessions/<pid>.json` for alive PIDs.
/// Claude Code itself maintains `"status": "busy"` while actively working on a turn and flips
/// it to `"idle"` as soon as a turn finishes or when an old conversation is merely re-opened/viewed.
/// Cached for 2s to keep polling instant.
fn load_claude_session_statuses() -> HashMap<String, String> {
    static CACHE: OnceLock<Mutex<(std::time::Instant, HashMap<String, String>)>> = OnceLock::new();
    let lock = CACHE.get_or_init(|| {
        Mutex::new((
            std::time::Instant::now() - std::time::Duration::from_secs(60),
            HashMap::new(),
        ))
    });
    if let Ok(g) = lock.lock()
        && g.0.elapsed() < std::time::Duration::from_secs(2)
    {
        return g.1.clone();
    }

    let mut statuses: HashMap<String, String> = HashMap::new();
    let Some(home) = dirs::home_dir() else {
        return statuses;
    };
    let sessions_dir = home.join(".claude/sessions");
    let Ok(entries) = fs::read_dir(&sessions_dir) else {
        return statuses;
    };

    let mut parsed_sessions: Vec<(u32, String, String)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&p) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(pid) = val.get("pid").and_then(|v| v.as_u64()).map(|v| v as u32) else {
            continue;
        };
        let Some(sid) = val
            .get("sessionId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(status) = val
            .get("status")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        parsed_sessions.push((pid, sid.to_owned(), status.to_owned()));
    }

    if !parsed_sessions.is_empty() {
        let mut alive_pids: HashSet<u32> = HashSet::new();
        if let Ok(out) = std::process::Command::new("/bin/ps")
            .args(["-eo", "pid="])
            .output()
            && out.status.success()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Ok(pid) = line.trim().parse::<u32>() {
                    alive_pids.insert(pid);
                }
            }
        }

        for (pid, sid, status) in parsed_sessions {
            if !alive_pids.contains(&pid) {
                continue;
            }
            // If multiple live PIDs reference the same session, a "busy" state takes precedence.
            let replace = match statuses.get(&sid) {
                None => true,
                Some(prev) => {
                    !is_claude_runtime_status_live(prev) && is_claude_runtime_status_live(&status)
                }
            };
            if replace {
                statuses.insert(sid, status);
            }
        }
    }

    if let Ok(mut g) = lock.lock() {
        *g = (std::time::Instant::now(), statuses.clone());
    }
    statuses
}

fn collect_claude_files(home: &Path, limit: usize) -> Vec<TranscriptFile> {
    let mut files = Vec::new();
    collect_jsonl_recursive(&home.join(".claude/projects"), 2, &mut files);
    files.sort_by_key(|f| std::cmp::Reverse(f.version.modified));
    files.truncate(limit);
    files
}

fn parse_claude_file(
    path: &Path,
    mtime: SystemTime,
    detail_mode: bool,
) -> io::Result<Option<ParsedTranscript>> {
    let mut cwd: Option<String> = None;
    let mut model: Option<String> = None;
    let mut messages: Vec<SessionMessage> = Vec::new();
    let mut sdk_entrypoint = false;
    let mut saw_sdk_origin = false;
    let mut saw_human_origin = false;
    let mut is_sidechain_only = true;

    visit_matching_lines(
        path,
        detail_mode,
        256 * 1024,
        3 * 1024 * 1024,
        |line| {
            line.contains("\"type\":\"user\"")
                || line.contains("\"type\":\"assistant\"")
                || line.contains("\"type\": \"user\"")
                || line.contains("\"type\": \"assistant\"")
                || line.contains("\"entrypoint\"")
                || line.contains("\"turnOrigin\"")
                || line.contains("\"promptSource\"")
                || line.contains("\"isSidechain\"")
        },
        |line| {
            let Ok(obj) = serde_json::from_str::<Value>(line) else {
                return;
            };
            let kind = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let ep = obj
                .get("entrypoint")
                .or_else(|| obj.pointer("/attachment/entrypoint"))
                .and_then(Value::as_str);
            sdk_entrypoint |= ep == Some("sdk-cli");
            let origin = obj.get("turnOrigin").and_then(Value::as_str);
            saw_sdk_origin |= origin == Some("sdk")
                || obj.get("promptSource").and_then(Value::as_str) == Some("sdk");
            saw_human_origin |=
                origin == Some("human") || matches!(ep, Some("cli" | "claude-desktop"));
            let is_message = matches!(kind, "user" | "assistant");
            if is_message && cwd.is_none() {
                cwd = obj.get("cwd").and_then(|v| v.as_str()).map(str::to_owned);
            }
            if obj.get("isMeta").and_then(|v| v.as_bool()) == Some(true) {
                return;
            }
            // Older main-thread messages may omit isSidechain. Housekeeping rows often omit it too.
            let sidechain = obj.get("isSidechain").and_then(Value::as_bool);
            if is_message || sidechain.is_some() {
                is_sidechain_only &= sidechain == Some(true);
            }
            if !is_message {
                return;
            }
            let ts = obj
                .get("timestamp")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            let Some(msg) = obj.get("message") else {
                return;
            };
            let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or(kind);
            if let Some(m) = msg.get("model").and_then(|v| v.as_str()) {
                model = Some(m.to_owned());
            }
            let is_user = role == "user";
            if let Some(content) = msg
                .get("content")
                .and_then(|c| extract_content_text(c, is_user))
            {
                // Merge consecutive assistant text chunks emitted within the same turn
                if !is_user
                    && let Some(last) = messages.last_mut()
                    && last.role == "assistant"
                    && last.timestamp == ts
                {
                    last.text.push_str("\n\n");
                    last.text.push_str(&content);
                    return;
                }
                messages.push(SessionMessage {
                    role: role.to_owned(),
                    text: content,
                    timestamp: ts,
                    model: msg.get("model").and_then(|v| v.as_str()).map(str::to_owned),
                });
            }
        },
    )?;

    // Skip subagent-only brains that have zero real human prompts
    let has_user = messages.iter().any(|m| m.role == "user");
    if messages.is_empty() || !has_user {
        return Ok(None);
    }

    let first_user = messages
        .iter()
        .find(|m| m.role == "user")
        .map(|m| m.text.as_str());
    let last_user = messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .map(|m| clean_snippet(&m.text, 140));
    let last_assistant = messages
        .iter()
        .rev()
        .find(|m| m.role == "assistant")
        .map(|m| clean_snippet(&m.text, 160));

    let project = project_basename(cwd.as_deref()).or_else(|| {
        path.parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(|s| s.trim_start_matches('-').to_owned())
    });
    let updated_at = last_message_timestamp(&messages, mtime);
    let id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_owned();

    let title = first_user
        .map(|s| clean_snippet(s, 72))
        .or_else(|| project.clone())
        .unwrap_or_else(|| "Claude Session".into());

    let msg_count = messages.len();
    if detail_mode && messages.len() > 80 {
        messages = messages.split_off(messages.len() - 80);
    }

    let claude_is_bg = is_sidechain_only
        || path.to_string_lossy().contains("/subagents/")
        || cwd
            .as_deref()
            .is_some_and(|c| c == "/tmp" || c == "/private/tmp");

    Ok(Some(ParsedTranscript {
        facts: SummaryFacts {
            sdk_worker: (sdk_entrypoint || saw_sdk_origin) && !saw_human_origin,
            base: SessionSummary {
                resume_id: Some(id.clone()),
                id,
                provider: ProviderKind::Claude,
                provider_name: "Claude".into(),
                title,
                project,
                cwd,
                last_user_message: last_user,
                last_assistant_message: last_assistant,
                updated_at,
                status: String::new(),
                message_count: msg_count,
                model,
                native_app: "Claude".into(),
                profile_label: None,
                is_background_worker: claude_is_bg,
                turn_completed: false,
                cli_resumable: true,
            },
        },
        messages,
    }))
}

// ============================================================
// 3. Antigravity (~/.gemini/antigravity/brain/<id>/.system_generated/logs/transcript.jsonl)
// ============================================================

const TASK_START: &str = "Tool is running as a background task with task id: ";

/// Read a complete `<conversation>/task-<digits>` token from the start of a notification.
fn antigravity_task_id(text: &str) -> Option<&str> {
    let id = text
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '/' | '-' | '_'))
        .next()?;
    let (conversation, number) = id.split_once("/task-")?;
    (is_valid_session_id(conversation)
        && !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit()))
    .then_some(id)
}

#[derive(Default)]
struct AntigravityWork {
    tasks: HashMap<String, DateTime<Utc>>,
    children: HashMap<uuid::Uuid, DateTime<Utc>>,
}

// Called during the versioned tail scan, including tool results that encode JSON as text.
// Keep the newest occurrence so out-of-order timestamps and the two-hour window both work.
fn collect_antigravity_subagent_ids(
    value: &Value,
    timestamp: DateTime<Utc>,
    children: &mut HashMap<uuid::Uuid, DateTime<Utc>>,
) {
    let mut record = |id: &str| {
        if let Ok(uuid) = uuid::Uuid::parse_str(id) {
            children
                .entry(uuid)
                .and_modify(|t| *t = (*t).max(timestamp))
                .or_insert(timestamp);
        }
    };
    match value {
        Value::Object(fields) => {
            if let Some(id) = fields.get("conversationId").and_then(Value::as_str) {
                record(id);
            }
        }
        Value::String(text) => {
            for field in text.split("\"conversationId\"").skip(1) {
                if let Some((id, _)) = field
                    .trim_start()
                    .strip_prefix(':')
                    .and_then(|v| v.trim_start().strip_prefix('"'))
                    .and_then(|v| v.split_once('"'))
                {
                    record(id);
                }
            }
        }
        _ => {}
    }
}

impl AntigravityWork {
    fn observe(&mut self, value: &Value, generic: bool, timestamp: DateTime<Utc>) {
        collect_antigravity_subagent_ids(value, timestamp, &mut self.children);
        match value {
            Value::Object(fields) => {
                for field in fields.values() {
                    self.observe(field, generic, timestamp);
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.observe(item, generic, timestamp);
                }
            }
            Value::String(text) => {
                if generic {
                    for task in text
                        .split(TASK_START)
                        .skip(1)
                        .filter_map(antigravity_task_id)
                    {
                        self.tasks.insert(task.to_owned(), timestamp);
                    }
                }
                for event in text.split("Task id \"").skip(1) {
                    if let Some((id, _)) = event.split_once("\" finished") {
                        self.tasks.remove(id);
                    }
                }
                // Only clear a task via `sender=` when the message actually reports completion,
                // NEVER on "Background command is still running..." progress heartbeats!
                let is_still_running_notice = text.contains("still running");
                let is_completion_notice = text.contains("finished")
                    || text.contains("Command exited")
                    || text.contains("exited with");
                if is_completion_notice && !is_still_running_notice {
                    for sender in text.split("sender=").skip(1) {
                        if let Some(id) = antigravity_task_id(sender.trim_start_matches(['"', '\''])) {
                            self.tasks.remove(id);
                        }
                    }
                }
                // Also clear explicitly killed/cancelled background tasks (e.g. manage_task kill)
                if text.contains("Killed task")
                    || text.contains("killed task")
                    || text.contains("Task cancelled")
                    || text.contains("terminated")
                {
                    self.tasks.retain(|id, _| !text.contains(id.as_str()));
                }
            }
            _ => {}
        }
    }
}

/// Detects Antigravity recurring scheduled/cron wakeups (e.g. a `/schedule` cron firing every 2h
/// via `SYSTEM_MESSAGE` with `sender=<conv>/task-<N>` without command-completion keywords and
/// without a fresh `USER_INPUT`), so automated health-check ticks never spam "✅ 작업 완료".
fn antigravity_is_cron_turn(tail: &str) -> bool {
    let mut parsed: Vec<(String, String, bool)> = Vec::new();
    for line in tail.lines() {
        let Ok(obj) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if !matches!(kind, "USER_INPUT" | "SYSTEM_MESSAGE" | "PLANNER_RESPONSE") {
            continue;
        }
        let has_tools = obj
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|calls| !calls.is_empty());
        let content = obj
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        parsed.push((kind.to_owned(), content, has_tools));
    }

    // Find the turn initiator (USER_INPUT or SYSTEM_MESSAGE) immediately preceding the final response
    let mut idx = parsed.len();
    let mut initiator: Option<(usize, &str, &str)> = None;
    while idx > 0 {
        idx -= 1;
        let (ref kind, ref content, _) = parsed[idx];
        if kind == "USER_INPUT" {
            return false; // Directly user-initiated turn
        }
        if kind == "SYSTEM_MESSAGE" {
            initiator = Some((idx, kind.as_str(), content.as_str()));
            break;
        }
    }
    let Some((init_idx, _, init_content)) = initiator else {
        return false;
    };

    // Real background command completions are NOT cron ticks
    if (init_content.contains("Task id \"") && init_content.contains("\" finished"))
        || init_content.contains("Command exited")
        || init_content.contains("exited with")
    {
        return false;
    }

    // Extract `sender=<id>`; subagent replies have a bare UUID (no `/task-`), while cron/timers have `/task-<N>`
    let sender_task_id = init_content
        .split("sender=")
        .nth(1)
        .and_then(|s| antigravity_task_id(s.trim_start_matches(['"', '\''])));
    let Some(task_id) = sender_task_id else {
        return false;
    };

    // Confirm this is a recurring or idle-waking scheduled timer (either the same timer sender fired
    // earlier in the tail, OR there was already a completed text-only PLANNER_RESPONSE before it
    // with no USER_INPUT in between).
    let mut saw_prior_final_text = false;
    for (kind, content, has_tools) in parsed[..init_idx].iter().rev() {
        if kind == "SYSTEM_MESSAGE" && content.contains(task_id) {
            return true;
        }
        if kind == "PLANNER_RESPONSE" && !has_tools && !content.trim().is_empty() {
            saw_prior_final_text = true;
        }
        if kind == "USER_INPUT" {
            return saw_prior_final_text;
        }
    }
    saw_prior_final_text
}

fn parse_antigravity_work(tail: &str, mtime: DateTime<Utc>) -> AntigravityWork {
    let mut work = AntigravityWork::default();
    for line in tail.lines() {
        if ![
            TASK_START,
            "Task id ",
            "sender=",
            "conversationId",
            "Killed task",
            "killed task",
            "Task cancelled",
            "terminated",
        ]
        .iter()
        .any(|s| line.contains(s))
        {
            continue;
        }
        if let Ok(event) = serde_json::from_str::<Value>(line) {
            let generic = event.get("type").and_then(Value::as_str) == Some("GENERIC");
            work.observe(&event, generic, event_time(&event, mtime));
        }
    }
    work
}

fn antigravity_pending_state(
    work: &AntigravityWork,
    path: &Path,
    now: DateTime<Utc>,
    mtime_age_secs: i64,
) -> (bool, bool) {
    // Only treat tasks launched within PENDING_TASK_MAX_SECS (30m) as inherently pending without
    // recent log writes, so abandoned tasks from yesterday inside the 1MB tail never pin a session live!
    let has_recent_unclosed = work
        .tasks
        .values()
        .any(|&launch| (now - launch).num_seconds() <= PENDING_TASK_MAX_SECS);
    if has_recent_unclosed && mtime_age_secs <= PENDING_TASK_MAX_SECS {
        return (true, true);
    }

    let Some(brain_dir) = path
        .ancestors()
        .nth(3)
        .filter(|_| path.ends_with(".system_generated/logs/transcript.jsonl"))
    else {
        return (false, has_recent_unclosed);
    };
    let recently_written = |path: PathBuf, window| {
        fs::metadata(path)
            .and_then(|meta| meta.modified())
            .is_ok_and(|mtime| (now - system_time_to_utc(mtime)).num_seconds() <= window)
    };
    for id in work.tasks.keys() {
        if let Some((_, name)) = id.split_once('/') {
            let log = brain_dir
                .join(".system_generated/tasks")
                .join(format!("{name}.log"));
            if recently_written(log, LIVE_ACTIVITY_SECS) {
                return (true, true);
            }
        }
    }
    let child_active = brain_dir.parent().is_some_and(|root| {
        work.children.iter().any(|(id, timestamp)| {
            if (now - *timestamp).num_seconds() > CHILD_REFERENCE_SECS {
                return false;
            }
            let sibling = root.join(id.to_string());
            sibling != brain_dir
                && recently_written(
                    sibling.join(".system_generated/logs/transcript.jsonl"),
                    LIVE_ACTIVITY_SECS,
                )
        })
    });
    (child_active, has_recent_unclosed || child_active)
}

/// Newest transcripts across the CLI and Desktop stores, one per conversation ID (the CLI copy
/// wins when both stores have it).
fn collect_antigravity_files(home: &Path, limit: usize) -> Vec<(String, TranscriptFile)> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for store in ANTIGRAVITY_STORES {
        let Ok(entries) = fs::read_dir(home.join(".gemini").join(store).join("brain")) else {
            continue;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let Some(id) = dir.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
                continue;
            };
            let transcript = dir.join(ANTIGRAVITY_TRANSCRIPT);
            if let Ok(version) = fs::metadata(&transcript).and_then(FileVersion::from_metadata)
                && seen.insert(id.clone())
            {
                items.push((
                    id,
                    TranscriptFile {
                        path: transcript,
                        version,
                    },
                ));
            }
        }
    }
    items.sort_by_key(|(_, f)| std::cmp::Reverse(f.version.modified));
    items.truncate(limit);
    items
}

/// Transcript of one conversation, looked up in the CLI store first and then in Desktop. `id`
/// must resolve to a file inside the store's own `brain` directory.
fn find_antigravity_transcript(home: &Path, id: &str) -> Option<TranscriptFile> {
    ANTIGRAVITY_STORES.iter().find_map(|store| {
        let brain_root = home
            .join(".gemini")
            .join(store)
            .join("brain")
            .canonicalize()
            .ok()?;
        let canon = brain_root
            .join(id)
            .join(ANTIGRAVITY_TRANSCRIPT)
            .canonicalize()
            .ok()?;
        if !canon.starts_with(&brain_root) {
            return None;
        }
        let version = FileVersion::from_metadata(fs::metadata(&canon).ok()?).ok()?;
        Some(TranscriptFile {
            path: canon,
            version,
        })
    })
}

fn parse_antigravity_file(
    id: &str,
    path: &Path,
    mtime: SystemTime,
    detail_mode: bool,
) -> io::Result<Option<ParsedTranscript>> {
    let mut model: Option<String> = None;
    let mut messages: Vec<SessionMessage> = Vec::new();

    visit_matching_lines(
        path,
        detail_mode,
        256 * 1024,
        2 * 1024 * 1024,
        |line| line.contains("\"USER_INPUT\"") || line.contains("\"PLANNER_RESPONSE\""),
        |line| {
            let Ok(obj) = serde_json::from_str::<Value>(line) else {
                return;
            };
            let kind = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let ts = obj
                .get("created_at")
                .and_then(|v| v.as_str())
                .map(str::to_owned);

            if kind == "USER_INPUT" {
                // Newer transcripts tag who produced the input; only `USER_EXPLICIT` was typed by
                // the human. Older transcripts carry no `source` and are kept as they are.
                let injected = obj
                    .get("source")
                    .and_then(Value::as_str)
                    .is_some_and(|source| source != "USER_EXPLICIT");
                if !injected
                    && let Some(cleaned) = obj
                        .get("content")
                        .and_then(|c| extract_content_text(c, true))
                {
                    messages.push(SessionMessage {
                        role: "user".into(),
                        text: cleaned,
                        timestamp: ts,
                        model: None,
                    });
                }
            } else if kind == "PLANNER_RESPONSE" {
                if let Some(m) = obj.get("model").and_then(|v| v.as_str()) {
                    model = Some(m.to_owned());
                }
                if let Some(raw) = obj
                    .get("content")
                    .and_then(|c| extract_content_text(c, false))
                {
                    messages.push(SessionMessage {
                        role: "assistant".into(),
                        text: raw,
                        timestamp: ts,
                        model: obj.get("model").and_then(|v| v.as_str()).map(str::to_owned),
                    });
                }
            }
        },
    )?;

    // Skip subagent-only brains that have zero real human prompts
    let has_user = messages.iter().any(|m| m.role == "user");
    if messages.is_empty() || !has_user {
        return Ok(None);
    }

    let first_user = messages
        .iter()
        .find(|m| m.role == "user")
        .map(|m| m.text.as_str());
    let last_user = messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .map(|m| clean_snippet(&m.text, 140));
    let last_assistant = messages
        .iter()
        .rev()
        .find(|m| m.role == "assistant")
        .map(|m| clean_snippet(&m.text, 160));

    let title = first_user
        .map(|s| clean_snippet(s, 72))
        .unwrap_or_else(|| format!("Antigravity {}", &id[..id.len().min(8)]));

    let updated_at = last_message_timestamp(&messages, mtime);
    let msg_count = messages.len();
    if detail_mode && messages.len() > 80 {
        messages = messages.split_off(messages.len() - 80);
    }

    Ok(Some(ParsedTranscript {
        facts: SummaryFacts {
            sdk_worker: false,
            base: SessionSummary {
                id: id.to_owned(),
                resume_id: Some(id.to_owned()),
                provider: ProviderKind::Antigravity,
                provider_name: "Antigravity".into(),
                title,
                project: None,
                cwd: None,
                last_user_message: last_user,
                last_assistant_message: last_assistant,
                updated_at,
                status: String::new(),
                message_count: msg_count,
                model,
                native_app: "Antigravity".into(),
                profile_label: None,
                is_background_worker: false,
                turn_completed: false,
                cli_resumable: antigravity_cli_resumable(path, id),
            },
        },
        messages,
    }))
}

// ============================================================
// Public APIs
// ============================================================

#[derive(Default)]
struct SessionIndexes {
    codex_desktop: Arc<HashMap<String, CodexDesktopMeta>>,
    codex_project_roots: Arc<HashMap<String, String>>,
    claude_desktop: HashMap<String, ClaudeDesktopMeta>,
    claude_runtime: HashMap<String, String>,
    antigravity: Arc<HashMap<String, AntigravityMeta>>,
}

impl SessionIndexes {
    fn load() -> Self {
        Self {
            codex_desktop: load_codex_desktop_index(),
            codex_project_roots: load_codex_project_roots(),
            claude_desktop: load_claude_desktop_index(),
            claude_runtime: load_claude_session_statuses(),
            antigravity: load_antigravity_index(),
        }
    }

    fn codex_meta(&self, summary: &SessionSummary) -> Option<&CodexDesktopMeta> {
        self.codex_desktop.get(summary.resume_id.as_deref()?)
    }

    /// True when the provider's own desktop app has this conversation explicitly archived.
    fn is_archived(&self, summary: &SessionSummary) -> bool {
        match summary.provider {
            ProviderKind::Codex => self.codex_meta(summary).is_some_and(|m| m.archived),
            ProviderKind::Claude => self
                .claude_desktop
                .get(&summary.id)
                .is_some_and(|m| m.is_archived),
            ProviderKind::Antigravity => false,
        }
    }
}

impl TranscriptFile {
    fn parse(
        &self,
        provider: ProviderKind,
        id: &str,
        detail: bool,
    ) -> io::Result<Option<ParsedTranscript>> {
        let mtime = self.version.modified;
        match provider {
            ProviderKind::Codex => parse_codex_file(&self.path, mtime, detail),
            ProviderKind::Claude => parse_claude_file(&self.path, mtime, detail),
            ProviderKind::Antigravity => parse_antigravity_file(id, &self.path, mtime, detail),
        }
    }

    fn summary(
        &self,
        provider: ProviderKind,
        id: &str,
        indexes: &SessionIndexes,
        now: DateTime<Utc>,
    ) -> Option<SessionSummary> {
        let entry = cache_entry(self);
        let (facts, turn) = entry
            .read(&entry.summary, || {
                let Some(parsed) = self.parse(provider, id, false)? else {
                    return Ok(None);
                };
                let turn = TurnFacts::read(provider, &self.path, self.version.modified)?;
                Ok(Some((parsed.facts, turn)))
            })
            .ok()?
            .as_ref()?;
        Some(self.present(facts, turn, indexes, now).0)
    }

    fn detail(
        &self,
        provider: ProviderKind,
        id: &str,
        indexes: &SessionIndexes,
        detail_mode: bool,
    ) -> Option<SessionDetail> {
        let parsed = self.parse(provider, id, detail_mode).ok()??;
        let turn = TurnFacts::read(provider, &self.path, self.version.modified).ok()?;
        let (summary, active_run, last_run_error) =
            self.present(&parsed.facts, &turn, indexes, Utc::now());
        Some(SessionDetail {
            summary,
            messages: parsed.messages,
            active_run,
            last_run_error,
        })
    }

    fn present(
        &self,
        facts: &SummaryFacts,
        turn: &TurnFacts,
        indexes: &SessionIndexes,
        now: DateTime<Utc>,
    ) -> (SessionSummary, bool, Option<String>) {
        let mut summary = facts.base.clone();
        let tracker_key = format!("{}:{}", summary.provider.as_str(), summary.id);
        let (active_run, last_error) = run_tracker()
            .lock()
            .map(|g| {
                (
                    g.running.get(&tracker_key).copied().unwrap_or(false),
                    g.last_error.get(&tracker_key).cloned(),
                )
            })
            .unwrap_or_default();
        let state = turn.evaluate(&self.path, self.version.modified, now, active_run);
        let mut live = state.is_live;
        let title = match summary.provider {
            ProviderKind::Codex => {
                let meta = indexes.codex_meta(&summary);
                if summary.cwd.is_none()
                    && let Some(cwd) = meta.and_then(|m| m.cwd.as_ref())
                {
                    summary.project = project_basename(Some(cwd));
                    summary.cwd = Some(cwd.clone());
                }
                if let Some(renamed) = meta
                    .and_then(|m| m.project_name.as_ref())
                    .or_else(|| {
                        summary
                            .cwd
                            .as_deref()
                            .and_then(|c| project_name_for_cwd(&indexes.codex_project_roots, c))
                    })
                {
                    summary.project = Some(renamed.clone());
                }
                meta.and_then(|m| m.title.as_ref())
            }
            ProviderKind::Claude => {
                if let Some(status) = indexes.claude_runtime.get(&summary.id) {
                    live |= is_claude_runtime_status_live(status);
                }
                summary.is_background_worker |= facts.sdk_worker && !active_run;
                let desktop = indexes.claude_desktop.get(&summary.id);
                summary.profile_label = desktop.and_then(|meta| meta.profile_owner.clone());
                desktop.and_then(|meta| meta.title.as_ref())
            }
            ProviderKind::Antigravity => {
                let meta = indexes.antigravity.get(&summary.id);
                if let Some(meta) = meta {
                    summary.is_background_worker |= meta.is_background;
                    if let Some(cwd) = &meta.cwd {
                        summary.cwd = Some(cwd.clone());
                    }
                    summary.project = meta
                        .project_name
                        .clone()
                        .or_else(|| meta.cwd.as_deref().and_then(|c| project_basename(Some(c))));
                }
                // Re-checked on every poll: the cached facts predate a conversation that `agy`
                // picked up later.
                summary.cli_resumable = antigravity_cli_resumable(&self.path, &summary.id);
                meta.and_then(|m| m.title.as_ref())
            }
        };
        if let Some(title) = title {
            summary.title.clone_from(title);
        }
        // Checked here, not while parsing: a worktree is usually removed long after its
        // transcript was last written, so the cached facts would never notice.
        if let Some(repo) = summary.cwd.as_deref().and_then(deleted_worktree_repo) {
            summary.cwd = Some(repo);
        }
        if live {
            summary.updated_at = summary.updated_at.max(self.version.modified.into());
        }
        summary.status = compute_status(summary.updated_at, live, now);
        summary.turn_completed =
            state.turn_completed && !(summary.provider == ProviderKind::Claude && live);
        (summary, active_run, last_error)
    }
}

/// Every session kind, including headless workers and subagents (flagged with
/// `is_background_worker`). Used by the session-done watcher, which must see a worker being
/// reclassified to tell it apart from a finished interactive session.
pub fn list_unified_sessions(limit: usize) -> Vec<SessionSummary> {
    list_unified_sessions_with_options(limit, true)
}

/// With `include_background == false` only real conversations are returned: headless workers,
/// subagents and chats archived in the provider's own app are skipped, and the result is
/// balanced across providers so one busy provider cannot crowd out the others.
pub fn list_unified_sessions_with_options(
    limit: usize,
    include_background: bool,
) -> Vec<SessionSummary> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    list_sessions_in(
        &home,
        limit,
        include_background,
        &SessionIndexes::load(),
        Utc::now(),
    )
}

/// Float actively running ("Live") sessions to the top, then sort by most recently updated.
fn sort_live_then_recent(sessions: &mut [SessionSummary]) {
    sessions.sort_by(|a, b| {
        let a_live = a.status == "active";
        let b_live = b.status == "active";
        b_live
            .cmp(&a_live)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });
}

fn list_sessions_in(
    home: &Path,
    limit: usize,
    include_background: bool,
    indexes: &SessionIndexes,
    now: DateTime<Utc>,
) -> Vec<SessionSummary> {
    if !include_background {
        return list_foreground_sessions_in(home, limit, indexes, now);
    }
    // Scan extra candidates before worker filtering so a burst of 12+ headless swarm workers
    // never evicts a still-running interactive parent session from the watcher or UI!
    let per_provider = (limit / 2).max(12);
    let scan_cap = per_provider.max(36);
    let mut all = Vec::new();
    let mut codex_kept = 0usize;
    for file in collect_codex_files(home, scan_cap) {
        if let Some(summary) = file.summary(ProviderKind::Codex, "", indexes, now) {
            let is_fg = !summary.is_background_worker;
            if is_fg || codex_kept < per_provider {
                all.push(summary);
                if is_fg {
                    codex_kept += 1;
                    if codex_kept >= per_provider {
                        break;
                    }
                }
            }
        }
    }
    let mut claude_kept = 0usize;
    for file in collect_claude_files(home, scan_cap) {
        if let Some(summary) = file.summary(ProviderKind::Claude, "", indexes, now) {
            let is_fg = !summary.is_background_worker;
            let is_busy_live = summary.status == "active";
            if is_fg || is_busy_live || claude_kept < per_provider {
                all.push(summary);
                if is_fg {
                    claude_kept += 1;
                    if claude_kept >= per_provider && !is_busy_live {
                        break;
                    }
                }
            }
        }
    }
    for (id, file) in collect_antigravity_files(home, per_provider) {
        if let Some(summary) = file.summary(ProviderKind::Antigravity, &id, indexes, now) {
            all.push(summary);
        }
    }

    sort_live_then_recent(&mut all);
    all.truncate(limit);
    all
}

// How many of a provider's most recent transcripts a foreground-only listing may look through.
// Swarms routinely bury a real conversation under hundreds of headless worker transcripts.
const CODEX_SCAN_FILES: usize = 600;
const CLAUDE_SCAN_FILES: usize = 400;
const ANTIGRAVITY_SCAN_DIRS: usize = 200;

/// Real conversations only, balanced across providers.
///
/// Each provider is scanned newest-first until it has `limit` foreground sessions or its scan
/// cap is reached. Every provider is then guaranteed an equal share of `limit`; slots a provider
/// cannot fill go to the most relevant leftover sessions of the others.
fn list_foreground_sessions_in(
    home: &Path,
    limit: usize,
    indexes: &SessionIndexes,
    now: DateTime<Utc>,
) -> Vec<SessionSummary> {
    let visible = |summary: &SessionSummary| {
        !summary.is_background_worker && !indexes.is_archived(summary)
    };

    let mut antigravity = Vec::new();
    for (id, file) in collect_antigravity_files(home, ANTIGRAVITY_SCAN_DIRS) {
        if antigravity.len() >= limit {
            break;
        }
        // Known subagents are skipped without ever opening their transcript.
        if indexes.antigravity.get(&id).is_some_and(|m| m.is_background) {
            continue;
        }
        if let Some(summary) = file.summary(ProviderKind::Antigravity, &id, indexes, now)
            && visible(&summary)
        {
            antigravity.push(summary);
        }
    }

    let mut claude = Vec::new();
    for file in collect_claude_files(home, CLAUDE_SCAN_FILES) {
        if claude.len() >= limit {
            break;
        }
        if let Some(summary) = file.summary(ProviderKind::Claude, "", indexes, now)
            && visible(&summary)
        {
            claude.push(summary);
        }
    }

    let mut codex = Vec::new();
    for file in sorted_codex_files(home).into_iter().take(CODEX_SCAN_FILES) {
        if codex.len() >= limit {
            break;
        }
        // `codex exec` workers and subagents are skipped on a cached first-line peek.
        if is_cached_codex_background(&file) {
            continue;
        }
        if let Some(summary) = file.summary(ProviderKind::Codex, "", indexes, now)
            && visible(&summary)
        {
            codex.push(summary);
        }
    }

    let mut providers = [antigravity, claude, codex];
    let share = limit / providers.len();
    let mut selected = Vec::with_capacity(limit);
    let mut leftovers = Vec::new();
    for sessions in &mut providers {
        sort_live_then_recent(sessions);
        let rest = sessions.split_off(share.min(sessions.len()));
        selected.append(sessions);
        leftovers.extend(rest);
    }
    sort_live_then_recent(&mut leftovers);
    leftovers.truncate(limit.saturating_sub(selected.len()));
    selected.append(&mut leftovers);
    sort_live_then_recent(&mut selected);
    selected
}

fn is_valid_session_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('-')
        && s != "."
        && s != ".."
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub fn get_session_detail(provider: ProviderKind, id: &str) -> Option<SessionDetail> {
    if id.is_empty()
        || id == "."
        || id == ".."
        || id.contains('/')
        || id.contains('\\')
        || id.contains("..")
    {
        return None;
    }
    let home = dirs::home_dir()?;
    match provider {
        ProviderKind::Codex => {
            // Not capped by recency: a foreground-only listing reaches far past the newest files.
            let mut files = Vec::new();
            collect_jsonl_recursive(&home.join(".codex/sessions"), 4, &mut files);
            let file = files
                .into_iter()
                .find(|f| codex_session_id_from_path(&f.path) == id)
                .filter(|f| !is_cached_codex_subagent(f))?;
            let indexes = SessionIndexes {
                codex_desktop: load_codex_desktop_index(),
                codex_project_roots: load_codex_project_roots(),
                ..Default::default()
            };
            file.detail(provider, id, &indexes, true)
        }
        ProviderKind::Claude => {
            let file = collect_claude_files(&home, usize::MAX)
                .into_iter()
                .find(|f| f.path.file_stem().and_then(|s| s.to_str()) == Some(id))?;
            let indexes = SessionIndexes {
                claude_desktop: load_claude_desktop_index(),
                claude_runtime: load_claude_session_statuses(),
                ..Default::default()
            };
            file.detail(provider, id, &indexes, true)
        }
        ProviderKind::Antigravity => find_antigravity_transcript(&home, id)?.detail(
            provider,
            id,
            &SessionIndexes {
                antigravity: load_antigravity_index(),
                ..Default::default()
            },
            true,
        ),
    }
}

// ============================================================
// Continuation preamble & recent workspaces (harness + remote bridge)
// ============================================================

/// Upper bound, in bytes, of a continuation preamble.
const CONTINUATION_MAX_BYTES: usize = 6 * 1024;
/// How many of the latest user/assistant messages a preamble may quote.
const CONTINUATION_MAX_TURNS: usize = 12;
/// Per-message quote budget, so one long answer cannot push every other turn out.
const CONTINUATION_TURN_BYTES: usize = 900;

/// Shortens `text` to at most `max_bytes` by cutting out its middle: the opening states the
/// request or approach and the ending usually carries the conclusion.
fn clip_middle(text: &str, max_bytes: usize) -> String {
    const GAP: &str = " … ";
    let text = text.trim();
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let room = max_bytes.saturating_sub(GAP.len());
    let head = text[..text.floor_char_boundary(room * 2 / 3)].trim_end();
    let tail = text[text.ceil_char_boundary(text.len() - room / 3)..].trim_start();
    format!("{head}{GAP}{tail}")
}

/// Context block that seeds a fresh CLI thread with where an earlier conversation left off:
/// title, workspace and the latest turns, newest kept first when the budget runs out. Never
/// longer than [`CONTINUATION_MAX_BYTES`].
fn continuation_preamble(detail: &SessionDetail) -> String {
    let summary = &detail.summary;
    let mut header = format!(
        "[Context from an earlier {} conversation, continued here in a new chat]\n",
        summary.provider.display_name()
    );
    header.push_str(&format!("Title: {}\n", clip_middle(&summary.title, 200)));
    if let Some(cwd) = summary.cwd.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
        header.push_str(&format!("Workspace: {}\n", clip_middle(cwd, 400)));
    }
    const FOOTER: &str = "[End of earlier conversation. Treat it as background and continue from \
                          there; the user's new message follows.]\n\n";

    let mut budget = CONTINUATION_MAX_BYTES.saturating_sub(header.len() + FOOTER.len());
    let mut turns = Vec::new();
    for message in detail
        .messages
        .iter()
        .rev()
        .filter(|m| matches!(m.role.as_str(), "user" | "assistant"))
        .take(CONTINUATION_MAX_TURNS)
    {
        let speaker = if message.role == "user" { "User" } else { "Assistant" };
        let turn = format!(
            "{speaker}: {}\n\n",
            clip_middle(&message.text, CONTINUATION_TURN_BYTES)
        );
        if turn.len() > budget {
            break;
        }
        budget -= turn.len();
        turns.push(turn);
    }

    let mut out = header;
    if !turns.is_empty() {
        out.push_str("\nRecent turns, oldest first:\n\n");
        out.extend(turns.into_iter().rev());
    }
    out.push_str(FOOTER);
    out
}

/// Preamble for continuing native session `id` in a brand-new CLI thread, for conversations the
/// CLI cannot resume directly (Antigravity Desktop chats) or that should start a fresh thread.
///
/// Returns `(preamble, title, cwd)`: the caller prepends the preamble to the first prompt, names
/// the thread after the session, and starts it in `cwd`. `cwd` is only returned while it is
/// still a directory (a removed agent worktree has already been mapped back to its repository),
/// so it can be passed straight to a launch. Errors are `invalid_provider`, `invalid_session_id`
/// and `session_not_found`. Reads the transcript: call from a blocking context.
// Called from the harness and the remote bridge, which are wired up separately.
#[allow(dead_code)]
pub fn build_continuation_preamble(
    provider: &str,
    id: &str,
) -> Result<(String, Option<String>, Option<String>), String> {
    let provider = match provider.trim().to_ascii_lowercase().as_str() {
        "codex" => ProviderKind::Codex,
        "claude" => ProviderKind::Claude,
        "antigravity" => ProviderKind::Antigravity,
        _ => return Err("invalid_provider".into()),
    };
    if !is_valid_session_id(id) {
        return Err("invalid_session_id".into());
    }
    let detail = get_session_detail(provider, id).ok_or("session_not_found")?;
    let preamble = continuation_preamble(&detail);
    let cwd = detail.summary.cwd.filter(|c| Path::new(c).is_dir());
    Ok((preamble, Some(detail.summary.title), cwd))
}

/// The folder a new chat for this session's project should start in, if it still exists.
/// Agent worktrees are throwaway: Claude's map back to their repository, and Codex worktrees and
/// Claude scratch folders (whose origin is not recorded) are not offered at all.
fn workspace_folder(cwd: &str) -> Option<String> {
    let trimmed = cwd.trim();
    let path = match trimmed.trim_end_matches('/') {
        "" if trimmed.starts_with('/') => "/",
        path => path,
    };
    if path.is_empty()
        || path.contains("/.codex/worktrees/")
        || path.contains("/scratch-workspaces/")
    {
        return None;
    }
    let path = agent_worktree(path).map_or(path, |(repo, _)| repo);
    (Path::new(path).is_absolute() && Path::new(path).is_dir()).then(|| compose_hangul(path))
}

/// Distinct workspace folders of real conversations for the mobile new-chat picker, most recently
/// used first. Each folder is listed once, under the provider that used it last, with its path
/// and project label NFC-normalized (see [`compose_hangul`]). Every provider is guaranteed an
/// equal share of `limit`; slots a provider cannot fill go to the most recent of the rest.
/// Background workers are ignored, and folders that no longer exist are dropped.
// Called from the harness and the remote bridge, which are wired up separately.
#[allow(dead_code)]
pub fn collect_recent_workspaces(
    sessions: &[SessionSummary],
    limit: usize,
) -> Vec<chat_protocol::RecentWorkspace> {
    let mut recent: Vec<&SessionSummary> = sessions
        .iter()
        .filter(|s| !s.is_background_worker)
        .collect();
    recent.sort_by_key(|s| std::cmp::Reverse(s.updated_at));

    let mut seen = HashSet::new();
    let mut workspaces = Vec::new();
    for session in recent {
        let Some(path) = session.cwd.as_deref().and_then(workspace_folder) else {
            continue;
        };
        if !seen.insert(path.clone()) {
            continue;
        }
        let project = session
            .project
            .as_deref()
            .map(|p| compose_hangul(p.trim()))
            .filter(|p| !p.is_empty())
            .or_else(|| project_basename(Some(&path)))
            .unwrap_or_default();
        workspaces.push(chat_protocol::RecentWorkspace {
            path,
            project,
            provider: match session.provider {
                ProviderKind::Codex => chat_protocol::Provider::Codex,
                ProviderKind::Claude => chat_protocol::Provider::Claude,
                ProviderKind::Antigravity => chat_protocol::Provider::Antigravity,
            },
        });
    }

    // Guaranteed share first, then the most recent leftovers; recency order is kept throughout.
    let share = limit / 3;
    let mut taken: HashMap<chat_protocol::Provider, usize> = HashMap::new();
    let mut keep: Vec<bool> = workspaces
        .iter()
        .map(|w| {
            let count = taken.entry(w.provider).or_default();
            *count += 1;
            *count <= share
        })
        .collect();
    let mut spare = limit.saturating_sub(keep.iter().filter(|k| **k).count());
    for slot in keep.iter_mut().filter(|k| !**k) {
        if spare == 0 {
            break;
        }
        *slot = true;
        spare -= 1;
    }
    let mut keep = keep.into_iter();
    workspaces.retain(|_| keep.next().unwrap_or(false));
    workspaces
}

const ALLOWED_GUI_AI_APPS: &[&str] = &["Codex", "ChatGPT", "Claude", "Antigravity", "Cursor"];

fn is_allowed_gui_ai_app(app: &str) -> bool {
    ALLOWED_GUI_AI_APPS
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(app))
}

fn resolve_native_app_candidates(provider: ProviderKind, app_override: Option<&str>) -> Vec<String> {
    if let Some(ov) = app_override.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(&canonical) = ALLOWED_GUI_AI_APPS
            .iter()
            .find(|a| a.eq_ignore_ascii_case(ov))
        {
            return vec![canonical.to_owned()];
        }
        return Vec::new();
    }
    match provider {
        ProviderKind::Antigravity => vec!["Antigravity".into()],
        ProviderKind::Claude => vec!["Claude".into(), "Terminal".into()],
        ProviderKind::Codex => vec!["Codex".into(), "ChatGPT".into(), "Terminal".into()],
    }
}

fn extract_codex_thread_uuid(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Ok(u) = uuid::Uuid::parse_str(trimmed) {
        return Some(u.to_string());
    }
    // Handle `rollout-YYYY-MM-DDTHH-MM-SS-<36-char-UUID>` filenames when session_meta was truncated
    // (`get`, not indexing: a file stem need not be ASCII).
    if trimmed.len() > 37
        && trimmed.as_bytes()[trimmed.len() - 37] == b'-'
        && let Some(tail) = trimmed.get(trimmed.len() - 36..)
        && let Ok(u) = uuid::Uuid::parse_str(tail)
    {
        return Some(u.to_string());
    }
    if is_valid_session_id(trimmed) && !trimmed.starts_with("rollout-") {
        return Some(trimmed.to_owned());
    }
    None
}

fn find_live_claude_host_session_id(cli_session_id: &str) -> Option<String> {
    let home = dirs::home_dir()?;
    let dir = home.join(".claude/sessions");
    let mut candidates: Vec<(Option<u32>, String)> = Vec::new();
    for entry in real_dir_entries(&dir) {
        let p = entry.path();
        if p.extension().and_then(|s| s.to_str()) != Some("json")
            || !fs::symlink_metadata(&p).is_ok_and(|m| m.is_file())
        {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&p) else {
            continue;
        };
        let Ok(obj) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if obj.get("sessionId").and_then(Value::as_str) == Some(cli_session_id)
            && let Some(host_id) = obj
                .get("hostSessionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| s.starts_with("local_") && is_valid_session_id(s))
        {
            let pid = obj
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .or_else(|| p.file_stem().and_then(|s| s.to_str())?.parse::<u32>().ok());
            candidates.push((pid, host_id.to_owned()));
        }
    }
    if candidates.is_empty() {
        return None;
    }
    let mut alive_pids: HashSet<u32> = HashSet::new();
    if let Ok(out) = std::process::Command::new("/bin/ps")
        .args(["-eo", "pid="])
        .stdin(std::process::Stdio::null())
        .output()
        && out.status.success()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if let Ok(pid) = line.trim().parse::<u32>() {
                alive_pids.insert(pid);
            }
        }
    }
    candidates
        .into_iter()
        .find(|(pid, _)| pid.is_some_and(|p| alive_pids.contains(&p)))
        .map(|(_, host_id)| host_id)
}

#[derive(Default)]
struct ClaudeDesktopTarget {
    local_id: Option<String>,
    meta: Option<ClaudeDesktopMeta>,
}

fn resolve_claude_desktop_target(rid: &str) -> ClaudeDesktopTarget {
    resolve_claude_desktop_target_with(
        rid,
        load_claude_desktop_index_inner,
        find_live_claude_host_session_id,
    )
}

fn resolve_claude_desktop_target_with(
    rid: &str,
    load: impl Fn(bool) -> HashMap<String, ClaudeDesktopMeta>,
    live_host: impl FnOnce(&str) -> Option<String>,
) -> ClaudeDesktopTarget {
    let direct = rid.starts_with("local_");
    let mut index = load(false);
    // Consult an alive host session before accepting a cached CLI mapping so a live
    // profile window beats a stale cached record from another profile.
    let host = if direct { None } else { live_host(rid) };
    let needs_refresh = if let Some(ref id) = host {
        !index.contains_key(id)
    } else {
        let active = |meta: &ClaudeDesktopMeta| direct || !meta.is_archived;
        !index.get(rid).is_some_and(active)
    };
    if needs_refresh {
        index = load(true);
    }
    if let Some(id) = host {
        // Bind ownership strictly to the live host's own desktop record; never inherit
        // a different profile's stale or archived CLI metadata.
        let meta = index.remove(&id);
        return ClaudeDesktopTarget {
            local_id: Some(id),
            meta,
        };
    }
    let meta = index.remove(rid);
    let local_id = if direct {
        Some(rid.to_owned())
    } else {
        meta.as_ref()
            .filter(|m| !m.is_archived)
            .map(|m| m.desktop_session_id.clone())
    };
    ClaudeDesktopTarget { local_id, meta }
}

fn claude_deep_url(rid: &str, cwd: Option<&str>, local_id: Option<&str>) -> String {
    if let Some(id) = local_id {
        let mut url = url::Url::parse("claude://code/continue").unwrap();
        url.query_pairs_mut()
            .append_pair("session", id)
            .append_pair("source", "desktop_action");
        url.into()
    } else {
        let mut url = url::Url::parse("claude://resume").unwrap();
        url.query_pairs_mut().append_pair("session", rid);
        if let Some(dir) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
            url.query_pairs_mut().append_pair("cwd", dir);
        }
        url.into()
    }
}

fn build_session_deep_link(
    provider: ProviderKind,
    resume_id: Option<&str>,
    cwd: Option<&str>,
) -> Option<(String, String)> {
    let rid = resume_id
        .map(str::trim)
        .filter(|s| is_valid_session_id(s))?;

    match provider {
        ProviderKind::Codex => {
            let thread_id = extract_codex_thread_uuid(rid)?;
            Some((format!("codex://threads/{thread_id}"), "Codex".into()))
        }
        ProviderKind::Claude => {
            // Notifications with an explicit desktop ID already have everything needed for the URL.
            let target = if rid.starts_with("local_") {
                Some(rid.to_owned())
            } else {
                resolve_claude_desktop_target(rid).local_id
            };
            Some((
                claude_deep_url(rid, cwd, target.as_deref()),
                "Claude".into(),
            ))
        }
        ProviderKind::Antigravity => None,
    }
}

/// Precomputes `(bundle_id, deep_link_url)` for macOS notifications so `nocap.app` can jump
/// directly to the target AI conversation from the active GUI process via `NSWorkspace` with
/// zero daemon focus-stealing issues.
pub fn resolve_notification_launch_info(
    provider: ProviderKind,
    session_id: &str,
    resume_id: Option<&str>,
    cwd: Option<&str>,
) -> (String, Option<String>) {
    let effective_rid = resume_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let sid = session_id.trim();
            (!sid.is_empty()).then_some(sid)
        });
    let bundle_id = match provider {
        ProviderKind::Codex => "com.openai.codex",
        ProviderKind::Claude => "com.anthropic.claudefordesktop",
        ProviderKind::Antigravity => "com.google.antigravity",
    };
    let deep_url = build_session_deep_link(provider, effective_rid, cwd).map(|(u, _)| u);
    (bundle_id.to_owned(), deep_url)
}

/// Isolated Claude profile for a notification click. A known default profile takes
/// precedence over a lower-priority identifier just as an isolated profile does.
pub fn resolve_notification_claude_profile(
    provider: ProviderKind,
    session_id: &str,
    resume_id: Option<&str>,
) -> Option<String> {
    notification_claude_profile_with(
        provider,
        session_id,
        resume_id,
        resolve_claude_desktop_target,
    )
}

fn notification_claude_profile_with(
    provider: ProviderKind,
    session_id: &str,
    resume_id: Option<&str>,
    resolve: impl Fn(&str) -> ClaudeDesktopTarget,
) -> Option<String> {
    if provider != ProviderKind::Claude {
        return None;
    }
    let sid = session_id.trim();
    resume_id
        .map(str::trim)
        .filter(|rid| *rid != sid)
        .into_iter()
        .chain([sid])
        .filter(|id| is_valid_session_id(id))
        .find_map(|id| resolve(id).meta)?
        .profile_dir
        .map(|dir| dir.to_string_lossy().into_owned())
}

pub async fn open_native_app(req: OpenNativeAppReq) -> Result<OpenNativeAppResp, String> {
    let mut copied_prompt = false;

    if let Some(prompt) = req
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        // Explicit UTF-8 locale prevents pbcopy from mangling Korean/Unicode when launched from macOS .app
        let mut child = Command::new("/usr/bin/pbcopy")
            .env("LANG", "en_US.UTF-8")
            .env("LC_ALL", "en_US.UTF-8")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("pbcopy failed: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            let _ = stdin.write_all(prompt.as_bytes()).await;
        }
        let status = child.wait().await.map_err(|e| e.to_string())?;
        copied_prompt = status.success();
    }

    let effective_override = req
        .app_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let route_claude_desktop = req.provider == ProviderKind::Claude
        && effective_override.is_none_or(|app| app.eq_ignore_ascii_case("Claude"));
    if route_claude_desktop {
        let rid = req
            .resume_id
            .as_deref()
            .map(str::trim)
            .filter(|id| is_valid_session_id(id));
        let target = rid.map(resolve_claude_desktop_target).unwrap_or_default();
        let deep_url =
            rid.map(|id| claude_deep_url(id, req.cwd.as_deref(), target.local_id.as_deref()));
        let profile = target.meta.as_ref().and_then(|m| m.profile_dir.as_deref());
        let window =
            crate::providers::claude::open_claude_profile_window(profile, deep_url.as_deref())
                .await?;
        let owner = target.meta.and_then(|m| m.profile_owner);
        return Ok(OpenNativeAppResp {
            ok: true,
            app_opened: owner.map_or_else(|| "Claude".into(), |owner| format!("Claude ({owner})")),
            target_pid: window.pid,
            deep_linked: window.deep_linked,
            copied_prompt,
            auto_pasted: false,
            auto_sent: false,
            paste_hint: window.paste_hint.or_else(|| {
                (copied_prompt && deep_url.is_none())
                    .then(|| "Prompt copied — press ⌘V to paste.".into())
            }),
        });
    }

    if req.provider == ProviderKind::Codex
        && req.app_override.is_none()
        && let Some((deep_url, app_label)) =
            build_session_deep_link(req.provider, req.resume_id.as_deref(), req.cwd.as_deref())
    {
        let opened = Command::new("/usr/bin/open")
            .args(["-b", "com.openai.codex", &deep_url])
            .status()
            .await
            .is_ok_and(|s| s.success())
            || Command::new("/usr/bin/open")
                .arg(&deep_url)
                .status()
                .await
                .is_ok_and(|s| s.success());
        if opened {
            return Ok(OpenNativeAppResp {
                ok: true,
                app_opened: app_label,
                target_pid: None,
                deep_linked: true,
                copied_prompt,
                auto_pasted: false,
                auto_sent: false,
                paste_hint: None,
            });
        }
    }

    // For Antigravity (which may run from a mounted volume like /Volumes/Antigravity/Antigravity.app),
    // try bundle ID activation first so LaunchServices always focuses the running instance.
    if req.app_override.is_none()
        && req.provider == ProviderKind::Antigravity
        && Command::new("/usr/bin/open")
            .args(["-b", "com.google.antigravity"])
            .status()
            .await
            .is_ok_and(|s| s.success())
    {
        return Ok(OpenNativeAppResp {
            ok: true,
            app_opened: "Antigravity".into(),
            target_pid: None,
            deep_linked: false,
            copied_prompt,
            auto_pasted: false,
            auto_sent: false,
            paste_hint: None,
        });
    }

    let candidates = resolve_native_app_candidates(req.provider, req.app_override.as_deref());
    for app in &candidates {
        let status = Command::new("/usr/bin/open")
            .args(["-a", app])
            .status()
            .await;
        if status.is_ok_and(|s| s.success()) {
            let mut auto_pasted = false;
            let mut auto_sent = false;
            let mut paste_hint = None;

            // Safety guard: NEVER auto-paste/send into Antigravity (no conversation deep-link)
            // OR into any terminal emulator (only allowlisted GUI AI chat apps!).
            if copied_prompt
                && req.auto_paste
                && req.provider != ProviderKind::Antigravity
                && is_allowed_gui_ai_app(app)
            {
                // Pass app name via argv (`on run argv`) — never interpolate strings into AppleScript source!
                // Physical key code 9 = V, key code 36 = Return (works across Korean/Japanese/English IMEs).
                let script = if req.auto_send {
                    concat!(
                        "on run argv\n",
                        "  tell application (item 1 of argv) to activate\n",
                        "  delay 0.55\n",
                        "  tell application \"System Events\"\n",
                        "    key code 9 using command down\n",
                        "    delay 0.22\n",
                        "    key code 36\n",
                        "  end tell\n",
                        "end run"
                    )
                } else {
                    concat!(
                        "on run argv\n",
                        "  tell application (item 1 of argv) to activate\n",
                        "  delay 0.55\n",
                        "  tell application \"System Events\"\n",
                        "    key code 9 using command down\n",
                        "  end tell\n",
                        "end run"
                    )
                };
                match Command::new("/usr/bin/osascript")
                    .args(["-e", script, "--", app])
                    .output()
                    .await
                {
                    Ok(out) if out.status.success() => {
                        auto_pasted = true;
                        auto_sent = req.auto_send;
                    }
                    Ok(out) => {
                        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                        if stderr.contains("-1743")
                            || stderr.contains("Not authorized to send Apple events")
                        {
                            paste_hint = Some(
                                "Automation permission required (System Settings → Privacy & Security → Automation → allow nocap → System Events), or press ⌘V now.".into(),
                            );
                        } else if stderr.contains("not allowed")
                            || stderr.contains("1002")
                            || stderr.contains("assistive")
                        {
                            paste_hint = Some(
                                "Accessibility permission required for auto-paste. Open Setup → Accessibility to enable nocap, or press ⌘V now.".into(),
                            );
                        } else {
                            paste_hint = Some("Prompt copied — press ⌘V to paste.".into());
                        }
                    }
                    Err(_) => {
                        paste_hint = Some("Prompt copied — press ⌘V to paste.".into());
                    }
                }
            }

            return Ok(OpenNativeAppResp {
                ok: true,
                app_opened: app.clone(),
                target_pid: None,
                deep_linked: false,
                copied_prompt,
                auto_pasted,
                auto_sent,
                paste_hint,
            });
        }
    }

    Err(format!("Could not open any app from {:?}", candidates))
}

fn find_cli_binary(name: &str) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".local/bin").join(name));
        candidates.push(home.join(".bun/bin").join(name));
        candidates.push(home.join(".npm-global/bin").join(name));
        candidates.push(home.join(".cargo/bin").join(name));
    }
    candidates.push(PathBuf::from("/opt/homebrew/bin").join(name));
    candidates.push(PathBuf::from("/usr/local/bin").join(name));
    candidates.into_iter().find(|p| p.is_file())
}

fn enriched_path() -> String {
    let mut parts = Vec::new();
    if let Some(home) = dirs::home_dir() {
        parts.push(home.join(".local/bin").display().to_string());
        parts.push(home.join(".bun/bin").display().to_string());
        parts.push(home.join(".cargo/bin").display().to_string());
    }
    parts.push("/opt/homebrew/bin".into());
    parts.push("/usr/local/bin".into());
    parts.push("/usr/bin".into());
    parts.push("/bin".into());
    if let Ok(existing) = std::env::var("PATH")
        && !existing.is_empty()
    {
        parts.push(existing);
    }
    parts.join(":")
}

fn is_codex_writer_conflict(stderr: &str) -> bool {
    let lower = stderr.to_lowercase();
    lower.contains("already has an active writer") || lower.contains("thread-store conflict")
}

fn format_cli_error(
    provider: ProviderKind,
    bin_name: &str,
    status: std::process::ExitStatus,
    stderr: &str,
) -> String {
    if provider == ProviderKind::Codex && is_codex_writer_conflict(stderr) {
        return "CODEX_ACTIVE_WRITER: This Codex thread is currently open in Codex Desktop (or another CLI), so direct CLI resume conflicted with the active writer.".into();
    }
    let trimmed = stderr.trim();
    if trimmed.is_empty() {
        return format!("{bin_name} exited with status {status}");
    }
    if let Some(err_line) = trimmed
        .lines()
        .rev()
        .find(|l| l.trim_start().starts_with("Error:") || l.contains("error:"))
    {
        return err_line.trim().to_owned();
    }
    trimmed.lines().take(3).collect::<Vec<_>>().join(" ")
}

async fn try_codex_queue_fallback(
    bin: &Path,
    path_env: &str,
    cwd: Option<&str>,
    resume_id: &str,
    prompt: &str,
) -> Result<String, String> {
    if !is_valid_session_id(resume_id) {
        return Err("Invalid session ID".into());
    }
    let mut qcmd = Command::new(bin);
    qcmd.env("PATH", path_env)
        .env("LANG", "en_US.UTF-8")
        .env("LC_ALL", "en_US.UTF-8")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let Some(dir) = cwd.filter(|c| Path::new(c).is_dir()) {
        qcmd.current_dir(dir);
    }
    qcmd.args([
        "queue",
        &format!("--thread={resume_id}"),
        &format!("--message={prompt}"),
    ]);
    let out = qcmd
        .output()
        .await
        .map_err(|e| format!("codex queue spawn failed: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        Err(if err.is_empty() {
            format!("codex queue exited with status {}", out.status)
        } else {
            err.lines().take(2).collect::<Vec<_>>().join(" ")
        })
    }
}

/// Send a follow-up prompt directly into the EXACT session & project via the official native CLI
/// (`codex exec resume <UUID>` / `claude --resume <UUID> -p`) — zero focus bugs, zero wrong-project paste!
/// When a Codex thread already has an active writer (e.g., open in Codex Desktop), automatically falls back
/// to `codex queue --thread <UUID> --message <PROMPT>` so the active writer receives it seamlessly.
/// Falls back to native GUI app activation + safe copy for GUI-only apps (Antigravity).
pub async fn send_prompt_to_session(
    req: SendSessionPromptReq,
) -> Result<SendSessionPromptResp, String> {
    let prompt = req.prompt.trim().to_owned();
    if prompt.is_empty() {
        return Err("Prompt is empty".into());
    }

    let prov_key = match req.provider {
        ProviderKind::Codex => "codex",
        ProviderKind::Claude => "claude",
        ProviderKind::Antigravity => "antigravity",
    };

    if matches!(req.provider, ProviderKind::Codex | ProviderKind::Claude) {
        let bin_name = match req.provider {
            ProviderKind::Codex => "codex",
            ProviderKind::Claude => "claude",
            ProviderKind::Antigravity => unreachable!(),
        };
        if let (Some(bin), Some(resume_id)) = (
            find_cli_binary(bin_name),
            req.resume_id
                .as_deref()
                .map(str::trim)
                .filter(|s| is_valid_session_id(s)),
        ) {
            let tracker_key = format!("{prov_key}:{}", req.session_id);
            let resume_owned = resume_id.to_owned();
            let cwd = req.cwd.clone().filter(|c| Path::new(c).is_dir());
            let provider = req.provider;
            let path_env = enriched_path();

            // If nocap itself already has a live Codex run on this thread, queue directly instead of conflicting.
            let already_running = run_tracker()
                .lock()
                .map(|g| *g.running.get(&tracker_key).unwrap_or(&false))
                .unwrap_or(false);
            if provider == ProviderKind::Codex && already_running {
                match try_codex_queue_fallback(
                    &bin,
                    &path_env,
                    cwd.as_deref(),
                    &resume_owned,
                    &prompt,
                )
                .await
                {
                    Ok(_) => {
                        if let Ok(mut g) = run_tracker().lock() {
                            g.last_error.remove(&tracker_key);
                        }
                        return Ok(SendSessionPromptResp {
                            ok: true,
                            mode: "native_cli_queued".into(),
                            target: req.provider.display_name().to_owned(),
                            auto_sent: true,
                            hint: Some(
                                "Thread already has an active run — queued your prompt directly into this Codex thread."
                                    .into(),
                            ),
                        });
                    }
                    Err(qerr) => {
                        let msg = format!(
                            "CODEX_ACTIVE_WRITER: This Codex thread already has an active run and queueing failed ({qerr})."
                        );
                        if let Ok(mut g) = run_tracker().lock() {
                            g.last_error.insert(tracker_key, msg.clone());
                        }
                        return Err(msg);
                    }
                }
            }

            if let Ok(mut g) = run_tracker().lock() {
                g.running.insert(tracker_key.clone(), true);
                g.cancelled.remove(&tracker_key);
                g.last_error.remove(&tracker_key);
            }

            let mut cmd = Command::new(&bin);
            cmd.env("PATH", &path_env)
                .env("LANG", "en_US.UTF-8")
                .env("LC_ALL", "en_US.UTF-8")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped());
            if let Some(dir) = cwd.as_deref() {
                cmd.current_dir(dir);
            }
            match provider {
                ProviderKind::Codex => {
                    cmd.args([
                        "exec",
                        "resume",
                        "--skip-git-repo-check",
                        "--",
                        &resume_owned,
                        &prompt,
                    ]);
                }
                ProviderKind::Claude => {
                    cmd.args([&format!("--resume={resume_owned}"), "-p", "--", &prompt]);
                }
                ProviderKind::Antigravity => unreachable!(),
            }

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    let msg = format!("spawn failed: {e}");
                    if let Ok(mut g) = run_tracker().lock() {
                        g.running.insert(tracker_key.clone(), false);
                        g.pids.remove(&tracker_key);
                        g.last_error.insert(tracker_key, msg.clone());
                    }
                    return Err(msg);
                }
            };

            if let Some(pid) = child.id()
                && let Ok(mut g) = run_tracker().lock()
            {
                g.pids.insert(tracker_key.clone(), pid);
            }

            // Continuously drain stderr (bounded to 64 KB) so long runs never block on pipe buffer.
            let stderr_handle = child.stderr.take().map(|mut s| {
                tokio::spawn(async move {
                    use tokio::io::AsyncReadExt;
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    loop {
                        match s.read(&mut chunk).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if buf.len() < 64 * 1024 {
                                    let take = n.min(64 * 1024 - buf.len());
                                    buf.extend_from_slice(&chunk[..take]);
                                }
                            }
                        }
                    }
                    String::from_utf8_lossy(&buf).trim().to_owned()
                })
            });

            // Fast early check (900ms): catches immediate Codex active-writer lock conflicts synchronously
            // so we can seamlessly route via `codex queue` and return an accurate toast without a red error.
            let early =
                tokio::time::timeout(std::time::Duration::from_millis(900), child.wait()).await;

            match early {
                Ok(wait_res) => {
                    let err_txt = match stderr_handle {
                        Some(h) => h.await.unwrap_or_default(),
                        None => String::new(),
                    };
                    let was_cancelled = if let Ok(mut g) = run_tracker().lock() {
                        g.running.insert(tracker_key.clone(), false);
                        g.pids.remove(&tracker_key);
                        g.cancelled.remove(&tracker_key).unwrap_or(false)
                    } else {
                        false
                    };
                    if was_cancelled {
                        if let Ok(mut g) = run_tracker().lock() {
                            g.last_error.remove(&tracker_key);
                        }
                        return Ok(SendSessionPromptResp {
                            ok: true,
                            mode: "native_cli".into(),
                            target: req.provider.display_name().to_owned(),
                            auto_sent: true,
                            hint: None,
                        });
                    }
                    match wait_res {
                        Ok(status) if status.success() => {
                            if let Ok(mut g) = run_tracker().lock() {
                                g.last_error.remove(&tracker_key);
                            }
                            return Ok(SendSessionPromptResp {
                                ok: true,
                                mode: "native_cli".into(),
                                target: req.provider.display_name().to_owned(),
                                auto_sent: true,
                                hint: None,
                            });
                        }
                        Ok(status) => {
                            if provider == ProviderKind::Codex && is_codex_writer_conflict(&err_txt)
                            {
                                match try_codex_queue_fallback(
                                    &bin,
                                    &path_env,
                                    cwd.as_deref(),
                                    &resume_owned,
                                    &prompt,
                                )
                                .await
                                {
                                    Ok(_) => {
                                        if let Ok(mut g) = run_tracker().lock() {
                                            g.last_error.remove(&tracker_key);
                                        }
                                        return Ok(SendSessionPromptResp {
                                            ok: true,
                                            mode: "native_cli_queued".into(),
                                            target: req.provider.display_name().to_owned(),
                                            auto_sent: true,
                                            hint: Some(
                                                "Thread is currently open in Codex Desktop — queued your prompt directly into that live thread."
                                                    .into(),
                                            ),
                                        });
                                    }
                                    Err(qerr) => {
                                        let msg = format!(
                                            "CODEX_ACTIVE_WRITER: This Codex thread is currently open in Codex Desktop (queue fallback failed: {qerr})."
                                        );
                                        if let Ok(mut g) = run_tracker().lock() {
                                            g.last_error.insert(tracker_key, msg.clone());
                                        }
                                        return Err(msg);
                                    }
                                }
                            }
                            let msg = format_cli_error(provider, bin_name, status, &err_txt);
                            if let Ok(mut g) = run_tracker().lock() {
                                g.last_error.insert(tracker_key, msg.clone());
                            }
                            return Err(msg);
                        }
                        Err(e) => {
                            let msg = format!("wait failed: {e}");
                            if let Ok(mut g) = run_tracker().lock() {
                                g.last_error.insert(tracker_key, msg.clone());
                            }
                            return Err(msg);
                        }
                    }
                }
                Err(_elapsed) => {
                    // Process is actively running — monitor completion in the background.
                    tokio::spawn(async move {
                        let res = child.wait().await;
                        let err_txt = match stderr_handle {
                            Some(h) => h.await.unwrap_or_default(),
                            None => String::new(),
                        };
                        let was_cancelled = if let Ok(mut g) = run_tracker().lock() {
                            g.running.insert(tracker_key.clone(), false);
                            g.pids.remove(&tracker_key);
                            g.cancelled.remove(&tracker_key).unwrap_or(false)
                        } else {
                            false
                        };
                        if was_cancelled {
                            if let Ok(mut g) = run_tracker().lock() {
                                g.last_error.remove(&tracker_key);
                            }
                            return;
                        }
                        match res {
                            Ok(status) if status.success() => {
                                if let Ok(mut g) = run_tracker().lock() {
                                    g.last_error.remove(&tracker_key);
                                }
                            }
                            Ok(status) => {
                                if provider == ProviderKind::Codex
                                    && is_codex_writer_conflict(&err_txt)
                                    && try_codex_queue_fallback(
                                        &bin,
                                        &path_env,
                                        cwd.as_deref(),
                                        &resume_owned,
                                        &prompt,
                                    )
                                    .await
                                    .is_ok()
                                {
                                    if let Ok(mut g) = run_tracker().lock() {
                                        g.last_error.remove(&tracker_key);
                                    }
                                    return;
                                }
                                let msg = format_cli_error(provider, bin_name, status, &err_txt);
                                if let Ok(mut g) = run_tracker().lock() {
                                    g.last_error.insert(tracker_key, msg);
                                }
                            }
                            Err(e) => {
                                if let Ok(mut g) = run_tracker().lock() {
                                    g.last_error
                                        .insert(tracker_key, format!("wait failed: {e}"));
                                }
                            }
                        }
                    });

                    return Ok(SendSessionPromptResp {
                        ok: true,
                        mode: "native_cli".into(),
                        target: req.provider.display_name().to_owned(),
                        auto_sent: true,
                        hint: None,
                    });
                }
            }
        }
    }

    // Safe fallback for Antigravity (no external conversation deep-link): copy to clipboard & focus app ONLY.
    // Never auto-paste or press Enter into an unverified conversation window (prevents context pollution).
    let resp = open_native_app(OpenNativeAppReq {
        provider: req.provider,
        prompt: Some(prompt),
        app_override: None,
        resume_id: req.resume_id,
        cwd: req.cwd,
        auto_paste: false,
        auto_send: false,
    })
    .await?;

    Ok(SendSessionPromptResp {
        ok: resp.ok,
        mode: "native_app".into(),
        target: resp.app_opened,
        auto_sent: false,
        hint: Some(
            "Copied safely to clipboard — select the matching conversation in Antigravity, then press ⌘V."
                .into(),
        ),
    })
}

pub async fn stop_session_run(req: StopSessionRunReq) -> StopSessionRunResp {
    let prov_key = match req.provider {
        ProviderKind::Codex => "codex",
        ProviderKind::Claude => "claude",
        ProviderKind::Antigravity => "antigravity",
    };
    let tracker_key = format!("{prov_key}:{}", req.session_id);
    let pid = if let Ok(mut g) = run_tracker().lock() {
        g.cancelled.insert(tracker_key.clone(), true);
        g.running.insert(tracker_key.clone(), false);
        g.last_error.remove(&tracker_key);
        g.pids.remove(&tracker_key)
    } else {
        None
    };

    if let Some(p) = pid {
        let _ = Command::new("/bin/kill")
            .args(["-TERM", &p.to_string()])
            .status()
            .await;
        return StopSessionRunResp {
            ok: true,
            stopped: true,
        };
    }

    StopSessionRunResp {
        ok: true,
        stopped: false,
    }
}

fn expand_user_dir(raw: Option<&str>) -> PathBuf {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return home;
    };
    if s == "~" {
        return home;
    }
    if let Some(rest) = s.strip_prefix("~/") {
        let p = home.join(rest);
        if p.is_dir() {
            return p;
        }
    }
    let p = PathBuf::from(s);
    if p.is_dir() { p } else { home }
}

pub async fn start_new_session(req: StartNewSessionReq) -> Result<StartNewSessionResp, String> {
    let prompt = req.prompt.trim().to_owned();
    if prompt.is_empty() {
        return Err("Prompt is empty".into());
    }

    if !matches!(req.provider, ProviderKind::Codex | ProviderKind::Claude) {
        return Err("New CLI chat is supported for Codex and Claude".into());
    }

    let bin_name = match req.provider {
        ProviderKind::Codex => "codex",
        ProviderKind::Claude => "claude",
        ProviderKind::Antigravity => unreachable!(),
    };
    let bin = find_cli_binary(bin_name)
        .ok_or_else(|| format!("'{bin_name}' CLI binary not found on this Mac"))?;

    let dir = expand_user_dir(req.cwd.as_deref());
    let dir_str = dir.display().to_string();
    let provider = req.provider;
    let path_env = enriched_path();

    tokio::spawn(async move {
        let mut cmd = Command::new(&bin);
        cmd.env("PATH", &path_env)
            .env("LANG", "en_US.UTF-8")
            .env("LC_ALL", "en_US.UTF-8")
            .current_dir(&dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());

        match provider {
            ProviderKind::Codex => {
                cmd.args(["exec", "--skip-git-repo-check", "--", &prompt]);
            }
            ProviderKind::Claude => {
                cmd.args(["-p", "--", &prompt]);
            }
            ProviderKind::Antigravity => unreachable!(),
        }

        if let Ok(mut child) = cmd.spawn() {
            let _ = child.wait().await;
        }
    });

    Ok(StartNewSessionResp {
        ok: true,
        provider: req.provider,
        cwd: dir_str,
        hint: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse_claude_transcript(
        path: &Path,
        mtime: SystemTime,
        detail: bool,
        desktop: &HashMap<String, ClaudeDesktopMeta>,
        runtime: &HashMap<String, String>,
    ) -> Option<SessionDetail> {
        let file = TranscriptFile {
            path: path.to_owned(),
            version: FileVersion {
                modified: mtime,
                len: fs::metadata(path).ok()?.len(),
            },
        };
        file.detail(
            ProviderKind::Claude,
            "",
            &SessionIndexes {
                claude_desktop: desktop.clone(),
                claude_runtime: runtime.clone(),
                ..Default::default()
            },
            detail,
        )
    }

    struct Fixture {
        root: PathBuf,
        now: DateTime<Utc>,
    }

    impl Fixture {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("nocap-sessions-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&root).unwrap();
            Self {
                root,
                now: DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
            }
        }

        fn time(&self, age_secs: i64) -> DateTime<Utc> {
            self.now - chrono::Duration::seconds(age_secs)
        }

        fn write(&self, relative: &str, rows: &[Value], age_secs: i64) -> PathBuf {
            use std::io::Write;
            let path = self.root.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut file = File::create(&path).unwrap();
            for row in rows {
                writeln!(file, "{row}").unwrap();
            }
            file.set_modified(self.time(age_secs).into()).unwrap();
            path
        }

        fn is_live(&self, provider: ProviderKind, path: &Path) -> bool {
            let mtime = fs::metadata(path).unwrap().modified().unwrap();
            detect_is_live_at(provider, path, mtime, self.now, false)
        }

        fn turn_state(&self, provider: ProviderKind, path: &Path) -> SessionTurnState {
            let mtime = fs::metadata(path).unwrap().modified().unwrap();
            detect_turn_state_at(provider, path, mtime, self.now, false)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn write_desktop_session(
        profile: &Path,
        local: &str,
        cli: &str,
        title: &str,
        archived: bool,
        activity: i64,
    ) -> PathBuf {
        let dir = profile.join("claude-code-sessions/org/space");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{local}.json"));
        fs::write(&path, json!({
            "cliSessionId": cli, "title": title, "isArchived": archived, "lastActivityAt": activity,
        }).to_string()).unwrap();
        path
    }

    #[test]
    fn indexes_default_and_isolated_profiles_with_deterministic_conflicts() {
        let f = Fixture::new();
        let data = f.root.join("data");
        let support = f.root.join("Library/Application Support");
        let default = support.join("Claude");
        let a = data.join("nocap/claude-profiles/a");
        let b = support.join("nocap/claude-profiles/b");
        let profiles = [&default, &a, &b];
        // Reverse creation order in the other fixture. Both must yield the same winners.
        for (cli, order) in [("forward", [0, 1, 2]), ("reverse", [2, 1, 0])] {
            for i in order {
                write_desktop_session(
                    profiles[i],
                    &format!("local_{cli}_{i}"),
                    cli,
                    " Tied ",
                    false,
                    6,
                );
            }
        }
        write_desktop_session(
            &default,
            "local_default",
            "default",
            " Default title ",
            false,
            5,
        );
        write_desktop_session(&a, "local_old", "activity", "Older", false, 4);
        write_desktop_session(&b, "local_new", "activity", "Newer", false, 8);
        write_desktop_session(&a, "local_archived", "activity", "Archived", true, 99);
        write_desktop_session(&b, "local_only_archive", "archived", "Archive", true, 10);
        fs::write(default.join(".nocap-owner"), "ignored").unwrap();
        fs::write(a.join(".nocap-owner"), "  alice@example.test\n").unwrap();
        fs::write(b.join(".nocap-owner"), " bob@example.test ").unwrap();

        let index = scan_claude_desktop_roots(&f.root, &data);
        let meta = &index["default"];
        assert_eq!(meta.title.as_deref(), Some("Default title"));
        assert!(meta.profile_dir.is_none() && meta.profile_owner.is_none());
        assert_eq!(index["activity"].desktop_session_id, "local_new");
        assert_eq!(index["activity"].profile_dir.as_ref(), Some(&b));
        assert!(!index["activity"].is_archived);
        assert_eq!(
            index["archived"].profile_owner.as_deref(),
            Some("bob@example.test")
        );
        assert!(index["archived"].is_archived);
        assert_eq!(
            index["local_archived"].profile_owner.as_deref(),
            Some("alice@example.test")
        );
        for cli in ["forward", "reverse"] {
            assert_eq!(index[cli].profile_dir.as_ref(), Some((&a).max(&b)));
            assert_eq!(index[cli].title.as_deref(), Some("Tied"));
        }
        // With only one Application Support location, the isolated tree is still discovered.
        let index = scan_claude_desktop_roots(&f.root, &support);
        assert_eq!(index["forward"].profile_dir.as_ref(), Some(&b));
    }

    #[cfg(unix)]
    #[test]
    fn scan_rejects_links_at_every_desktop_session_level() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        let support = f.root.join("Library/Application Support");
        let base = support.join("nocap/claude-profiles");
        let good = base.join("good");
        let outside = f.root.join("outside");
        let secret =
            write_desktop_session(&outside, "local_external", "external", "External", false, 1);
        let valid = write_desktop_session(&good, "local_good", "good", "Good", false, 1);
        let sessions = good.join("claude-code-sessions");
        let external_sessions = outside.join("claude-code-sessions");
        symlink(&outside, support.join("Claude")).unwrap();
        symlink(&outside, base.join("linked-profile")).unwrap();
        let linked = base.join("linked-sessions");
        fs::create_dir(&linked).unwrap();
        symlink(&external_sessions, linked.join("claude-code-sessions")).unwrap();
        symlink(external_sessions.join("org"), sessions.join("other-org")).unwrap();
        symlink(
            external_sessions.join("org/space"),
            sessions.join("org/other-space"),
        )
        .unwrap();
        symlink(secret, valid.with_file_name("local_link.json")).unwrap();
        fs::write(outside.join(".nocap-owner"), "external-owner").unwrap();
        symlink(outside.join(".nocap-owner"), good.join(".nocap-owner")).unwrap();
        write_desktop_session(
            &base.join("outer/inner"),
            "local_nested",
            "nested",
            "Nested",
            false,
            1,
        );
        let index = scan_claude_desktop_roots(&f.root, &support);
        assert!(!index.contains_key("external"));
        assert!(!index.contains_key("nested"));
        assert!(index["good"].profile_owner.is_none());
        let data = f.root.join("elsewhere");
        fs::create_dir_all(data.join("nocap")).unwrap();
        symlink(&base, data.join("nocap/claude-profiles")).unwrap();
        assert!(scan_claude_desktop_roots(&f.root.join("empty"), &data).is_empty());
    }

    #[test]
    fn profile_owner_is_trimmed_and_bounded_in_bytes() {
        let f = Fixture::new();
        let marker = f.root.join(".nocap-owner");
        assert!(claude_profile_owner(&f.root).is_none());
        for invalid in [
            vec![],
            b" \n".to_vec(),
            b"a@b.com\nspoof".to_vec(),
            b"a@b.com\x07".to_vec(),
            "a@b.com\u{202E}evil".as_bytes().to_vec(),
            vec![0xff],
            vec![b'x'; 257],
        ] {
            fs::write(&marker, invalid).unwrap();
            assert!(claude_profile_owner(&f.root).is_none());
        }
        let exact = "é".repeat(128);
        fs::write(&marker, &exact).unwrap();
        assert_eq!(
            claude_profile_owner(&f.root).as_deref(),
            Some(exact.as_str())
        );
        fs::remove_file(&marker).unwrap();
        fs::create_dir(&marker).unwrap();
        assert!(claude_profile_owner(&f.root).is_none());
    }

    #[test]
    fn summaries_and_details_present_current_desktop_owner() {
        let f = Fixture::new();
        let profile = f.root.join("nocap/claude-profiles/p");
        write_desktop_session(
            &profile,
            "local_thread",
            "thread",
            "Desktop title",
            false,
            1,
        );
        fs::write(profile.join(".nocap-owner"), "owner@example.test").unwrap();
        let path = f.write(
            ".claude/projects/demo/thread.jsonl",
            &[json!({"type":"user","message":{"content":"Review changes"}})],
            0,
        );
        let file = TranscriptFile {
            version: FileVersion::from_metadata(fs::metadata(&path).unwrap()).unwrap(),
            path,
        };
        let mut indexes = SessionIndexes {
            claude_desktop: scan_claude_desktop_roots(&f.root, &f.root),
            ..Default::default()
        };
        let summary = file
            .summary(ProviderKind::Claude, "thread", &indexes, f.now)
            .unwrap();
        let detail = file
            .detail(ProviderKind::Claude, "thread", &indexes, true)
            .unwrap();
        for s in [summary, detail.summary] {
            assert_eq!(s.title, "Desktop title");
            assert_eq!(s.profile_label.as_deref(), Some("owner@example.test"));
            assert_eq!(
                serde_json::to_value(s).unwrap()["profile_label"],
                "owner@example.test"
            );
        }
        indexes.claude_desktop.clear();
        let cached = file
            .summary(ProviderKind::Claude, "thread", &indexes, f.now)
            .unwrap();
        assert!(
            serde_json::to_value(cached)
                .unwrap()
                .get("profile_label")
                .is_none()
        );
    }

    #[test]
    fn notification_and_native_targets_resolve_cached_fresh_archived_and_live_ids() {
        let f = Fixture::new();
        let profile = f.root.join("nocap/claude-profiles/p");
        let default = f.root.join("Library/Application Support/Claude");
        write_desktop_session(&default, "local_default", "default", "Default", false, 1);
        let cached = scan_claude_desktop_roots(&f.root, &f.root);
        write_desktop_session(&profile, "local_thread", "thread", "Isolated", false, 1);
        write_desktop_session(&profile, "local_old", "old", "Archived", true, 1);
        let fresh = scan_claude_desktop_roots(&f.root, &f.root);
        let resolve = |id: &str| {
            resolve_claude_desktop_target_with(
                id,
                |force| if force { fresh.clone() } else { cached.clone() },
                |id| (id == "live-cli").then(|| "local_thread".into()),
            )
        };
        let notify = |session, resume| {
            notification_claude_profile_with(ProviderKind::Claude, session, resume, resolve)
        };
        let expected = profile.to_str();
        for id in ["thread", "local_thread", "live-cli", "old"] {
            assert_eq!(notify("default", Some(id)).as_deref(), expected);
        }
        assert_eq!(notify("thread", Some("unknown")).as_deref(), expected);
        assert!(notify("thread", Some("default")).is_none());
        assert!(notify("missing", None).is_none());
        assert!(resolve_notification_claude_profile(ProviderKind::Codex, "thread", None).is_none());
        assert!(
            resolve_notification_claude_profile(ProviderKind::Claude, "../invalid", None).is_none()
        );
        assert_eq!(
            resolve("live-cli").local_id.as_deref(),
            Some("local_thread")
        );
        assert_eq!(
            resolve("local_unindexed").local_id.as_deref(),
            Some("local_unindexed")
        );
        let old = resolve("old");
        assert!(old.local_id.is_none());
        assert_eq!(old.meta.unwrap().profile_dir, Some(profile));
        assert_eq!(
            claude_deep_url("old", Some("/two words"), None),
            "claude://resume?session=old&cwd=%2Ftwo+words"
        );

        // Live host beats a stale cached mapping and never inherits another profile's metadata.
        let unindexed_live = resolve_claude_desktop_target_with(
            "old",
            |force| if force { fresh.clone() } else { cached.clone() },
            |_| Some("local_brand_new".into()),
        );
        assert_eq!(unindexed_live.local_id.as_deref(), Some("local_brand_new"));
        assert!(unindexed_live.meta.is_none());

        let live_overrides_cached = resolve_claude_desktop_target_with(
            "default",
            |force| if force { fresh.clone() } else { cached.clone() },
            |_| Some("local_thread".into()),
        );
        assert_eq!(
            live_overrides_cached.local_id.as_deref(),
            Some("local_thread")
        );
        assert_eq!(
            live_overrides_cached.meta.unwrap().profile_dir,
            Some(f.root.join("nocap/claude-profiles/p"))
        );

        // Local-only desktop metadata without cliSessionId is still indexed by its local_ ID.
        let local_only_dir = f
            .root
            .join("nocap/claude-profiles/p/claude-code-sessions/org/space");
        fs::write(
            local_only_dir.join("local_only.json"),
            r#"{"sessionId":"local_only","title":"Local Only","isArchived":false,"lastActivityAt":5}"#,
        )
        .unwrap();
        let rescanned = scan_claude_desktop_roots(&f.root, &f.root);
        let local_only = rescanned.get("local_only").expect("local_only indexed");
        assert_eq!(local_only.title.as_deref(), Some("Local Only"));
        assert_eq!(
            local_only.profile_dir,
            Some(f.root.join("nocap/claude-profiles/p"))
        );
    }

    #[test]
    fn unchanged_unified_scans_reuse_summaries_and_skip_every_transcript_open() {
        use std::time::Instant;

        let f = Fixture::new();
        let padding = json!({"type":"attachment", "data":"x".repeat(256 * 1024)});
        for i in 0..40 {
            let codex = json!({"type":"event_msg","payload":{"type":"user_message","message":"Review changes"}});
            let header = json!({"type":"session_meta","payload":{"id":format!("thread-{i}"),"thread_source":if i % 3 == 0 { "subagent" } else { "user" }}});
            f.write(
                &format!(".codex/sessions/day/{i}.jsonl"),
                &[header, padding.clone(), codex],
                i,
            );
            let claude = json!({"type":"user","message":{"content":"Review changes"}});
            f.write(
                &format!(".claude/projects/demo/{i}.jsonl"),
                &[padding.clone(), claude],
                i,
            );
            let ag = json!({"type":"USER_INPUT","content":"Review changes"});
            let child = json!({"type":"GENERIC","tool_result":{"conversationId":"00000000-0000-4000-8000-000000000005"}});
            f.write(
                &format!(".gemini/antigravity/brain/{i}/.system_generated/logs/transcript.jsonl"),
                &[padding.clone(), ag, child],
                i,
            );
        }
        let indexes = SessionIndexes::default();
        let scan = || list_sessions_in(&f.root, 40, true, &indexes, f.now);
        let start = Instant::now();
        let first = scan();
        let cold = start.elapsed();
        assert_eq!(first.len(), 40);
        for provider in [
            ProviderKind::Codex,
            ProviderKind::Claude,
            ProviderKind::Antigravity,
        ] {
            assert!(first.iter().any(|s| s.provider == provider));
        }
        let expected = serde_json::to_value(first).unwrap();
        let opens = TRANSCRIPT_OPENS.get();
        assert!(opens > 0);
        let mut times = Vec::new();
        for _ in 0..9 {
            let start = Instant::now();
            let warm = scan();
            times.push(start.elapsed());
            assert_eq!(serde_json::to_value(warm).unwrap(), expected);
        }
        assert_eq!(TRANSCRIPT_OPENS.get(), opens);
        times.sort();
        let median = times[times.len() / 2];
        eprintln!(
            "120 synthetic transcripts, limit 40: cold {cold:?}, warm median {median:?}, {:.1}x",
            cold.as_secs_f64() / median.as_secs_f64()
        );
        assert!(median < cold);
    }

    #[test]
    fn same_mtime_append_immediately_refreshes_summary_and_turn() {
        use std::io::Write;
        let f = Fixture::new();
        let rows = [
            json!({"type":"user","message":{"content":"Review changes"}}),
            json!({"type":"assistant","message":{"content":"Working","stop_reason":"tool_use"}}),
        ];
        let path = f.write(".claude/projects/demo/chat.jsonl", &rows, 0);
        let scan = || {
            list_sessions_in(&f.root, 40, true, &SessionIndexes::default(), f.now)
                .pop()
                .unwrap()
        };
        let before = scan();
        assert_eq!(before.status, "active");
        assert!(!before.turn_completed);
        let mut file = File::options().append(true).open(path).unwrap();
        let original = file.metadata().unwrap().modified().unwrap();
        let final_row = json!({"type":"assistant","timestamp":f.now,"message":{"content":"Finished review","stop_reason":"end_turn"}});
        writeln!(file, "{final_row}").unwrap();
        file.set_modified(original).unwrap();
        assert_eq!(file.metadata().unwrap().modified().unwrap(), original);
        let after = scan();
        assert_eq!(after.message_count, before.message_count + 1);
        assert_eq!(
            after.last_assistant_message.as_deref(),
            Some("Finished review")
        );
        assert_eq!(after.status, "recent");
        assert!(after.turn_completed);
    }

    #[test]
    fn cached_tool_activity_expires_and_status_keeps_aging() {
        let f = Fixture::new();
        f.write(".codex/sessions/day/chat.jsonl", &[
            json!({"type":"event_msg","payload":{"type":"user_message","message":"Review changes"}}),
            json!({"type":"response_item","payload":{"type":"function_call"}}),
        ], 0);
        let scan = |elapsed| {
            list_sessions_in(
                &f.root,
                40,
                true,
                &SessionIndexes::default(),
                f.now + chrono::Duration::seconds(elapsed),
            )
            .pop()
            .unwrap()
        };
        assert_eq!(scan(0).status, "active");
        let opens = TRANSCRIPT_OPENS.get();
        assert_eq!(scan(LIVE_ACTIVITY_SECS).status, "active");
        let expired = scan(LIVE_ACTIVITY_SECS + 1);
        assert_eq!(expired.status, "recent");
        assert!(!expired.turn_completed);
        assert_eq!(scan(1860).status, "idle");
        assert_eq!(TRANSCRIPT_OPENS.get(), opens);
    }

    #[test]
    fn cached_parent_tracks_external_work_and_runtime_without_reopening() {
        let f = Fixture::new();
        let id = "00000000-0000-4000-8000-000000000005";
        f.write(
            ".gemini/antigravity/brain/parent/.system_generated/logs/transcript.jsonl",
            &[
                json!({"type":"USER_INPUT","content":"Run review"}),
                json!({"type":"GENERIC","tool_result":{"conversationId":id}}),
                json!({"type":"PLANNER_RESPONSE","content":"Waiting for results"}),
            ],
            2000,
        );
        let session = uuid::Uuid::new_v4().to_string();
        let path = format!(".claude/projects/demo/{session}.jsonl");
        f.write(
            &path,
            &[json!({"type":"user","message":{"content":"Run review"}})],
            2000,
        );
        let mut indexes = SessionIndexes::default();
        let scan = |indexes: &SessionIndexes| list_sessions_in(&f.root, 40, true, indexes, f.now);
        assert!(scan(&indexes).iter().all(|s| s.status == "idle"));
        let opens = TRANSCRIPT_OPENS.get();
        f.write(
            &format!(".gemini/antigravity/brain/{id}/.system_generated/logs/transcript.jsonl"),
            &[],
            10,
        );
        let subagent = f.write(
            &format!(".claude/projects/demo/{session}/subagents/agent-worker.jsonl"),
            &[],
            10,
        );
        let rows = scan(&indexes);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|s| s.status == "active"));
        // The newly discovered empty sibling was scanned once. Neither parent was reopened.
        assert_eq!(TRANSCRIPT_OPENS.get(), opens + 1);
        fs::remove_file(subagent).unwrap();
        indexes
            .claude_runtime
            .insert(session.clone(), "busy".into());
        assert!(scan(&indexes).iter().all(|s| s.status == "active"));
        indexes
            .claude_runtime
            .insert(session.clone(), "idle".into());
        let claude = scan(&indexes)
            .into_iter()
            .find(|s| s.provider == ProviderKind::Claude)
            .unwrap();
        assert_eq!(claude.status, "idle");
        let tracker_key = format!("claude:{session}");
        run_tracker()
            .lock()
            .unwrap()
            .running
            .insert(tracker_key.clone(), true);
        let tracked = scan(&indexes);
        run_tracker().lock().unwrap().running.remove(&tracker_key);
        assert!(tracked.iter().all(|s| s.status == "active"));
        assert_eq!(TRANSCRIPT_OPENS.get(), opens + 1);
    }

    #[test]
    fn claude_classifies_headless_and_interactive_transcripts() {
        let fixture = Fixture::new();
        for (entrypoint, origin, prompt_source, later_human, expected) in [
            ("sdk-cli", "sdk", "", false, true),
            ("claude-desktop", "human", "", false, false),
            ("sdk-cli", "", "", false, true), // Only the attachment identifies this worker.
            ("", "sdk", "", false, true),
            ("", "", "sdk", false, true),
            ("cli", "sdk", "", true, false),
        ] {
            let mut rows = vec![
                json!({"type":"attachment", "entrypoint":entrypoint}),
                json!({"type":"user", "cwd":"/projects/demo", "turnOrigin":origin,
                       "promptSource":prompt_source, "message":{"role":"user","content":"Run tests"}}),
            ];
            if later_human {
                rows.push(
                    json!({"type":"user", "turnOrigin":"human", "message":{"content":"Continue"}}),
                );
            }
            let path = fixture.write("claude.jsonl", &rows, 0);
            let detail = parse_claude_transcript(
                &path,
                fixture.now.into(),
                false,
                &HashMap::new(),
                &HashMap::new(),
            )
            .unwrap();
            assert_eq!(detail.summary.is_background_worker, expected, "{rows:?}");
        }
    }

    #[test]
    fn claude_distinguishes_sidechain_only_and_mixed_transcripts() {
        let fixture = Fixture::new();
        let mut rows = vec![
            json!({"type":"user", "isMeta":true, "isSidechain":false}),
            json!({"type":"user", "isSidechain":true, "cwd":"/projects/demo", "message":{"content":"Review"}}),
        ];
        for expected in [true, false] {
            let path = fixture.write("claude.jsonl", &rows, 0);
            let detail = parse_claude_transcript(
                &path,
                fixture.now.into(),
                false,
                &HashMap::new(),
                &HashMap::new(),
            )
            .unwrap();
            assert_eq!(detail.summary.is_background_worker, expected);
            rows.push(
                json!({"type":"assistant", "isSidechain":false, "message":{"content":"Done"}}),
            );
        }
    }

    const PARENT: &str = "brain/conv/.system_generated/logs/transcript.jsonl";

    #[test]
    fn antigravity_text_response_waits_for_each_launched_task() {
        let f = Fixture::new();
        let launch = |id: &str| {
            json!({"type":"GENERIC", "created_at":f.time(80),
            "content":format!("Tool is running as a background task with task id: conv/{id}")})
        };
        let response = json!({"type":"PLANNER_RESPONSE","created_at":f.time(40),"content":"Waiting for results."});
        let finished = json!({"type":"GENERIC","created_at":f.time(50),"content":"Task id \"conv/task-4854\" finished"});
        let heartbeat = json!({"type":"USER_INPUT","created_at":f.time(46),"content":"<message sender=conv/task-48540>Background command is still running</message>"});
        let sender = json!({"type":"USER_INPUT","created_at":f.time(45),"content":"<message sender=conv/task-48540>Command exited with code 0</message>"});

        let rows = [launch("task-4854"), response.clone()];
        assert!(f.is_live(ProviderKind::Antigravity, &f.write(PARENT, &rows, 40)));
        let rows = [launch("task-4854"), finished.clone(), response.clone()];
        assert!(!f.is_live(ProviderKind::Antigravity, &f.write(PARENT, &rows, 40)));

        let mut rows = vec![launch("task-4854"), launch("task-48540"), finished, response];
        assert!(f.is_live(ProviderKind::Antigravity, &f.write(PARENT, &rows, 40)));
        rows.insert(rows.len() - 1, heartbeat);
        assert!(f.is_live(ProviderKind::Antigravity, &f.write(PARENT, &rows, 40)));
        rows.insert(rows.len() - 1, sender);
        assert!(!f.is_live(ProviderKind::Antigravity, &f.write(PARENT, &rows, 40)));
    }

    #[test]
    fn antigravity_pending_task_needs_a_recent_parent_write_or_its_own_recent_log() {
        let f = Fixture::new();
        let recent_rows = [
            json!({"type":"GENERIC","created_at":f.time(1750),"content":"Tool is running as a background task with task id: conv/task-4854"}),
            json!({"type":"PLANNER_RESPONSE","created_at":f.time(1740),"content":"Building"}),
        ];
        assert!(f.is_live(ProviderKind::Antigravity, &f.write(PARENT, &recent_rows, 1800)));

        // Unclosed task whose parent write timed out past 30m must drop out of live WITHOUT turn_completed
        let timed_out = f.turn_state(ProviderKind::Antigravity, &f.write(PARENT, &recent_rows, 1801));
        assert!(!timed_out.is_live);
        assert!(
            !timed_out.turn_completed,
            "Unclosed recent task timing out past 30m must never mark turn_completed=true"
        );
        // Yesterday's abandoned task inside the 1MB tail must not pin today's completed session live
        let stale_rows = [
            json!({"type":"GENERIC","created_at":f.time(86_400),"content":"Tool is running as a background task with task id: conv/task-4854"}),
            json!({"type":"USER_INPUT","created_at":f.time(60),"content":"Quick check"}),
            json!({"type":"PLANNER_RESPONSE","created_at":f.time(45),"content":"Done"}),
        ];
        let stale = f.turn_state(ProviderKind::Antigravity, &f.write(PARENT, &stale_rows, 45));
        assert!(!stale.is_live);
        assert!(stale.turn_completed);
        let old_rows = [
            json!({"type":"GENERIC","created_at":f.time(2100),"content":"Tool is running as a background task with task id: conv/task-4854"}),
            json!({"type":"PLANNER_RESPONSE","created_at":f.time(2000),"content":"Building"}),
        ];
        let path = f.write(PARENT, &old_rows, 2000);
        f.write("brain/conv/.system_generated/tasks/task-99.log", &[], 1);
        let log = "brain/conv/.system_generated/tasks/task-4854.log";
        f.write(log, &[], 241);
        assert!(!f.is_live(ProviderKind::Antigravity, &path));
        f.write(log, &[], 240);
        assert!(f.is_live(ProviderKind::Antigravity, &path));
        let mut errored_rows = recent_rows.to_vec();
        errored_rows.push(json!({"type":"ERROR_MESSAGE","created_at":f.now,"content":"Cancelled"}));
        let errored = f.turn_state(ProviderKind::Antigravity, &f.write(PARENT, &errored_rows, 0));
        assert!(!errored.is_live);
        assert!(!errored.turn_completed);
    }

    #[test]
    fn claude_pending_async_subagents_and_bg_bash_stay_live_across_stop_hook() {
        let f = Fixture::new();
        let mut rows = vec![
            json!({"type":"user","timestamp":f.time(120),"message":{"role":"user","content":"Score all 433 applicants"}}),
            json!({
                "type":"user","timestamp":f.time(110),
                "toolUseResult":{"isAsync":true,"status":"async_launched","agentId":"a3767b45bf3acb268"},
                "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","content":"Launched"}]}
            }),
            json!({
                "type":"user","timestamp":f.time(100),
                "toolUseResult":{"backgroundTaskId":"b2yqponh0"},
                "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu2","content":"Running"}]}
            }),
            json!({"type":"assistant","timestamp":f.time(60),"message":{"stop_reason":"end_turn","content":[{"type":"text","text":"Waiting for remaining batches."}]}}),
            json!({"type":"system","subtype":"stop_hook_summary","timestamp":f.time(60)}),
        ];
        let path = f.write("proj/sess.jsonl", &rows, 60);
        let st = f.turn_state(ProviderKind::Claude, &path);
        assert!(st.is_live, "Pending async agent + bg bash must keep Claude live across stop_hook_summary");
        assert!(!st.turn_completed);

        // First subagent completes, bg bash still pending -> STILL live!
        rows.push(json!({
            "type":"user","timestamp":f.time(40),
            "message":{"role":"user","content":"<task-notification>\n<task-id>a3767b45bf3acb268</task-id>\n<status>completed</status>\n</task-notification>"}
        }));
        rows.push(json!({"type":"assistant","timestamp":f.time(38),"message":{"stop_reason":"end_turn","content":[{"type":"text","text":"1 left"}]}}));
        rows.push(json!({"type":"system","subtype":"stop_hook_summary","timestamp":f.time(38)}));
        let st2 = f.turn_state(ProviderKind::Claude, &f.write("proj/sess.jsonl", &rows, 38));
        assert!(st2.is_live, "Still-pending background Bash must keep Claude live");
        assert!(!st2.turn_completed);

        // Background Bash completes and parent emits final answer -> done & turn_completed=true!
        rows.push(json!({
            "type":"queue-operation","operation":"enqueue","timestamp":f.time(20),
            "content":"<task-notification>\n<task-id>b2yqponh0</task-id>\n<status>completed</status>\n</task-notification>"
        }));
        rows.push(json!({"type":"assistant","timestamp":f.time(10),"message":{"stop_reason":"end_turn","content":[{"type":"text","text":"All 433 scored!"}]}}));
        rows.push(json!({"type":"system","subtype":"stop_hook_summary","timestamp":f.time(10)}));
        let st3 = f.turn_state(ProviderKind::Claude, &f.write("proj/sess.jsonl", &rows, 10));
        assert!(!st3.is_live);
        assert!(st3.turn_completed);
    }

    #[test]
    fn claude_active_subagent_jsonl_keeps_parent_live_even_when_launch_is_outside_tail() {
        let f = Fixture::new();
        let rows = [
            json!({"type":"assistant","timestamp":f.time(400),"message":{"stop_reason":"end_turn","content":[{"type":"text","text":"Running batches"}]}}),
            json!({"type":"system","subtype":"stop_hook_summary","timestamp":f.time(400)}),
        ];
        let path = f.write("proj/sess.jsonl", &rows, 400);
        f.write("proj/sess/subagents/agent-abc123.jsonl", &[], 30);
        let st = f.turn_state(ProviderKind::Claude, &path);
        assert!(st.is_live, "Recently written subagent JSONL must keep parent live even after parent is quiet");
        assert!(!st.turn_completed);

        f.write("proj/sess/subagents/agent-abc123.jsonl", &[], 241);
        let st2 = f.turn_state(ProviderKind::Claude, &path);
        assert!(!st2.is_live);
        assert!(st2.turn_completed);
    }

    #[test]
    fn antigravity_recurring_cron_turn_never_marks_turn_completed() {
        let f = Fixture::new();
        let rows = [
            json!({"type":"SYSTEM_MESSAGE","created_at":f.time(7200),"content":"<SYSTEM_MESSAGE> [Message] sender=conv/task-2174 content=Check release status"}),
            json!({"type":"PLANNER_RESPONSE","created_at":f.time(7180),"content":"*(07:10 KST 정기 체크)* OK"}),
            json!({"type":"SYSTEM_MESSAGE","created_at":f.time(60),"content":"<SYSTEM_MESSAGE> [Message] sender=conv/task-2174 content=Check release status"}),
            json!({"type":"PLANNER_RESPONSE","created_at":f.time(45),"content":"*(09:10 KST 정기 체크)* OK"}),
        ];
        let st = f.turn_state(ProviderKind::Antigravity, &f.write(PARENT, &rows, 45));
        assert!(!st.is_live);
        assert!(!st.turn_completed, "Recurring cron turn must not fire session-done alert");

        // Contrast: real user turn with background command completion DOES mark turn_completed=true
        let real_rows = [
            json!({"type":"USER_INPUT","created_at":f.time(300),"content":"Run the scan"}),
            json!({"type":"GENERIC","created_at":f.time(280),"content":"Tool is running as a background task with task id: conv/task-2114"}),
            json!({"type":"SYSTEM_MESSAGE","created_at":f.time(60),"content":"Task id \"conv/task-2114\" finished with result: Command exited with code 0."}),
            json!({"type":"PLANNER_RESPONSE","created_at":f.time(45),"content":"Scan complete!"}),
        ];
        let real = f.turn_state(ProviderKind::Antigravity, &f.write(PARENT, &real_rows, 45));
        assert!(!real.is_live);
        assert!(real.turn_completed, "User-initiated task finishing via SYSTEM_MESSAGE must mark turn_completed=true");
    }

    #[test]
    fn timed_out_tool_call_never_marks_turn_completed() {
        let f = Fixture::new();
        // Codex tool call aged past 240s without task_complete
        let codex = f.write(
            "codex.jsonl",
            &[json!({"type":"response_item","timestamp":f.time(260),"payload":{"type":"function_call","name":"exec_command"}})],
            260,
        );
        let st_codex = f.turn_state(ProviderKind::Codex, &codex);
        assert!(!st_codex.is_live && !st_codex.turn_completed);

        // Codex turn_aborted must never mark turn_completed
        let aborted = f.write(
            "codex_aborted.jsonl",
            &[json!({"type":"event_msg","timestamp":f.time(20),"payload":{"type":"turn_aborted"}})],
            20,
        );
        let st_aborted = f.turn_state(ProviderKind::Codex, &aborted);
        assert!(!st_aborted.is_live && !st_aborted.turn_completed);

        // Claude tool_use aged past 240s without end_turn
        let claude = f.write(
            "claude.jsonl",
            &[json!({"type":"assistant","timestamp":f.time(260),"message":{"stop_reason":"tool_use","content":[{"type":"tool_use","name":"Bash"}]}})],
            260,
        );
        let st_claude = f.turn_state(ProviderKind::Claude, &claude);
        assert!(!st_claude.is_live && !st_claude.turn_completed);

        // Antigravity tool_calls aged past 240s without text-only PLANNER_RESPONSE
        let agy = f.write(
            PARENT,
            &[json!({"type":"PLANNER_RESPONSE","created_at":f.time(260),"tool_calls":[{"name":"run_command"}]})],
            260,
        );
        let st_agy = f.turn_state(ProviderKind::Antigravity, &agy);
        assert!(!st_agy.is_live && !st_agy.turn_completed);
    }

    #[test]
    fn antigravity_waits_only_for_a_recent_child_reference_and_sibling_write() {
        let f = Fixture::new();
        let id = "00000000-0000-4000-8000-000000000005";
        let child = format!("brain/{id}/.system_generated/logs/transcript.jsonl");
        for (reference_age, child_age, expected) in
            [(7200, 240, true), (7201, 240, false), (7200, 241, false)]
        {
            f.write(&child, &[], child_age);
            for result in [
                json!({"conversationId":id}),
                json!(format!("Tool result: {{\"conversationId\": \"{id}\"}}")),
            ] {
                let rows = [
                    json!({"type":"GENERIC","created_at":f.time(reference_age),"tool_result":result}),
                    json!({"type":"PLANNER_RESPONSE","created_at":f.time(320),"content":"Waiting for review"}),
                ];
                let path = f.write(PARENT, &rows, 320);
                assert_eq!(
                    f.is_live(ProviderKind::Antigravity, &path),
                    expected,
                    "{rows:?}"
                );
            }
        }
    }

    #[test]
    fn claude_and_antigravity_tool_activity_expires_at_four_minutes() {
        let f = Fixture::new();
        for (provider, event) in [
            (
                ProviderKind::Claude,
                json!({"type":"assistant","message":{"stop_reason":"tool_use"}}),
            ),
            (
                ProviderKind::Antigravity,
                json!({"type":"GENERIC","status":"DONE"}),
            ),
            (
                ProviderKind::Antigravity,
                json!({"type":"PLANNER_RESPONSE","content":"Building","tool_calls":[{"name":"build"}]}),
            ),
        ] {
            for (ev_age, write_age, expected) in
                [(240, 240, true), (241, 240, false), (240, 241, false)]
            {
                let mut row = event.clone();
                row["timestamp"] = json!(f.time(ev_age));
                let path = f.write("transcript.jsonl", &[row], write_age);
                assert_eq!(
                    f.is_live(provider, &path),
                    expected,
                    "{provider:?} {ev_age} {write_age}"
                );
            }
        }
    }

    #[test]
    fn codex_tool_call_remains_live_until_terminal_event_or_timeout() {
        let f = Fixture::new();
        let tool = |age| {
            json!({"type":"response_item", "timestamp":f.time(age),
                                "payload":{"type":"function_call","name":"build"}})
        };
        for (age, expected) in [(150, true), (240, true), (241, false)] {
            let path = f.write("codex.jsonl", &[tool(age)], age);
            assert_eq!(f.is_live(ProviderKind::Codex, &path), expected);
        }
        for terminal in [
            json!({"type":"event_msg","payload":{"type":"task_complete"}}),
            json!({"type":"event_msg","payload":{"type":"turn_aborted"}}),
            json!({"type":"event_msg","payload":{"type":"agent_message","phase":"final_answer"}}),
            json!({"type":"response_item","payload":{"type":"message","phase":"final_answer"}}),
        ] {
            let path = f.write("codex.jsonl", &[tool(150), terminal], 0);
            assert!(!f.is_live(ProviderKind::Codex, &path));
        }
    }

    #[test]
    fn detects_codex_active_writer_conflict() {
        let sample = "2026-11-28T07:00:57.765673Z ERROR codex_core::session::session: failed to initialize thread persistence: thread-store conflict: thread 019fc000-0000-7000-8000-000000000003 already has an active writer\nError: thread/resume: thread/resume failed: thread 019fc000-0000-7000-8000-000000000003 already has an active writer (code -32600)";
        assert!(is_codex_writer_conflict(sample));
        assert!(!is_codex_writer_conflict("Error: network timeout"));
    }

    #[test]
    fn antigravity_long_tool_loop_stays_live_even_when_last_chat_bubble_is_old() {
        let now = Utc::now();
        let old_msg = now - chrono::Duration::minutes(20);
        let tmp = std::env::temp_dir().join("nocap_test_agy_live.jsonl");
        let content = format!(
            "{{\"type\":\"USER_INPUT\",\"created_at\":\"{}\",\"content\":\"run phases\"}}\n{{\"type\":\"GENERIC\",\"status\":\"DONE\",\"created_at\":\"{}\"}}\n",
            old_msg.to_rfc3339(),
            now.to_rfc3339(),
        );
        std::fs::write(&tmp, content).unwrap();
        let mtime = std::fs::metadata(&tmp).unwrap().modified().unwrap();
        assert!(detect_is_live(
            ProviderKind::Antigravity,
            &tmp,
            mtime,
            old_msg,
            false
        ));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn claude_old_session_touched_by_metadata_is_not_live() {
        let now = Utc::now();
        let old_msg = now - chrono::Duration::days(5);
        let tmp = std::env::temp_dir().join("nocap_test_claude_meta.jsonl");
        let content = format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"{}\",\"message\":{{\"stop_reason\":\"end_turn\"}}}}\n{{\"type\":\"cost-state\",\"timestamp\":\"{}\"}}\n",
            old_msg.to_rfc3339(),
            now.to_rfc3339(),
        );
        std::fs::write(&tmp, content).unwrap();
        let mtime = std::fs::metadata(&tmp).unwrap().modified().unwrap();
        assert!(!detect_is_live(
            ProviderKind::Claude,
            &tmp,
            mtime,
            old_msg,
            false
        ));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn claude_thinking_only_end_turn_and_giant_attachment_stay_live() {
        let now = Utc::now();
        let tmp = std::env::temp_dir().join("nocap_test_claude_live_thinking.jsonl");
        let giant_blob = "x".repeat(200_000);
        let content = format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"{}\",\"message\":{{\"stop_reason\":\"end_turn\",\"content\":[{{\"type\":\"thinking\",\"thinking\":\"working\"}}]}}}}\n{{\"type\":\"attachment\",\"blob\":\"{}\"}}\n",
            now.to_rfc3339(),
            giant_blob,
        );
        std::fs::write(&tmp, content).unwrap();
        let mtime = std::fs::metadata(&tmp).unwrap().modified().unwrap();
        assert!(detect_is_live(
            ProviderKind::Claude,
            &tmp,
            mtime,
            now,
            false
        ));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn claude_runtime_status_is_strictly_busy_only() {
        assert!(is_claude_runtime_status_live("busy"));
        assert!(is_claude_runtime_status_live("running"));
        assert!(!is_claude_runtime_status_live("idle"));
        assert!(!is_claude_runtime_status_live("ready"));
        assert!(!is_claude_runtime_status_live(""));
    }

    #[test]
    fn antigravity_undone_stale_user_input_is_not_live() {
        let now = Utc::now();
        let old_input = now - chrono::Duration::seconds(35);
        let tmp = std::env::temp_dir().join("nocap_test_agy_undo.jsonl");
        let content = format!(
            "{{\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"created_at\":\"{}\",\"content\":\"undone prompt\"}}\n",
            old_input.to_rfc3339(),
        );
        std::fs::write(&tmp, content).unwrap();
        let mtime = std::fs::metadata(&tmp).unwrap().modified().unwrap();
        assert!(!detect_is_live(
            ProviderKind::Antigravity,
            &tmp,
            mtime,
            old_input,
            false
        ));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn notification_launch_info_extracts_codex_uuid_and_bundle_ids() {
        let (bid, url) = resolve_notification_launch_info(
            ProviderKind::Codex,
            "rollout-2026-12-03T14-05-22-01a23000-0000-7000-8000-000000000002",
            None,
            Some("/tmp/wt"),
        );
        assert_eq!(bid, "com.openai.codex");
        assert_eq!(
            url.as_deref(),
            Some("codex://threads/01a23000-0000-7000-8000-000000000002")
        );

        let (ag_bid, ag_url) = resolve_notification_launch_info(
            ProviderKind::Antigravity,
            "00000000-0000-4000-8000-000000000004",
            Some("00000000-0000-4000-8000-000000000004"),
            None,
        );
        assert_eq!(ag_bid, "com.google.antigravity");
        assert_eq!(ag_url, None);

        let (cl_bid, cl_url) = resolve_notification_launch_info(
            ProviderKind::Claude,
            "local_b38a32db-0fa4-48a9-af86-3a77e2a4e7a8",
            Some("local_b38a32db-0fa4-48a9-af86-3a77e2a4e7a8"),
            None,
        );
        assert_eq!(cl_bid, "com.anthropic.claudefordesktop");
        assert_eq!(
            cl_url.as_deref(),
            Some("claude://code/continue?session=local_b38a32db-0fa4-48a9-af86-3a77e2a4e7a8&source=desktop_action")
        );
    }

    // "샘플 폴더" as macOS stores it on disk (decomposed Hangul jamo).
    const KOREAN_DIR: &str =
        "\u{1109}\u{1162}\u{11B7}\u{1111}\u{1173}\u{11AF} \u{1111}\u{1169}\u{11AF}\u{1103}\u{1165}";
    const KOREAN_DIR_ESCAPED: &str =
        "%E1%84%89%E1%85%A2%E1%86%B7%E1%84%91%E1%85%B3%E1%86%AF%20%E1%84%91%E1%85%A9%E1%86%AF%E1%84%83%E1%85%A5";

    #[test]
    fn percent_decode_path_handles_utf8_spaces_and_malformed_escapes() {
        assert_eq!(percent_decode_path("/plain/path"), "/plain/path");
        assert_eq!(percent_decode_path("/My%20Repo/a%2Fb"), "/My Repo/a/b");
        assert_eq!(
            percent_decode_path(&format!("/Users/example/Documents/sample/{KOREAN_DIR_ESCAPED}")),
            format!("/Users/example/Documents/sample/{KOREAN_DIR}")
        );
        // Lower-case hex, and precomposed Hangul.
        assert_eq!(percent_decode_path("%ed%86%a0%ED%81%B0"), "토큰");
        // `+` is a literal plus in a file URI path.
        assert_eq!(percent_decode_path("/c++/a+b"), "/c++/a+b");
        // Malformed or truncated escapes are preserved instead of dropped.
        assert_eq!(percent_decode_path("100%"), "100%");
        assert_eq!(percent_decode_path("%2"), "%2");
        assert_eq!(percent_decode_path("%zz%4"), "%zz%4");
        assert_eq!(percent_decode_path("%%41"), "%A");
        // Invalid UTF-8 never panics.
        assert_eq!(percent_decode_path("%FF%FE"), "\u{FFFD}\u{FFFD}");
        assert_eq!(percent_decode_path(""), "");

        for path in ["/Users/me/My Repo", "/a/100%/x?y#z", "/샘플 폴더/~-._"] {
            let encoded = percent_encode_path(path);
            assert!(encoded.is_ascii() && !encoded.contains([' ', '?', '#']));
            assert_eq!(percent_decode_path(&encoded), path);
        }
    }

    #[test]
    fn antigravity_workspace_uris_resolve_to_the_first_local_folder() {
        let korean = format!(r#"["file:///Users/example/Documents/sample/{KOREAN_DIR_ESCAPED}"]"#);
        assert_eq!(
            antigravity_workspace_path(&korean),
            Some(format!("/Users/example/Documents/sample/{KOREAN_DIR}"))
        );
        assert_eq!(
            antigravity_workspace_path(r#"["file:///Users/me/My%20Repo/"]"#).as_deref(),
            Some("/Users/me/My Repo")
        );
        // The first *local* folder wins; remote and malformed entries are skipped.
        assert_eq!(
            antigravity_workspace_path(
                r#"["vscode-remote://ssh/x", 7, "file://server/share", "file://localhost/a/b", "file:///c"]"#
            )
            .as_deref(),
            Some("/a/b")
        );
        assert_eq!(antigravity_workspace_path(r#"["file:///"]"#).as_deref(), Some("/"));
        for none in ["", "[]", "not json", r#"{"a":1}"#, r#"["file:///a%0Ab"]"#, r#"["/no/scheme"]"#] {
            assert_eq!(antigravity_workspace_path(none), None, "{none}");
        }
    }

    #[test]
    fn project_basename_attributes_worktrees_to_their_repository() {
        let home = Path::new("/Users/example");
        let project = |cwd: &str| project_basename_in(Some(cwd), Some(home));
        for (cwd, expected) in [
            ("/Users/example/Projects/sample-project", Some("sample-project")),
            ("/Users/example/Projects/sample-project/", Some("sample-project")),
            (
                "/Users/example/Projects/sample-project/.claude/worktrees/sample-worktree",
                Some("sample-project"),
            ),
            (
                "/Users/example/Projects/sample-project/.claude/worktrees/sample-worktree/web/src",
                Some("sample-project"),
            ),
            ("/Users/example/.codex/worktrees/1a2b/shop", Some("shop")),
            ("/Users/example/.codex/worktrees/1a2b/shop/packages/api", Some("shop")),
            // No repository folder under the worktree id: fall back to the plain basename.
            ("/Users/example/.codex/worktrees/1a2b", Some("1a2b")),
            ("/Users/example/x/scratch-workspaces/abc", Some("Claude Scratch")),
            ("/Users/example/Documents/My Repo", Some("My Repo")),
            ("/Users/example", Some("Home")),
            ("/Users/example/", Some("Home")),
            ("/Users/other", Some("other")),
            ("/", None),
            ("", None),
        ] {
            assert_eq!(project(cwd).as_deref(), expected, "{cwd}");
        }
        assert_eq!(project_basename_in(None, Some(home)), None);
        assert_eq!(
            project_basename_in(Some("/Users/example"), None).as_deref(),
            Some("lee")
        );
        assert_eq!(
            project_basename(Some("/srv/repo/.claude/worktrees/wt")).as_deref(),
            Some("repo")
        );

        // The same Korean folder gets one label whether a tool reports it decomposed or not.
        assert_ne!(KOREAN_DIR, "샘플 폴더");
        for cwd in [
            format!("/Users/example/Documents/sample/{KOREAN_DIR}"),
            "/Users/example/Documents/sample/샘플 폴더".to_owned(),
            format!("/Users/example/Documents/sample/{KOREAN_DIR}/.claude/worktrees/wt"),
            format!("/Users/example/.codex/worktrees/1a2b/{KOREAN_DIR}"),
        ] {
            assert_eq!(project(&cwd).as_deref(), Some("샘플 폴더"), "{cwd}");
        }
    }

    #[test]
    fn compose_hangul_matches_nfc_for_jamo_and_leaves_other_text_alone() {
        assert_eq!(compose_hangul(KOREAN_DIR), "샘플 폴더");
        // Leading consonant + vowel, with and without a trailing consonant.
        assert_eq!(compose_hangul("\u{1100}\u{1161}"), "가");
        assert_eq!(compose_hangul("\u{1112}\u{1175}\u{11C2}"), "힣");
        // A precomposed LV syllable still takes a trailing consonant; an LVT one does not.
        assert_eq!(compose_hangul("가\u{11A8}"), "각");
        assert_eq!(compose_hangul("각\u{11A8}"), "각\u{11A8}");
        // Lone or out-of-order jamo are left untouched.
        for same in ["\u{1100}", "\u{1161}\u{1100}", "\u{11A8}\u{1161}", "a\u{1161}", ""] {
            assert_eq!(compose_hangul(same), same);
        }
        for same in ["plain-repo_1.2", "샘플 폴더", "日本語 café", "e\u{301}"] {
            assert_eq!(compose_hangul(same), same);
        }
    }

    #[test]
    fn codex_background_peek_adds_exec_workers_without_changing_the_subagent_peek() {
        let f = Fixture::new();
        for (name, payload, subagent, background) in [
            ("desktop", json!({"source":"vscode","originator":"Codex Desktop","thread_source":"user"}), false, false),
            ("tui", json!({"source":"cli","originator":"codex-tui"}), false, false),
            ("exec", json!({"source":"exec","originator":"codex_exec","thread_source":"user"}), false, true),
            ("exec-source", json!({"source":"EXEC"}), false, true),
            ("exec-originator", json!({"originator":"codex_exec"}), false, true),
            ("spawned", json!({"source":{"subagent":{"thread_spawn":{"depth":1}}},"originator":"Codex Desktop"}), true, true),
            ("thread-source", json!({"thread_source":"subagent"}), true, true),
            ("labelled", json!({"source":"subagent_review"}), false, true),
        ] {
            let path = f.write(
                &format!("{name}.jsonl"),
                &[json!({"type":"session_meta","payload":payload})],
                0,
            );
            assert_eq!(is_codex_subagent_file(&path).unwrap(), subagent, "{name}");
            assert_eq!(is_codex_background_file(&path).unwrap(), background, "{name}");
        }
        // Only a leading session_meta row is trusted.
        let other = f.write(
            "other.jsonl",
            &[json!({"type":"event_msg","payload":{"source":"exec","thread_source":"subagent"}})],
            0,
        );
        let garbage = f.root.join("garbage.jsonl");
        fs::write(&garbage, "not json\n").unwrap();
        for path in [&other, &garbage] {
            assert!(!is_codex_subagent_file(path).unwrap());
            assert!(!is_codex_background_file(path).unwrap());
        }
        assert!(is_codex_background_file(&f.root.join("missing.jsonl")).is_err());
    }

    #[test]
    fn codex_thread_rows_prefer_the_official_name_and_keep_archive_and_cwd() {
        let index = parse_codex_threads(concat!(
            "named\t  Fix   checkout \tfirst prompt text\t0\t/work/shop\n",
            "unnamed\t\tPlease review the diff\t0\t/work/api\n",
            "archived\tOld chat\told\t1\t\n",
            "boilerplate\t\t<environment_context>cwd</environment_context>\t0\t/work/x\n",
            "wrapped\t\t<USER_REQUEST>Ship it</USER_REQUEST><ADDITIONAL_METADATA>x\t0\t/work/y\n",
            "\tno id\tx\t0\t/work/z\n",
            "short\trow\n",
        ));
        assert_eq!(index.len(), 5);
        assert_eq!(
            index["named"],
            CodexDesktopMeta {
                title: Some("Fix checkout".into()),
                archived: false,
                cwd: Some("/work/shop".into()),
                project_name: None,
            }
        );
        assert_eq!(index["unnamed"].title.as_deref(), Some("Please review the diff"));
        assert!(index["archived"].archived && index["archived"].cwd.is_none());
        assert_eq!(index["boilerplate"].title, None);
        assert_eq!(index["wrapped"].title.as_deref(), Some("Ship it"));
        let long = format!("long\t{}\t\t0\t/w\n", "가".repeat(100));
        let title = parse_codex_threads(&long)["long"].title.clone().unwrap();
        assert_eq!(title.chars().count(), 73);
        assert!(title.ends_with('…'));
    }

    fn antigravity_rows(korean_uri: &str) -> String {
        [
            format!("ag-real\tPlan  the migration\t[\"{korean_uri}\"]\t\t0\t0"),
            "ag-untitled\t\t[\"file:///work/shop/.claude/worktrees/tidy-fox\"]\t\t0\t0".into(),
            "ag-sub\tReview worker\t[\"file:///work/shop\"]\tag-real\t1\t0".into(),
            "ag-parent-only\t\t[]\tag-real\t0\t0".into(),
            "ag-killed\t\t[\"file:///work/shop\"]\t\t0\t1".into(),
            "\tno id\t[]\t\t0\t0".into(),
            "short\trow".into(),
        ]
        .join("\n")
    }

    #[test]
    fn antigravity_rows_carry_title_workspace_and_subagent_flags() {
        let uri = format!("file:///Users/example/Documents/sample/{KOREAN_DIR_ESCAPED}");
        let mut index = parse_antigravity_summaries(&antigravity_rows(&uri));
        assert_eq!(index.len(), 5);
        assert_eq!(
            index["ag-real"],
            AntigravityMeta {
                title: Some("Plan the migration".into()),
                cwd: Some(format!("/Users/example/Documents/sample/{KOREAN_DIR}")),
                project_name: None,
                is_background: false,
            }
        );
        assert_eq!(index["ag-untitled"].title, None);
        assert!(!index["ag-untitled"].is_background);
        for id in ["ag-sub", "ag-parent-only", "ag-killed"] {
            assert!(index[id].is_background, "{id}");
        }
        assert_eq!(index["ag-parent-only"].cwd, None);

        // Spawned conversations without a summary row of their own are still subagents.
        apply_antigravity_parents(
            &mut index,
            "ag-orphan\tag-real\nag-untitled\t\n\tag-real\nmalformed\nag-parent-only\tag-untitled\n",
        );
        assert_eq!(index.len(), 6);
        assert!(index["ag-orphan"].is_background);
        assert_eq!(index["ag-orphan"].cwd, index["ag-real"].cwd);
        assert!(!index["ag-untitled"].is_background);
        assert_eq!(
            index["ag-parent-only"].cwd.as_deref(),
            Some("/work/shop/.claude/worktrees/tidy-fox")
        );
    }

    #[test]
    fn sqlite_indexes_read_real_databases_even_after_the_owner_closed_them() {
        const SQLITE: &str = "/usr/bin/sqlite3";
        if !Path::new(SQLITE).is_file() {
            eprintln!("skipped: {SQLITE} is not installed");
            return;
        }
        let f = Fixture::new();
        // A folder name that must be escaped in the immutable `file:` URI fallback.
        let dir = f.root.join("샘플 폴더 #1?");
        fs::create_dir_all(&dir).unwrap();
        let create = |name: &str, sql: &str| {
            let db = dir.join(name);
            let out = std::process::Command::new(SQLITE)
                .arg(&db)
                .arg(format!("PRAGMA journal_mode=WAL; {sql} PRAGMA wal_checkpoint(TRUNCATE);"))
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            db
        };
        let sidecars = || {
            let mut paths: Vec<_> = fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| {
                    let name = p.to_string_lossy();
                    name.ends_with("-wal") || name.ends_with("-shm") || name.ends_with("-journal")
                })
                .collect();
            paths.sort();
            paths
        };

        let uri = format!("file:///Users/example/Documents/sample/{KOREAN_DIR_ESCAPED}");
        let antigravity = create(
            "conversation_summaries.db",
            &format!(
                "CREATE TABLE conversation_summaries (conversation_id text PRIMARY KEY, title text NOT NULL DEFAULT '',
                   workspace_uris text NOT NULL, parent_conversation_id text NOT NULL DEFAULT '',
                   nesting_depth integer NOT NULL DEFAULT 0, killed numeric NOT NULL DEFAULT false);
                 CREATE TABLE conversation_parents (conversation_id TEXT PRIMARY KEY, parent_id TEXT NOT NULL);
                 INSERT INTO conversation_summaries VALUES
                   ('real', 'Plan' || char(10) || 'the' || char(9) || 'migration', '[\"{uri}\"]', '', 0, 0),
                   ('sub', '', '[\"file:///work/shop\"]', 'real', 1, 0),
                   ('killed', '', '[]', '', 0, 1);
                 INSERT INTO conversation_parents VALUES ('orphan', 'real');"
            ),
        );
        // Older Antigravity builds have no conversation_parents table.
        let legacy = create(
            "legacy_summaries.db",
            "CREATE TABLE conversation_summaries (conversation_id text, title text, workspace_uris text,
               parent_conversation_id text, nesting_depth integer, killed numeric);
             INSERT INTO conversation_summaries VALUES ('only', NULL, NULL, NULL, 0, 0);",
        );
        let codex = create(
            "state_5.sqlite",
            "CREATE TABLE threads (id TEXT PRIMARY KEY, cwd TEXT NOT NULL, title TEXT NOT NULL,
               archived INTEGER NOT NULL DEFAULT 0, name TEXT);
             INSERT INTO threads VALUES
               ('named', '/work/shop', 'first prompt', 0, ' Fix checkout '),
               ('unnamed', '/work/api', 'Review' || char(10) || 'the diff', 0, NULL),
               ('archived', '/work/old', 'old', 1, '');",
        );
        // Older Codex builds have no `name` column.
        let old_codex = create(
            "state_old.sqlite",
            "CREATE TABLE threads (id TEXT PRIMARY KEY, cwd TEXT NOT NULL, title TEXT NOT NULL,
               archived INTEGER NOT NULL DEFAULT 0);
             INSERT INTO threads VALUES ('t', '/work/shop', 'Auto title', 1);",
        );

        let check = || {
            let index = read_antigravity_index(&antigravity).unwrap();
            assert_eq!(index.len(), 4);
            assert_eq!(index["real"].title.as_deref(), Some("Plan the migration"));
            assert_eq!(
                index["real"].cwd,
                Some(format!("/Users/example/Documents/sample/{KOREAN_DIR}"))
            );
            assert!(!index["real"].is_background);
            for id in ["sub", "killed", "orphan"] {
                assert!(index[id].is_background, "{id}");
            }
            assert_eq!(index["orphan"].cwd, index["real"].cwd);

            let index = read_antigravity_index(&legacy).unwrap();
            assert_eq!(index["only"], AntigravityMeta::default());

            let index = read_codex_desktop_index(&codex).unwrap();
            assert_eq!(index.len(), 3);
            assert_eq!(index["named"].title.as_deref(), Some("Fix checkout"));
            assert_eq!(index["named"].cwd.as_deref(), Some("/work/shop"));
            assert_eq!(index["unnamed"].title.as_deref(), Some("Review the diff"));
            assert!(index["archived"].archived && !index["named"].archived);
            assert_eq!(index["archived"].title.as_deref(), Some("old"));

            let index = read_codex_desktop_index(&old_codex).unwrap();
            assert_eq!(index["t"].title.as_deref(), Some("Auto title"));
            assert!(index["t"].archived);
        };

        // While the owning app holds the database open (its WAL files exist) ...
        check();
        // ... and after it closed the database and removed them, which a plain read-only open
        // of a WAL-mode database cannot handle.
        for path in sidecars() {
            fs::remove_file(path).unwrap();
        }
        check();
        // Reading never creates files next to the app's data.
        assert_eq!(sidecars(), Vec::<PathBuf>::new());

        // A missing database is an empty index; an unreadable one is a failure to retry.
        assert_eq!(read_antigravity_index(&dir.join("missing.db")), Some(HashMap::new()));
        assert_eq!(read_codex_desktop_index(&dir.join("missing.db")), Some(HashMap::new()));
        let corrupt = dir.join("corrupt.db");
        fs::write(&corrupt, "this is not a database").unwrap();
        assert_eq!(read_antigravity_index(&corrupt), None);
        assert_eq!(read_codex_desktop_index(&corrupt), None);
    }

    #[test]
    fn sqlite_index_cache_reuses_a_snapshot_and_survives_failed_reloads() {
        static CACHE: IndexCache<u8> = OnceLock::new();
        let loads = std::cell::Cell::new(0);
        let load = |value: Option<u8>| {
            cached_sqlite_index(&CACHE, || {
                loads.set(loads.get() + 1);
                value.map(|v| HashMap::from([("k".to_owned(), v)]))
            })
        };
        assert_eq!(load(Some(1))["k"], 1);
        assert_eq!(load(Some(2))["k"], 1);
        assert_eq!(loads.get(), 1);
        // Expire the snapshot: a failed reload keeps serving it and backs off briefly.
        CACHE.get().unwrap().lock().unwrap().0 = Some(std::time::Instant::now());
        assert_eq!(load(None)["k"], 1);
        assert_eq!(load(Some(3))["k"], 1);
        assert_eq!(loads.get(), 2);
        CACHE.get().unwrap().lock().unwrap().0 = Some(std::time::Instant::now());
        assert_eq!(load(Some(4))["k"], 4);
        assert_eq!(loads.get(), 3);
    }

    fn codex_rollout(f: &Fixture, name: &str, payload: Value, prompt: &str, age_secs: i64) {
        f.write(
            &format!(".codex/sessions/2026/12/05/{name}.jsonl"),
            &[
                json!({"type":"session_meta","payload":payload}),
                json!({"type":"event_msg","payload":{"type":"user_message","message":prompt}}),
            ],
            age_secs,
        );
    }

    fn claude_chat(f: &Fixture, name: &str, entrypoint: &str, cwd: &str, prompt: &str, age_secs: i64) {
        let origin = if entrypoint == "sdk-cli" { "sdk" } else { "human" };
        f.write(
            &format!(".claude/projects/demo/{name}.jsonl"),
            &[
                json!({"type":"attachment","entrypoint":entrypoint}),
                json!({"type":"user","cwd":cwd,"turnOrigin":origin,"message":{"role":"user","content":prompt}}),
                json!({"type":"assistant","message":{"role":"assistant","content":"OK","stop_reason":"end_turn"}}),
            ],
            age_secs,
        );
    }

    fn antigravity_chat(f: &Fixture, id: &str, prompt: &str, age_secs: i64) {
        f.write(
            &format!(".gemini/antigravity/brain/{id}/.system_generated/logs/transcript.jsonl"),
            &[
                json!({"type":"USER_INPUT","content":prompt}),
                json!({"type":"PLANNER_RESPONSE","content":"Done"}),
            ],
            age_secs,
        );
    }

    fn archived_claude_desktop(id: &str, is_archived: bool) -> (String, ClaudeDesktopMeta) {
        (
            id.to_owned(),
            ClaudeDesktopMeta {
                desktop_session_id: format!("local_{id}"),
                title: Some(format!("Desktop {id}")),
                is_archived,
                last_activity_at: 1,
                profile_dir: None,
                profile_owner: None,
            },
        )
    }

    /// Real conversations buried under 45 newer headless workers per provider.
    fn swarm_fixture() -> (Fixture, SessionIndexes) {
        let f = Fixture::new();
        let exec = json!({"id":"w","source":"exec","originator":"codex_exec","thread_source":"user","cwd":"/work/shop"});
        let spawned = json!({"id":"s","source":{"subagent":{"thread_spawn":{"depth":1}}},"originator":"Codex Desktop","thread_source":"subagent","cwd":"/work/shop"});
        for i in 0..45 {
            codex_rollout(&f, &format!("exec-{i}"), exec.clone(), "Run the audit", 10_000 + i);
            claude_chat(&f, &format!("worker-{i}"), "sdk-cli", "/work/shop", "Reply with just OK", 10_000 + i);
        }
        codex_rollout(&f, "spawned", spawned, "Review as a subagent", 10_050);
        let desktop = |id: &str, cwd: Option<&str>| {
            let mut payload = json!({"id":id,"source":"vscode","originator":"Codex Desktop","thread_source":"user"});
            if let Some(cwd) = cwd {
                payload["cwd"] = json!(cwd);
            }
            payload
        };
        codex_rollout(&f, "cx-real", desktop("thr-real", Some("/work/shop")), "please fix the checkout flow", 20_000);
        codex_rollout(&f, "cx-nocwd", desktop("thr-nocwd", None), "tidy the api", 20_100);
        codex_rollout(&f, "cx-archived", desktop("thr-archived", Some("/work/old")), "an old idea", 20_200);
        codex_rollout(&f, "cx-unindexed", json!({"id":"thr-tui","source":"cli","originator":"codex-tui","cwd":"/work/cli"}), "terminal chat", 20_300);

        claude_chat(&f, "cl-real", "claude-desktop", "/work/shop/.claude/worktrees/sample-worktree", "Refactor billing", 21_000);
        claude_chat(&f, "cl-archived", "claude-desktop", "/work/shop", "Archived idea", 21_100);
        claude_chat(&f, "cl-cli", "cli", "/work/cli", "Terminal session", 21_200);
        claude_chat(&f, "cl-tmp", "cli", "/private/tmp", "Scratch run", 21_300);

        antigravity_chat(&f, "ag-sub", "You are a review worker", 10_000);
        antigravity_chat(&f, "ag-parent-only", "You are another worker", 10_001);
        antigravity_chat(&f, "ag-killed", "Internal conversation", 10_002);
        antigravity_chat(&f, "ag-orphan", "Spawned without a summary", 10_003);
        antigravity_chat(&f, "ag-real", "first prompt that is not the title", 22_000);
        antigravity_chat(&f, "ag-untitled", "Draw the architecture", 22_100);
        antigravity_chat(&f, "ag-unindexed", "Not known to the index", 22_200);

        let uri = format!("file:///Users/example/Documents/sample/{KOREAN_DIR_ESCAPED}");
        let mut antigravity = parse_antigravity_summaries(&antigravity_rows(&uri));
        apply_antigravity_parents(&mut antigravity, "ag-orphan\tag-real\n");
        let indexes = SessionIndexes {
            codex_desktop: Arc::new(parse_codex_threads(concat!(
                "thr-real\tFix checkout flow\tplease fix the checkout flow\t0\t/work/shop\n",
                "thr-nocwd\t\ttidy the api\t0\t/work/api/.claude/worktrees/tidy-fox\n",
                "thr-archived\tOld idea\tan old idea\t1\t/work/old\n",
            ))),
            claude_desktop: HashMap::from([
                archived_claude_desktop("cl-real", false),
                archived_claude_desktop("cl-archived", true),
            ]),
            antigravity: Arc::new(antigravity),
            ..Default::default()
        };
        (f, indexes)
    }

    fn ids(sessions: &[SessionSummary]) -> Vec<&str> {
        let mut ids: Vec<_> = sessions.iter().map(|s| s.id.as_str()).collect();
        ids.sort();
        ids
    }

    #[test]
    fn foreground_listing_digs_past_workers_and_hides_archived_and_subagents() {
        let (f, indexes) = swarm_fixture();
        let sessions = list_sessions_in(&f.root, 120, false, &indexes, f.now);
        assert_eq!(
            ids(&sessions),
            [
                "ag-real", "ag-unindexed", "ag-untitled", "cl-cli", "cl-real", "cx-nocwd", "cx-real",
                "cx-unindexed",
            ]
        );
        assert!(sessions.iter().all(|s| !s.is_background_worker));
        let get = |id: &str| sessions.iter().find(|s| s.id == id).unwrap();

        // Codex: official thread name, and the index fills in a cwd the transcript lacks.
        assert_eq!(get("cx-real").title, "Fix checkout flow");
        assert_eq!(get("cx-real").project.as_deref(), Some("shop"));
        assert_eq!(get("cx-nocwd").title, "tidy the api");
        assert_eq!(get("cx-nocwd").cwd.as_deref(), Some("/work/api/.claude/worktrees/tidy-fox"));
        assert_eq!(get("cx-nocwd").project.as_deref(), Some("api"));
        assert_eq!(get("cx-unindexed").title, "terminal chat");
        assert_eq!(get("cx-unindexed").project.as_deref(), Some("cli"));

        // Claude: a worktree session belongs to its repository.
        assert_eq!(get("cl-real").title, "Desktop cl-real");
        assert_eq!(get("cl-real").project.as_deref(), Some("shop"));

        // Antigravity: official title, workspace folder and project from its own index.
        let real = get("ag-real");
        assert_eq!(real.title, "Plan the migration");
        assert_eq!(real.cwd, Some(format!("/Users/example/Documents/sample/{KOREAN_DIR}")));
        // ... labelled exactly like the same folder reported in precomposed form elsewhere.
        assert_eq!(real.project.as_deref(), Some("샘플 폴더"));
        assert_eq!(get("ag-untitled").title, "Draw the architecture");
        assert_eq!(get("ag-untitled").project.as_deref(), Some("shop"));
        // Unknown to the index: still listed, with what the transcript alone provides.
        let unindexed = get("ag-unindexed");
        assert_eq!(unindexed.title, "Not known to the index");
        assert!(unindexed.project.is_none() && unindexed.cwd.is_none());

        // Even a small page reaches the buried conversations of every provider.
        let small = list_sessions_in(&f.root, 6, false, &indexes, f.now);
        assert_eq!(
            ids(&small),
            ["ag-real", "ag-untitled", "cl-cli", "cl-real", "cx-nocwd", "cx-real"]
        );

        // Polling again reuses every cached peek and summary.
        let opens = TRANSCRIPT_OPENS.get();
        let again = list_sessions_in(&f.root, 120, false, &indexes, f.now);
        assert_eq!(ids(&again), ids(&sessions));
        assert_eq!(TRANSCRIPT_OPENS.get(), opens);
    }

    #[test]
    fn session_detail_header_uses_the_provider_indexes() {
        let (f, indexes) = swarm_fixture();
        let detail = |provider, id: &str, relative: &str| {
            let path = f.root.join(relative);
            TranscriptFile {
                version: FileVersion::from_metadata(fs::metadata(&path).unwrap()).unwrap(),
                path,
            }
            .detail(provider, id, &indexes, true)
            .unwrap()
        };
        let antigravity = detail(
            ProviderKind::Antigravity,
            "ag-real",
            ".gemini/antigravity/brain/ag-real/.system_generated/logs/transcript.jsonl",
        );
        assert_eq!(antigravity.summary.title, "Plan the migration");
        assert_eq!(antigravity.summary.project.as_deref(), Some("샘플 폴더"));
        assert!(!antigravity.summary.is_background_worker);
        assert_eq!(antigravity.messages.len(), 2);
        let subagent = detail(
            ProviderKind::Antigravity,
            "ag-sub",
            ".gemini/antigravity/brain/ag-sub/.system_generated/logs/transcript.jsonl",
        );
        assert!(subagent.summary.is_background_worker);
        assert_eq!(subagent.summary.project.as_deref(), Some("shop"));
        let codex = detail(
            ProviderKind::Codex,
            "cx-nocwd",
            ".codex/sessions/2026/12/05/cx-nocwd.jsonl",
        );
        assert_eq!(codex.summary.project.as_deref(), Some("api"));
        assert_eq!(codex.summary.title, "tidy the api");
    }

    #[test]
    fn foreground_listing_never_opens_indexed_antigravity_subagents() {
        let (f, indexes) = swarm_fixture();
        fs::remove_dir_all(f.root.join(".codex")).unwrap();
        fs::remove_dir_all(f.root.join(".claude")).unwrap();
        let before = TRANSCRIPT_OPENS.get();
        let sessions = list_sessions_in(&f.root, 120, false, &indexes, f.now);
        assert_eq!(ids(&sessions), ["ag-real", "ag-unindexed", "ag-untitled"]);
        // Summary + turn tail for each of the three listed conversations, nothing for the
        // four subagents.
        assert_eq!(TRANSCRIPT_OPENS.get() - before, 6);
    }

    #[test]
    fn background_listing_still_reports_workers_flagged_for_the_watcher() {
        let (f, indexes) = swarm_fixture();
        let sessions = list_sessions_in(&f.root, 200, true, &indexes, f.now);
        let get = |id: &str| sessions.iter().find(|s| s.id == id).unwrap();
        let count = |provider, background| {
            sessions
                .iter()
                .filter(|s| s.provider == provider && s.is_background_worker == background)
                .count()
        };
        // `codex exec` and `claude -p` workers are listed but flagged; the Codex subagent
        // rollout stays excluded as before.
        assert_eq!(count(ProviderKind::Codex, true), 45);
        assert_eq!(count(ProviderKind::Codex, false), 4);
        assert!(sessions.iter().all(|s| s.id != "spawned"));
        // 45 one-shot pings plus the /private/tmp run.
        assert_eq!(count(ProviderKind::Claude, true), 46);
        assert_eq!(count(ProviderKind::Claude, false), 3);
        assert!(get("worker-0").is_background_worker && get("worker-0").message_count <= 2);
        assert!(get("cl-tmp").is_background_worker);
        // Antigravity subagents and killed conversations are now flagged too.
        for id in ["ag-sub", "ag-parent-only", "ag-killed", "ag-orphan"] {
            assert!(get(id).is_background_worker, "{id}");
        }
        for id in ["ag-real", "ag-untitled", "ag-unindexed"] {
            assert!(!get(id).is_background_worker, "{id}");
        }
        assert_eq!(get("ag-orphan").project.as_deref(), Some("샘플 폴더"));
        // Archived chats are only hidden from the foreground listing.
        assert!(!get("cx-archived").is_background_worker);
        assert_eq!(get("cx-archived").title, "Old idea");
        assert_eq!(get("cl-archived").title, "Desktop cl-archived");
    }

    #[test]
    fn foreground_listing_balances_providers_and_reassigns_unused_slots() {
        let f = Fixture::new();
        let desktop = json!({"source":"vscode","originator":"Codex Desktop","cwd":"/work/shop"});
        // Codex is the most recently used provider, Antigravity the least and the smallest.
        for i in 0..30 {
            codex_rollout(&f, &format!("cx-{i:02}"), desktop.clone(), "Codex chat", 10_000 + i);
            claude_chat(&f, &format!("cl-{i:02}"), "cli", "/work/shop", "Claude chat", 20_000 + i);
        }
        for i in 0..4 {
            antigravity_chat(&f, &format!("ag-{i:02}"), "Antigravity chat", 30_000 + i);
        }
        let indexes = SessionIndexes::default();
        let list = |limit| list_sessions_in(&f.root, limit, false, &indexes, f.now);
        let count = |sessions: &[SessionSummary], provider| {
            sessions.iter().filter(|s| s.provider == provider).count()
        };
        let is_sorted = |sessions: &[SessionSummary]| {
            sessions.windows(2).all(|w| w[0].updated_at >= w[1].updated_at)
        };

        // Recency alone would hand all nine slots to Codex.
        let nine = list(9);
        assert_eq!(nine.len(), 9);
        assert!(nine.iter().all(|s| s.status != "active"));
        for provider in [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity] {
            assert_eq!(count(&nine, provider), 3, "{provider:?}");
        }
        assert!(is_sorted(&nine));
        // Each provider contributes its own most recent conversations.
        assert_eq!(
            ids(&nine),
            ["ag-00", "ag-01", "ag-02", "cl-00", "cl-01", "cl-02", "cx-00", "cx-01", "cx-02"]
        );

        // Antigravity cannot fill its ten slots; the six spare ones go to the most recent rest.
        let thirty = list(30);
        assert_eq!(thirty.len(), 30);
        assert_eq!(count(&thirty, ProviderKind::Antigravity), 4);
        assert_eq!(count(&thirty, ProviderKind::Claude), 10);
        assert_eq!(count(&thirty, ProviderKind::Codex), 16);
        assert!(is_sorted(&thirty));

        // A remainder slot and tiny limits go to the most recent conversation overall.
        let ten = list(10);
        assert_eq!(
            (
                count(&ten, ProviderKind::Codex),
                count(&ten, ProviderKind::Claude),
                count(&ten, ProviderKind::Antigravity),
            ),
            (4, 3, 3)
        );
        assert_eq!(ids(&list(1)), ["cx-00"]);
        assert_eq!(ids(&list(2)), ["cx-00", "cx-01"]);
        assert!(list(0).is_empty());

        // Never more than exists, never duplicated.
        let all = list(200);
        assert_eq!(all.len(), 64);
        assert_eq!(ids(&all).windows(2).filter(|w| w[0] == w[1]).count(), 0);
        assert!(is_sorted(&all));
    }

    #[test]
    fn live_sessions_lead_their_provider_share_and_the_merged_list() {
        let f = Fixture::new();
        let desktop = json!({"source":"vscode","originator":"Codex Desktop","cwd":"/work/shop"});
        for i in 0..6 {
            codex_rollout(&f, &format!("cx-{i}"), desktop.clone(), "Codex chat", 10_000 + i);
        }
        // The oldest Claude transcript is the only one still running.
        for i in 0..6 {
            claude_chat(&f, &format!("cl-{i}"), "cli", "/work/shop", "Claude chat", 20_000 + i);
        }
        let mut indexes = SessionIndexes::default();
        indexes.claude_runtime.insert("cl-5".into(), "busy".into());
        let sessions = list_sessions_in(&f.root, 6, false, &indexes, f.now);
        assert_eq!(sessions.len(), 6);
        assert_eq!(sessions[0].id, "cl-5");
        assert_eq!(sessions[0].status, "active");
        assert_eq!(
            ids(&sessions),
            ["cl-0", "cl-5", "cx-0", "cx-1", "cx-2", "cx-3"]
        );
    }

    #[test]
    fn renamed_projects_from_antigravity_and_codex_override_raw_folder_names() {
        let dir = Fixture::new().root.clone();
        let projects_dir = dir.join("ag-projects");
        fs::create_dir_all(&projects_dir).unwrap();
        fs::write(
            projects_dir.join("proj-nocap.json"),
            format!(
                r#"{{"id":"proj-nocap","name":"nocap","projectResources":{{"resources":[{{"gitFolder":{{"folderUri":"file:///Users/example/Documents/sample/{KOREAN_DIR_ESCAPED}"}}}}]}}}}"#
            ),
        )
        .unwrap();
        fs::write(
            projects_dir.join("proj-p2.json"),
            r#"{"id":"proj-p2","name":"SampleHost2","projectResources":{"resources":[{"folderUri":"file:///Users/example/Documents/sample/SampleHost"}]}}"#,
        )
        .unwrap();

        let ag_db = dir.join("ag.db");
        let ag_sql = format!(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                workspace_uris TEXT NOT NULL DEFAULT '[]',
                project_id TEXT NOT NULL DEFAULT '',
                parent_conversation_id TEXT NOT NULL DEFAULT '',
                nesting_depth INTEGER NOT NULL DEFAULT 0,
                killed INTEGER NOT NULL DEFAULT 0
             );
             INSERT INTO conversation_summaries VALUES
               ('c-nocap', 'Sidebar polish', '[\"file:///Users/example/Documents/sample/{KOREAN_DIR_ESCAPED}\"]', 'proj-nocap', '', 0, 0),
               ('c-p2', 'Cluster check', '[\"file:///Users/example/Documents/sample/SampleHost\"]', '', '', 0, 0);"
        );
        let st = std::process::Command::new("/usr/bin/sqlite3")
            .arg(&ag_db)
            .arg(&ag_sql)
            .status()
            .unwrap();
        assert!(st.success());

        let ag_idx = read_antigravity_index_with_projects(&ag_db, Some(&projects_dir)).unwrap();
        assert_eq!(ag_idx["c-nocap"].project_name.as_deref(), Some("nocap"));
        assert_eq!(ag_idx["c-p2"].project_name.as_deref(), Some("SampleHost2"));

        let cx_db = dir.join("cx.db");
        let cx_sql = "CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT NOT NULL);
             CREATE TABLE project_roots (project_id TEXT NOT NULL, position INTEGER NOT NULL, path TEXT NOT NULL);
             CREATE TABLE threads (id TEXT PRIMARY KEY, name TEXT, title TEXT NOT NULL DEFAULT '', archived INTEGER NOT NULL DEFAULT 0, cwd TEXT NOT NULL DEFAULT '', project_id TEXT);
             INSERT INTO projects VALUES ('p1', 'Sample GPU'), ('p2', '샘플 사원, 1호기 노트북');
             INSERT INTO project_roots VALUES ('p1', 0, '/Users/example/Documents/sample/SampleGPU'), ('p2', 0, '/Users/example/Documents/sample/샘플 사원 노트북');
             INSERT INTO threads VALUES ('t1', 'GPU build', '', 0, '/Users/example/Documents/sample/SampleGPU', 'p1'),
                                        ('t2', 'Laptop setup', '', 0, '/Users/example/Documents/sample/샘플 사원 노트북', NULL);";
        let st = std::process::Command::new("/usr/bin/sqlite3")
            .arg(&cx_db)
            .arg(cx_sql)
            .status()
            .unwrap();
        assert!(st.success());

        let cx_idx = read_codex_desktop_index(&cx_db).unwrap();
        assert_eq!(cx_idx["t1"].project_name.as_deref(), Some("Sample GPU"));
        assert_eq!(
            cx_idx["t2"].project_name.as_deref(),
            Some("샘플 사원, 1호기 노트북")
        );
    }

    // ---- Antigravity CLI store, Codex resume/model, worktree recovery, continuation helpers ----

    fn antigravity_cli_chat(f: &Fixture, id: &str, prompt: &str, age_secs: i64) {
        f.write(
            &format!(".gemini/antigravity-cli/brain/{id}/.system_generated/logs/transcript.jsonl"),
            &[
                json!({"type":"USER_INPUT","content":prompt,"source":"USER_EXPLICIT","step_index":0}),
                json!({"type":"PLANNER_RESPONSE","content":"Done in the CLI","model":"gemini-cli-model","step_index":1}),
            ],
            age_secs,
        );
        f.write(&format!(".gemini/antigravity-cli/conversations/{id}.db"), &[], age_secs);
    }

    fn summaries_db(f: &Fixture, store: &str, values: &str) {
        let db = f.root.join(".gemini").join(store).join("conversation_summaries.db");
        fs::create_dir_all(db.parent().unwrap()).unwrap();
        let sql = format!(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                workspace_uris TEXT NOT NULL DEFAULT '[]',
                project_id TEXT NOT NULL DEFAULT '',
                parent_conversation_id TEXT NOT NULL DEFAULT '',
                nesting_depth INTEGER NOT NULL DEFAULT 0,
                killed INTEGER NOT NULL DEFAULT 0
             );
             INSERT INTO conversation_summaries VALUES {values};"
        );
        let status = std::process::Command::new("/usr/bin/sqlite3")
            .arg(&db)
            .arg(&sql)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn antigravity_cli_and_desktop_chats_are_both_listed_and_only_cli_ones_resume() {
        let f = Fixture::new();
        antigravity_chat(&f, "ag-desktop", "Desktop prompt", 300);
        antigravity_cli_chat(&f, "ag-cli", "CLI prompt", 200);
        // In both stores, with the Desktop copy written last: still one row, from the CLI.
        antigravity_cli_chat(&f, "ag-both", "CLI copy", 500);
        antigravity_chat(&f, "ag-both", "Desktop copy", 100);
        // Desktop's own conversation file does not make a chat resumable through `agy`.
        f.write(".gemini/antigravity/conversations/ag-desktop.db", &[], 300);
        // A CLI brain folder that has no transcript yet hides nothing.
        fs::create_dir_all(f.root.join(".gemini/antigravity-cli/brain/ag-desktop")).unwrap();

        for include_background in [false, true] {
            let sessions = list_sessions_in(
                &f.root,
                40,
                include_background,
                &SessionIndexes::default(),
                f.now,
            );
            assert_eq!(ids(&sessions), ["ag-both", "ag-cli", "ag-desktop"]);
            let get = |id: &str| sessions.iter().find(|s| s.id == id).unwrap();
            assert!(get("ag-cli").cli_resumable);
            assert_eq!(get("ag-cli").resume_id.as_deref(), Some("ag-cli"));
            assert_eq!(get("ag-cli").model.as_deref(), Some("gemini-cli-model"));
            assert!(!get("ag-desktop").cli_resumable);
            assert!(get("ag-both").cli_resumable);
            assert_eq!(get("ag-both").title, "CLI copy");
            assert_eq!(get("ag-both").updated_at, f.time(500));
        }

        // Detail looks in the CLI store first, then Desktop, and never outside a brain folder.
        let detail = |id: &str| {
            find_antigravity_transcript(&f.root, id)?.detail(
                ProviderKind::Antigravity,
                id,
                &SessionIndexes::default(),
                true,
            )
        };
        let cli = detail("ag-cli").unwrap();
        assert!(cli.summary.cli_resumable);
        let texts: Vec<_> = cli.messages.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, ["CLI prompt", "Done in the CLI"]);
        assert_eq!(detail("ag-both").unwrap().messages[0].text, "CLI copy");
        let desktop = detail("ag-desktop").unwrap();
        assert!(!desktop.summary.cli_resumable);
        assert_eq!(desktop.messages[0].text, "Desktop prompt");
        assert!(detail("ag-missing").is_none());
        // A brain entry that links out of its store is not followed.
        f.write("outside/.system_generated/logs/transcript.jsonl", &[json!({"type":"USER_INPUT","content":"elsewhere"})], 10);
        for store in ANTIGRAVITY_STORES {
            let link = f.root.join(".gemini").join(store).join("brain/ag-link");
            std::os::unix::fs::symlink(f.root.join("outside"), link).unwrap();
        }
        assert!(find_antigravity_transcript(&f.root, "ag-link").is_none());

        // A conversation `agy` picks up later becomes resumable without its transcript changing.
        f.write(".gemini/antigravity-cli/conversations/ag-desktop.db", &[], 300);
        let sessions = list_sessions_in(&f.root, 40, false, &SessionIndexes::default(), f.now);
        assert!(sessions.iter().find(|s| s.id == "ag-desktop").unwrap().cli_resumable);
    }

    #[test]
    fn antigravity_index_merges_the_cli_summaries_over_desktop() {
        let f = Fixture::new();
        // No database at all: an empty index, not a failure.
        assert_eq!(read_antigravity_indexes(&f.root), Some(HashMap::new()));

        summaries_db(
            &f,
            "antigravity",
            "('ag-desktop', 'Desktop title', '[\"file:///work/desk\"]', '', '', 0, 0),
             ('ag-both', 'Stale desktop title', '[\"file:///work/both\"]', '', '', 0, 0),
             ('ag-fill', 'Only desktop knows', '[\"file:///work/fill\"]', '', '', 0, 1)",
        );
        // Desktop alone still loads when the CLI has never been used.
        let desktop_only = read_antigravity_indexes(&f.root).unwrap();
        assert_eq!(desktop_only.len(), 3);

        summaries_db(
            &f,
            "antigravity-cli",
            "('ag-cli', 'CLI title', '[\"file:///work/cli\"]', '', '', 0, 0),
             ('ag-both', 'CLI title wins', '[\"file:///work/both-cli\"]', '', '', 0, 0),
             ('ag-fill', '', '[]', '', '', 0, 0)",
        );
        let index = read_antigravity_indexes(&f.root).unwrap();
        assert_eq!(index.len(), 4);
        assert_eq!(index["ag-desktop"].title.as_deref(), Some("Desktop title"));
        assert_eq!(index["ag-cli"].title.as_deref(), Some("CLI title"));
        assert_eq!(index["ag-cli"].cwd.as_deref(), Some("/work/cli"));
        assert_eq!(index["ag-both"].title.as_deref(), Some("CLI title wins"));
        assert_eq!(index["ag-both"].cwd.as_deref(), Some("/work/both-cli"));
        // What the CLI row leaves empty comes from Desktop, including the killed flag.
        assert_eq!(index["ag-fill"].title.as_deref(), Some("Only desktop knows"));
        assert_eq!(index["ag-fill"].cwd.as_deref(), Some("/work/fill"));
        assert!(index["ag-fill"].is_background);

        // The merged index titles a CLI chat exactly like a Desktop one.
        antigravity_cli_chat(&f, "ag-cli", "first prompt, not the title", 100);
        let indexes = SessionIndexes {
            antigravity: Arc::new(index),
            ..Default::default()
        };
        let sessions = list_sessions_in(&f.root, 40, false, &indexes, f.now);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title, "CLI title");
        assert_eq!(sessions[0].project.as_deref(), Some("cli"));

        // A CLI database that cannot be read costs only the CLI rows.
        fs::write(
            f.root.join(".gemini/antigravity-cli/conversation_summaries.db"),
            "not a database",
        )
        .unwrap();
        let degraded = read_antigravity_indexes(&f.root).unwrap();
        assert_eq!(degraded.len(), 3);
        assert_eq!(degraded["ag-both"].title.as_deref(), Some("Stale desktop title"));
    }

    #[test]
    fn codex_rollout_reports_its_latest_model_and_resumes_by_file_name() {
        const UUID: &str = "019b2f6e-1111-7222-8333-444455556666";
        let f = Fixture::new();
        let turn = |model: &str| json!({"type":"turn_context","payload":{"cwd":"/work/shop","model":model,"effort":"high"}});
        let user = |text: &str| json!({"type":"event_msg","payload":{"type":"user_message","message":text}});
        let reply = |text: &str| json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}});
        let rows = [
            turn("gpt-5.1-codex"),
            user("first question"),
            reply("first answer"),
            turn("gpt-5.2-codex"),
            user("second question"),
            reply("second answer"),
            // An empty model never wipes out a known one.
            json!({"type":"turn_context","payload":{"model":" "}}),
        ];

        // No `session_meta` line at all: the thread UUID comes from the rollout file name.
        let orphan = f.write(
            &format!(".codex/sessions/2026/12/05/rollout-2026-12-05T10-00-00-{UUID}.jsonl"),
            &rows,
            100,
        );
        let mtime = fs::metadata(&orphan).unwrap().modified().unwrap();
        let parsed = parse_codex_file(&orphan, mtime, true).unwrap().unwrap();
        assert_eq!(parsed.facts.base.resume_id.as_deref(), Some(UUID));
        assert_eq!(parsed.facts.base.model.as_deref(), Some("gpt-5.2-codex"));
        let models: Vec<_> = parsed.messages.iter().map(|m| m.model.as_deref()).collect();
        assert_eq!(
            models,
            [None, Some("gpt-5.1-codex"), None, Some("gpt-5.2-codex")]
        );

        // A parsed `session_meta` id still wins over the file name.
        let mut with_meta = vec![json!({"type":"session_meta","payload":{"id":"thr-meta","cwd":"/work/shop"}})];
        with_meta.extend(rows.iter().cloned());
        let named = f.write(
            ".codex/sessions/2026/12/05/rollout-2026-12-05T11-00-00-019b2f6e-aaaa-7bbb-8ccc-ddddeeeeffff.jsonl",
            &with_meta,
            50,
        );
        let parsed = parse_codex_file(&named, mtime, false).unwrap().unwrap();
        assert_eq!(parsed.facts.base.resume_id.as_deref(), Some("thr-meta"));
        assert_eq!(parsed.facts.base.model.as_deref(), Some("gpt-5.2-codex"));

        // A rollout without any `turn_context` keeps reporting no model.
        codex_rollout(&f, "cx-plain", json!({"id":"thr-plain"}), "hello", 10);
        let listed = list_sessions_in(&f.root, 40, false, &SessionIndexes::default(), f.now);
        let get = |id: &str| listed.iter().find(|s| s.resume_id.as_deref() == Some(id)).unwrap();
        assert_eq!(get(UUID).model.as_deref(), Some("gpt-5.2-codex"));
        assert_eq!(get("thr-plain").model, None);

        assert_eq!(
            extract_codex_thread_uuid(&format!("rollout-2026-12-05T10-00-00-{UUID}")).as_deref(),
            Some(UUID)
        );
        assert_eq!(extract_codex_thread_uuid(UUID).as_deref(), Some(UUID));
        // A timestamp alone is not a thread id, and odd file names are rejected, not sliced.
        assert_eq!(extract_codex_thread_uuid("rollout-2026-12-05T10-00-00"), None);
        assert_eq!(extract_codex_thread_uuid(&format!("{}x", "한".repeat(13))), None);
    }

    #[test]
    fn deleted_claude_worktree_cwd_falls_back_to_its_repository() {
        let f = Fixture::new();
        let repo = f.root.join("shop");
        fs::create_dir_all(repo.join(".claude/worktrees/alive/src")).unwrap();
        let repo = repo.to_str().unwrap();
        let gone = format!("{repo}/.claude/worktrees/gone");
        let alive = format!("{repo}/.claude/worktrees/alive");
        let no_repo = format!("{}/vanished/.claude/worktrees/gone", f.root.display());

        assert_eq!(deleted_worktree_repo(&gone).as_deref(), Some(repo));
        assert_eq!(deleted_worktree_repo(&format!("{gone}/src/lib/")).as_deref(), Some(repo));
        // Still there, even when only a sub-folder of it went away: left alone.
        assert_eq!(deleted_worktree_repo(&alive), None);
        assert_eq!(deleted_worktree_repo(&format!("{alive}/removed")), None);
        // Nothing to fall back to, or not a worktree path at all.
        assert_eq!(deleted_worktree_repo(&no_repo), None);
        assert_eq!(deleted_worktree_repo(repo), None);
        assert_eq!(deleted_worktree_repo(&format!("{repo}/.claude/worktrees/")), None);

        claude_chat(&f, "cl-gone", "cli", &gone, "Finished branch", 100);
        claude_chat(&f, "cl-alive", "cli", &alive, "Ongoing branch", 200);
        claude_chat(&f, "cl-norepo", "cli", &no_repo, "Lost repository", 300);
        let list = || list_sessions_in(&f.root, 40, false, &SessionIndexes::default(), f.now);
        let sessions = list();
        let get = |id: &str| sessions.iter().find(|s| s.id == id).unwrap();
        assert_eq!(get("cl-gone").cwd.as_deref(), Some(repo));
        assert_eq!(get("cl-gone").project.as_deref(), Some("shop"));
        assert_eq!(get("cl-alive").cwd.as_deref(), Some(alive.as_str()));
        assert_eq!(get("cl-norepo").cwd.as_deref(), Some(no_repo.as_str()));

        // Removing a worktree later is noticed although the transcript (and its cache) is unchanged.
        fs::remove_dir_all(&alive).unwrap();
        let sessions = list();
        let moved = sessions.iter().find(|s| s.id == "cl-alive").unwrap();
        assert_eq!(moved.cwd.as_deref(), Some(repo));
    }

    #[test]
    fn nocap_worktree_sessions_retain_the_renamed_project_after_deletion() {
        let f = Fixture::new();
        let repo = f.root.join(KOREAN_DIR);
        let checkout = repo.join(".nocap-worktrees/topic");
        let nested = checkout.join("src");
        fs::create_dir_all(&nested).unwrap();
        let mut indexes = SessionIndexes::default();
        let owner_key = compose_hangul(repo.to_str().unwrap());
        indexes.codex_project_roots = Arc::new(parse_codex_project_roots(&format!("{owner_key}\tRenamed project")));
        for (id, cwd) in [("checkout", &checkout), ("nested", &nested)] {
            codex_rollout(&f, id, json!({"id":id,"cwd":cwd}), "Work on topic", 100);
            assert_eq!(deleted_worktree_repo(cwd.to_str().unwrap()), None);
            assert_eq!(workspace_folder(cwd.to_str().unwrap()).as_deref(), Some(owner_key.as_str()));
        }
        let list = || list_sessions_in(&f.root, 10, false, &indexes, f.now);
        let sessions = list();
        assert_eq!(sessions.len(), 2);
        for s in &sessions {
            assert_eq!(s.project.as_deref(), Some("Renamed project"));
            assert!(Path::new(s.cwd.as_deref().unwrap()).starts_with(&checkout));
        }
        fs::remove_dir(&nested).unwrap();
        assert_eq!(deleted_worktree_repo(nested.to_str().unwrap()), None);
        fs::remove_dir(&checkout).unwrap();
        let recovered = list();
        assert_eq!(recovered.len(), 2);
        for s in recovered {
            assert_eq!(s.cwd.as_deref(), repo.to_str());
            assert_eq!(s.project.as_deref(), Some("Renamed project"));
        }
    }

    fn summary_at(
        provider: ProviderKind,
        id: &str,
        cwd: Option<&str>,
        updated_at: DateTime<Utc>,
    ) -> SessionSummary {
        SessionSummary {
            id: id.to_owned(),
            resume_id: Some(id.to_owned()),
            provider,
            provider_name: provider.display_name().to_owned(),
            title: format!("Title of {id}"),
            project: None,
            cwd: cwd.map(str::to_owned),
            last_user_message: None,
            last_assistant_message: None,
            updated_at,
            status: "idle".into(),
            message_count: 2,
            model: None,
            native_app: String::new(),
            profile_label: None,
            is_background_worker: false,
            turn_completed: true,
            cli_resumable: true,
        }
    }

    #[test]
    fn continuation_preamble_is_bounded_and_keeps_the_latest_turns_in_order() {
        let f = Fixture::new();
        let message = |i: usize, text: String| SessionMessage {
            role: if i.is_multiple_of(2) { "user" } else { "assistant" }.into(),
            text,
            timestamp: None,
            model: None,
        };
        let mut summary = summary_at(ProviderKind::Antigravity, "ag-1", Some("/work/shop"), f.now);
        summary.title = "결제 흐름 수정".into();

        // A short chat is quoted whole, oldest turn first.
        let short = SessionDetail {
            summary: summary.clone(),
            messages: vec![
                message(0, "fix the checkout".into()),
                message(1, "Patched cart.rs".into()),
                SessionMessage { role: "system".into(), ..message(0, "internal note".into()) },
                message(2, "now add a test".into()),
            ],
            active_run: false,
            last_run_error: None,
        };
        let preamble = continuation_preamble(&short);
        assert!(preamble.starts_with("[Context from an earlier Antigravity conversation"));
        assert!(preamble.contains("Title: 결제 흐름 수정\n"));
        assert!(preamble.contains("Workspace: /work/shop\n"));
        assert!(!preamble.contains("internal note"));
        let at = |needle: &str| preamble.find(needle).unwrap_or_else(|| panic!("{needle}"));
        assert!(at("User: fix the checkout") < at("Assistant: Patched cart.rs"));
        assert!(at("Assistant: Patched cart.rs") < at("User: now add a test"));
        // Ends ready for the caller to append the user's new prompt.
        assert!(preamble.ends_with("]\n\n"));

        // 40 long Korean messages: bounded, newest kept, each one clipped around its middle.
        let long = SessionDetail {
            summary: summary.clone(),
            messages: (0..40)
                .map(|i| message(i, format!("<{i:02}-start> {} <{i:02}-end>", "가나다라 ".repeat(800))))
                .collect(),
            active_run: false,
            last_run_error: None,
        };
        let preamble = continuation_preamble(&long);
        assert!(preamble.len() <= CONTINUATION_MAX_BYTES, "{}", preamble.len());
        assert!(preamble.len() > CONTINUATION_MAX_BYTES / 2, "{}", preamble.len());
        assert!(preamble.contains("<39-start>") && preamble.contains("<39-end>"));
        assert!(!preamble.contains("<27-start>"), "at most 12 turns");
        let quoted: Vec<usize> = (0..40)
            .filter(|i| preamble.contains(&format!("<{i:02}-start>")))
            .collect();
        assert!(quoted.len() >= 4 && quoted.len() <= CONTINUATION_MAX_TURNS, "{quoted:?}");
        assert_eq!(quoted, (40 - quoted.len()..40).collect::<Vec<_>>());
        let at = |needle: &str| preamble.find(needle).unwrap();
        assert!(at("<38-start>") < at("<39-start>"));

        // An absurd title or workspace cannot break the bound either, and no turn means no heading.
        let mut huge = summary.clone();
        huge.title = "제목".repeat(5_000);
        huge.cwd = Some(format!("/{}", "폴더/".repeat(5_000)));
        let preamble = continuation_preamble(&SessionDetail {
            summary: huge,
            messages: Vec::new(),
            active_run: false,
            last_run_error: None,
        });
        assert!(preamble.len() <= CONTINUATION_MAX_BYTES);
        assert!(!preamble.contains("Recent turns"));

        assert_eq!(clip_middle("  short  ", 100), "short");
        let clipped = clip_middle(&"한글".repeat(100), 100);
        assert!(clipped.len() <= 100 && clipped.contains(" … "), "{clipped}");

        // Rejected before any transcript is looked up.
        assert_eq!(
            build_continuation_preamble("gemini", "ag-1").unwrap_err(),
            "invalid_provider"
        );
        for id in ["", "../ag-1", "a/b", "-rf"] {
            assert_eq!(
                build_continuation_preamble("antigravity", id).unwrap_err(),
                "invalid_session_id",
                "{id}"
            );
        }
    }

    #[test]
    fn recent_workspaces_are_distinct_existing_folders_balanced_across_providers() {
        use chat_protocol::Provider;
        let f = Fixture::new();
        // Decomposed (NFD) Hangul, as macOS file APIs hand it out.
        const NFD: &str = "\u{1110}\u{1169}\u{110F}\u{1173}\u{11AB}";
        let dir = |name: &str| {
            let path = f.root.join(name);
            fs::create_dir_all(&path).unwrap();
            path.to_str().unwrap().to_owned()
        };
        let shop = dir("shop");
        let api = dir("api");
        let korean = dir(NFD);
        let codex: Vec<String> = (0..5).map(|i| dir(&format!("codex-{i}"))).collect();
        let missing = format!("{}/missing", f.root.display());
        let worktree = format!("{shop}/.claude/worktrees/busy-fox/src");

        let mut sessions = Vec::new();
        // Codex is the busiest and most recent provider.
        for (i, path) in codex.iter().enumerate() {
            sessions.push(summary_at(ProviderKind::Codex, &format!("cx-{i}"), Some(path), f.time(i as i64)));
        }
        sessions.push(summary_at(ProviderKind::Codex, "cx-shop", Some(&format!("{shop}/")), f.time(50)));
        sessions.push(summary_at(ProviderKind::Claude, "cl-worktree", Some(&worktree), f.time(100)));
        sessions.push(summary_at(ProviderKind::Claude, "cl-api", Some(&api), f.time(110)));
        sessions.push(summary_at(ProviderKind::Antigravity, "ag-korean", Some(&korean), f.time(200)));
        sessions.push(summary_at(ProviderKind::Antigravity, "ag-missing", Some(&missing), f.time(1)));
        sessions.push(summary_at(ProviderKind::Antigravity, "ag-nocwd", None, f.time(2)));
        sessions.push(summary_at(
            ProviderKind::Claude,
            "cl-scratch",
            Some(&format!("{}/scratch-workspaces/s1", f.root.display())),
            f.time(3),
        ));
        let mut worker = summary_at(ProviderKind::Claude, "cl-worker", Some(&dir("worker-only")), f.time(0));
        worker.is_background_worker = true;
        sessions.push(worker);
        let mut renamed = summary_at(ProviderKind::Antigravity, "ag-renamed", Some(&dir("raw-folder")), f.time(300));
        renamed.project = Some(format!(" {NFD} project "));
        sessions.push(renamed);
        // Listing order must not matter: recency does.
        sessions.reverse();

        let all = collect_recent_workspaces(&sessions, 50);
        let paths: Vec<&str> = all.iter().map(|w| w.path.as_str()).collect();
        let korean_nfc = format!("{}/토큰", f.root.display());
        let mut expected: Vec<&str> = codex.iter().map(String::as_str).collect();
        expected.extend([shop.as_str(), api.as_str(), korean_nfc.as_str()]);
        expected.push(all.last().unwrap().path.as_str());
        assert_eq!(paths, expected);
        assert!(all.last().unwrap().path.ends_with("/raw-folder"));
        let get = |path: &str| all.iter().find(|w| w.path == path).unwrap();
        // The live worktree and `shop/` are one folder, listed under whoever used it last.
        assert_eq!(get(&shop).provider, Provider::Codex);
        assert_eq!(get(&shop).project, "shop");
        assert_eq!(get(&api).provider, Provider::Claude);
        // Path and label are NFC, and a renamed project keeps its official name.
        assert_eq!(get(&korean_nfc).project, "토큰");
        assert_eq!(get(&korean_nfc).provider, Provider::Antigravity);
        assert_eq!(all.last().unwrap().project, "토큰 project");

        // Recency alone would hand every slot to Codex.
        let three = collect_recent_workspaces(&sessions, 3);
        let providers = |list: &[chat_protocol::RecentWorkspace]| {
            list.iter().map(|w| w.provider).collect::<Vec<_>>()
        };
        assert_eq!(
            providers(&three),
            [Provider::Codex, Provider::Claude, Provider::Antigravity]
        );
        assert_eq!(three[0].path, codex[0]);
        assert_eq!(three[1].path, api);
        assert_eq!(three[2].path, korean_nfc);
        // Spare slots go to the most recent leftovers, and the result stays in recency order.
        // (two each for Codex, Claude and Antigravity; Claude has one, so Codex gets two more).
        let seven = collect_recent_workspaces(&sessions, 7);
        let seven_paths: Vec<&str> = seven.iter().map(|w| w.path.as_str()).collect();
        assert_eq!(
            seven_paths,
            [
                codex[0].as_str(),
                codex[1].as_str(),
                codex[2].as_str(),
                codex[3].as_str(),
                api.as_str(),
                korean_nfc.as_str(),
                all.last().unwrap().path.as_str(),
            ]
        );
        assert_eq!(
            providers(&seven)[4..],
            [Provider::Claude, Provider::Antigravity, Provider::Antigravity]
        );

        // Tiny limits are plain recency; zero and empty input are empty.
        assert_eq!(collect_recent_workspaces(&sessions, 1)[0].path, codex[0]);
        assert!(collect_recent_workspaces(&sessions, 0).is_empty());
        assert!(collect_recent_workspaces(&[], 10).is_empty());
    }

    #[test]
    fn foreground_listing_survives_fifty_newer_workers_per_provider() {
        let f = Fixture::new();
        let exec = json!({"id":"w","source":"exec","originator":"codex_exec","thread_source":"user","cwd":"/work/shop"});
        let desktop = json!({"source":"vscode","originator":"Codex Desktop","thread_source":"user","cwd":"/work/shop"});
        let mut antigravity = HashMap::new();
        for i in 0..50 {
            codex_rollout(&f, &format!("exec-{i}"), exec.clone(), "Run the audit", 100 + i);
            claude_chat(&f, &format!("worker-{i}"), "sdk-cli", "/work/shop", "Reply with just OK", 100 + i);
            // Subagents live in both stores, like the chats they belong to.
            let id = format!("ag-sub-{i}");
            if i % 2 == 0 {
                antigravity_chat(&f, &id, "You are a review worker", 100 + i);
            } else {
                antigravity_cli_chat(&f, &id, "You are a review worker", 100 + i);
            }
            antigravity.insert(id, AntigravityMeta { is_background: true, ..Default::default() });
        }
        for i in 0..2 {
            codex_rollout(&f, &format!("cx-chat-{i}"), desktop.clone(), "Codex chat", 50_000 + i);
            claude_chat(&f, &format!("cl-chat-{i}"), "cli", "/work/shop", "Claude chat", 60_000 + i);
        }
        antigravity_chat(&f, "ag-chat-0", "Antigravity Desktop chat", 70_000);
        antigravity_cli_chat(&f, "ag-chat-1", "Antigravity CLI chat", 70_001);
        let indexes = SessionIndexes {
            antigravity: Arc::new(antigravity),
            ..Default::default()
        };

        // What the phone's recent list asks for.
        let sessions = list_sessions_in(&f.root, 40, false, &indexes, f.now);
        assert_eq!(
            ids(&sessions),
            ["ag-chat-0", "ag-chat-1", "cl-chat-0", "cl-chat-1", "cx-chat-0", "cx-chat-1"]
        );
        assert!(sessions.iter().all(|s| !s.is_background_worker));
        for provider in [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity] {
            assert_eq!(sessions.iter().filter(|s| s.provider == provider).count(), 2, "{provider:?}");
        }
        let get = |id: &str| sessions.iter().find(|s| s.id == id).unwrap();
        assert!(get("ag-chat-1").cli_resumable && !get("ag-chat-0").cli_resumable);
        // Even a page far smaller than the swarm reaches every provider.
        let small = list_sessions_in(&f.root, 3, false, &indexes, f.now);
        let mut providers: Vec<_> = small.iter().map(|s| s.provider.as_str()).collect();
        providers.sort();
        assert_eq!(providers, ["antigravity", "claude", "codex"]);

        // The worker-inclusive listing of the same size is all workers for Codex and Claude,
        // which is why a recent-chats view must not be built from it.
        let crowded = list_sessions_in(&f.root, 40, true, &indexes, f.now);
        assert!(
            crowded
                .iter()
                .all(|s| s.provider == ProviderKind::Antigravity || s.is_background_worker)
        );
    }

    const EPHEMERAL: &str = "The following is an <EPHEMERAL_MESSAGE> not actually sent by the user. Do not acknowledge it.\n<EPHEMERAL_MESSAGE>\nRemember the active plan.\n</EPHEMERAL_MESSAGE>";

    #[test]
    fn antigravity_system_xml_is_boilerplate_and_stripped_mid_text() {
        for injected in [
            EPHEMERAL,
            "<EPHEMERAL_MESSAGE>\nRemember the active plan.\n</EPHEMERAL_MESSAGE>",
            "<USER_SETTINGS_CHANGE>\nmodel: gemini-4-neon-high\n</USER_SETTINGS_CHANGE>",
            "<message sender=conv/task-7>Command exited with code 0</message>",
            "<message sender=\"0b6c1f0e\">Subagent finished</message>",
            "  <EPHEMERAL_MESSAGE>unterminated reminder",
        ] {
            assert!(is_boilerplate_user_text(injected), "{injected}");
            assert_eq!(strip_user_request_tags(injected), "", "{injected}");
            assert_eq!(extract_content_text(&json!(injected), true), None);
            // The assistant's own text is never rewritten.
            assert_eq!(
                extract_content_text(&json!(injected), false).as_deref(),
                Some(injected.trim())
            );
        }

        let mixed = format!(
            "Ship it\n{EPHEMERAL}\nafter the tests pass\n<USER_SETTINGS_CHANGE>mode: plan</USER_SETTINGS_CHANGE>\n<message sender=conv/task-7>still running</message> today"
        );
        let cleaned = strip_user_request_tags(&mixed);
        assert_eq!(clean_snippet(&cleaned, 80), "Ship it after the tests pass today");
        assert!(!is_boilerplate_user_text(&cleaned));

        let wrapped = format!("{EPHEMERAL}\n<USER_REQUEST>\nReal prompt\n</USER_REQUEST>");
        assert_eq!(strip_user_request_tags(&wrapped), "Real prompt");
        assert_eq!(
            extract_content_text(&json!([{"type":"text","text":EPHEMERAL},{"type":"text","text":"Real prompt"}]), true)
                .as_deref(),
            Some("Real prompt")
        );
        // Ordinary prose and angle brackets are left alone.
        for kept in ["message sender=me", "<message>hi</message>", "a < b"] {
            assert!(!is_boilerplate_user_text(kept));
            assert_eq!(strip_user_request_tags(kept), kept);
        }
    }

    #[test]
    fn antigravity_archive_keeps_only_explicit_or_untagged_user_input() {
        let f = Fixture::new();
        let input = |source: Option<&str>, content: &str| {
            let mut row = json!({"type":"USER_INPUT","created_at":f.time(60),"content":content});
            if let Some(source) = source {
                row["source"] = json!(source);
            }
            row
        };
        let rows = [
            input(Some("SYSTEM_INJECTED"), "Background command finished"),
            input(Some("USER_EXPLICIT"), "Fix the build"),
            input(Some("USER_IMPLICIT"), "Auto-continue"),
            input(None, "Legacy prompt"),
            input(Some(""), "Empty source is still not explicit"),
            input(
                Some("USER_EXPLICIT"),
                "<message sender=conv/task-7>Command exited with code 0</message>",
            ),
            input(None, EPHEMERAL),
            input(None, "<USER_SETTINGS_CHANGE>mode: plan</USER_SETTINGS_CHANGE>"),
            input(Some("USER_EXPLICIT"), &format!("Ship it\n{EPHEMERAL}")),
            json!({"type":"PLANNER_RESPONSE","created_at":f.time(30),"model":"gemini-4-neon-high","content":"Done. <EPHEMERAL_MESSAGE> stays in my own reply."}),
        ];
        let path = f.write(PARENT, &rows, 30);
        let mtime = fs::metadata(&path).unwrap().modified().unwrap();
        for detail in [false, true] {
            let parsed = parse_antigravity_file("conv", &path, mtime, detail)
                .unwrap()
                .unwrap();
            let bubbles: Vec<_> = parsed
                .messages
                .iter()
                .map(|m| (m.role.as_str(), m.text.as_str()))
                .collect();
            assert_eq!(
                bubbles,
                [
                    ("user", "Fix the build"),
                    ("user", "Legacy prompt"),
                    ("user", "Ship it"),
                    ("assistant", "Done. <EPHEMERAL_MESSAGE> stays in my own reply."),
                ]
            );
            let summary = &parsed.facts.base;
            assert_eq!(summary.title, "Fix the build");
            assert_eq!(summary.last_user_message.as_deref(), Some("Ship it"));
            assert_eq!(summary.message_count, 4);
        }

        // A transcript whose every input was injected has no human prompt and is not a chat.
        let rows = [
            input(Some("SYSTEM_INJECTED"), "Scheduled wakeup"),
            input(None, EPHEMERAL),
            json!({"type":"PLANNER_RESPONSE","created_at":f.time(30),"content":"Nothing to do."}),
        ];
        let path = f.write("brain/auto/.system_generated/logs/transcript.jsonl", &rows, 30);
        let mtime = fs::metadata(&path).unwrap().modified().unwrap();
        assert!(
            parse_antigravity_file("auto", &path, mtime, true)
                .unwrap()
                .is_none()
        );
    }
}
