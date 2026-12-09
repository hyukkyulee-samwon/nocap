use crate::models::{PublicTelegramStatus, TelegramSettings};
use reqwest::Client;
use serde_json::{Value, json};
use std::sync::{Mutex as StdMutex, OnceLock};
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

/// Registers the background Telegram push dispatcher channel so every `notifier::enqueue_notification`
/// automatically mirrors to the user's paired Telegram chat.
pub fn init_push_channel() -> mpsc::UnboundedReceiver<TelegramPushEvent> {
    let (tx, rx) = mpsc::unbounded_channel();
    if let Ok(mut guard) = push_sender().lock() {
        *guard = Some(tx);
    }
    rx
}

/// Called by `notifier::enqueue_notification` (non-blocking, fire-and-forget).
pub fn forward_notification(title: &str, body: &str, action: &str) {
    if let Ok(guard) = push_sender().lock() {
        if let Some(tx) = guard.as_ref() {
            let _ = tx.send(TelegramPushEvent {
                title: title.to_owned(),
                body: body.to_owned(),
                action: action.to_owned(),
            });
        }
    }
}

pub fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn mask_chat_id(chat_id: i64) -> String {
    let s = chat_id.to_string();
    if s.len() <= 4 {
        return "••••".into();
    }
    format!("{}•••{}", &s[..2], &s[s.len() - 2..])
}

pub fn build_public_status(
    cfg: &TelegramSettings,
    pairing: bool,
    pairing_nonce: Option<&str>,
    last_error: Option<String>,
) -> PublicTelegramStatus {
    let connected = cfg.bot_token.as_deref().is_some_and(|s| !s.is_empty()) && cfg.chat_id.is_some();
    let deep_link = cfg
        .bot_username
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|u| match pairing_nonce.filter(|n| !n.is_empty()) {
            Some(nonce) => format!("https://t.me/{u}?start={nonce}"),
            None => format!("https://t.me/{u}"),
        });
    PublicTelegramStatus {
        enabled: cfg.enabled,
        connected,
        pairing,
        bot_username: cfg.bot_username.clone(),
        deep_link,
        chat_label: cfg.chat_label.clone(),
        chat_id_masked: cfg.chat_id.map(mask_chat_id),
        notify_alerts: cfg.notify_alerts,
        notify_sessions: cfg.notify_sessions,
        allow_remote_commands: cfg.allow_remote_commands,
        last_error,
    }
}

/// Generates a 16-byte URL-safe random nonce for Telegram 1-click pairing (`?start=<nonce>`).
pub fn generate_pairing_nonce() -> String {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Never leak the bot token embedded in `https://api.telegram.org/bot<TOKEN>/...` URLs.
fn sanitize_reqwest_err(e: reqwest::Error) -> String {
    e.without_url().to_string()
}

/// Validates a BotFather token via Telegram `getMe`, clears any stale webhook (`deleteWebhook`),
/// returns `@bot_username`, and registers the `/` command menu.
pub async fn verify_and_register_bot(client: &Client, token: &str) -> Result<String, String> {
    let clean = token.trim();
    if !clean.contains(':') || clean.len() < 20 {
        return Err("올바른 Telegram 봇 토큰 형식이 아닙니다 (예: 123456:ABC-DEF...)".into());
    }

    let url = format!("https://api.telegram.org/bot{clean}/getMe");
    let resp = client
        .get(&url)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("Telegram 연결 실패: {}", sanitize_reqwest_err(e)))?;

    if !resp.status().is_success() {
        return Err(format!("Telegram 토큰 인증 실패 (HTTP {}) — 토큰을 다시 확인해 주세요.", resp.status()));
    }
    let val: Value = resp
        .json()
        .await
        .map_err(|e| format!("Telegram 응답 파싱 실패: {}", sanitize_reqwest_err(e)))?;
    if val.get("ok").and_then(Value::as_bool) != Some(true) {
        let desc = val
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("Unauthorized");
        return Err(format!("Telegram 봇 검증 실패: {desc}"));
    }
    let username = val
        .pointer("/result/username")
        .and_then(Value::as_str)
        .ok_or_else(|| "봇 username을 가져오지 못했습니다".to_owned())?
        .to_owned();

    // Clear any leftover webhook so outbound getUpdates long-polling never gets HTTP 409 Conflict
    let del_wh_url = format!("https://api.telegram.org/bot{clean}/deleteWebhook");
    let _ = client
        .post(&del_wh_url)
        .json(&json!({ "drop_pending_updates": false }))
        .timeout(std::time::Duration::from_secs(6))
        .send()
        .await;

    // Register slash commands in Telegram's native menu (best-effort)
    let cmds_url = format!("https://api.telegram.org/bot{clean}/setMyCommands");
    let _ = client
        .post(&cmds_url)
        .json(&json!({
            "commands": [
                { "command": "cook", "description": "🔥 지금 먼저 태울 1순위 & 전체 쿼터" },
                { "command": "perks", "description": "구독별 Usage 외 혜택 & 국가별 지원 조회" },
                { "command": "start5h", "description": "⏱️ 유휴 5시간 타이머 시동 (5h 한도 계정)" },
                { "command": "switch", "description": "⚡ Codex CLI 계정 원격 전환" },
                { "command": "sessions", "description": "💻 실행 중인 AI 코딩 세션 확인" },
                { "command": "refresh", "description": "🔄 전체 쿼터 & 리셋 피드 강제 새로고침" },
                { "command": "help", "description": "📖 명령어 안내" }
            ]
        }))
        .timeout(std::time::Duration::from_secs(6))
        .send()
        .await;

    Ok(username)
}

