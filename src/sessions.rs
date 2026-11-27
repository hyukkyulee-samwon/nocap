use crate::models::ProviderKind;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::SystemTime,
};
use tokio::process::Command;

#[derive(Debug, Clone, Serialize)]
pub struct SessionSummary {
    pub id: String,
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
}

#[derive(Debug, Deserialize)]
pub struct OpenNativeAppReq {
    pub provider: ProviderKind,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub app_override: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct OpenNativeAppResp {
    pub ok: bool,
    pub app_opened: String,
    pub copied_prompt: bool,
}

/// Read head + tail bytes of a potentially huge JSONL file in O(1) time.
fn read_head_and_tail_lines(path: &Path, head_bytes: usize, tail_bytes: usize) -> Vec<String> {
    let Ok(mut f) = File::open(path) else {
        return Vec::new();
    };
    let Ok(meta) = f.metadata() else {
        return Vec::new();
    };
    let len = meta.len() as usize;
    if len == 0 {
        return Vec::new();
    }

    if len <= head_bytes + tail_bytes {
        let mut buf = Vec::with_capacity(len);
        if f.read_to_end(&mut buf).is_err() {
            return Vec::new();
        }
        return String::from_utf8_lossy(&buf)
            .lines()
            .map(str::to_owned)
            .collect();
    }

    let mut head_buf = vec![0u8; head_bytes];
    let head_n = f.read(&mut head_buf).unwrap_or(0);
    head_buf.truncate(head_n);

    let mut lines: Vec<String> = String::from_utf8_lossy(&head_buf)
        .lines()
        .map(str::to_owned)
        .collect();
    // Drop last potentially truncated line from head slice
    if !lines.is_empty() {
        lines.pop();
    }

    let tail_start = (len - tail_bytes) as u64;
    if f.seek(SeekFrom::Start(tail_start)).is_ok() {
        let mut tail_buf = Vec::with_capacity(tail_bytes);
        if f.read_to_end(&mut tail_buf).is_ok() {
            let tail_str = String::from_utf8_lossy(&tail_buf);
            // Skip first potentially partial line from tail slice
            for line in tail_str.lines().skip(1) {
                lines.push(line.to_owned());
            }
        }
    }
    lines
}

fn system_time_to_utc(t: SystemTime) -> DateTime<Utc> {
    DateTime::<Utc>::from(t)
}

fn compute_status(updated_at: DateTime<Utc>) -> String {
    let mins = (Utc::now() - updated_at).num_minutes();
    if mins <= 3 {
        "active".into()
    } else if mins <= 30 {
        "recent".into()
    } else {
        "idle".into()
    }
}

fn clean_snippet(raw: &str, max_chars: usize) -> String {
    let collapsed: String = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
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
        || t.starts_with("<command-name>")
        || t.starts_with("<system-reminder>")
        || t.starts_with("The following is a <SYSTEM_MESSAGE>")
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
    // Strip trailing metadata block if present
    if let Some(idx) = s.find("<ADDITIONAL_METADATA>") {
        s = s[..idx].trim().to_owned();
    }
    s
}

fn project_basename(cwd: Option<&str>) -> Option<String> {
    cwd.and_then(|c| {
        Path::new(c)
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_owned)
    })
}

fn extract_content_text(val: &Value) -> Option<String> {
    if let Some(s) = val.as_str() {
        let t = s.trim();
        return if t.is_empty() { None } else { Some(t.to_owned()) };
    }
    if let Some(arr) = val.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if matches!(item_type, "tool_use" | "tool_result" | "thinking") {
                continue;
            }
            if let Some(txt) = item.get("text").and_then(|v| v.as_str()) {
                let t = txt.trim();
                if !t.is_empty() {
                    parts.push(t.to_owned());
                }
            }
        }
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    None
}

// ============================================================
// 1. OpenAI Codex (~/.codex/sessions/YYYY/MM/DD/*.jsonl)
// ============================================================

fn collect_codex_files(limit: usize) -> Vec<(PathBuf, SystemTime)> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let root = home.join(".codex/sessions");
    let mut files = Vec::new();
    collect_jsonl_recursive(&root, 4, &mut files);
    files.sort_by(|a, b| b.1.cmp(&a.1));
    files.truncate(limit);
    files
}

