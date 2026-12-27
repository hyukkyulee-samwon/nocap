use crate::models::{DashboardResponse, ProviderKind, PublicTelegramStatus, TelegramSettings};
use chrono::Utc;
use reqwest::Client;
use serde_json::{Value, json};
use std::{fmt::Write as _, sync::{Mutex as StdMutex, OnceLock}, time::Duration};
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct TelegramPushEvent {
    generation: usize,
    pub title: String,
    pub body: String,
    pub action: String,
}

static PAIRING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub fn pairing_changed() { PAIRING.fetch_add(1, std::sync::atomic::Ordering::AcqRel); }
impl TelegramPushEvent {
    pub fn current(&self) -> bool { self.generation == PAIRING.load(std::sync::atomic::Ordering::Acquire) }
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
        let _ = tx.send(TelegramPushEvent { generation: PAIRING.load(std::sync::atomic::Ordering::Acquire), title: title.to_owned(), body: body.to_owned(), action: action.to_owned() });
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

pub fn pairing_token<'a>(sent: &'a str, stored: Option<&'a str>) -> Option<&'a str> {
    [Some(sent), stored].into_iter().flatten().map(str::trim).find(|s| !s.is_empty())
}

pub fn pairing_still_current(before: &TelegramSettings, current: &TelegramSettings, renew: bool) -> bool {
    before.bot_token == current.bot_token && before.chat_id == current.chat_id
        && before.enabled == current.enabled && (!renew || current.chat_id.is_none())
}

pub fn build_public_status(
    cfg: &TelegramSettings,
    pairing_nonce: Option<&str>,
    last_error: Option<String>,
) -> PublicTelegramStatus {
    let has_token = cfg.bot_token.as_deref().is_some_and(|s| !s.trim().is_empty());
    let connected = has_token && cfg.chat_id.is_some();
    let nonce = pairing_nonce.filter(|n| has_token && !connected && !n.is_empty());
    let pairing_expired = has_token && !connected && nonce.is_none();
    let deep_link = cfg.bot_username.as_deref().filter(|s| !s.is_empty() && !pairing_expired).map(|u| {
        nonce.map_or_else(|| format!("https://t.me/{u}"), |n| format!("https://t.me/{u}?start={n}"))
    });
    PublicTelegramStatus {
        enabled: cfg.enabled, connected, pairing: nonce.is_some(), pairing_expired, bot_username: cfg.bot_username.clone(), deep_link,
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

/// Replaces the bot token in `text`. Matching only the part after the colon also catches the `%3A`-encoded form.
fn scrub_token(token: &str, text: &str) -> String {
    let token = token.trim();
    let needle = token.split_once(':').map(|(_, secret)| secret).filter(|s| s.len() >= 16).unwrap_or(token);
    if needle.is_empty() { return text.to_owned(); }
    text.replace(needle, "[REDACTED_BOT_TOKEN]")
}

/// Telegram's own reason for a failed call. Scrubbed before it is cut, so the cut cannot leave part of the token behind.
fn api_error_detail(token: &str, reply: &Value) -> String {
    let description = reply.get("description").and_then(Value::as_str).unwrap_or("no description");
    scrub_token(token, description).into_chars().take(120).collect()
}

async fn post_json(client: &Client, token: &str, method: &str, body: &Value, secs: u64) -> Result<reqwest::Response, reqwest::Error> {
    client.post(api_url(token, method)).json(body).timeout(Duration::from_secs(secs)).send().await
}

const BOT_COMMANDS: &[(&str, &str)] = &[
    ("cook", "🔥 지금 먼저 태울 1순위 & 전체 쿼터"),
    ("credits", "💳 월간 API 크레딧 잔여량 및 만료 임박 순위"),
    ("redeem", "🎁 만료 임박 리셋권(Banked Reset) 조회 및 발동"),
    ("perks", "구독별 Usage 외 혜택 & 국가별 지원 조회"),
    ("start5h", "⏱️ 유휴 5시간 타이머 시동 (5h 한도 계정)"),
    ("switch", "⚡ 계정 전환 (Codex · Claude · Antigravity)"),
    ("sessions", "💻 실행 중인 AI 코딩 세션 확인"),
    ("bots", "쿼터 게이트 봇 목록 및 상태"),
    ("bot_run", "특정 봇 즉시 실행 (/bot_run <id>)"),
    ("needs_you", "내 결정 대기함 (Needs You)"),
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
        return Err(format!("Telegram 봇 검증 실패: {}", api_error_detail(clean, &val)));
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

pub fn truncate_html_safe(html: &str) -> String {
    let Some((cut, _)) = html.char_indices().nth(3950) else { return html.to_owned() };
    if html[cut..].chars().nth(50).is_none() {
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
        // A body that is not JSON came from a proxy or gateway and is not shown.
        let reply: Value = resp.json().await.unwrap_or_default();
        return Err(format!("Telegram 전송 오류 (HTTP {status}): {}", api_error_detail(token, &reply)));
    }
    Ok(())
}

pub async fn answer_callback_query(client: &Client, token: &str, callback_id: &str, text: &str) {
    let _ = post_json(client, token, "answerCallbackQuery", &json!({ "callback_query_id": callback_id, "text": text }), 6).await;
}

pub fn quick_actions_keyboard() -> Value {
    json!({ "inline_keyboard": [
        [{ "text": "🔥 1순위 조회", "callback_data": "cb:cook" }, { "text": "⏱️ 5h 시동", "callback_data": "cb:start5h" }],
        [{ "text": "⚡ 계정 전환", "callback_data": "cb:switch_menu" }, { "text": "💻 세션 상태", "callback_data": "cb:sessions" }],
        [{ "text": "🤖 쿼터 봇", "callback_data": "cb:bots" }, { "text": "📬 내 결정 대기함", "callback_data": "cb:needs_you" }]
    ]})
}

pub const TELEGRAM_CALLBACK_DATA_MAX_BYTES: usize = 64;

pub fn is_authorized_remote_command(cfg: &TelegramSettings, chat_id: i64) -> bool {
    cfg.enabled && cfg.allow_remote_commands && cfg.chat_id == Some(chat_id)
}

pub fn poll_is_current(cfg: &TelegramSettings, token: &str) -> bool {
    !token.is_empty() && cfg.bot_token.as_deref().map(str::trim) == Some(token)
}

#[derive(Default)]
pub struct UpdateCursor {
    token: String,
    offset: i64,
    drained: bool,
}

#[derive(Debug, PartialEq)]
pub enum UpdateRequest {
    Wait,
    Drain,
    Poll(i64, u64),
}

impl UpdateCursor {
    pub fn next_request(&mut self, cfg: &TelegramSettings, pairing: bool) -> UpdateRequest {
        let token = cfg.bot_token.as_deref().unwrap_or_default().trim();
        if self.token != token { *self = Self { token: token.to_owned(), ..Default::default() }; }
        if token.is_empty() || (!cfg.enabled && !pairing) {
            self.drained = false;
            UpdateRequest::Wait
        } else if pairing || cfg.chat_id.is_none() {
            UpdateRequest::Poll(self.offset, 5)
        } else if !self.drained {
            UpdateRequest::Drain
        } else {
            UpdateRequest::Poll(self.offset, 25)
        }
    }

    pub fn token(&self) -> &str { &self.token }

    pub fn finish_drain(&mut self, result: Result<Vec<Value>, String>) -> Result<(), String> {
        let stale = result?;
        if let Some(uid) = stale.last().and_then(|u| u.get("update_id")).and_then(Value::as_i64) {
            self.offset = uid + 1;
        }
        self.drained = true;
        Ok(())
    }

    pub fn advance(&mut self, update: &Value) {
        if let Some(uid) = update.get("update_id").and_then(Value::as_i64) { self.offset = self.offset.max(uid + 1); }
    }
}

/// Compact deterministic Telegram `callback_data` (22 bytes, well under Telegram's 64-byte cap)
/// for triggering a bot run (`cb:br:<16hex>`).
pub fn bot_run_callback_data(bot_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(bot_id.as_bytes());
    format!("cb:br:{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}", d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7])
}

/// Compact deterministic Telegram `callback_data` (22 bytes, well under Telegram's 64-byte cap)
/// for responding to a `(item_id, action_id)` Needs-You prompt (`cb:ny:<16hex>`).
pub fn needs_you_callback_data(item_id: &str, action_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(item_id.as_bytes());
    h.update([0u8]);
    h.update(action_id.as_bytes());
    let d = h.finalize();
    format!("cb:ny:{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}", d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7])
}

/// Encodes `bot_run:<id>` when it fits cleanly within Telegram's 64-byte cap, falling back to `cb:br:<16hex>`.
#[allow(dead_code)]
pub fn bot_run_direct_callback_data(bot_id: &str) -> String {
    let clean = bot_id.trim();
    if !clean.is_empty()
        && !clean.bytes().any(|b| b.is_ascii_whitespace())
        && "bot_run:".len() + clean.len() <= TELEGRAM_CALLBACK_DATA_MAX_BYTES
    {
        format!("bot_run:{clean}")
    } else {
        bot_run_callback_data(clean)
    }
}

/// Encodes `bot_ny:<item_id>:<action_id>` when it fits cleanly within Telegram's 64-byte cap,
/// falling back to `cb:ny:<16hex>`.
#[allow(dead_code)]
pub fn bot_ny_direct_callback_data(item_id: &str, action_id: &str) -> String {
    let (item, act) = (item_id.trim(), action_id.trim());
    if !item.is_empty()
        && !act.is_empty()
        && !item.contains(':')
        && !act.contains(':')
        && !item.bytes().any(|b| b.is_ascii_whitespace())
        && !act.bytes().any(|b| b.is_ascii_whitespace())
        && "bot_ny:".len() + item.len() + 1 + act.len() <= TELEGRAM_CALLBACK_DATA_MAX_BYTES
    {
        format!("bot_ny:{item}:{act}")
    } else {
        needs_you_callback_data(item, act)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotTelegramCallback {
    ListBots,
    ListNeedsYou,
    RunBotHash(String),
    RunBotDirect(String),
    NeedsYouHash(String),
    NeedsYouDirect { item_id: String, action_id: String },
}

pub fn parse_bot_callback_data(data: &str) -> Option<BotTelegramCallback> {
    if data.is_empty() || data.len() > TELEGRAM_CALLBACK_DATA_MAX_BYTES {
        return None;
    }
    match data {
        "cb:bots" => return Some(BotTelegramCallback::ListBots),
        "cb:needs_you" => return Some(BotTelegramCallback::ListNeedsYou),
        _ => {}
    }
    if let Some(hex) = data.strip_prefix("cb:br:") {
        return (hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| BotTelegramCallback::RunBotHash(hex.to_ascii_lowercase()));
    }
    if let Some(id) = data.strip_prefix("bot_run:").or_else(|| data.strip_prefix("cb:bot_run:")) {
        let clean = id.trim();
        return (!clean.is_empty() && !clean.bytes().any(|b| b.is_ascii_whitespace()))
            .then(|| BotTelegramCallback::RunBotDirect(clean.to_owned()));
    }
    if let Some(hex) = data.strip_prefix("cb:ny:") {
        return (hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| BotTelegramCallback::NeedsYouHash(hex.to_ascii_lowercase()));
    }
    if let Some(rest) = data.strip_prefix("bot_ny:").or_else(|| data.strip_prefix("cb:bot_ny:")) {
        let (item_id, action_id) = rest.rsplit_once(':')?;
        let (item_clean, act_clean) = (item_id.trim(), action_id.trim());
        return (!item_clean.is_empty()
            && !act_clean.is_empty()
            && !item_clean.bytes().any(|b| b.is_ascii_whitespace())
            && !act_clean.bytes().any(|b| b.is_ascii_whitespace()))
        .then(|| BotTelegramCallback::NeedsYouDirect {
            item_id: item_clean.to_owned(),
            action_id: act_clean.to_owned(),
        });
    }
    None
}

#[allow(dead_code)]
pub fn format_credits_html(dash: &DashboardResponse) -> String {
    if dash.api_credit_summaries.is_empty() {
        return "💳 <b>월간 API 크레딧</b>\n연동된 API 크레딧 풀이 없습니다. 앱의 API Studio에서 키를 등록해 주세요.".into();
    }
    let ready_cnt = dash.api_credit_summaries.iter().filter(|c| c.has_key && !c.exhausted).count();
    let total_rem: f64 = dash.api_credit_summaries.iter().filter(|c| c.has_key && !c.exhausted).map(|c| c.remaining_usd).sum();
    let total_allow: f64 = dash.api_credit_summaries.iter().map(|c| c.monthly_allowance_usd).sum();
    let mut rows = dash.api_credit_summaries.iter().collect::<Vec<_>>();
    rows.sort_by_key(|c| (c.exhausted, !c.has_key, c.days_until_expiry.unwrap_or(i64::MAX)));
    let mut out = format!("💳 <b>월간 API 크레딧</b> · 준비 키 {ready_cnt}개 · 잔여 <b>${total_rem:.2}</b> / ${total_allow:.0}\n");
    for c in rows {
        let label = dash.accounts.iter().find(|a| a.id == c.account_id).map_or(c.account_id.as_str(), |a| a.label.as_str());
        let exp = c.days_until_expiry.map(|d| format!("D-{d}")).unwrap_or_else(|| "12mo".into());
        let state = if c.exhausted { "소진" } else if c.has_key { "준비됨" } else { "키 미등록" };
        let _ = writeln!(out, "• [{}] {} — <b>${:.2}</b> / ${:.0} ({exp} · {state})",
            escape_html(c.provider.display_name()), escape_html(label), c.remaining_usd, c.monthly_allowance_usd);
    }
    out.trim_end().to_owned()
}

/// Compact deterministic Telegram `callback_data` (22 bytes, well under Telegram's 64-byte cap)
/// for redeeming `(account_id, credit_id)` even when both IDs are full 36-char UUIDs.
pub fn redeem_callback_data(account_id: &str, credit_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(account_id.as_bytes());
    h.update([0u8]);
    h.update(credit_id.as_bytes());
    let d = h.finalize();
    format!("cb:rd:{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}", d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7])
}

pub fn format_redeem_html_and_keyboard(dash: &DashboardResponse) -> (String, Option<Value>) {
    let now = Utc::now();
    let mut grants = Vec::new();
    for acc in dash.accounts.iter().filter(|a| a.enabled && matches!(a.provider, ProviderKind::Codex | ProviderKind::Claude)) {
        for br in &acc.banked_resets {
            let eff = br.effective_expires_at.or(br.expires_at);
            grants.push((eff.map_or(i64::MAX, |t| t.timestamp()), acc, br, eff));
        }
    }
    if grants.is_empty() {
        return ("🎁 <b>보유 리셋권(Banked Reset)</b>\n현재 만료 대기 중인 리셋권이 없습니다.".into(), None);
    }
    grants.sort_by_key(|(ts, ..)| *ts);
    let mut out = format!("🎁 <b>보유 리셋권 ({}개)</b>\n", grants.len());
    let mut kb_rows = Vec::new();
    for (_, acc, br, eff) in grants {
        let rem = eff.map(|at| {
            let hrs = (at - now).num_hours();
            if hrs <= 0 { "만료 임박".into() } else if hrs < 48 { format!("{hrs}시간 남음") } else { format!("{}일 남음", hrs / 24) }
        }).unwrap_or_else(|| "만료 없음".into());
        let cutoff = if br.cutoff_by_subscription == Some(true) { " 🚨구독종료 소멸" } else { "" };
        let _ = writeln!(out, "• [{}] {} — {} ({rem}{cutoff})",
            escape_html(acc.provider.display_name()), escape_html(&acc.label), escape_html(&br.label));
        if br.source != "manual" && br.usable_now != Some(false) {
            let cb = redeem_callback_data(&acc.id, &br.id);
            kb_rows.push(json!([{ "text": format!("🎁 발동 · {} ({})", acc.label, br.label), "callback_data": cb }]));
        }
    }
    let kb = (!kb_rows.is_empty()).then(|| json!({ "inline_keyboard": kb_rows }));
    (out.trim_end().to_owned(), kb)
}

pub async fn get_updates(client: &Client, token: &str, offset: i64, timeout_secs: u64) -> Result<Vec<Value>, String> {
    let resp = client.get(api_url(token, "getUpdates"))
        .query(&[("offset", offset.to_string()), ("timeout", timeout_secs.to_string()), ("allowed_updates", r#"["message","callback_query"]"#.into())])
        .timeout(Duration::from_secs(timeout_secs + 10))
        .send().await.map_err(|e| format!("Telegram 폴링 실패: {}", sanitize_err(e)))?;
    if !resp.status().is_success() {
        return Err(format!("Telegram getUpdates HTTP {}", resp.status()));
    }
    parse_updates(token, resp.json().await.map_err(sanitize_err)?)
}

/// Telegram can report a failure with HTTP 200 and `ok: false`. That must not pass for an empty batch of updates.
fn parse_updates(token: &str, mut reply: Value) -> Result<Vec<Value>, String> {
    if reply.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(format!("Telegram getUpdates 실패: {}", api_error_detail(token, &reply)));
    }
    match reply.get_mut("result").map(Value::take) {
        Some(Value::Array(updates)) => Ok(updates),
        _ => Err("Telegram getUpdates 응답 형식이 올바르지 않습니다".into()),
    }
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

    #[test]
    fn bot_commands_keyboard_and_credits_redeem_helpers_work() {
        let cmds: Vec<&str> = BOT_COMMANDS.iter().map(|(c, _)| *c).collect();
        assert!(cmds.contains(&"credits") && cmds.contains(&"redeem"));
        assert!(BOT_COMMANDS.iter().all(|(_, d)| !d.contains("Codex CLI")));
        let kb = quick_actions_keyboard().to_string();
        assert!(kb.contains("계정 전환") && !kb.contains("Codex 전환"));

        let mut dash = crate::advisor::build_dashboard(&crate::models::PersistedStore::default(), crate::models::NewsSnapshot::default(), "ko");
        assert!(format_credits_html(&dash).contains("연동된 API 크레딧 풀이 없습니다"));
        assert!(format_redeem_html_and_keyboard(&dash).0.contains("리셋권이 없습니다"));

        dash.api_credit_summaries.push(crate::models::ApiCreditAccountSummary {
            account_id: "a1".into(), provider: ProviderKind::Antigravity, has_key: true, has_admin_key: false,
            is_active_api_credit: true, monthly_allowance_usd: 100.0, spent_usd: 25.0, remaining_usd: 75.0,
            balance_source: "estimated".into(), live_synced_at: None, resets_monthly: true,
            next_expiry_iso: None, days_until_expiry: Some(3), exhausted: false, over_allowance: false, verified_models: vec![],
        });
        let credits_html = format_credits_html(&dash);
        assert!(credits_html.contains("$75.00") && credits_html.contains("D-3") && credits_html.contains("준비됨"));

        let mut acc: crate::models::AccountRecord = serde_json::from_value(json!({
            "id": "claude-oauth-12345678-1234-4567-8901-abcdef123456", "provider": "claude", "source": "o_auth", "label": "Work <1>", "enabled": true
        })).unwrap();
        acc.api_banked_resets.push(crate::models::BankedResetCredit {
            id: "claude-ce-grant-1234567890-0-0".into(), label: "Weekly Reset".into(), expires_at: Some(Utc::now() + chrono::Duration::hours(10)),
            source: "claude_api".into(), grant_id: Some("grant-1234567890".into()), usable_now: Some(true), use_requires_limit: None,
            effective_expires_at: None, cutoff_by_subscription: Some(true), clears: vec![], survival_policy: None,
        });
        let dash_with_grant = crate::advisor::build_dashboard(
            &crate::models::PersistedStore { accounts: vec![acc], ..Default::default() },
            crate::models::NewsSnapshot::default(), "ko",
        );
        let (redeem_html, redeem_kb) = format_redeem_html_and_keyboard(&dash_with_grant);
        assert!(redeem_html.contains("Work &lt;1&gt;") && redeem_html.contains("Weekly Reset"));
        let cb = redeem_kb.unwrap()["inline_keyboard"][0][0]["callback_data"].as_str().unwrap().to_owned();
        assert!(cb.len() <= 64 && cb.starts_with("cb:rd:"));
        assert_eq!(cb, redeem_callback_data("claude-oauth-12345678-1234-4567-8901-abcdef123456", "claude-ce-grant-1234567890-0-0"));
    }

    #[test]
    fn bot_commands_and_64_byte_bot_callbacks_build_and_parse_safely() {
        let cmds: Vec<&str> = BOT_COMMANDS.iter().map(|(c, _)| *c).collect();
        for required in ["bots", "bot_run", "needs_you"] {
            assert!(cmds.contains(&required), "missing command {required}");
        }
        let kb = quick_actions_keyboard().to_string();
        assert!(kb.contains("cb:bots") && kb.contains("cb:needs_you"));

        let huge_id = "bot-".to_owned() + &"a1b2c3d4e5f6".repeat(12);
        let br = bot_run_callback_data(&huge_id);
        assert_eq!(br.len(), 22);
        assert!(br.len() <= TELEGRAM_CALLBACK_DATA_MAX_BYTES && br.starts_with("cb:br:"));
        assert!(matches!(parse_bot_callback_data(&br), Some(BotTelegramCallback::RunBotHash(_))));

        let ny1 = needs_you_callback_data("item:alpha", "merge_worktree");
        let ny2 = needs_you_callback_data("item", "alpha:merge_worktree");
        assert_eq!(ny1.len(), 22);
        assert_ne!(ny1, ny2, "NUL delimiter must prevent tuple boundary collisions");
        assert!(matches!(parse_bot_callback_data(&ny1), Some(BotTelegramCallback::NeedsYouHash(_))));

        let direct_br = bot_run_direct_callback_data("health-01");
        assert_eq!(direct_br, "bot_run:health-01");
        assert_eq!(
            parse_bot_callback_data(&direct_br),
            Some(BotTelegramCallback::RunBotDirect("health-01".into()))
        );
        let fallback_br = bot_run_direct_callback_data(&huge_id);
        assert_eq!(fallback_br, br);

        let direct_ny = bot_ny_direct_callback_data("ny-001", "merge_worktree");
        assert_eq!(direct_ny, "bot_ny:ny-001:merge_worktree");
        assert_eq!(
            parse_bot_callback_data(&direct_ny),
            Some(BotTelegramCallback::NeedsYouDirect {
                item_id: "ny-001".into(),
                action_id: "merge_worktree".into(),
            })
        );
        let fallback_ny = bot_ny_direct_callback_data(&huge_id, "discard_worktree");
        assert_eq!(fallback_ny.len(), 22);
        assert!(fallback_ny.starts_with("cb:ny:"));

        assert_eq!(parse_bot_callback_data("cb:bots"), Some(BotTelegramCallback::ListBots));
        assert_eq!(parse_bot_callback_data("cb:needs_you"), Some(BotTelegramCallback::ListNeedsYou));
        for invalid in [
            "",
            "cb:cook",
            "bot_run:",
            "bot_ny:only_one",
            "bot_ny::act",
            "bot_ny:item:",
            "cb:br:not16hex",
            "cb:ny:zzzzzzzzzzzzzzzz",
            &format!("bot_run:{}", "x".repeat(60)),
            &format!("bot_ny:{}:merge", "y".repeat(60)),
        ] {
            assert!(parse_bot_callback_data(invalid).is_none(), "expected None for {invalid}");
        }

        let mut cfg = TelegramSettings {
            enabled: true,
            chat_id: Some(777),
            allow_remote_commands: true,
            ..Default::default()
        };
        assert!(is_authorized_remote_command(&cfg, 777));
        assert!(!is_authorized_remote_command(&cfg, 888));
        cfg.allow_remote_commands = false;
        assert!(!is_authorized_remote_command(&cfg, 777));
    }

    const FIXTURE_TOKEN: &str = "123456:FIXTURE-not-a-real-bot-token";

    #[test]
    fn pairing_token_prefers_input_and_can_renew_without_resending_it() {
        assert_eq!(pairing_token(" new ", Some(FIXTURE_TOKEN)), Some("new"));
        assert_eq!(pairing_token("", Some(FIXTURE_TOKEN)), Some(FIXTURE_TOKEN));
        assert_eq!(pairing_token(" ", None), None);
        assert_eq!(pairing_token("", Some(" ")), None);
    }

    #[test]
    fn delayed_bot_verification_respects_disconnect_replacement_and_pairing() {
        let before = TelegramSettings { enabled: true, bot_token: Some(FIXTURE_TOKEN.into()), ..Default::default() };
        for renew in [true, false] {
            let mut live = before.clone();
            live.notify_alerts = false;
            assert!(pairing_still_current(&before, &live, renew));
            assert!(!pairing_still_current(&before, &TelegramSettings::default(), renew));
            live.chat_id = Some(42);
            assert!(!pairing_still_current(&before, &live, renew));
            live.chat_id = None;
            live.bot_token = Some("different".into());
            assert!(!pairing_still_current(&before, &live, renew));
        }
    }

    #[test]
    fn pairing_link_requires_a_live_code_until_connected() {
        let mut cfg = TelegramSettings::default();
        let empty = build_public_status(&cfg, None, None);
        assert!(!empty.connected && !empty.pairing && !empty.pairing_expired);
        cfg.bot_token = Some(FIXTURE_TOKEN.into());
        cfg.bot_username = Some("fixture".into());
        let live = build_public_status(&cfg, Some("code"), None);
        assert!(live.pairing && !live.pairing_expired && !live.connected);
        assert_eq!(live.deep_link.as_deref(), Some("https://t.me/fixture?start=code"));
        assert!(!json!(live).to_string().contains(FIXTURE_TOKEN));
        let expired = build_public_status(&cfg, None, None);
        assert!(!expired.pairing && expired.pairing_expired && !expired.connected && expired.deep_link.is_none());
        cfg.chat_id = Some(7);
        let connected = build_public_status(&cfg, None, None);
        assert!(!connected.pairing && !connected.pairing_expired && connected.connected);
        assert_eq!(connected.deep_link.as_deref(), Some("https://t.me/fixture"));
    }

    #[test]
    fn remote_poll_waits_for_a_successful_drain_on_start_reenable_and_token_change() {
        use UpdateRequest::*;
        let mut cfg = TelegramSettings { enabled: true, bot_token: Some(FIXTURE_TOKEN.into()), chat_id: Some(7), ..Default::default() };
        let mut cursor = UpdateCursor::default();
        assert_eq!(cursor.next_request(&cfg, false), Drain);
        assert_eq!(cursor.finish_drain(Err("offline".into())), Err("offline".into()));
        assert_eq!(cursor.next_request(&cfg, false), Drain);
        cursor.finish_drain(Ok(vec![json!({"update_id": 42})])).unwrap();
        assert_eq!(cursor.next_request(&cfg, false), Poll(43, 25));
        cursor.advance(&json!({"update_id": 44}));
        assert_eq!(cursor.next_request(&cfg, false), Poll(45, 25));
        cfg.enabled = false;
        assert_eq!(cursor.next_request(&cfg, false), Wait);
        cfg.enabled = true;
        assert_eq!(cursor.next_request(&cfg, false), Drain);
        cursor.finish_drain(Ok(vec![])).unwrap();
        assert_eq!(cursor.next_request(&cfg, false), Poll(45, 25));
        assert!(poll_is_current(&cfg, cursor.token()));
        assert!(!poll_is_current(&TelegramSettings::default(), cursor.token()));
        cfg.bot_token = Some("different".into());
        assert!(!poll_is_current(&cfg, cursor.token()));
        assert_eq!(cursor.next_request(&cfg, false), Drain);
        assert!(poll_is_current(&cfg, cursor.token()));
        assert_eq!(cursor.next_request(&cfg, true), Poll(0, 5));
        assert_eq!(cursor.next_request(&cfg, false), Drain);
        cursor.finish_drain(Ok(vec![])).unwrap();
        assert_eq!(cursor.next_request(&cfg, false), Poll(0, 25));
    }

    #[test]
    fn scrub_token_covers_plain_encoded_short_and_empty_tokens() {
        let secret = FIXTURE_TOKEN.split_once(':').unwrap().1;
        for text in [format!("GET /bot{FIXTURE_TOKEN}/getMe"), format!("GET /bot123456%3A{secret}/getMe")] {
            let scrubbed = scrub_token(FIXTURE_TOKEN, &text);
            assert!(!scrubbed.contains(secret) && scrubbed.contains("[REDACTED_BOT_TOKEN]") && scrubbed.ends_with("/getMe"), "{scrubbed}");
        }
        // A secret too short to be one is matched only together with its bot id.
        assert_eq!(scrub_token("1:ab", "about bot1:ab"), "about bot[REDACTED_BOT_TOKEN]");
        for token in ["", "  "] { assert_eq!(scrub_token(token, "Bad Request"), "Bad Request"); }
    }

    #[test]
    fn api_error_detail_scrubs_before_cutting() {
        let secret = FIXTURE_TOKEN.split_once(':').unwrap().1;
        // The cut at 120 falls inside the secret.
        let reply = json!({ "ok": false, "description": format!("{}{FIXTURE_TOKEN} tail", "x".repeat(105)) });
        let detail = api_error_detail(FIXTURE_TOKEN, &reply);
        assert_eq!(detail.chars().count(), 120);
        assert!(!detail.contains(&secret[..4]), "{detail}");

        let reply = json!({ "ok": false, "description": "Bad Request: chat not found" });
        assert_eq!(api_error_detail(FIXTURE_TOKEN, &reply), "Bad Request: chat not found");
        for reply in [Value::Null, json!({ "ok": false }), json!({ "description": 7 })] {
            assert_eq!(api_error_detail(FIXTURE_TOKEN, &reply), "no description");
        }
    }

    #[test]
    fn parse_updates_accepts_only_a_successful_array() {
        let updates = json!([{ "update_id": 1 }, { "update_id": 2 }]);
        assert_eq!(parse_updates(FIXTURE_TOKEN, json!({ "ok": true, "result": updates })).unwrap().len(), 2);
        assert!(parse_updates(FIXTURE_TOKEN, json!({ "ok": true, "result": [] })).unwrap().is_empty());

        let failed = json!({ "ok": false, "description": format!("Conflict for {FIXTURE_TOKEN}"), "result": [] });
        let err = parse_updates(FIXTURE_TOKEN, failed).unwrap_err();
        assert!(err.contains("Conflict for ") && !err.contains(FIXTURE_TOKEN), "{err}");
        for bad in [json!({ "result": [] }), json!({ "ok": "true", "result": [] }), json!({ "ok": true, "result": {} }), json!({ "ok": true }), json!([])] {
            assert!(parse_updates(FIXTURE_TOKEN, bad.clone()).is_err(), "{bad}");
        }
    }
}