pub fn format_pre_block_safe(plain: &str, max_chars: usize) -> String {
    let mut trimmed = String::new();
    let mut count = 0usize;
    let mut truncated = false;
    for ch in plain.chars() {
        if count >= max_chars {
            truncated = true;
            break;
        }
        trimmed.push(ch);
        count += 1;
    }
    if truncated {
        trimmed.push_str("\n… (truncated)");
    }
    format!("<pre>{}</pre>", escape_html(&trimmed))
}

/// Keep catalog lines together and leave room for the HTML wrapper in send_message.
pub fn perks_message_blocks(report: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut block = String::new();
    let mut chars = 0;
    for line in report.split_inclusive('\n') {
        let escaped = escape_html(line);
        let line_chars = escaped.chars().count();
        if chars > 0 && chars + line_chars > 3950 {
            blocks.push(format!("<pre>{block}</pre>"));
            block.clear();
            chars = 0;
        }
        block.push_str(&escaped);
        chars += line_chars;
    }
    if !block.is_empty() {
        blocks.push(format!("<pre>{block}</pre>"));
    }
    blocks
}

pub async fn send_message(
    client: &Client,
    token: &str,
    chat_id: i64,
    html_text: &str,
    reply_markup: Option<Value>,
) -> Result<(), String> {
    // Enforce Telegram's 4096-character limit safely without slicing mid-UTF-8 char
    let safe_text: String = if html_text.chars().count() > 4000 {
        let mut s: String = html_text.chars().take(3950).collect();
        // Close an unclosed <pre> tag if we truncated inside one
        if s.matches("<pre>").count() > s.matches("</pre>").count() {
            s.push_str("\n…</pre>");
        } else {
            s.push_str("\n…");
        }
        s
    } else {
        html_text.to_owned()
    };

    let url = format!("https://api.telegram.org/bot{token}/sendMessage");
    let mut payload = json!({
        "chat_id": chat_id,
        "text": safe_text,
        "parse_mode": "HTML",
        "disable_web_page_preview": true,
    });
    if let Some(rm) = reply_markup {
        payload["reply_markup"] = rm;
    }

    let resp = client
        .post(&url)
        .json(&payload)
        .timeout(std::time::Duration::from_secs(12))
        .send()
        .await
        .map_err(|e| format!("Telegram 전송 실패: {}", sanitize_reqwest_err(e)))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        let snippet: String = body.chars().take(120).collect();
        return Err(format!("Telegram 전송 오류 (HTTP {status}): {snippet}"));
    }
    Ok(())
}

pub async fn answer_callback_query(client: &Client, token: &str, callback_id: &str, text: &str) {
    let url = format!("https://api.telegram.org/bot{token}/answerCallbackQuery");
    let _ = client
        .post(&url)
        .json(&json!({
            "callback_query_id": callback_id,
            "text": text,
        }))
        .timeout(std::time::Duration::from_secs(6))
        .send()
        .await;
}

pub fn quick_actions_keyboard() -> Value {
    json!({
        "inline_keyboard": [
            [
                { "text": "🔥 1순위 조회", "callback_data": "cb:cook" },
                { "text": "⏱️ 5h 시동", "callback_data": "cb:start5h" }
            ],
            [
                { "text": "⚡ Codex 전환", "callback_data": "cb:switch_menu" },
                { "text": "💻 세션 상태", "callback_data": "cb:sessions" }
            ]
        ]
    })
}

pub async fn get_updates(
    client: &Client,
    token: &str,
    offset: i64,
    timeout_secs: u64,
) -> Result<Vec<Value>, String> {
    let url = format!(
        "https://api.telegram.org/bot{token}/getUpdates?offset={offset}&timeout={timeout_secs}&allowed_updates=[\"message\",\"callback_query\"]"
    );
    let resp = client
        .get(&url)
        .timeout(std::time::Duration::from_secs(timeout_secs + 10))
        .send()
        .await
        .map_err(|e| format!("Telegram 폴링 실패: {}", sanitize_reqwest_err(e)))?;

    if !resp.status().is_success() {
        return Err(format!("Telegram getUpdates HTTP {}", resp.status()));
    }
    let val: Value = resp
        .json()
        .await
        .map_err(|e| sanitize_reqwest_err(e))?;
    Ok(val
        .get("result")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_chat_id_and_escapes_html_safely() {
        assert_eq!(mask_chat_id(123456789), "12•••89");
        assert_eq!(mask_chat_id(999), "••••");
        assert_eq!(
            escape_html("Claude <5h> & Codex > 0"),
            "Claude &lt;5h&gt; &amp; Codex &gt; 0"
        );
        let long_ko = "가나다라마바사🔥".repeat(600);
        let pre = format_pre_block_safe(&long_ko, 200);
        assert!(pre.starts_with("<pre>"));
        assert!(pre.ends_with("</pre>"));
        assert!(pre.contains("truncated"));
    }
}
