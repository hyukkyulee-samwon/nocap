use crate::models::{PublicTelegramStatus, TelegramSettings};
use reqwest::Client;
use serde_json::{Value, json};
use std::{sync::{Mutex as StdMutex, OnceLock}, time::Duration};
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct TelegramPushEvent {
    pub title: String,
    pub body: String,
    pub action: String,
}

fn push_sender() -> &'static StdMutex<Option<mpsc::UnboundedSender<TelegramPushEvent>>> {
    static TX: OnceLock<StdMutex<Option<mpsc::UnboundedSender<TelegramPushEvent>>>> = OnceLock::new();
    TX.get_or_init(|| StdMutex::new(None))
}

pub fn init_push_channel() -> mpsc::UnboundedReceiver<TelegramPushEvent> {
    let (tx, rx) = mpsc::unbounded_channel();
    if let Ok(mut g) = push_sender().lock() {
        *g = Some(tx);
    }
    rx
}

pub fn forward_notification(title: &str, body: &str, action: &str) {
    if let Ok(g) = push_sender().lock() && let Some(tx) = g.as_ref() {
        let _ = tx.send(TelegramPushEvent { title: title.to_owned(), body: body.to_owned(), action: action.to_owned() });
    }
}

pub fn escape_html(s: &str) -> String {
    if !s.bytes().any(|b| matches!(b, b'&' | b'<' | b'>')) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len() + 16);
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn mask_chat_id(chat_id: i64) -> String {
    let s = chat_id.to_string();
    if s.len() <= 4 { "••••".into() } else { format!("{}•••{}", &s[..2], &s[s.len() - 2..]) }
}

pub fn build_public_status(
    cfg: &TelegramSettings,
    pairing: bool,
    pairing_nonce: Option<&str>,
    last_error: Option<String>,
) -> PublicTelegramStatus {
    let connected = cfg.bot_token.as_deref().is_some_and(|s| !s.is_empty()) && cfg.chat_id.is_some();
    let deep_link = cfg.bot_username.as_deref().filter(|s| !s.is_empty()).map(|u| {
        pairing_nonce.filter(|n| !n.is_empty()).map_or_else(|| format!("https://t.me/{u}"), |n| format!("https://t.me/{u}?start={n}"))
    });
    PublicTelegramStatus {
        enabled: cfg.enabled, connected, pairing, bot_username: cfg.bot_username.clone(), deep_link,
        chat_label: cfg.chat_label.clone(), chat_id_masked: cfg.chat_id.map(mask_chat_id),
        notify_alerts: cfg.notify_alerts, notify_sessions: cfg.notify_sessions,
        allow_remote_commands: cfg.allow_remote_commands, last_error,
    }
}

pub fn generate_pairing_nonce() -> String {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn api_url(token: &str, method: &str) -> String {
    format!("https://api.telegram.org/bot{token}/{method}")
}

/// Never leak the bot token embedded in `https://api.telegram.org/bot<TOKEN>/...` URLs.
fn sanitize_err(e: reqwest::Error) -> String {
    e.without_url().to_string()
}

async fn post_json(client: &Client, token: &str, method: &str, body: &Value, secs: u64) -> Result<reqwest::Response, reqwest::Error> {
    client.post(api_url(token, method)).json(body).timeout(Duration::from_secs(secs)).send().await
}

const BOT_COMMANDS: &[(&str, &str)] = &[
    ("cook", "🔥 지금 먼저 태울 1순위 & 전체 쿼터"),
    ("perks", "구독별 Usage 외 혜택 & 국가별 지원 조회"),
    ("start5h", "⏱️ 유휴 5시간 타이머 시동 (5h 한도 계정)"),
    ("switch", "⚡ Codex CLI 계정 원격 전환"),
    ("sessions", "💻 실행 중인 AI 코딩 세션 확인"),
    ("refresh", "🔄 전체 쿼터 & 리셋 피드 강제 새로고침"),
    ("help", "📖 명령어 안내"),
];

pub async fn verify_and_register_bot(client: &Client, token: &str) -> Result<String, String> {
    let clean = token.trim();
    if !clean.contains(':') || clean.len() < 20 {
        return Err("올바른 Telegram 봇 토큰 형식이 아닙니다 (예: 123456:ABC-DEF...)".into());
    }
    let resp = client.get(api_url(clean, "getMe")).timeout(Duration::from_secs(10)).send().await
        .map_err(|e| format!("Telegram 연결 실패: {}", sanitize_err(e)))?;
    if !resp.status().is_success() {
        return Err(format!("Telegram 토큰 인증 실패 (HTTP {}) — 토큰을 다시 확인해 주세요.", resp.status()));
    }
    let val: Value = resp.json().await.map_err(|e| format!("Telegram 응답 파싱 실패: {}", sanitize_err(e)))?;
    if val.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(format!("Telegram 봇 검증 실패: {}", val.get("description").and_then(Value::as_str).unwrap_or("Unauthorized")));
    }
    let username = val.pointer("/result/username").and_then(Value::as_str)
        .ok_or_else(|| "봇 username을 가져오지 못했습니다".to_owned())?.to_owned();

    let del_body = json!({ "drop_pending_updates": false });
    let cmd_body = json!({ "commands": BOT_COMMANDS.iter().map(|(c, d)| json!({ "command": c, "description": d })).collect::<Vec<_>>() });
    let _ = tokio::join!(
        post_json(client, clean, "deleteWebhook", &del_body, 6),
        post_json(client, clean, "setMyCommands", &cmd_body, 6),
    );
    Ok(username)
}