fn collect_jsonl_recursive(dir: &Path, depth: usize, out: &mut Vec<(PathBuf, SystemTime)>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_jsonl_recursive(&path, depth - 1, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            if let Ok(meta) = entry.metadata() {
                if let Ok(mtime) = meta.modified() {
                    out.push((path, mtime));
                }
            }
        }
    }
}

fn codex_session_id_from_path(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_owned()
}

fn parse_codex_file(path: &Path, mtime: SystemTime, detail_mode: bool) -> Option<SessionDetail> {
    let lines = if detail_mode {
        read_head_and_tail_lines(path, 48 * 1024, 512 * 1024)
    } else {
        read_head_and_tail_lines(path, 48 * 1024, 96 * 1024)
    };
    let mut cwd: Option<String> = None;
    let mut originator: Option<String> = None;
    let mut messages: Vec<SessionMessage> = Vec::new();

    for line in lines {
        let Ok(obj) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let kind = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let ts = obj.get("timestamp").and_then(|v| v.as_str()).map(str::to_owned);
        let Some(payload) = obj.get("payload") else {
            continue;
        };

        if kind == "session_meta" {
            if cwd.is_none() {
                cwd = payload.get("cwd").and_then(|v| v.as_str()).map(str::to_owned);
            }
            if originator.is_none() {
                originator = payload
                    .get("originator")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned);
            }
        } else if kind == "response_item"
            && payload.get("type").and_then(|v| v.as_str()) == Some("message")
        {
            let role = payload.get("role").and_then(|v| v.as_str()).unwrap_or("");
            if role != "user" && role != "assistant" {
                continue;
            }
            if let Some(content) = payload.get("content").and_then(extract_content_text) {
                let cleaned = if role == "user" {
                    strip_user_request_tags(&content)
                } else {
                    content
                };
                if role == "user" && is_boilerplate_user_text(&cleaned) {
                    continue;
                }
                if cleaned.trim().is_empty() {
                    continue;
                }
                messages.push(SessionMessage {
                    role: role.to_owned(),
                    text: cleaned,
                    timestamp: ts,
                    model: None,
                });
            }
        }
    }

    if messages.is_empty() && cwd.is_none() {
        return None;
    }

    let first_user = messages.iter().find(|m| m.role == "user").map(|m| m.text.as_str());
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

    let updated_at = system_time_to_utc(mtime);
    let native_app = if originator.as_deref().is_some_and(|o| o.to_lowercase().contains("desktop")) {
        "Codex / ChatGPT".into()
    } else {
        "Codex CLI / Terminal".into()
    };

    let msg_count = messages.len();
    if detail_mode && messages.len() > 60 {
        messages = messages.split_off(messages.len() - 60);
    }

    Some(SessionDetail {
        summary: SessionSummary {
            id: codex_session_id_from_path(path),
            provider: ProviderKind::Codex,
            provider_name: "OpenAI Codex".into(),
            title,
            project,
            cwd,
            last_user_message: last_user,
            last_assistant_message: last_assistant,
            updated_at,
            status: compute_status(updated_at),
            message_count: msg_count,
            model: None,
            native_app,
        },
        messages,
    })
}

// ============================================================
// 2. Claude Code (~/.claude/projects/<dir>/*.jsonl)
// ============================================================

fn collect_claude_files(limit: usize) -> Vec<(PathBuf, SystemTime)> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let root = home.join(".claude/projects");
    let mut files = Vec::new();
    collect_jsonl_recursive(&root, 2, &mut files);
    files.sort_by(|a, b| b.1.cmp(&a.1));
    files.truncate(limit);
    files
}

fn parse_claude_file(path: &Path, mtime: SystemTime, detail_mode: bool) -> Option<SessionDetail> {
    let lines = if detail_mode {
        read_head_and_tail_lines(path, 48 * 1024, 512 * 1024)
    } else {
        read_head_and_tail_lines(path, 48 * 1024, 96 * 1024)
    };
    let mut cwd: Option<String> = None;
    let mut model: Option<String> = None;
    let mut messages: Vec<SessionMessage> = Vec::new();

    for line in lines {
        let Ok(obj) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let kind = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if cwd.is_none() {
            cwd = obj.get("cwd").and_then(|v| v.as_str()).map(str::to_owned);
        }
        if kind != "user" && kind != "assistant" {
            continue;
        }
        let ts = obj.get("timestamp").and_then(|v| v.as_str()).map(str::to_owned);
        let Some(msg) = obj.get("message") else {
            continue;
        };
        let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or(kind);
        if let Some(m) = msg.get("model").and_then(|v| v.as_str()) {
            model = Some(m.to_owned());
        }
        if let Some(content) = msg.get("content").and_then(extract_content_text) {
            if role == "user" && is_boilerplate_user_text(&content) {
                continue;
            }
            messages.push(SessionMessage {
                role: role.to_owned(),
                text: content,
                timestamp: ts,
                model: msg.get("model").and_then(|v| v.as_str()).map(str::to_owned),
            });
        }
    }

    if messages.is_empty() {
        return None;
    }

    let first_user = messages.iter().find(|m| m.role == "user").map(|m| m.text.as_str());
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
    let title = first_user
        .map(|s| clean_snippet(s, 72))
        .or_else(|| project.clone())
        .unwrap_or_else(|| "Claude Session".into());

    let updated_at = system_time_to_utc(mtime);
    let id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_owned();

    let msg_count = messages.len();
    if detail_mode && messages.len() > 60 {
        messages = messages.split_off(messages.len() - 60);
    }

    Some(SessionDetail {
        summary: SessionSummary {
            id,
            provider: ProviderKind::Claude,
            provider_name: "Claude".into(),
            title,
            project,
            cwd,
            last_user_message: last_user,
            last_assistant_message: last_assistant,
            updated_at,
            status: compute_status(updated_at),
            message_count: msg_count,
            model,
            native_app: "Claude".into(),
        },
        messages,
    })
}

// ============================================================
// 3. Antigravity (~/.gemini/antigravity/brain/<id>/.system_generated/logs/transcript.jsonl)
// ============================================================

fn collect_antigravity_files(limit: usize) -> Vec<(String, PathBuf, SystemTime)> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let root = home.join(".gemini/antigravity/brain");
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Some(id) = dir.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        let transcript = dir.join(".system_generated/logs/transcript.jsonl");
        if let Ok(meta) = fs::metadata(&transcript) {
            if let Ok(mtime) = meta.modified() {
                items.push((id, transcript, mtime));
            }
        }
    }
    items.sort_by(|a, b| b.2.cmp(&a.2));
    items.truncate(limit);
    items
}

fn parse_antigravity_file(
    id: &str,
    path: &Path,
    mtime: SystemTime,
    detail_mode: bool,
) -> Option<SessionDetail> {
    let lines = if detail_mode {
        read_head_and_tail_lines(path, 48 * 1024, 512 * 1024)
    } else {
        read_head_and_tail_lines(path, 48 * 1024, 96 * 1024)
    };
    let mut model: Option<String> = None;
    let mut messages: Vec<SessionMessage> = Vec::new();

    for line in lines {
        let Ok(obj) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let kind = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let ts = obj.get("created_at").and_then(|v| v.as_str()).map(str::to_owned);

        if kind == "USER_INPUT" {
            if let Some(raw) = obj.get("content").and_then(extract_content_text) {
                let cleaned = strip_user_request_tags(&raw);
                if !cleaned.is_empty() && !is_boilerplate_user_text(&cleaned) {
                    messages.push(SessionMessage {
                        role: "user".into(),
                        text: cleaned,
                        timestamp: ts,
                        model: None,
                    });
                }
            }
        } else if kind == "PLANNER_RESPONSE" {
            if let Some(m) = obj.get("model").and_then(|v| v.as_str()) {
                model = Some(m.to_owned());
            }
            if let Some(raw) = obj.get("content").and_then(extract_content_text) {
                if !raw.trim().is_empty() {
                    messages.push(SessionMessage {
                        role: "assistant".into(),
                        text: raw,
                        timestamp: ts,
                        model: obj.get("model").and_then(|v| v.as_str()).map(str::to_owned),
                    });
                }
            }
        }
    }

    if messages.is_empty() {
        return None;
    }

    let first_user = messages.iter().find(|m| m.role == "user").map(|m| m.text.as_str());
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

    let updated_at = system_time_to_utc(mtime);
    let msg_count = messages.len();
    if detail_mode && messages.len() > 60 {
        messages = messages.split_off(messages.len() - 60);
    }

    Some(SessionDetail {
        summary: SessionSummary {
            id: id.to_owned(),
            provider: ProviderKind::Antigravity,
            provider_name: "Antigravity".into(),
            title,
            project: None,
            cwd: None,
            last_user_message: last_user,
            last_assistant_message: last_assistant,
            updated_at,
            status: compute_status(updated_at),
            message_count: msg_count,
            model,
            native_app: "Antigravity".into(),
        },
        messages,
    })
}