pub fn format_pre_block_safe(plain: &str, max_chars: usize) -> String {
    match plain.char_indices().nth(max_chars) {
        Some((idx, _)) => format!("<pre>{}\n… (truncated)</pre>", escape_html(&plain[..idx])),
        None => format!("<pre>{}</pre>", escape_html(plain)),
    }
}

pub fn perks_message_blocks(report: &str) -> Vec<String> {
    let (mut blocks, mut block, mut chars) = (Vec::new(), String::new(), 0usize);
    for line in report.split_inclusive('\n') {
        let escaped = escape_html(line);
        let n = escaped.chars().count();
        if chars > 0 && chars + n > 3950 {
            blocks.push(format!("<pre>{block}</pre>"));
            block.clear();
            chars = 0;
        }
        block.push_str(&escaped);
        chars += n;
    }
    if !block.is_empty() {
        blocks.push(format!("<pre>{block}</pre>"));
    }
    blocks
}

fn truncate_html_safe(html: &str) -> String {
    let Some((cut, _)) = html.char_indices().nth(3950) else { return html.to_owned() };
    if html.chars().count() <= 4000 {
        return html.to_owned();
    }
    let mut slice = &html[..cut];
    if let Some(lt) = slice.rfind('<') && !slice[lt..].contains('>') { slice = &slice[..lt]; }
    if let Some(amp) = slice.rfind('&') && !slice[amp..].contains(';') { slice = &slice[..amp]; }
    let mut out = format!("{slice}\n…");
    for tag in ["code", "i", "b", "pre"] {
        if out.matches(&format!("<{tag}>")).count() > out.matches(&format!("</{tag}>")).count() {
            out.push_str(&format!("</{tag}>"));
        }
    }
    out
}

pub async fn send_message(client: &Client, token: &str, chat_id: i64, html_text: &str, reply_markup: Option<Value>) -> Result<(), String> {
    let mut payload = json!({
        "chat_id": chat_id, "text": truncate_html_safe(html_text),
        "parse_mode": "HTML", "disable_web_page_preview": true,
    });
    if let Some(rm) = reply_markup {
        payload["reply_markup"] = rm;
    }
    let resp = post_json(client, token, "sendMessage", &payload, 12).await
        .map_err(|e| format!("Telegram 전송 실패: {}", sanitize_err(e)))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let snippet: String = resp.text().await.unwrap_or_default().chars().take(120).collect();
        return Err(format!("Telegram 전송 오류 (HTTP {status}): {snippet}"));
    }
    Ok(())
}

pub async fn answer_callback_query(client: &Client, token: &str, callback_id: &str, text: &str) {
    let _ = post_json(client, token, "answerCallbackQuery", &json!({ "callback_query_id": callback_id, "text": text }), 6).await;
}

pub fn quick_actions_keyboard() -> Value {
    json!({ "inline_keyboard": [
        [{ "text": "🔥 1순위 조회", "callback_data": "cb:cook" }, { "text": "⏱️ 5h 시동", "callback_data": "cb:start5h" }],
        [{ "text": "⚡ Codex 전환", "callback_data": "cb:switch_menu" }, { "text": "💻 세션 상태", "callback_data": "cb:sessions" }]
    ]})
}

pub async fn get_updates(client: &Client, token: &str, offset: i64, timeout_secs: u64) -> Result<Vec<Value>, String> {
    let resp = client.get(api_url(token, "getUpdates"))
        .query(&[("offset", offset.to_string()), ("timeout", timeout_secs.to_string()), ("allowed_updates", r#"["message","callback_query"]"#.into())])
        .timeout(Duration::from_secs(timeout_secs + 10))
        .send().await.map_err(|e| format!("Telegram 폴링 실패: {}", sanitize_err(e)))?;
    if !resp.status().is_success() {
        return Err(format!("Telegram getUpdates HTTP {}", resp.status()));
    }
    let val: Value = resp.json().await.map_err(sanitize_err)?;
    Ok(val.get("result").and_then(Value::as_array).cloned().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_chat_id_escapes_and_truncates_html_safely() {
        assert_eq!((mask_chat_id(123456789), mask_chat_id(999)), ("12•••89".into(), "••••".into()));
        assert_eq!(escape_html("plain"), "plain");
        assert_eq!(escape_html("Claude <5h> & Codex > 0"), "Claude &lt;5h&gt; &amp; Codex &gt; 0");
        let pre = format_pre_block_safe(&"가나다라마바사🔥".repeat(600), 200);
        assert!(pre.starts_with("<pre>") && pre.ends_with("</pre>") && pre.contains("truncated"));
        let raw = format!("<pre><b>{}&amp;</b></pre>{}", "a".repeat(3944), "x".repeat(200));
        let truncated = truncate_html_safe(&raw);
        assert!(truncated.ends_with("</b></pre>") && !truncated.contains("&am\n"));
    }
}