// ============================================================
// Public APIs
// ============================================================

pub fn list_unified_sessions(limit: usize) -> Vec<SessionSummary> {
    let per_provider = (limit / 2).max(12);
    let mut all = Vec::new();

    for (path, mtime) in collect_codex_files(per_provider) {
        if let Some(detail) = parse_codex_file(&path, mtime, false) {
            all.push(detail.summary);
        }
    }
    for (path, mtime) in collect_claude_files(per_provider) {
        if let Some(detail) = parse_claude_file(&path, mtime, false) {
            all.push(detail.summary);
        }
    }
    for (id, path, mtime) in collect_antigravity_files(per_provider) {
        if let Some(detail) = parse_antigravity_file(&id, &path, mtime, false) {
            all.push(detail.summary);
        }
    }

    all.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    all.truncate(limit);
    all
}

pub fn get_session_detail(provider: ProviderKind, id: &str) -> Option<SessionDetail> {
    // Reject path traversal
    if id.contains('/') || id.contains('\\') || id.contains("..") {
        return None;
    }
    match provider {
        ProviderKind::Codex => {
            for (path, mtime) in collect_codex_files(80) {
                if codex_session_id_from_path(&path) == id {
                    return parse_codex_file(&path, mtime, true);
                }
            }
            None
        }
        ProviderKind::Claude => {
            for (path, mtime) in collect_claude_files(80) {
                if path.file_stem().and_then(|s| s.to_str()) == Some(id) {
                    return parse_claude_file(&path, mtime, true);
                }
            }
            None
        }
        ProviderKind::Antigravity => {
            let home = dirs::home_dir()?;
            let path = home
                .join(".gemini/antigravity/brain")
                .join(id)
                .join(".system_generated/logs/transcript.jsonl");
            let mtime = fs::metadata(&path).ok()?.modified().ok()?;
            parse_antigravity_file(id, &path, mtime, true)
        }
    }
}

fn resolve_native_app_candidates(provider: ProviderKind, app_override: Option<&str>) -> Vec<String> {
    if let Some(ov) = app_override.map(str::trim).filter(|s| !s.is_empty()) {
        return vec![ov.to_owned()];
    }
    match provider {
        ProviderKind::Antigravity => vec!["Antigravity".into()],
        ProviderKind::Claude => vec!["Claude".into(), "Terminal".into()],
        ProviderKind::Codex => vec!["Codex".into(), "ChatGPT".into(), "Terminal".into()],
    }
}

pub async fn open_native_app(req: OpenNativeAppReq) -> Result<OpenNativeAppResp, String> {
    let mut copied_prompt = false;

    if let Some(prompt) = req.prompt.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let mut child = Command::new("/usr/bin/pbcopy")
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

    let candidates = resolve_native_app_candidates(req.provider, req.app_override.as_deref());
    for app in &candidates {
        let status = Command::new("/usr/bin/open")
            .args(["-a", app])
            .status()
            .await;
        if status.is_ok_and(|s| s.success()) {
            return Ok(OpenNativeAppResp {
                ok: true,
                app_opened: app.clone(),
                copied_prompt,
            });
        }
    }

    Err(format!("Could not open any app from {:?}", candidates))
}
