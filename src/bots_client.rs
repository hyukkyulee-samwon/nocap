#![allow(dead_code)]

use crate::advisor;
use crate::models::{ProviderKind, TelegramSettings};
use crate::telegram::{
    BotTelegramCallback, bot_run_callback_data, escape_html, is_authorized_remote_command,
    needs_you_callback_data, parse_bot_callback_data, quick_actions_keyboard, truncate_html_safe,
};
use crate::vault::redact_secrets_in_text;
use chrono::{DateTime, Datelike, Local, Utc, Weekday};
use reqwest::{Client, StatusCode, Url};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};
use std::{fmt::Write as _, path::Path, sync::OnceLock, time::Duration};

const DEFAULT_PORT: u16 = 4747;
const MAX_CLI_SUMMARY_CHARS: usize = 280;
const MAX_CLI_DIFF_CHARS: usize = 600;
const MAX_TG_SUMMARY_CHARS: usize = 200;
const MAX_TG_DIFF_CHARS: usize = 260;
const VERSION_DRIFT_GRACE: Duration = Duration::from_millis(150);

/// Client for the local daemon only. `HTTP_PROXY` and system proxies must never carry loopback traffic.
pub(super) fn loopback_http() -> &'static Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(12))
            .connect_timeout(Duration::from_secs(6))
            .build()
            .expect("failed to build loopback HTTP client")
    })
}

pub fn parse_loopback_base_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let parsed = Url::parse(trimmed).ok()?;
    if parsed.scheme() != "http"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || (parsed.path() != "/" && !parsed.path().is_empty())
    {
        return None;
    }
    let is_loopback = match parsed.host()? {
        url::Host::Domain(d) => d.eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(ip) => ip == std::net::Ipv4Addr::LOCALHOST,
        url::Host::Ipv6(ip) => ip == std::net::Ipv6Addr::LOCALHOST,
    };
    if !is_loopback {
        return None;
    }
    Some(parsed.as_str().trim_end_matches('/').to_owned())
}

pub fn daemon_base_url() -> String {
    if let Ok(override_url) = std::env::var("NOCAP_BOTS_API_URL")
        && let Some(valid) = parse_loopback_base_url(&override_url)
    {
        return valid;
    }
    let port = std::env::var("NOCAP_PORT")
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_PORT);
    format!("http://127.0.0.1:{port}")
}

fn pick<'a>(ko: bool, k: &'a str, e: &'a str) -> &'a str {
    if ko { k } else { e }
}

fn is_ko(lang: &str) -> bool {
    lang.eq_ignore_ascii_case("ko")
}

fn is_daemon_unreachable(err: &reqwest::Error) -> bool {
    err.is_connect() && !err.is_timeout()
}

fn format_daemon_error(base_url: &str, err: reqwest::Error, ko: bool) -> String {
    if is_daemon_unreachable(&err) {
        if ko {
            format!(
                "로컬 nocap 데몬({base_url})에 연결할 수 없습니다. 먼저 nocap 앱 또는 서버를 실행해 주세요."
            )
        } else {
            format!(
                "Could not connect to local nocap daemon ({base_url}). Start nocap.app or the `nocap` server first."
            )
        }
    } else {
        let clean = err.without_url();
        if ko {
            format!("로컬 데몬 요청 실패: {clean}")
        } else {
            format!("Local daemon request failed: {clean}")
        }
    }
}

fn bots_url(base_url: &str, segments: &[&str]) -> Result<Url, String> {
    let mut url = Url::parse(base_url).map_err(|_| "Invalid local daemon base URL".to_owned())?;
    {
        let mut path = url
            .path_segments_mut()
            .map_err(|_| "Invalid local daemon HTTP URL".to_owned())?;
        path.extend(["api", "bots"]);
        path.extend(segments.iter().copied());
    }
    Ok(url)
}

fn format_daemon_version_drift_note(cli_version: &str, health_json: &Value) -> Option<String> {
    if let Some(app) = health_json.get("app").and_then(Value::as_str)
        && app != "nocap"
    {
        return None;
    }
    let raw_daemon = health_json.get("version").and_then(Value::as_str)?.trim();
    let clean_daemon = sanitize_and_truncate(raw_daemon, 48);
    let daemon_ver = clean_daemon.trim_start_matches('v').trim();
    let cli_ver = cli_version.trim().trim_start_matches('v').trim();
    if daemon_ver.is_empty() || cli_ver.is_empty() || daemon_ver == cli_ver {
        return None;
    }
    Some(format!(
        "note: nocap CLI v{cli_ver} talking to daemon v{daemon_ver} — re-link or restart nocap.app if needed"
    ))
}

async fn check_daemon_version_drift_at(client: &Client, base_url: &str) -> Option<String> {
    let resp = client
        .get(format!("{base_url}/api/health"))
        .timeout(Duration::from_millis(1200))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val = resp.json::<Value>().await.ok()?;
    format_daemon_version_drift_note(env!("CARGO_PKG_VERSION"), &val)
}

/// Runs `command` with the version check beside it. A failed check is dropped, and a slow one
/// delays the finished command by at most `VERSION_DRIFT_GRACE`.
async fn with_version_drift_note<T>(
    client: &Client,
    base_url: &str,
    command: impl Future<Output = T>,
) -> (T, Option<String>) {
    let (client, base_url) = (client.clone(), base_url.to_owned());
    let drift =
        tokio::spawn(async move { check_daemon_version_drift_at(&client, &base_url).await });
    let outcome = command.await;
    let note = tokio::time::timeout(VERSION_DRIFT_GRACE, drift).await;
    (outcome, note.ok().and_then(Result::ok).flatten())
}

async fn decode_http_error(resp: reqwest::Response, ko: bool) -> String {
    let status = resp.status();
    let raw = resp.text().await.unwrap_or_default();
    let msg = serde_json::from_str::<Value>(&raw)
        .ok()
        .and_then(|v| {
            v.get("error")
                .or_else(|| v.get("message"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| raw.trim().to_owned());
    let safe_msg = sanitize_and_truncate(&msg, 200);
    if safe_msg.is_empty() {
        format!("HTTP {status}")
    } else if ko {
        format!("HTTP {status} · {safe_msg}")
    } else {
        format!("HTTP {status}: {safe_msg}")
    }
}

/// Why a bot's work was not merged, in the words of `botWorktreeError` in the web UI.
fn refused_merge_text(raw: &str, ko: bool) -> Option<String> {
    let (code, detail) = raw.split_once(": ").unwrap_or((raw, ""));
    let named = |name: &str| (!name.is_empty() && name != "[path]").then(|| name.to_owned());
    if code == "base_branch_not_checked_out" {
        let base = detail.strip_prefix("check out ").and_then(|s| s.strip_suffix(" first")).and_then(named);
        return Some(match base {
            Some(base) if ko => format!("먼저 {base} 브랜치를 체크아웃해 주세요."),
            Some(base) => format!("Check out {base} first."),
            None => pick(ko, "기준 브랜치를 먼저 체크아웃해 주세요.", "Check out the base branch first.").into(),
        });
    }
    let text = match code {
        "base_branch_unknown" => pick(ko,
            "이 작업이 시작된 브랜치를 알 수 없어 병합하지 않았습니다. 브랜치는 그대로 있으니 Git에서 직접 병합해 주세요.",
            "Not merged: nocap does not know which branch this work was started from. The branch is still there; merge it yourself with git."),
        "invalid_base_branch" => pick(ko,
            "병합 대상 브랜치가 올바르지 않아 병합하지 않았습니다. Git에서 대상 브랜치를 확인해 주세요.",
            "Not merged: invalid destination branch. Check the branch in Git."),
        "base_dirty" if detail == "git status failed" => pick(ko,
            "병합 대상 브랜치의 상태를 확인하지 못해 병합하지 않았습니다. Git 상태를 확인한 뒤 다시 시도해 주세요.",
            "Not merged: could not check the destination. Check git status and retry."),
        "base_dirty" => pick(ko,
            "병합하지 않았습니다. 병합 대상 브랜치를 체크아웃한 폴더에서 변경 사항을 커밋하거나 스태시한 뒤 다시 시도해 주세요.",
            "Not merged: commit or stash changes where the destination branch is checked out, then retry."),
        "would_overwrite_ignored" => pick(ko,
            "병합하지 않았습니다. 원본 폴더의 Git 무시 파일을 덮어쓰게 됩니다. 파일을 옮기거나 이름을 바꾼 뒤 다시 시도해 주세요.",
            "Not merged: it would overwrite git-ignored files in your folder. Move or rename them, then retry."),
        "merge_abort_failed" => pick(ko,
            "Git이 병합을 중단하지 못했습니다. 다시 시도하기 전에 병합 대상 폴더에서 git status를 실행해 주세요.",
            "Git could not abort the merge. Run git status in the destination folder before retrying."),
        "merge_conflict" => pick(ko,
            "충돌이 있어 병합을 취소했습니다. Git에서 충돌을 해결한 뒤 다시 시도해 주세요.",
            "Merge canceled. Resolve the conflicts in Git and retry."),
        "merge_signing_failed" => pick(ko,
            "병합 커밋에 서명하지 못해 병합하지 않았습니다. GPG 설정을 확인하거나 터미널에서 병합해 주세요.",
            "Not merged: the merge commit could not be signed. Check your GPG setup, or merge in a terminal."),
        "merge_failed" => pick(ko,
            "병합하지 못했습니다. Git 상태를 확인하거나 터미널에서 병합해 주세요.",
            "Merge failed. Check git status or merge in a terminal."),
        "worktree_sensitive_commit" => pick(ko,
            "민감 파일을 변경한 커밋이 있어 병합하지 않았습니다. 워크트리에서 커밋 내역을 확인해 주세요.",
            "Merge stopped because a commit changed a sensitive file. Review the worktree history."),
        "worktree_sensitive_only" => pick(ko,
            "민감 파일만 남아 병합하지 않았습니다. 워크트리에서 직접 확인해 주세요.",
            "Not merged: only sensitive files remain. Review them in the worktree."),
        "worktree_dirty" => pick(ko,
            "병합하지 않았습니다. 워크트리의 Git 상태와 변경 사항을 확인한 뒤 다시 시도해 주세요.",
            "Not merged. Check git status and review the worktree changes before retrying."),
        "worktree_autocommit_failed" => pick(ko,
            "변경 사항을 자동으로 커밋하지 못해 병합하지 않았습니다. 워크트리에서 직접 커밋한 뒤 다시 시도해 주세요.",
            "Not merged: automatic commit failed. Commit the changes in the worktree and retry."),
        "tampered_worktree_gitfile" => pick(ko,
            "워크트리의 Git 정보가 바뀌어 있어 병합하지 않고 워크트리와 브랜치를 삭제했습니다.",
            "Not merged: the worktree's Git metadata had been changed, so nocap deleted the worktree and its branch."),
        "not_a_nocap_worktree" => pick(ko,
            "nocap 워크트리인지 확인할 수 없어 병합하지 않았습니다. Git에서 브랜치를 확인해 주세요.",
            "Not merged: could not verify the nocap worktree. Check the branch in Git."),
        "worktree_not_found" | "cwd_not_found" => pick(ko,
            "워크트리 폴더를 찾지 못해 병합하지 않았습니다. Git에서 브랜치를 확인해 주세요.",
            "Not merged: worktree folder not found. Check the branch in Git."),
        "worktree_create_failed" => pick(ko,
            "임시 워크트리를 만들지 못해 병합하지 않았습니다. 폴더 권한과 디스크 공간을 확인해 주세요.",
            "Not merged: could not create a temporary worktree. Check folder permissions and disk space."),
        "not_a_git_repo" | "git_repo_has_no_commits" => pick(ko,
            "병합할 저장소나 커밋을 찾지 못했습니다. Git에서 저장소와 커밋을 확인해 주세요.",
            "Not merged: check that the folder is a Git repository with commits."),
        "git_unavailable" => pick(ko,
            "Git을 사용할 수 없어 병합하지 않았습니다. Git이 정상적으로 실행되는지 확인한 뒤 다시 시도해 주세요.",
            "Not merged: Git is unavailable. Check that Git runs and retry."),
        "worktree_inspection_failed" => pick(ko,
            "워크트리 상태를 확인하지 못해 병합하지 않았습니다. Git 상태를 확인한 뒤 다시 시도해 주세요.",
            "Not merged: could not inspect the worktree. Check git status and retry."),
        _ => return None,
    };
    // The daemon may put [path] in place of a nested path and the punctuation after it.
    let files = matches!(code, "merge_conflict" | "would_overwrite_ignored")
        .then(|| [" merge aborted", " nothing was merged"].iter().find_map(|end| detail.split_once(end)).map_or(detail, |(files, _)| files))
        .and_then(|files| named(files.trim_end_matches(';')));
    Some(match files {
        Some(files) => format!("{text} · {files}"),
        None => text.to_owned(),
    })
}

/// Redacts secrets via Vault patterns, strips control characters, and truncates
/// on a safe UTF-8 scalar boundary.
pub fn sanitize_and_truncate(raw: &str, max_chars: usize) -> String {
    if raw.is_empty() || max_chars == 0 {
        return String::new();
    }
    let (redacted, _) = redact_secrets_in_text(raw);
    let cleaned: String = redacted
        .into_chars()
        .filter(|&ch| ch == '\n' || ch == '\t' || !ch.is_control())
        .collect();
    let trimmed = cleaned.trim();
    match trimmed.char_indices().nth(max_chars) {
        Some((idx, _)) => format!("{}…", trimmed[..idx].trim_end()),
        None => trimmed.to_owned(),
    }
}

/// Projects `cwd` safely: folder basename only for remote Telegram surfaces,
/// or `~/...` home-collapsed path for local CLI output.
pub fn project_cwd_safe(cwd: &str, basename_only: bool) -> String {
    let safe = sanitize_and_truncate(cwd, 240);
    if safe.is_empty() {
        return "—".to_owned();
    }
    if basename_only {
        return Path::new(&safe)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&safe)
            .to_owned();
    }
    if let Some(home) = dirs::home_dir()
        && let Some(home_str) = home.to_str().filter(|s| !s.is_empty())
        && let Some(rest) = safe.strip_prefix(home_str)
    {
        if rest.is_empty() {
            return "~".to_owned();
        }
        if rest.starts_with('/') {
            return format!("~{rest}");
        }
    }
    safe
}

fn redact_json_value(val: &mut Value) {
    match val {
        Value::String(s) => {
            let (cleaned, hits) = redact_secrets_in_text(s);
            if hits > 0 {
                *s = cleaned;
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_json_value(item);
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                redact_json_value(v);
            }
        }
        _ => {}
    }
}

fn to_redacted_pretty_json<T: Serialize>(value: &T) -> Result<String, String> {
    let mut raw = serde_json::to_value(value).map_err(|e| format!("JSON encoding failed: {e}"))?;
    redact_json_value(&mut raw);
    serde_json::to_string_pretty(&raw).map_err(|e| format!("JSON formatting failed: {e}"))
}

// ============================================================================
// Canonical Wire DTOs (Contract #11 & #30 §0)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotPermissionMode {
    #[default]
    ReadOnly,
    WorktreeWrite,
}

impl BotPermissionMode {
    pub fn label(self, ko: bool) -> &'static str {
        match (self, ko) {
            (Self::ReadOnly, true) => "읽기 전용",
            (Self::ReadOnly, false) => "READ-ONLY",
            (Self::WorktreeWrite, true) => "격리 워크트리",
            (Self::WorktreeWrite, false) => "WORKTREE",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BotScheduleKind {
    Cron { expr: String },
    Interval { every_mins: u32 },
    #[default]
    ManualOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveHours {
    pub start_hour: u8,
    pub end_hour: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BotSchedule {
    pub schedule: BotScheduleKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_hours: Option<ActiveHours>,
    pub timezone: String,
    pub catch_up_missed: bool,
}

impl Default for BotSchedule {
    fn default() -> Self {
        Self {
            schedule: BotScheduleKind::ManualOnly,
            active_hours: None,
            timezone: "local".to_owned(),
            catch_up_missed: true,
        }
    }
}

impl BotSchedule {
    pub fn summary(&self, ko: bool) -> String {
        let base = match &self.schedule {
            BotScheduleKind::Cron { expr } => format!("cron `{expr}`"),
            BotScheduleKind::Interval { every_mins } => {
                if ko {
                    format!("{every_mins}분마다")
                } else {
                    format!("every {every_mins}m")
                }
            }
            BotScheduleKind::ManualOnly => pick(ko, "수동 전용", "manual only").to_owned(),
        };
        match self.active_hours {
            Some(ah) => format!("{base} ({:02}:00–{:02}:00 {})", ah.start_hour, ah.end_hour, self.timezone),
            None => base,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QuotaTriggerMode {
    #[default]
    ScheduleOnly,
    #[serde(rename = "idle_5h", alias = "idle5h")]
    Idle5h,
    ExpiringBankedReset {
        within_hours: u32,
    },
    ExpiringApiCredit {
        within_days: u32,
        min_remaining_usd: f64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuotaGatePolicy {
    pub max_quota_age_secs: u64,
    pub min_surplus_pct: f64,
    pub safety_margin_pct: f64,
    pub require_5h_headroom_pct: f64,
    pub trigger: QuotaTriggerMode,
    pub max_runs_per_day: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_daily_spend_usd: Option<f64>,
    pub allow_manual_accounts: bool,
}

impl Default for QuotaGatePolicy {
    fn default() -> Self {
        Self {
            max_quota_age_secs: 900,
            min_surplus_pct: 15.0,
            safety_margin_pct: 10.0,
            require_5h_headroom_pct: 10.0,
            trigger: QuotaTriggerMode::ScheduleOnly,
            max_runs_per_day: 6,
            max_daily_spend_usd: None,
            allow_manual_accounts: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotStatus {
    #[default]
    Idle,
    Running,
    Paused,
    BlockedByGate,
    NeedsYou,
    Error,
}

impl BotStatus {
    pub fn label(self, ko: bool) -> &'static str {
        match (self, ko) {
            (Self::Idle, true) => "대기",
            (Self::Idle, false) => "idle",
            (Self::Running, true) => "실행 중",
            (Self::Running, false) => "running",
            (Self::Paused, true) => "일시정지",
            (Self::Paused, false) => "paused",
            (Self::BlockedByGate, true) => "게이트 보류",
            (Self::BlockedByGate, false) => "blocked by gate",
            (Self::NeedsYou, true) => "결정 대기",
            (Self::NeedsYou, false) => "needs you",
            (Self::Error, true) => "오류",
            (Self::Error, false) => "error",
        }
    }

    pub fn tg_icon(self) -> &'static str {
        match self {
            Self::Idle => "🟢",
            Self::Running => "🟠",
            Self::Paused => "⏸️",
            Self::BlockedByGate => "🟡",
            Self::NeedsYou => "📬",
            Self::Error => "🔴",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotRunOutcome {
    Success,
    NeedsYou,
    SkippedByGate,
    #[default]
    Failed,
    TimedOut,
    Cancelled,
}

impl BotRunOutcome {
    pub fn label(self, ko: bool) -> &'static str {
        match (self, ko) {
            (Self::Success, true) => "성공",
            (Self::Success, false) => "success",
            (Self::NeedsYou, true) => "결정 필요",
            (Self::NeedsYou, false) => "needs-you",
            (Self::SkippedByGate, true) => "게이트 보류",
            (Self::SkippedByGate, false) => "skipped by gate",
            (Self::Failed, true) => "실패",
            (Self::Failed, false) => "failed",
            (Self::TimedOut, true) => "시간 초과",
            (Self::TimedOut, false) => "timed out",
            (Self::Cancelled, true) => "취소됨",
            (Self::Cancelled, false) => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotRunTrigger {
    Scheduled,
    CatchUp,
    #[default]
    Manual,
    DryRun,
}

impl BotRunTrigger {
    pub fn label(self, ko: bool) -> &'static str {
        match (self, ko) {
            (Self::Scheduled, true) => "스케줄",
            (Self::Scheduled, false) => "scheduled",
            (Self::CatchUp, true) => "슬립 보충(1회)",
            (Self::CatchUp, false) => "catch-up",
            (Self::Manual, true) => "수동",
            (Self::Manual, false) => "manual",
            (Self::DryRun, true) => "시뮬레이션",
            (Self::DryRun, false) => "dry-run",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NeedsYouStatus {
    #[default]
    Pending,
    Resolved,
    Dismissed,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GateDenyReason {
    QuotaDepletedOrBankedTrap,
    BelowProtectedCapacity,
    StaleQuota,
    UnknownQuota,
    Session5hHeadroomLow,
    TriggerConditionUnmet,
    OutsideActiveHours,
    DailyRunCapReached,
    DailySpendCapReached,
    AlreadyRunning,
    InBackoff,
    BotDisabled,
    NoMatchingAccounts,
    Other(String),
}

impl GateDenyReason {
    pub fn from_wire_str(raw: &str) -> Self {
        match raw.trim() {
            "quota_depleted_or_banked_trap" => Self::QuotaDepletedOrBankedTrap,
            "below_protected_capacity" => Self::BelowProtectedCapacity,
            "stale_quota" => Self::StaleQuota,
            "unknown_quota" => Self::UnknownQuota,
            "session_5h_headroom_low" | "session5h_headroom_low" => Self::Session5hHeadroomLow,
            "trigger_condition_unmet" => Self::TriggerConditionUnmet,
            "outside_active_hours" => Self::OutsideActiveHours,
            "daily_run_cap_reached" => Self::DailyRunCapReached,
            "daily_spend_cap_reached" => Self::DailySpendCapReached,
            "already_running" => Self::AlreadyRunning,
            "in_backoff" => Self::InBackoff,
            "bot_disabled" => Self::BotDisabled,
            "no_matching_accounts" => Self::NoMatchingAccounts,
            other => Self::Other(other.to_owned()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::QuotaDepletedOrBankedTrap => "quota_depleted_or_banked_trap",
            Self::BelowProtectedCapacity => "below_protected_capacity",
            Self::StaleQuota => "stale_quota",
            Self::UnknownQuota => "unknown_quota",
            Self::Session5hHeadroomLow => "session_5h_headroom_low",
            Self::TriggerConditionUnmet => "trigger_condition_unmet",
            Self::OutsideActiveHours => "outside_active_hours",
            Self::DailyRunCapReached => "daily_run_cap_reached",
            Self::DailySpendCapReached => "daily_spend_cap_reached",
            Self::AlreadyRunning => "already_running",
            Self::InBackoff => "in_backoff",
            Self::BotDisabled => "bot_disabled",
            Self::NoMatchingAccounts => "no_matching_accounts",
            Self::Other(s) => s.as_str(),
        }
    }

    pub fn describe(&self, ko: bool) -> String {
        match (self, ko) {
            (Self::QuotaDepletedOrBankedTrap, true) => {
                "남은 한도 1% 이하".into()
            }
            (Self::QuotaDepletedOrBankedTrap, false) => {
                "1% quota or less remaining".into()
            }
            (Self::BelowProtectedCapacity, true) => {
                "보호 용량(Protected Capacity) + 안전 마진 이상의 잉여 쿼터 부족".into()
            }
            (Self::BelowProtectedCapacity, false) => {
                "Surplus quota below Protected Capacity + safety margin".into()
            }
            (Self::StaleQuota, _) => pick(ko,
                "쿼터 정보가 오래되었습니다. 실제 실행 시 먼저 쿼터를 새로고침한 뒤 다시 확인합니다.",
                "Quota data is stale. A real run refreshes quota first, then checks again.",
            ).into(),
            (Self::UnknownQuota, true) => "쿼터 잔여량을 확인할 수 없음".into(),
            (Self::UnknownQuota, false) => "Quota remaining percentage is unknown".into(),
            (Self::Session5hHeadroomLow, true) => "5시간 세션 창 여유량 부족".into(),
            (Self::Session5hHeadroomLow, false) => "5h session window headroom is too low".into(),
            (Self::TriggerConditionUnmet, true) => "쿼터 트리거 발동 조건 미충족".into(),
            (Self::TriggerConditionUnmet, false) => "Quota trigger condition not met".into(),
            (Self::OutsideActiveHours, true) => "허용된 활성 시간대(Active Hours) 외 시간".into(),
            (Self::OutsideActiveHours, false) => "Outside configured active hours".into(),
            (Self::DailyRunCapReached, true) => "일일 최대 실행 횟수 도달".into(),
            (Self::DailyRunCapReached, false) => "Daily run cap reached".into(),
            (Self::DailySpendCapReached, true) => "일일 최대 예상 비용 한도 도달".into(),
            (Self::DailySpendCapReached, false) => "Daily spend cap reached".into(),
            (Self::AlreadyRunning, true) => "이미 실행 중".into(),
            (Self::AlreadyRunning, false) => "Bot is already running".into(),
            (Self::InBackoff, true) => "연속 실패 백오프 대기 중".into(),
            (Self::InBackoff, false) => "Waiting in failure backoff window".into(),
            (Self::BotDisabled, true) => "봇이 일시정지(비활성화) 상태".into(),
            (Self::BotDisabled, false) => "Bot is paused / disabled".into(),
            (Self::NoMatchingAccounts, true) => "조건에 맞는 활성 계정이 없음".into(),
            (Self::NoMatchingAccounts, false) => "No matching enabled accounts found".into(),
            (Self::Other(s), _) => sanitize_and_truncate(s, 120),
        }
    }
}

impl Serialize for GateDenyReason {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for GateDenyReason {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let val = Value::deserialize(deserializer)?;
        if let Some(s) = val.as_str() {
            return Ok(Self::from_wire_str(s));
        }
        if let Some(obj) = val.as_object()
            && let Some(first_key) = obj.keys().next()
        {
            return Ok(Self::from_wire_str(first_key));
        }
        Err(serde::de::Error::custom("expected GateDenyReason string"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BotSpec {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub cwd: String,
    pub prompt: String,
    pub permission_mode: BotPermissionMode,
    pub schedule: BotSchedule,
    pub gate: QuotaGatePolicy,
    pub timeout_secs: u64,
    pub max_output_bytes: usize,
    pub notify_on_success: bool,
    pub notify_on_needs_you: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Default for BotSpec {
    fn default() -> Self {
        let now = Utc::now();
        Self {
            id: String::new(),
            name: String::new(),
            description: None,
            template_id: None,
            enabled: true,
            provider: None,
            account_id: None,
            model: None,
            cwd: String::new(),
            prompt: String::new(),
            permission_mode: BotPermissionMode::ReadOnly,
            schedule: BotSchedule::default(),
            gate: QuotaGatePolicy::default(),
            timeout_secs: 300,
            max_output_bytes: 65_536,
            notify_on_success: false,
            notify_on_needs_you: true,
            created_at: now,
            updated_at: now,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BotView {
    pub spec: BotSpec,
    pub status: BotStatus,
    pub next_run_at: Option<DateTime<Utc>>,
    pub last_run_at: Option<DateTime<Utc>>,
    pub last_outcome: Option<BotRunOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub runs_today: u32,
    pub spend_today_usd: f64,
    pub consecutive_failures: u32,
    pub backoff_until: Option<DateTime<Utc>>,
    pub pending_needs_you_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_gate_denial: Option<GateDenyReason>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BotsListResponse {
    pub bots: Vec<BotView>,
    pub active_run_count: usize,
    pub pending_needs_you_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateCandidateEval {
    pub account_id: String,
    pub label: String,
    pub provider: ProviderKind,
    pub remaining_pct: Option<f64>,
    #[serde(default)]
    pub protected_pct: f64,
    #[serde(default)]
    pub safety_margin_pct: f64,
    pub surplus_pct: Option<f64>,
    pub session_5h_remaining_pct: Option<f64>,
    pub quota_age_secs: Option<i64>,
    pub admitted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny_reason: Option<GateDenyReason>,
    #[serde(default)]
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateDecision {
    pub admitted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny_reason: Option<GateDenyReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_account_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_provider: Option<ProviderKind>,
    #[serde(default)]
    pub candidates: Vec<GateCandidateEval>,
    pub evaluated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DryRunResponse {
    #[serde(flatten)]
    pub gate: GateDecision,
    #[serde(default)]
    pub next_scheduled_runs: Vec<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BotRunRecord {
    pub id: String,
    pub bot_id: String,
    pub bot_name: String,
    pub trigger: BotRunTrigger,
    pub outcome: BotRunOutcome,
    pub provider: Option<ProviderKind>,
    pub account_id: Option<String>,
    pub account_label: Option<String>,
    pub model: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub duration_ms: Option<u64>,
    pub exit_code: Option<i32>,
    pub summary: String,
    pub output_redacted: String,
    pub diff_redacted: Option<String>,
    pub worktree_path: Option<String>,
    pub worktree_branch: Option<String>,
    pub redactions_applied: usize,
    pub est_cost_usd: Option<f64>,
    pub needs_you_id: Option<String>,
    pub gate_decision: Option<GateDecision>,
}

impl Default for BotRunRecord {
    fn default() -> Self {
        Self {
            id: String::new(),
            bot_id: String::new(),
            bot_name: String::new(),
            trigger: BotRunTrigger::Manual,
            outcome: BotRunOutcome::Failed,
            provider: None,
            account_id: None,
            account_label: None,
            model: None,
            started_at: Utc::now(),
            finished_at: None,
            duration_ms: None,
            exit_code: None,
            summary: String::new(),
            output_redacted: String::new(),
            diff_redacted: None,
            worktree_path: None,
            worktree_branch: None,
            redactions_applied: 0,
            est_cost_usd: None,
            needs_you_id: None,
            gate_decision: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BotRunsResponse {
    pub bot_id: String,
    pub runs: Vec<BotRunRecord>,
    pub total: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NeedsYouActionStyle {
    Primary,
    #[default]
    Secondary,
    Danger,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NeedsYouAction {
    pub id: String,
    pub label_en: String,
    pub label_ko: String,
    #[serde(default)]
    pub style: NeedsYouActionStyle,
}

impl NeedsYouAction {
    pub fn label(&self, ko: bool) -> &str {
        if ko && !self.label_ko.trim().is_empty() {
            &self.label_ko
        } else if !self.label_en.trim().is_empty() {
            &self.label_en
        } else {
            &self.id
        }
    }

    pub fn tg_button_text(&self, item: &NeedsYouItem) -> String {
        // Older worktree items still carry a neutral dismiss label.
        if self.id == "dismiss" && let Some(label) = item.confirm_label(&self.id, true) {
            return label.to_owned();
        }
        let icon = match self.style {
            NeedsYouActionStyle::Primary => "✅ ",
            NeedsYouActionStyle::Danger => "🗑️ ",
            NeedsYouActionStyle::Secondary => "• ",
        };
        let label = sanitize_and_truncate(self.label(true), 24);
        format!("{icon}{label}")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NeedsYouItem {
    pub id: String,
    pub bot_id: String,
    pub bot_name: String,
    pub run_id: String,
    pub provider: ProviderKind,
    pub status: NeedsYouStatus,
    pub title: String,
    pub summary: String,
    pub diff_preview: Option<String>,
    pub worktree_branch: Option<String>,
    pub worktree_path: Option<String>,
    pub suggested_actions: Vec<NeedsYouAction>,
    pub created_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
    pub resolved_at: Option<DateTime<Utc>>,
    pub resolved_action: Option<String>,
    pub note: Option<String>,
}

impl NeedsYouItem {
    pub fn has_worktree(&self) -> bool {
        self.worktree_path
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty())
            || self
                .worktree_branch
                .as_deref()
                .is_some_and(|b| !b.trim().is_empty())
    }

    fn confirm_label(&self, action_id: &str, ko: bool) -> Option<&'static str> {
        match action_id {
            "merge_worktree" => Some(pick(ko, "✅ 워크트리 병합", "✅ Merge worktree")),
            "discard_worktree" if self.has_worktree() => Some(pick(ko, "🗑️ 워크트리 폐기", "🗑️ Discard worktree")),
            "dismiss" if self.has_worktree() => Some(pick(ko, "🗑️ 닫고 삭제", "🗑️ Dismiss and delete")),
            _ => None,
        }
    }
}

impl Default for NeedsYouItem {
    fn default() -> Self {
        Self {
            id: String::new(),
            bot_id: String::new(),
            bot_name: String::new(),
            run_id: String::new(),
            provider: ProviderKind::Codex,
            status: NeedsYouStatus::Pending,
            title: String::new(),
            summary: String::new(),
            diff_preview: None,
            worktree_branch: None,
            worktree_path: None,
            suggested_actions: Vec::new(),
            created_at: Utc::now(),
            expires_at: None,
            resolved_at: None,
            resolved_action: None,
            note: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NeedsYouListResponse {
    pub items: Vec<NeedsYouItem>,
    pub pending_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RespondNeedsYouRequest {
    pub action_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RespondNeedsYouResponse {
    #[serde(default = "default_true")]
    pub ok: bool,
    pub item: NeedsYouItem,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotTemplate {
    pub id: String,
    pub name_en: String,
    pub name_ko: String,
    pub summary_en: String,
    pub summary_ko: String,
    pub default_permission: BotPermissionMode,
    pub default_schedule: BotSchedule,
    pub default_gate: QuotaGatePolicy,
    pub prompt_en: String,
    pub prompt_ko: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RunNowRequest {
    pub bypass_schedule: bool,
    pub bypass_gate: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TriggerBotRunResult {
    Started {
        run_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gate: Option<GateDecision>,
    },
    Denied {
        gate: GateDecision,
    },
    AlreadyRunning {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_run_id: Option<String>,
    },
    ConcurrencyLimited,
}

// ============================================================================
// Timestamp & ID Prefix Resolution Helpers
// ============================================================================

fn ko_weekday(wd: Weekday) -> &'static str {
    match wd {
        Weekday::Mon => "월",
        Weekday::Tue => "화",
        Weekday::Wed => "수",
        Weekday::Thu => "목",
        Weekday::Fri => "금",
        Weekday::Sat => "토",
        Weekday::Sun => "일",
    }
}

fn fmt_local_time(dt: DateTime<Utc>, ko: bool) -> String {
    let local: DateTime<Local> = dt.with_timezone(&Local);
    let tz = advisor::local_tz_short_for_offset(local.offset().local_minus_utc());
    if ko {
        format!(
            "{}. {}. ({}) {} {tz}",
            local.month(),
            local.day(),
            ko_weekday(local.weekday()),
            local.format("%H:%M")
        )
    } else {
        format!("{} {tz}", local.format("%a, %b %d, %H:%M"))
    }
}

fn fmt_countdown(dt: DateTime<Utc>, ko: bool) -> String {
    let mins = (dt - Utc::now()).num_minutes();
    if mins <= 0 {
        return pick(ko, "임박", "due now").into();
    }
    let (d, h, m) = (mins / 1440, (mins % 1440) / 60, mins % 60);
    match (ko, d > 0, h > 0) {
        (true, true, _) => format!("{d}일 {h}시간"),
        (true, false, true) => format!("{h}시간 {m}분"),
        (true, false, false) => format!("{m}분"),
        (false, true, _) => format!("{d}d {h}h"),
        (false, false, true) => format!("{h}h {m}m"),
        (false, false, false) => format!("{m}m"),
    }
}

fn short_id(id: &str) -> &str {
    match id.char_indices().nth(8) {
        Some((idx, _)) => &id[..idx],
        None => id,
    }
}

pub fn resolve_bot_id_or_prefix<'a>(
    bots: &'a [BotView],
    query: &str,
    ko: bool,
) -> Result<&'a BotView, String> {
    let q = query.trim();
    if q.is_empty() {
        return Err(pick(ko, "봇 ID 또는 이름을 입력하세요.", "Bot ID or name is required.").into());
    }
    if let Some(exact) = bots.iter().find(|b| b.spec.id == q) {
        return Ok(exact);
    }
    let q_low = q.to_lowercase();
    let by_name: Vec<_> = bots
        .iter()
        .filter(|b| b.spec.name.to_lowercase() == q_low)
        .collect();
    if by_name.len() == 1 {
        return Ok(by_name[0]);
    }
    if by_name.len() > 1 {
        return Err(pick(
            ko,
            "동일한 이름의 봇이 여러 개 있습니다. 봇 ID를 지정해 주세요.",
            "Multiple bots share that name. Please specify the bot ID.",
        )
        .into());
    }
    let by_prefix: Vec<_> = bots
        .iter()
        .filter(|b| b.spec.id.to_lowercase().starts_with(&q_low))
        .collect();
    match by_prefix.as_slice() {
        [single] => Ok(*single),
        [] => Err(if ko {
            format!("봇 '{q}'을(를) 찾을 수 없습니다.")
        } else {
            format!("Bot '{q}' not found.")
        }),
        _ => Err(if ko {
            format!("접두사 '{q}'와 일치하는 봇이 여러 개입니다. 더 긴 ID를 입력하세요.")
        } else {
            format!("Multiple bots match prefix '{q}'. Provide a longer ID.")
        }),
    }
}

pub fn resolve_needs_you_id_or_prefix<'a>(
    items: &'a [NeedsYouItem],
    query: &str,
    ko: bool,
) -> Result<&'a NeedsYouItem, String> {
    let q = query.trim();
    if q.is_empty() {
        return Err(pick(ko, "항목 ID를 입력하세요.", "Needs-You item ID is required.").into());
    }
    if let Some(exact) = items.iter().find(|i| i.id == q) {
        return Ok(exact);
    }
    let q_low = q.to_lowercase();
    let matches: Vec<_> = items
        .iter()
        .filter(|i| i.id.to_lowercase().starts_with(&q_low))
        .collect();
    match matches.as_slice() {
        [single] => Ok(*single),
        [] => Err(if ko {
            format!("결정 대기 항목 '{q}'을(를) 찾을 수 없습니다.")
        } else {
            format!("Needs-You item '{q}' not found.")
        }),
        _ => Err(if ko {
            format!("접두사 '{q}'와 일치하는 항목이 여러 개입니다. 전체 ID를 입력하세요.")
        } else {
            format!("Multiple items match prefix '{q}'. Provide the full item ID.")
        }),
    }
}

pub fn resolve_bot_run_callback<'a>(bots: &'a [BotView], callback_data: &str) -> Option<&'a BotView> {
    match parse_bot_callback_data(callback_data)? {
        BotTelegramCallback::RunBotHash(_) => bots
            .iter()
            .find(|b| bot_run_callback_data(&b.spec.id) == callback_data),
        BotTelegramCallback::RunBotDirect(id) => resolve_bot_id_or_prefix(bots, &id, true).ok(),
        _ => None,
    }
}

const FALLBACK_ACTION_IDS: &[&str] = &[
    "merge_worktree",
    "discard_worktree",
    "acknowledge",
    "dismiss",
    "snooze_4h",
];

pub fn resolve_needs_you_callback<'a>(
    items: &'a [NeedsYouItem],
    callback_data: &str,
) -> Option<(&'a NeedsYouItem, String)> {
    match parse_bot_callback_data(callback_data)? {
        BotTelegramCallback::NeedsYouHash(_) => {
            for item in items {
                let has_wt = item.has_worktree();
                for act in &item.suggested_actions {
                    if (has_wt && act.id == "acknowledge") || act.id.starts_with("confirm:") {
                        continue;
                    }
                    if needs_you_callback_data(&item.id, &act.id) == callback_data {
                        return Some((item, act.id.clone()));
                    }
                }
                for &fallback in FALLBACK_ACTION_IDS {
                    if has_wt && fallback == "acknowledge" {
                        continue;
                    }
                    if needs_you_callback_data(&item.id, fallback) == callback_data {
                        return Some((item, fallback.to_owned()));
                    }
                    if item.confirm_label(fallback, true).is_some() {
                        let confirmed = format!("confirm:{fallback}");
                        if needs_you_callback_data(&item.id, &confirmed) == callback_data {
                            return Some((item, confirmed));
                        }
                    }
                }
            }
            None
        }
        BotTelegramCallback::NeedsYouDirect { item_id, action_id } => {
            let item = resolve_needs_you_id_or_prefix(items, &item_id, true).ok()?;
            Some((item, action_id))
        }
        _ => None,
    }
}

// ============================================================================
// Loopback HTTP Client (`http://127.0.0.1:4747/api/bots*`)
// ============================================================================

pub async fn fetch_bots_list_at(
    client: &Client,
    base_url: &str,
    ko: bool,
) -> Result<BotsListResponse, String> {
    let url = bots_url(base_url, &[])?;
    let resp = client
        .get(url)
        .timeout(Duration::from_secs(6))
        .send()
        .await
        .map_err(|e| format_daemon_error(base_url, e, ko))?;
    if !resp.status().is_success() {
        return Err(decode_http_error(resp, ko).await);
    }
    resp.json::<BotsListResponse>()
        .await
        .map_err(|e| format!("Invalid /api/bots response: {}", e.without_url()))
}

pub async fn fetch_bot_templates_at(
    client: &Client,
    base_url: &str,
    ko: bool,
) -> Result<Vec<BotTemplate>, String> {
    let url = bots_url(base_url, &["templates"])?;
    let resp = client
        .get(url)
        .timeout(Duration::from_secs(6))
        .send()
        .await
        .map_err(|e| format_daemon_error(base_url, e, ko))?;
    if !resp.status().is_success() {
        return Err(decode_http_error(resp, ko).await);
    }
    let val = resp
        .json::<Value>()
        .await
        .map_err(|e| format!("Invalid /api/bots/templates response: {}", e.without_url()))?;
    decode_templates_value(val)
}

fn decode_templates_value(val: Value) -> Result<Vec<BotTemplate>, String> {
    if val.is_array() {
        serde_json::from_value(val).map_err(|e| format!("Invalid templates list: {e}"))
    } else if let Some(arr) = val.get("templates").cloned() {
        serde_json::from_value(arr).map_err(|e| format!("Invalid templates field: {e}"))
    } else {
        Err("Expected array or {templates:[...]} from /api/bots/templates".into())
    }
}

async fn resolve_remote_bot_target(
    client: &Client,
    base_url: &str,
    id_or_prefix: &str,
    ko: bool,
) -> Result<(String, String), String> {
    let list = fetch_bots_list_at(client, base_url, ko).await?;
    let found = resolve_bot_id_or_prefix(&list.bots, id_or_prefix, ko)?;
    Ok((found.spec.id.clone(), found.spec.name.clone()))
}

pub async fn post_bot_dry_run_at(
    client: &Client,
    base_url: &str,
    id_or_prefix: &str,
    ko: bool,
) -> Result<(String, String, DryRunResponse), String> {
    let (bot_id, bot_name) = resolve_remote_bot_target(client, base_url, id_or_prefix, ko).await?;
    let url = bots_url(base_url, &[&bot_id, "dry-run"])?;
    let resp = client
        .post(url)
        .json(&json!({}))
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format_daemon_error(base_url, e, ko))?;
    if !resp.status().is_success() {
        return Err(decode_http_error(resp, ko).await);
    }
    let dry = resp
        .json::<DryRunResponse>()
        .await
        .map_err(|e| format!("Invalid dry-run response: {}", e.without_url()))?;
    Ok((bot_id, bot_name, dry))
}

fn decode_trigger_run_response(status: StatusCode, val: Value) -> Result<TriggerBotRunResult, String> {
    if let Ok(parsed) = serde_json::from_value::<TriggerBotRunResult>(val.clone()) {
        return Ok(parsed);
    }
    if status == StatusCode::CONFLICT {
        let active_run_id = val
            .get("active_run_id")
            .or_else(|| val.get("run_id"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        return Ok(TriggerBotRunResult::AlreadyRunning { active_run_id });
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Ok(TriggerBotRunResult::ConcurrencyLimited);
    }
    let ok_flag = val.get("ok").and_then(Value::as_bool);
    if ok_flag == Some(false)
        && let Some(gate_val) = val.get("gate").cloned()
    {
        let gate: GateDecision =
            serde_json::from_value(gate_val).map_err(|e| format!("Invalid gate payload: {e}"))?;
        return Ok(TriggerBotRunResult::Denied { gate });
    }
    if (status == StatusCode::ACCEPTED || ok_flag == Some(true))
        && let Some(run_id) = val
            .get("run_id")
            .or_else(|| val.pointer("/run/id"))
            .and_then(Value::as_str)
    {
        let gate = val
            .get("gate")
            .cloned()
            .and_then(|g| serde_json::from_value::<GateDecision>(g).ok());
        return Ok(TriggerBotRunResult::Started {
            run_id: run_id.to_owned(),
            gate,
        });
    }
    if let Some(gate_val) = val.get("gate").cloned()
        && let Ok(gate) = serde_json::from_value::<GateDecision>(gate_val)
    {
        if gate.admitted && status == StatusCode::ACCEPTED {
            return Ok(TriggerBotRunResult::Started {
                run_id: val
                    .get("run_id")
                    .and_then(Value::as_str)
                    .unwrap_or("pending")
                    .to_owned(),
                gate: Some(gate),
            });
        }
        return Ok(TriggerBotRunResult::Denied { gate });
    }
    Err("Unrecognized /api/bots/{id}/run response".into())
}

pub async fn post_bot_run_at(
    client: &Client,
    base_url: &str,
    id_or_prefix: &str,
    bypass_schedule: bool,
    ko: bool,
) -> Result<(String, String, TriggerBotRunResult, Value), String> {
    let (bot_id, bot_name) = resolve_remote_bot_target(client, base_url, id_or_prefix, ko).await?;
    let url = bots_url(base_url, &[&bot_id, "run"])?;
    let resp = client
        .post(url)
        .json(&RunNowRequest {
            bypass_schedule,
            bypass_gate: false,
        })
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format_daemon_error(base_url, e, ko))?;
    let status = resp.status();
    if status == StatusCode::CONFLICT || status == StatusCode::TOO_MANY_REQUESTS || status.is_success() {
        let raw = resp.text().await.unwrap_or_default();
        let val = serde_json::from_str::<Value>(&raw).unwrap_or_else(|_| json!({}));
        if let Ok(outcome) = decode_trigger_run_response(status, val.clone()) {
            return Ok((bot_id, bot_name, outcome, val));
        }
        if status == StatusCode::CONFLICT {
            return Ok((
                bot_id,
                bot_name,
                TriggerBotRunResult::AlreadyRunning {
                    active_run_id: None,
                },
                val,
            ));
        }
        let detail = sanitize_and_truncate(
            val.get("error").and_then(Value::as_str).unwrap_or(raw.trim()),
            200,
        );
        return Err(if detail.is_empty() {
            format!("HTTP {status}")
        } else {
            format!("HTTP {status}: {detail}")
        });
    }
    Err(decode_http_error(resp, ko).await)
}

pub async fn fetch_bot_runs_at(
    client: &Client,
    base_url: &str,
    id_or_prefix: &str,
    limit: usize,
    ko: bool,
) -> Result<(String, String, BotRunsResponse), String> {
    let (bot_id, bot_name) = resolve_remote_bot_target(client, base_url, id_or_prefix, ko).await?;
    let clamped = limit.clamp(1, 50);
    let mut url = bots_url(base_url, &[&bot_id, "runs"])?;
    url.query_pairs_mut().append_pair("limit", &clamped.to_string());
    let resp = client
        .get(url)
        .timeout(Duration::from_secs(6))
        .send()
        .await
        .map_err(|e| format_daemon_error(base_url, e, ko))?;
    if !resp.status().is_success() {
        return Err(decode_http_error(resp, ko).await);
    }
    let val = resp
        .json::<Value>()
        .await
        .map_err(|e| format!("Invalid /api/bots/{{id}}/runs response: {}", e.without_url()))?;
    let parsed = if val.is_array() {
        let runs: Vec<BotRunRecord> =
            serde_json::from_value(val).map_err(|e| format!("Invalid runs array: {e}"))?;
        let total = runs.len();
        BotRunsResponse {
            bot_id: bot_id.clone(),
            runs,
            total,
        }
    } else {
        serde_json::from_value::<BotRunsResponse>(val)
            .map_err(|e| format!("Invalid BotRunsResponse: {e}"))?
    };
    Ok((bot_id, bot_name, parsed))
}

pub async fn fetch_needs_you_at(
    client: &Client,
    base_url: &str,
    include_all: bool,
    ko: bool,
) -> Result<NeedsYouListResponse, String> {
    let mut url = bots_url(base_url, &["needs-you"])?;
    url.query_pairs_mut()
        .append_pair("status", if include_all { "all" } else { "pending" });
    let resp = client
        .get(url)
        .timeout(Duration::from_secs(6))
        .send()
        .await
        .map_err(|e| format_daemon_error(base_url, e, ko))?;
    if !resp.status().is_success() {
        return Err(decode_http_error(resp, ko).await);
    }
    resp.json::<NeedsYouListResponse>()
        .await
        .map_err(|e| format!("Invalid /api/bots/needs-you response: {}", e.without_url()))
}

pub async fn post_respond_needs_you_at(
    client: &Client,
    base_url: &str,
    item_id_or_prefix: &str,
    action_id: &str,
    note: Option<String>,
    ko: bool,
) -> Result<RespondNeedsYouResponse, String> {
    let action_trimmed = action_id.trim();
    if action_trimmed.is_empty() {
        return Err(pick(ko, "수행할 액션 ID가 필요합니다.", "Action ID is required.").into());
    }
    let list = fetch_needs_you_at(client, base_url, true, ko).await?;
    let resolved_id = resolve_needs_you_id_or_prefix(&list.items, item_id_or_prefix, ko)?
        .id
        .clone();
    let url = bots_url(base_url, &["needs-you", &resolved_id, "respond"])?;
    let clean_note = note
        .map(|n| sanitize_and_truncate(&n, 500))
        .filter(|s| !s.is_empty());
    let resp = client
        .post(url)
        .json(&RespondNeedsYouRequest {
            action_id: action_trimmed.to_owned(),
            note: clean_note,
        })
        .timeout(Duration::from_secs(180)) // a merge in a large repository, or one that waits for a signature
        .send()
        .await
        .map_err(|e| format_daemon_error(base_url, e, ko))?;
    if !resp.status().is_success() {
        let error = decode_http_error(resp, ko).await;
        let raw = error.split_once(if ko { " · " } else { ": " }).map_or(error.as_str(), |(_, raw)| raw);
        return Err(refused_merge_text(raw, ko).unwrap_or(error));
    }
    let val = resp
        .json::<Value>()
        .await
        .map_err(|e| format!("Invalid respond response: {}", e.without_url()))?;
    if val.get("item").is_some() {
        serde_json::from_value::<RespondNeedsYouResponse>(val)
            .map_err(|e| format!("Invalid RespondNeedsYouResponse: {e}"))
    } else {
        let item: NeedsYouItem =
            serde_json::from_value(val).map_err(|e| format!("Invalid NeedsYouItem: {e}"))?;
        Ok(RespondNeedsYouResponse {
            ok: true,
            item,
            message: None,
        })
    }
}

// ============================================================================
// CLI Formatters (EN / KO + Secret-Safe Truncation)
// ============================================================================

pub fn format_bots_list_text(list: &BotsListResponse, lang: &str) -> String {
    let ko = is_ko(lang);
    if list.bots.is_empty() {
        return if ko {
            "등록된 봇이 없습니다. 대화 중인 에이전트에게 봇 등록을 요청하거나 `nocap bots create < bot.json`을 실행하세요.".into()
        } else {
            "No bots yet. Ask your agent to add a nocap bot or run `nocap bots create < bot.json`.".into()
        };
    }
    let mut out = String::with_capacity(512);
    if ko {
        let _ = writeln!(
            out,
            "nocap 쿼터 게이트 봇 ({}개 · 실행 중 {} · 결정 대기 {})",
            list.bots.len(),
            list.active_run_count,
            list.pending_needs_you_count
        );
    } else {
        let _ = writeln!(
            out,
            "nocap Quota-Gated Bots ({} total · {} running · {} needs-you)",
            list.bots.len(),
            list.active_run_count,
            list.pending_needs_you_count
        );
    }
    for b in &list.bots {
        let prov = b
            .spec
            .provider
            .map_or_else(|| pick(ko, "자동", "auto").to_owned(), |p| p.display_name().to_owned());
        let name = sanitize_and_truncate(&b.spec.name, 64);
        let cwd = project_cwd_safe(&b.spec.cwd, false);
        let _ = writeln!(
            out,
            "• [{}] {} ({}) · {} · {} · {} {}/{} · {}",
            b.status.label(ko),
            name,
            b.spec.id,
            prov,
            b.spec.permission_mode.label(ko),
            pick(ko, "오늘", "today"),
            b.runs_today,
            b.spec.gate.max_runs_per_day,
            b.spec.schedule.summary(ko),
        );
        let mut meta = Vec::new();
        meta.push(format!("cwd={cwd}"));
        if let Some(next) = b.next_run_at {
            meta.push(format!(
                "{}: {}",
                pick(ko, "다음 실행", "next"),
                fmt_local_time(next, ko)
            ));
        }
        if let Some(last) = b.last_run_at {
            let outcome_tag = b
                .last_outcome
                .map(|o| format!(" ({})", o.label(ko)))
                .unwrap_or_default();
            meta.push(format!(
                "{}: {}{outcome_tag}",
                pick(ko, "최근 실행", "last"),
                fmt_local_time(last, ko)
            ));
        }
        if b.pending_needs_you_count > 0 {
            meta.push(if ko {
                format!("결정 대기 {}건", b.pending_needs_you_count)
            } else {
                format!("{} pending decision(s)", b.pending_needs_you_count)
            });
        }
        let _ = writeln!(out, "    {}", meta.join(" · "));
        if let Some(reason) = &b.last_gate_denial {
            let _ = writeln!(
                out,
                "    {}: {}",
                pick(ko, "게이트 보류 사유", "Gate hold"),
                reason.describe(ko)
            );
        }
    }
    out.trim_end().to_owned()
}

pub fn format_bot_templates_text(templates: &[BotTemplate], lang: &str) -> String {
    let ko = is_ko(lang);
    if templates.is_empty() {
        return pick(ko, "사용 가능한 기본 템플릿이 없습니다.", "No built-in bot templates available.").into();
    }
    let mut out = String::with_capacity(512);
    let _ = writeln!(
        out,
        "{} ({})",
        pick(ko, "nocap 내장 쿼터 봇 템플릿", "nocap Built-in Quota Bot Templates"),
        templates.len()
    );
    for t in templates {
        let name = if ko { &t.name_ko } else { &t.name_en };
        let summary = if ko { &t.summary_ko } else { &t.summary_en };
        let _ = writeln!(
            out,
            "• {} [{}] · {} · {} · min_surplus {:.0}%\n    {}",
            sanitize_and_truncate(name, 64),
            t.id,
            t.default_permission.label(ko),
            t.default_schedule.summary(ko),
            t.default_gate.min_surplus_pct,
            sanitize_and_truncate(summary, 200),
        );
    }
    out.trim_end().to_owned()
}

pub fn format_dry_run_text(bot_name: &str, bot_id: &str, dry: &DryRunResponse, lang: &str) -> String {
    let ko = is_ko(lang);
    let mut out = String::with_capacity(512);
    let verdict = if dry.gate.admitted {
        pick(ko, "통과 (ADMITTED)", "ADMITTED")
    } else {
        pick(ko, "차단/보류 (DENIED)", "DENIED")
    };
    let _ = writeln!(
        out,
        "{} — {} ({bot_id}): {verdict}",
        pick(ko, "쿼터 게이트 시뮬레이션", "Quota Gate Dry-Run"),
        sanitize_and_truncate(bot_name, 64)
    );
    if dry.gate.admitted {
        let prov = dry
            .gate
            .selected_provider
            .as_ref()
            .map_or("—", ProviderKind::display_name);
        let acct = dry
            .gate
            .selected_account_label
            .as_deref()
            .or(dry.gate.selected_account_id.as_deref())
            .unwrap_or("—");
        let _ = writeln!(
            out,
            "  {}: {} ({prov})",
            pick(ko, "선택된 계정", "Selected account"),
            sanitize_and_truncate(acct, 64)
        );
    } else if let Some(reason) = &dry.gate.deny_reason {
        let _ = writeln!(
            out,
            "  {}: {}",
            pick(ko, "거부 사유", "Deny reason"),
            reason.describe(ko)
        );
    }
    if !dry.gate.candidates.is_empty() {
        let _ = writeln!(out, "  {}:", pick(ko, "후보 계정 평가", "Candidates"));
        for c in &dry.gate.candidates {
            let status = if c.admitted {
                pick(ko, "통과", "PASS")
            } else {
                pick(ko, "제외", "SKIP")
            };
            let rem = c
                .remaining_pct
                .map(|v| format!("{v:.0}%"))
                .unwrap_or_else(|| "—".into());
            let sur = c
                .surplus_pct
                .map(|v| format!("{v:+.0}%"))
                .unwrap_or_else(|| "—".into());
            let reason = c
                .deny_reason
                .as_ref()
                .map(|r| format!(" · {}", r.describe(ko)))
                .unwrap_or_default();
            let detail = sanitize_and_truncate(&c.detail, 120);
            let detail_part = if detail.is_empty() {
                String::new()
            } else {
                format!(" ({detail})")
            };
            let _ = writeln!(
                out,
                "    - [{status}] {} [{}] · {}: {rem} · {}: {:.0}%+{:.0}% · {}: {sur}{reason}{detail_part}",
                sanitize_and_truncate(&c.label, 48),
                c.provider.display_name(),
                pick(ko, "잔여", "rem"),
                pick(ko, "보호+마진", "prot+margin"),
                c.protected_pct,
                c.safety_margin_pct,
                pick(ko, "잉여", "surplus"),
            );
        }
    }
    if !dry.next_scheduled_runs.is_empty() {
        let next_str: Vec<_> = dry
            .next_scheduled_runs
            .iter()
            .take(3)
            .map(|dt| fmt_local_time(*dt, ko))
            .collect();
        let _ = writeln!(
            out,
            "  {}: {}",
            pick(ko, "다음 예정 시각", "Next scheduled"),
            next_str.join(", ")
        );
    }
    out.trim_end().to_owned()
}

pub fn format_trigger_run_text(
    bot_name: &str,
    bot_id: &str,
    outcome: &TriggerBotRunResult,
    lang: &str,
) -> String {
    let ko = is_ko(lang);
    let safe_name = sanitize_and_truncate(bot_name, 64);
    match outcome {
        TriggerBotRunResult::Started { run_id, gate } => {
            let acct = gate
                .as_ref()
                .and_then(|g| {
                    g.selected_account_label
                        .as_deref()
                        .or(g.selected_account_id.as_deref())
                })
                .map(|a| format!(" · {}", sanitize_and_truncate(a, 48)))
                .unwrap_or_default();
            if ko {
                format!("▶️ 봇 실행 시작됨: {safe_name} ({bot_id}) · run_id={run_id}{acct}")
            } else {
                format!("Started bot run: {safe_name} ({bot_id}) · run_id={run_id}{acct}")
            }
        }
        TriggerBotRunResult::Denied { gate } => {
            let reason = gate
                .deny_reason
                .as_ref()
                .map(|r| r.describe(ko))
                .unwrap_or_else(|| pick(ko, "쿼터 게이트 조건 미충족", "Denied by Quota Gate").into());
            if ko {
                format!("🟡 쿼터 게이트 실행 보류: {safe_name} ({bot_id}) — {reason}")
            } else {
                format!("Blocked by Quota Gate: {safe_name} ({bot_id}) — {reason}")
            }
        }
        TriggerBotRunResult::AlreadyRunning { active_run_id } => {
            let tag = active_run_id
                .as_deref()
                .map(|id| format!(" (run_id={id})"))
                .unwrap_or_default();
            if ko {
                format!("⏳ 이미 실행 중인 봇입니다: {safe_name} ({bot_id}){tag}")
            } else {
                format!("Bot is already running: {safe_name} ({bot_id}){tag}")
            }
        }
        TriggerBotRunResult::ConcurrencyLimited => {
            if ko {
                format!("⏳ 전역 동시 실행 한도에 도달해 실행하지 않았습니다. 다른 봇의 실행이 끝난 뒤 다시 시도해 주세요. {safe_name} ({bot_id})")
            } else {
                format!("Global bot concurrency limit reached: {safe_name} ({bot_id})")
            }
        }
    }
}

pub fn format_bot_runs_text(
    bot_name: &str,
    bot_id: &str,
    resp: &BotRunsResponse,
    lang: &str,
) -> String {
    let ko = is_ko(lang);
    let safe_name = sanitize_and_truncate(bot_name, 64);
    if resp.runs.is_empty() {
        return if ko {
            format!("{safe_name} ({bot_id})의 실행 이력이 없습니다.")
        } else {
            format!("No run history for {safe_name} ({bot_id}).")
        };
    }
    let mut out = String::with_capacity(512);
    let total = resp.total.max(resp.runs.len());
    let _ = writeln!(
        out,
        "{} — {safe_name} ({bot_id}) · {}/{total}",
        pick(ko, "봇 실행 이력", "Bot Run History"),
        resp.runs.len()
    );
    for r in &resp.runs {
        let dur = r
            .duration_ms
            .map(|ms| format!("{:.1}s", ms as f64 / 1000.0))
            .unwrap_or_else(|| "—".into());
        let prov = r.provider.as_ref().map_or("—", ProviderKind::display_name);
        let exit = r
            .exit_code
            .map(|c| format!(" · exit={c}"))
            .unwrap_or_default();
        let red = if r.redactions_applied > 0 {
            if ko {
                format!(" · 시크릿 마스킹 {}건", r.redactions_applied)
            } else {
                format!(" · {} redacted", r.redactions_applied)
            }
        } else {
            String::new()
        };
        let _ = writeln!(
            out,
            "• [{}] {} · {} · {prov} · {dur}{exit}{red} · {}",
            r.outcome.label(ko),
            r.id,
            r.trigger.label(ko),
            fmt_local_time(r.started_at, ko)
        );
        let summary = sanitize_and_truncate(
            if r.summary.trim().is_empty() {
                &r.output_redacted
            } else {
                &r.summary
            },
            MAX_CLI_SUMMARY_CHARS,
        );
        if !summary.is_empty() {
            let _ = writeln!(out, "    {}", summary.replace('\n', " ⏎ "));
        }
        if let Some(branch) = r.worktree_branch.as_deref().filter(|s| !s.is_empty()) {
            let _ = writeln!(
                out,
                "    worktree={} (needs_you={})",
                sanitize_and_truncate(branch, 64),
                r.needs_you_id.as_deref().unwrap_or("—")
            );
        }
    }
    out.trim_end().to_owned()
}

fn needs_you_deadline(item: &NeedsYouItem, dt: DateTime<Utc>, ko: bool) -> String {
    let (cd, tm) = (fmt_countdown(dt, ko), fmt_local_time(dt, ko));
    match (item.status == NeedsYouStatus::Pending && item.has_worktree(), ko) {
        // The countdown of the last minute is a word ("임박" / "due now") that fits neither sentence below.
        (true, _) if (dt - Utc::now()).num_minutes() <= 0 => {
            format!("{} ({tm})", pick(ko, "곧 변경 사항 자동 삭제", "changes about to be deleted"))
        }
        (true, true) => format!("{cd} 뒤 변경 사항 자동 삭제 ({tm})"),
        (true, false) => format!("changes deleted in {cd} ({tm})"),
        (false, true) => format!("{cd} 남음 ({tm})"),
        (false, false) => format!("expires in {cd} ({tm})"),
    }
}

pub fn format_needs_you_text(list: &NeedsYouListResponse, lang: &str) -> String {
    let ko = is_ko(lang);
    if list.items.is_empty() {
        return pick(
            ko,
            "현재 대기 중인 결정 항목(Needs You)이 없습니다.",
            "No Needs-You items in the inbox.",
        )
        .into();
    }
    let mut out = String::with_capacity(512);
    let _ = writeln!(
        out,
        "{} ({}: {})",
        pick(ko, "nocap 내 결정 대기함 (Needs You)", "nocap Needs You Inbox"),
        pick(ko, "대기 중", "pending"),
        list.pending_count
    );
    for item in &list.items {
        let exp = item
            .expires_at
            .map(|dt| format!(" · {}", needs_you_deadline(item, dt, ko)))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "• [{}] {} ({}) · {} [{}]{exp}",
            sanitize_and_truncate(&item.bot_name, 48),
            sanitize_and_truncate(&item.title, 80),
            item.id,
            item.provider.display_name(),
            match item.status {
                NeedsYouStatus::Pending => pick(ko, "대기", "pending"),
                NeedsYouStatus::Resolved => pick(ko, "처리됨", "resolved"),
                NeedsYouStatus::Dismissed => pick(ko, "닫힘", "dismissed"),
                NeedsYouStatus::Expired => pick(ko, "만료", "expired"),
            }
        );
        let summary = sanitize_and_truncate(&item.summary, MAX_CLI_SUMMARY_CHARS);
        if !summary.is_empty() {
            let _ = writeln!(out, "    {}", summary.replace('\n', " ⏎ "));
        }
        if let Some(branch) = item.worktree_branch.as_deref().filter(|s| !s.is_empty()) {
            let _ = writeln!(out, "    branch: {}", sanitize_and_truncate(branch, 80));
        }
        if let Some(diff) = item.diff_preview.as_deref().filter(|s| !s.trim().is_empty()) {
            let _ = writeln!(
                out,
                "    diff: {}",
                sanitize_and_truncate(diff, MAX_CLI_DIFF_CHARS).replace('\n', " ⏎ ")
            );
        }
        if !item.suggested_actions.is_empty() && item.status == NeedsYouStatus::Pending {
            let acts: Vec<_> = item
                .suggested_actions
                .iter()
                .map(|a| format!("`{}` ({})", a.id, sanitize_and_truncate(a.label(ko), 32)))
                .collect();
            let _ = writeln!(
                out,
                "    {}: {} -> `nocap bots respond {} <action_id>`",
                pick(ko, "선택 가능 액션", "Actions"),
                acts.join(", "),
                item.id
            );
        }
    }
    out.trim_end().to_owned()
}

pub fn format_respond_needs_you_text(resp: &RespondNeedsYouResponse, lang: &str) -> String {
    let ko = is_ko(lang);
    let action = resp
        .item
        .resolved_action
        .as_deref()
        .unwrap_or("resolved");
    let extra = resp
        .message
        .as_deref()
        .map(|m| sanitize_and_truncate(m, 200))
        .filter(|s| !s.is_empty())
        .map(|s| format!("\n  {s}"))
        .unwrap_or_default();
    if ko {
        format!(
            "✅ 결정 처리 완료: {} ({}) · 액션=`{}`{extra}",
            sanitize_and_truncate(&resp.item.title, 80),
            resp.item.id,
            sanitize_and_truncate(action, 40)
        )
    } else {
        format!(
            "Resolved Needs-You item: {} ({}) · action=`{}`{extra}",
            sanitize_and_truncate(&resp.item.title, 80),
            resp.item.id,
            sanitize_and_truncate(action, 40)
        )
    }
}

// ============================================================================
// Telegram HTML & 64-Byte-Safe Inline Keyboard Builders
// ============================================================================

pub fn format_bots_telegram_html_and_keyboard(
    list: &BotsListResponse,
    allow_remote: bool,
) -> (String, Option<Value>) {
    if list.bots.is_empty() {
        let html = "🤖 <b>봇 관리</b>\n등록된 봇이 없습니다. 대화 중인 에이전트에게 “이 작업을 nocap 봇에 추가해 줘”라고 요청하세요.";
        return (html.into(), allow_remote.then(quick_actions_keyboard));
    }

    let mut out = format!(
        "🤖 <b>쿼터 게이트 봇 ({}개)</b> · 실행 중 <b>{}</b> · 결정 대기 <b>{}</b>\n",
        list.bots.len(),
        list.active_run_count,
        list.pending_needs_you_count
    );
    let mut kb_rows = Vec::new();

    for b in &list.bots {
        let name = escape_html(&sanitize_and_truncate(&b.spec.name, 48));
        let sid = escape_html(short_id(&b.spec.id));
        let prov = b
            .spec
            .provider
            .as_ref()
            .map_or("Auto", ProviderKind::display_name);
        let proj = escape_html(&project_cwd_safe(&b.spec.cwd, true));
        let _ = writeln!(
            out,
            "\n{} <b>{name}</b> (<code>{sid}</code>)\n  • [{prov} · {}] 📁 <code>{proj}</code> · 오늘 {}/{}\n  • 스케줄: {}",
            b.status.tg_icon(),
            b.spec.permission_mode.label(true),
            b.runs_today,
            b.spec.gate.max_runs_per_day,
            escape_html(&b.spec.schedule.summary(true)),
        );
        if let Some(next) = b.next_run_at {
            let _ = writeln!(out, "  • 다음 실행: {}", escape_html(&fmt_local_time(next, true)));
        }
        if let Some(reason) = &b.last_gate_denial {
            let _ = writeln!(out, "  • 보류 사유: {}", escape_html(&reason.describe(true)));
        }
        if allow_remote && b.spec.enabled && b.status != BotStatus::Running && kb_rows.len() < 8 {
            let btn_name = sanitize_and_truncate(&b.spec.name, 22);
            kb_rows.push(json!([{
                "text": format!("▶️ 실행 · {btn_name}"),
                "callback_data": bot_run_callback_data(&b.spec.id),
            }]));
        }
    }

    if allow_remote {
        kb_rows.push(json!([
            { "text": "📬 내 결정 대기함", "callback_data": "cb:needs_you" },
            { "text": "🔥 1순위 조회", "callback_data": "cb:cook" }
        ]));
    }
    let kb = (!kb_rows.is_empty()).then(|| json!({ "inline_keyboard": kb_rows }));
    (truncate_html_safe(out.trim_end()), kb)
}

pub fn format_bot_run_telegram_html(
    bot_name: &str,
    bot_id: &str,
    outcome: &TriggerBotRunResult,
) -> String {
    let name = escape_html(&sanitize_and_truncate(bot_name, 48));
    let sid = escape_html(short_id(bot_id));
    let html = match outcome {
        TriggerBotRunResult::Started { run_id, gate } => {
            let rid = escape_html(short_id(run_id));
            let acct = gate
                .as_ref()
                .and_then(|g| {
                    g.selected_account_label
                        .as_deref()
                        .or(g.selected_account_id.as_deref())
                })
                .map(|a| format!("\n계정: <code>{}</code>", escape_html(&sanitize_and_truncate(a, 48))))
                .unwrap_or_default();
            format!(
                "▶️ <b>봇 실행 시작됨</b>\n대상: <b>{name}</b> (<code>{sid}</code>)\n실행 ID: <code>{rid}</code>{acct}"
            )
        }
        TriggerBotRunResult::Denied { gate } => {
            let reason = gate
                .deny_reason
                .as_ref()
                .map(|r| r.describe(true))
                .unwrap_or_else(|| "쿼터 게이트 정책에 의해 보류되었습니다.".into());
            format!(
                "🟡 <b>쿼터 게이트 실행 보류</b>\n대상: <b>{name}</b> (<code>{sid}</code>)\n사유: {}",
                escape_html(&reason)
            )
        }
        TriggerBotRunResult::AlreadyRunning { active_run_id } => {
            let rid = active_run_id
                .as_deref()
                .map(|r| format!("\n실행 중 ID: <code>{}</code>", escape_html(short_id(r))))
                .unwrap_or_default();
            format!("⏳ <b>이미 실행 중인 봇입니다</b>\n대상: <b>{name}</b> (<code>{sid}</code>){rid}")
        }
        TriggerBotRunResult::ConcurrencyLimited => format!(
            "⏳ <b>전역 동시 실행 한도 도달</b>\n대상: <b>{name}</b> (<code>{sid}</code>)\n다른 봇 실행이 끝난 뒤 다시 시도해 주세요."
        ),
    };
    truncate_html_safe(&html)
}

pub fn build_needs_you_item_keyboard(item: &NeedsYouItem) -> Option<Value> {
    if item.status != NeedsYouStatus::Pending {
        return None;
    }
    let has_wt = item.has_worktree();
    let allowed: Vec<&NeedsYouAction> = item
        .suggested_actions
        .iter()
        .filter(|act| !(has_wt && act.id == "acknowledge"))
        .collect();
    if allowed.is_empty() {
        return None;
    }
    let mut rows = Vec::new();
    for chunk in allowed.chunks(2) {
        let row: Vec<Value> = chunk
            .iter()
            .map(|act| {
                json!({
                    "text": act.tg_button_text(item),
                    "callback_data": needs_you_callback_data(&item.id, &act.id),
                })
            })
            .collect();
        rows.push(Value::Array(row));
    }
    (!rows.is_empty()).then(|| json!({ "inline_keyboard": rows }))
}

pub fn format_needs_you_telegram_html_and_keyboard(
    list: &NeedsYouListResponse,
    allow_remote: bool,
) -> (String, Option<Value>) {
    let pending: Vec<&NeedsYouItem> = list
        .items
        .iter()
        .filter(|i| i.status == NeedsYouStatus::Pending)
        .collect();
    if pending.is_empty() {
        return (
            "📬 <b>내 결정 대기함 (Needs You)</b>\n현재 대기 중인 승인/결정 항목이 없습니다.".into(),
            allow_remote.then(quick_actions_keyboard),
        );
    }

    let mut out = format!("📬 <b>내 결정 대기함 (Needs You · {}건)</b>\n", pending.len());
    let mut kb_rows: Vec<Value> = Vec::new();

    for (idx, item) in pending.iter().take(6).enumerate() {
        let bot_name = escape_html(&sanitize_and_truncate(&item.bot_name, 40));
        let title = escape_html(&sanitize_and_truncate(&item.title, 72));
        let sid = escape_html(short_id(&item.id));
        let exp = item
            .expires_at
            .map(|dt| format!(" · ⏳ {}", needs_you_deadline(item, dt, true)))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "\n<b>{}. [{}] {}</b> (<code>{sid}</code>)\n  • {}{}",
            idx + 1,
            escape_html(item.provider.display_name()),
            title,
            bot_name,
            escape_html(&exp),
        );
        let summary = sanitize_and_truncate(&item.summary, MAX_TG_SUMMARY_CHARS);
        if !summary.is_empty() {
            let _ = writeln!(out, "  • {}", escape_html(&summary));
        }
        if let Some(branch) = item.worktree_branch.as_deref().filter(|s| !s.is_empty()) {
            let _ = writeln!(
                out,
                "  • 브랜치: <code>{}</code>",
                escape_html(&sanitize_and_truncate(branch, 64))
            );
        }
        if let Some(diff) = item.diff_preview.as_deref().filter(|s| !s.trim().is_empty()) {
            let _ = writeln!(
                out,
                "<pre>{}</pre>",
                escape_html(&sanitize_and_truncate(diff, MAX_TG_DIFF_CHARS))
            );
        }
        if allow_remote && !item.suggested_actions.is_empty() {
            let has_wt = item.has_worktree();
            let allowed: Vec<&NeedsYouAction> = item
                .suggested_actions
                .iter()
                .filter(|act| !(has_wt && act.id == "acknowledge"))
                .collect();
            for chunk in allowed.chunks(2) {
                let row: Vec<Value> = chunk
                    .iter()
                    .map(|act| {
                        json!({
                            "text": format!("#{} {}", idx + 1, act.tg_button_text(item)),
                            "callback_data": needs_you_callback_data(&item.id, &act.id),
                        })
                    })
                    .collect();
                kb_rows.push(Value::Array(row));
            }
        }
    }

    let kb = (!kb_rows.is_empty()).then(|| json!({ "inline_keyboard": kb_rows }));
    (truncate_html_safe(out.trim_end()), kb)
}

// ============================================================================
// High-Level Telegram Loopback Dispatchers (for ~18-line `src/main.rs` Hook)
// ============================================================================

pub async fn telegram_needs_you_notification_keyboard(
    client: &Client,
    action: &str,
    allow_remote: bool,
) -> Option<Value> {
    telegram_needs_you_notification_keyboard_at(client, &daemon_base_url(), action, allow_remote).await
}

pub async fn telegram_needs_you_notification_keyboard_at(
    client: &Client,
    base_url: &str,
    action: &str,
    allow_remote: bool,
) -> Option<Value> {
    if !allow_remote {
        return None;
    }
    let item_id = action
        .strip_prefix("bot_needs_you:")?
        .rsplit(':')
        .next()?
        .trim();
    if item_id.is_empty() {
        return None;
    }
    if let Ok(list) = fetch_needs_you_at(client, base_url, false, true).await
        && let Some(item) = list.items.iter().find(|i| i.id == item_id)
    {
        if let Some(kb) = build_needs_you_item_keyboard(item) {
            return Some(kb);
        }
        if !item.has_worktree() {
            return Some(json!({
                "inline_keyboard": [[
                    {
                        "text": "✅ 확인",
                        "callback_data": needs_you_callback_data(item_id, "acknowledge"),
                    },
                    {
                        "text": "📬 대기함 열기",
                        "callback_data": "cb:needs_you",
                    }
                ]]
            }));
        }
    }
    Some(json!({
        "inline_keyboard": [[
            {
                "text": "📬 대기함 열기",
                "callback_data": "cb:needs_you",
            }
        ]]
    }))
}

pub async fn try_handle_telegram_bot_command(
    client: &Client,
    cfg: &TelegramSettings,
    chat_id: i64,
    text: &str,
) -> Option<(String, Option<Value>)> {
    try_handle_telegram_bot_command_at(client, &daemon_base_url(), cfg, chat_id, text).await
}

pub async fn try_handle_telegram_bot_command_at(
    client: &Client,
    base_url: &str,
    cfg: &TelegramSettings,
    chat_id: i64,
    text: &str,
) -> Option<(String, Option<Value>)> {
    let trimmed = text.trim();
    let (cmd_token, rest_raw) = match trimmed.split_once(char::is_whitespace) {
        Some((first, rest)) => (first, rest.trim()),
        None => (trimmed, ""),
    };
    let cmd = cmd_token.split('@').next().unwrap_or("");
    if !matches!(cmd, "/bots" | "/bot_run" | "/needs_you") {
        return None;
    }
    if !is_authorized_remote_command(cfg, chat_id) {
        return Some((
            "🔒 원격 명령이 비활성화되어 있거나 인증되지 않은 채팅입니다.".into(),
            None,
        ));
    }
    let reply = match cmd {
        "/bots" => match fetch_bots_list_at(client, base_url, true).await {
            Ok(list) => format_bots_telegram_html_and_keyboard(&list, cfg.allow_remote_commands),
            Err(e) => (format!("❌ 봇 목록 조회 실패: {}", escape_html(&e)), None),
        },
        "/bot_run" => {
            if rest_raw.is_empty() {
                return Some((
                    "사용법: <code>/bot_run &lt;봇ID_또는_이름&gt;</code>\n먼저 /bots 명령으로 목록을 확인하세요.".into(),
                    Some(json!({ "inline_keyboard": [[{ "text": "🤖 봇 목록 보기", "callback_data": "cb:bots" }]] })),
                ));
            }
            match post_bot_run_at(client, base_url, rest_raw, false, true).await {
                Ok((bot_id, bot_name, outcome, _)) => (
                    format_bot_run_telegram_html(&bot_name, &bot_id, &outcome),
                    Some(quick_actions_keyboard()),
                ),
                Err(e) => (format!("❌ 봇 실행 요청 실패: {}", escape_html(&e)), None),
            }
        }
        "/needs_you" => match fetch_needs_you_at(client, base_url, false, true).await {
            Ok(list) => format_needs_you_telegram_html_and_keyboard(&list, cfg.allow_remote_commands),
            Err(e) => (format!("❌ 결정 대기함 조회 실패: {}", escape_html(&e)), None),
        },
        _ => unreachable!(),
    };
    Some(reply)
}

fn telegram_worktree_confirmation(
    item: &NeedsYouItem,
    action_id: &str,
    ko: bool,
) -> Option<(String, Option<Value>)> {
    let label = item.confirm_label(action_id, ko)?;
    let title = escape_html(&sanitize_and_truncate(&item.title, 100));
    let branch = item.worktree_branch.as_deref().filter(|s| !s.trim().is_empty())
        .map(|s| format!("\n<code>{}</code>", escape_html(&sanitize_and_truncate(s, 100))))
        .unwrap_or_default();
    let warning = if action_id == "merge_worktree" {
        pick(ko,
            "이 작업이 시작된 브랜치에 병합한 뒤 이 워크트리를 삭제합니다. 커밋되지 않은 민감 파일(.env, 키, .claude/ 등)과 Git 무시 파일은 병합되지 않고 함께 삭제됩니다.",
            "Merges into the branch this work was started from, then deletes this worktree. Uncommitted sensitive files (.env, keys, .claude/ and similar) and git-ignored files are not merged and are deleted with it.")
    } else {
        pick(ko,
            "이 워크트리와 병합되지 않은 변경을 삭제합니다. 여기서는 되돌릴 수 없습니다.",
            "Deletes this worktree and its unmerged changes. This can't be undone here.")
    };
    let question = pick(ko, "계속할까요?", "Continue?");
    let html = format!("<b>{title}</b>{branch}\n\n{warning}\n{question}");
    let keyboard = json!({ "inline_keyboard": [[
        { "text": label, "callback_data": needs_you_callback_data(&item.id, &format!("confirm:{action_id}")) },
        { "text": pick(ko, "취소", "Cancel"), "callback_data": "cb:needs_you" }
    ]] });
    Some((html, Some(keyboard)))
}

pub async fn try_handle_telegram_bot_callback(
    client: &Client,
    cfg: &TelegramSettings,
    chat_id: i64,
    callback_data: &str,
) -> Option<(String, Option<Value>)> {
    try_handle_telegram_bot_callback_at(client, &daemon_base_url(), cfg, chat_id, callback_data).await
}

pub async fn try_handle_telegram_bot_callback_at(
    client: &Client,
    base_url: &str,
    cfg: &TelegramSettings,
    chat_id: i64,
    callback_data: &str,
) -> Option<(String, Option<Value>)> {
    let parsed = parse_bot_callback_data(callback_data)?;
    if !is_authorized_remote_command(cfg, chat_id) {
        return Some((
            "🔒 원격 명령이 비활성화되어 있거나 인증되지 않은 채팅입니다.".into(),
            None,
        ));
    }
    let reply = match parsed {
        BotTelegramCallback::ListBots => match fetch_bots_list_at(client, base_url, true).await {
            Ok(list) => format_bots_telegram_html_and_keyboard(&list, true),
            Err(e) => (format!("❌ 봇 목록 조회 실패: {}", escape_html(&e)), None),
        },
        BotTelegramCallback::ListNeedsYou => {
            match fetch_needs_you_at(client, base_url, false, true).await {
                Ok(list) => format_needs_you_telegram_html_and_keyboard(&list, true),
                Err(e) => (format!("❌ 결정 대기함 조회 실패: {}", escape_html(&e)), None),
            }
        }
        BotTelegramCallback::RunBotHash(_) | BotTelegramCallback::RunBotDirect(_) => {
            let list = match fetch_bots_list_at(client, base_url, true).await {
                Ok(l) => l,
                Err(e) => return Some((format!("❌ 봇 조회 실패: {}", escape_html(&e)), None)),
            };
            let Some(bot) = resolve_bot_run_callback(&list.bots, callback_data) else {
                return Some((
                    "❌ 대상 봇을 찾을 수 없습니다 (삭제되었거나 변경되었을 수 있습니다).".into(),
                    Some(quick_actions_keyboard()),
                ));
            };
            match post_bot_run_at(client, base_url, &bot.spec.id, false, true).await {
                Ok((bot_id, bot_name, outcome, _)) => (
                    format_bot_run_telegram_html(&bot_name, &bot_id, &outcome),
                    Some(quick_actions_keyboard()),
                ),
                Err(e) => (format!("❌ 봇 실행 실패: {}", escape_html(&e)), None),
            }
        }
        BotTelegramCallback::NeedsYouHash(_) | BotTelegramCallback::NeedsYouDirect { .. } => {
            let list = match fetch_needs_you_at(client, base_url, false, true).await {
                Ok(l) => l,
                Err(e) => return Some((format!("❌ 결정 대기함 조회 실패: {}", escape_html(&e)), None)),
            };
            let Some((item, action_id)) = resolve_needs_you_callback(&list.items, callback_data) else {
                return Some((
                    "❌ 해당 결정 항목을 찾을 수 없습니다 (이미 처리되었거나 만료되었을 수 있습니다).".into(),
                    Some(quick_actions_keyboard()),
                ));
            };
            if let Some(question) = telegram_worktree_confirmation(item, action_id.trim(), true) {
                return Some(question);
            }
            let action_id = action_id.strip_prefix("confirm:").unwrap_or(&action_id);
            match post_respond_needs_you_at(client, base_url, &item.id, action_id, None, true).await {
                Ok(resp) => (
                    truncate_html_safe(&escape_html(&format_respond_needs_you_text(&resp, "ko"))),
                    Some(quick_actions_keyboard()),
                ),
                Err(e) => (format!("❌ 결정 처리 실패: {}", escape_html(&e)), None),
            }
        }
    };
    Some(reply)
}

// ============================================================================
// CLI Parser & Entry Point (`nocap bots ...`) + Read-Only MCP Helper
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotsSubcommand {
    Help,
    Create { dry_run: bool },
    List,
    Templates,
    DryRun { id: String },
    Run { id: String, bypass_schedule: bool },
    Runs { id: String, limit: usize },
    NeedsYou { include_all: bool },
    Respond {
        item_id: String,
        action_id: String,
        note: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedBotsCli {
    pub command: BotsSubcommand,
    pub json: bool,
    pub lang: String,
}

pub fn bots_cli_usage(ko: bool) -> &'static str {
    if ko {
        "사용법: nocap bots create [--dry-run] [--json] < bot.json\n필수 필드: name, cwd, prompt. 기본값은 수동 실행, 읽기 전용입니다.\n       nocap bots [list|templates|dry-run <id>|run <id>|runs <id> [--limit 1..50]|needs-you [--all]|respond <item_id> <action_id> [--note <텍스트>]] [--json] [--lang ko|en|--ko]"
    } else {
        "Usage: nocap bots create [--dry-run] [--json] < bot.json\nRequired fields: name, cwd, prompt. Defaults to manual, read-only.\n       nocap bots [list|templates|dry-run <id>|run <id>|runs <id> [--limit 1..50]|needs-you [--all]|respond <item_id> <action_id> [--note <text>]] [--json] [--lang ko|en|--ko]"
    }
}

pub fn parse_bots_cli_args(args: &[String], default_lang: &str) -> Result<ParsedBotsCli, String> {
    let mut json_flag = false;
    let mut lang = if is_ko(default_lang) {
        "ko".to_owned()
    } else {
        "en".to_owned()
    };
    let mut limit: Option<usize> = None;
    let mut note: Option<String> = None;
    let mut include_all = false;
    let mut bypass_schedule = false;
    let mut dry_run = false;
    let mut positionals: Vec<String> = Vec::new();

    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" | "help" if positionals.is_empty() => {
                return Ok(ParsedBotsCli {
                    command: BotsSubcommand::Help,
                    json: false,
                    lang,
                });
            }
            "-h" | "--help" => {
                return Ok(ParsedBotsCli {
                    command: BotsSubcommand::Help,
                    json: false,
                    lang,
                });
            }
            "--json" => json_flag = true,
            "--ko" => lang = "ko".into(),
            "--en" => lang = "en".into(),
            "--all" => include_all = true,
            "--bypass-schedule" => bypass_schedule = true,
            "--dry-run" => dry_run = true,
            "--lang" | "-l" => {
                let val = it
                    .next()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty() && !s.starts_with("--"))
                    .ok_or_else(|| "Missing value for --lang (expected ko or en)".to_owned())?;
                if val.eq_ignore_ascii_case("ko") {
                    lang = "ko".into();
                } else if val.eq_ignore_ascii_case("en") {
                    lang = "en".into();
                } else {
                    return Err(format!("Unsupported --lang '{val}'. Expected ko or en."));
                }
            }
            "--limit" => {
                let raw = it
                    .next()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty() && !s.starts_with("--"))
                    .ok_or_else(|| "Missing value for --limit (expected 1..=50)".to_owned())?;
                let parsed = raw
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=50).contains(n))
                    .ok_or_else(|| "Expected --limit from 1 to 50".to_owned())?;
                limit = Some(parsed);
            }
            "--note" => {
                let val = it
                    .next()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty() && !matches!(*s, "-h" | "-l")
                        && (!s.starts_with("--") || s.contains(char::is_whitespace)))
                    .ok_or_else(|| pick(is_ko(&lang), "--note에 입력할 내용이 필요합니다.", "Missing value for --note").to_owned())?;
                note = Some(val.to_owned());
            }
            other if other.starts_with('-') => {
                return Err(format!("Unknown bots option '{other}'. {}", bots_cli_usage(is_ko(&lang))));
            }
            pos => positionals.push(pos.to_owned()),
        }
    }

    let ko = is_ko(&lang);
    let sub = positionals.first().map(String::as_str).unwrap_or("list");
    let responding = sub == "respond" || (matches!(sub, "needs-you" | "needs_you")
        && positionals.get(1).is_some_and(|word| word == "respond"));
    if (limit.is_some() && sub != "runs")
        || (include_all && (!matches!(sub, "needs-you" | "needs_you") || responding))
        || (bypass_schedule && sub != "run")
        || (dry_run && !matches!(sub, "create" | "add"))
        || (note.is_some() && !responding)
    {
        return Err(bots_cli_usage(ko).into());
    }
    let command = match sub {
        "create" | "add" if positionals.len() == 1 => BotsSubcommand::Create { dry_run },
        "list" | "ls" => {
            if positionals.len() > 1 {
                return Err(format!("Unexpected argument '{}'. {}", positionals[1], bots_cli_usage(ko)));
            }
            BotsSubcommand::List
        }
        "templates" => {
            if positionals.len() > 1 {
                return Err(format!("Unexpected argument '{}'. {}", positionals[1], bots_cli_usage(ko)));
            }
            BotsSubcommand::Templates
        }
        "dry-run" | "dry_run" | "simulate" => {
            if positionals.len() != 2 {
                return Err(pick(
                    ko,
                    "사용법: nocap bots dry-run <bot_id>",
                    "Usage: nocap bots dry-run <bot_id>",
                )
                .into());
            }
            BotsSubcommand::DryRun {
                id: positionals[1].clone(),
            }
        }
        "run" => {
            if positionals.len() != 2 {
                return Err(pick(
                    ko,
                    "사용법: nocap bots run <bot_id>",
                    "Usage: nocap bots run <bot_id>",
                )
                .into());
            }
            BotsSubcommand::Run {
                id: positionals[1].clone(),
                bypass_schedule,
            }
        }
        "runs" => {
            if positionals.len() != 2 {
                return Err(pick(
                    ko,
                    "사용법: nocap bots runs <bot_id> [--limit 1..50]",
                    "Usage: nocap bots runs <bot_id> [--limit 1..50]",
                )
                .into());
            }
            BotsSubcommand::Runs {
                id: positionals[1].clone(),
                limit: limit.unwrap_or(20),
            }
        }
        "needs-you" | "needs_you" => {
            if positionals.get(1).map(String::as_str) == Some("respond") {
                if positionals.len() != 4 {
                    return Err(pick(
                        ko,
                        "사용법: nocap bots needs-you respond <item_id> <action_id> [--note <텍스트>]",
                        "Usage: nocap bots needs-you respond <item_id> <action_id> [--note <text>]",
                    )
                    .into());
                }
                BotsSubcommand::Respond {
                    item_id: positionals[2].clone(),
                    action_id: positionals[3].clone(),
                    note,
                }
            } else if positionals.len() == 1 {
                BotsSubcommand::NeedsYou { include_all }
            } else {
                return Err(format!("Unexpected argument '{}'. {}", positionals[1], bots_cli_usage(ko)));
            }
        }
        "respond" => {
            if positionals.len() != 3 {
                return Err(pick(
                    ko,
                    "사용법: nocap bots respond <item_id> <action_id> [--note <텍스트>]",
                    "Usage: nocap bots respond <item_id> <action_id> [--note <text>]",
                )
                .into());
            }
            BotsSubcommand::Respond {
                item_id: positionals[1].clone(),
                action_id: positionals[2].clone(),
                note,
            }
        }
        unknown => {
            return Err(format!(
                "{} '{unknown}'. {}",
                pick(ko, "알 수 없는 하위 명령", "Unknown subcommand"),
                bots_cli_usage(ko)
            ));
        }
    };

    Ok(ParsedBotsCli {
        command,
        json: json_flag,
        lang,
    })
}

pub async fn execute_bots_cli_at(
    client: &Client,
    base_url: &str,
    parsed: &ParsedBotsCli,
) -> Result<String, String> {
    bots_cli_result(client, base_url, parsed).await.map(|(output, _)| output)
}

// Run refusals still carry a useful gate decision, including in --json output.
fn bot_run_succeeded(outcome: &TriggerBotRunResult) -> bool {
    matches!(outcome, TriggerBotRunResult::Started { .. })
}

// Use the same wire contract as the desktop. The prompt travels on stdin and is
// never echoed to stdout, logged as an argument, or sent to a separate agent.
fn read_bot_draft(input: impl std::io::Read) -> Result<crate::bots::CreateBotRequest, String> {
    use std::io::Read;
    const MAX: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    input.take(MAX + 1).read_to_end(&mut bytes).map_err(|_| "Cannot read bot JSON")?;
    if bytes.len() as u64 > MAX { return Err("Bot JSON exceeds 1 MiB".into()); }
    let draft: crate::bots::CreateBotRequest = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Invalid bot JSON at line {}, column {}. See nocap skill.", e.line(), e.column()))?;
    if draft.name.trim().is_empty() || draft.prompt.trim().is_empty() || draft.cwd.trim().is_empty() {
        return Err("Required bot fields: name, cwd, prompt".into());
    }
    // Don't silently save a manual bot when an agent supplied a misspelled schedule.
    fn known_keys(raw: &Value, parsed: &Value) -> bool {
        raw.as_object().is_none_or(|map| map.iter().all(|(key, value)| {
            value.is_null() || parsed.get(key).is_some_and(|v| known_keys(value, v))
        }))
    }
    let raw: Value = serde_json::from_slice(&bytes).map_err(|_| "Invalid bot JSON")?;
    if !known_keys(&raw, &json!(draft)) { return Err("Unknown bot field. See nocap skill for the schedule and gate format.".into()); }
    if !(crate::bots::MIN_MAX_RUNS_PER_DAY..=crate::bots::MAX_MAX_RUNS_PER_DAY).contains(&draft.gate.max_runs_per_day) {
        return Err(format!("max_runs_per_day must be 1..{}", crate::bots::MAX_MAX_RUNS_PER_DAY));
    }
    Ok(draft)
}

async fn submit_bot_draft(
    client: &Client, base_url: &str, draft: &crate::bots::CreateBotRequest, dry_run: bool, ko: bool, as_json: bool,
) -> Result<String, String> {
    let url = bots_url(base_url, if dry_run { &["dry-run"] } else { &[] })?;
    let resp = client.post(url).json(draft).send().await.map_err(|e| format_daemon_error(base_url, e, ko))?;
    if !resp.status().is_success() { return Err(decode_http_error(resp, ko).await); }
    if dry_run {
        let dry = resp.json::<DryRunResponse>().await.map_err(|_| "Invalid bot preview response")?;
        return if as_json { to_redacted_pretty_json(&dry) }
            else { Ok(format_dry_run_text(&draft.name, "draft", &dry, if ko { "ko" } else { "en" })) };
    }
    let bot = resp.json::<BotView>().await.map_err(|_| "Check nocap bots list before retrying: invalid response")?;
    if bot.spec.id.is_empty() { return Err("Missing bot ID. Check nocap bots list before retrying.".into()); }
    if as_json {
        return to_redacted_pretty_json(&json!({
            "id": bot.spec.id, "name": bot.spec.name, "enabled": bot.spec.enabled, "status": bot.status,
            "schedule": bot.spec.schedule, "max_runs_per_day": bot.spec.gate.max_runs_per_day,
            "permission_mode": bot.spec.permission_mode, "provider": bot.spec.provider, "model": bot.spec.model,
            "next_run_at": bot.next_run_at
        }));
    }
    Ok(format!("{} {}", pick(ko, "봇 등록 완료", "Bot registered"), sanitize_and_truncate(&bot.spec.id, 128)))
}

async fn bots_cli_result(client: &Client, base_url: &str, parsed: &ParsedBotsCli) -> Result<(String, bool), String> {
    let ko = is_ko(&parsed.lang);
    let mut succeeded = true;
    let output = match &parsed.command {
        BotsSubcommand::Help => Ok(bots_cli_usage(ko).to_owned()),
        BotsSubcommand::Create { dry_run } => {
            use std::io::IsTerminal;
            if std::io::stdin().is_terminal() { return Err(bots_cli_usage(ko).into()); }
            let draft = read_bot_draft(std::io::stdin().lock())?;
            submit_bot_draft(client, base_url, &draft, *dry_run, ko, parsed.json).await
        }
        BotsSubcommand::List => {
            let list = fetch_bots_list_at(client, base_url, ko).await?;
            if parsed.json {
                to_redacted_pretty_json(&list)
            } else {
                Ok(format_bots_list_text(&list, &parsed.lang))
            }
        }
        BotsSubcommand::Templates => {
            let templates = fetch_bot_templates_at(client, base_url, ko).await?;
            if parsed.json {
                to_redacted_pretty_json(&templates)
            } else {
                Ok(format_bot_templates_text(&templates, &parsed.lang))
            }
        }
        BotsSubcommand::DryRun { id } => {
            let (bot_id, bot_name, dry) = post_bot_dry_run_at(client, base_url, id, ko).await?;
            if parsed.json {
                to_redacted_pretty_json(&dry)
            } else {
                Ok(format_dry_run_text(&bot_name, &bot_id, &dry, &parsed.lang))
            }
        }
        BotsSubcommand::Run {
            id,
            bypass_schedule,
        } => {
            let (bot_id, bot_name, outcome, mut raw_val) =
                post_bot_run_at(client, base_url, id, *bypass_schedule, ko).await?;
            succeeded = bot_run_succeeded(&outcome);
            if parsed.json {
                redact_json_value(&mut raw_val);
                serde_json::to_string_pretty(&raw_val).map_err(|e| e.to_string())
            } else {
                Ok(format_trigger_run_text(
                    &bot_name,
                    &bot_id,
                    &outcome,
                    &parsed.lang,
                ))
            }
        }
        BotsSubcommand::Runs { id, limit } => {
            let (bot_id, bot_name, runs) =
                fetch_bot_runs_at(client, base_url, id, *limit, ko).await?;
            if parsed.json {
                to_redacted_pretty_json(&runs)
            } else {
                Ok(format_bot_runs_text(&bot_name, &bot_id, &runs, &parsed.lang))
            }
        }
        BotsSubcommand::NeedsYou { include_all } => {
            let list = fetch_needs_you_at(client, base_url, *include_all, ko).await?;
            if parsed.json {
                to_redacted_pretty_json(&list)
            } else {
                Ok(format_needs_you_text(&list, &parsed.lang))
            }
        }
        BotsSubcommand::Respond {
            item_id,
            action_id,
            note,
        } => {
            let resp = post_respond_needs_you_at(
                client,
                base_url,
                item_id,
                action_id,
                note.clone(),
                ko,
            )
            .await?;
            if parsed.json {
                to_redacted_pretty_json(&resp)
            } else {
                Ok(format_respond_needs_you_text(&resp, &parsed.lang))
            }
        }
    }?;
    Ok((output, succeeded))
}

pub async fn run_cli_bots(args: &[String]) {
    let default_lang = std::env::var("NOCAP_LANG").unwrap_or_else(|_| "en".to_owned());
    let parsed = match parse_bots_cli_args(args, &default_lang) {
        Ok(p) => p,
        Err(e) => {
            cli_eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let base_url = daemon_base_url();
    let command = bots_cli_result(loopback_http(), &base_url, &parsed);
    let (outcome, drift_note) = if parsed.command == BotsSubcommand::Help {
        (command.await, None)
    } else {
        with_version_drift_note(loopback_http(), &base_url, command).await
    };
    if let Some(note) = drift_note {
        cli_eprintln!("{note}");
    }
    match outcome {
        Ok((out, succeeded)) => {
            cli_println!("{out}");
            if !succeeded { std::process::exit(1); }
        }
        Err(e) => {
            cli_eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotsStatusToolArgs {
    pub view: Option<String>,
    pub bot_id: Option<String>,
    pub limit: Option<usize>,
    pub lang: Option<String>,
    #[serde(default)]
    pub json: bool,
}

pub async fn mcp_bots_status(args: BotsStatusToolArgs) -> Result<String, String> {
    mcp_bots_status_at(loopback_http(), &daemon_base_url(), args).await
}

pub async fn mcp_bots_status_at(
    client: &Client,
    base_url: &str,
    args: BotsStatusToolArgs,
) -> Result<String, String> {
    let lang = if args
        .lang
        .as_deref()
        .is_some_and(|l| l.eq_ignore_ascii_case("ko"))
    {
        "ko".to_owned()
    } else {
        "en".to_owned()
    };
    if let Some(lim) = args.limit
        && !(1..=50).contains(&lim)
    {
        return Err("Expected limit between 1 and 50".into());
    }
    let command = match args.view.as_deref().unwrap_or("list") {
        "list" | "overview" => BotsSubcommand::List,
        "templates" => BotsSubcommand::Templates,
        "needs_you" | "needs-you" => BotsSubcommand::NeedsYou { include_all: false },
        "dry_run" | "dry-run" => {
            let id = args
                .bot_id
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| "bot_id is required when view is 'dry_run'".to_owned())?;
            BotsSubcommand::DryRun { id }
        }
        "runs" => {
            let id = args
                .bot_id
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| "bot_id is required when view is 'runs'".to_owned())?;
            BotsSubcommand::Runs {
                id,
                limit: args.limit.unwrap_or(15),
            }
        }
        other => {
            return Err(format!(
                "Invalid view '{other}'. Expected list, templates, needs_you, dry_run, or runs."
            ));
        }
    };
    execute_bots_cli_at(
        client,
        base_url,
        &ParsedBotsCli {
            command,
            json: args.json,
            lang,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telegram::TELEGRAM_CALLBACK_DATA_MAX_BYTES;
    use axum::{
        Json, Router,
        extract::{Path as AxumPath, Query as AxumQuery},
        routing::{get, post},
    };
    use std::collections::HashMap;

    fn sample_bot(id: &str, name: &str, status: BotStatus) -> BotView {
        BotView {
            spec: BotSpec {
                id: id.into(),
                name: name.into(),
                enabled: status != BotStatus::Paused,
                provider: Some(ProviderKind::Codex),
                cwd: "/Users/fixture_user/workspace/secret-project".into(),
                permission_mode: BotPermissionMode::ReadOnly,
                schedule: BotSchedule {
                    schedule: BotScheduleKind::Interval { every_mins: 30 },
                    active_hours: Some(ActiveHours {
                        start_hour: 9,
                        end_hour: 22,
                    }),
                    timezone: "local".into(),
                    catch_up_missed: true,
                },
                ..Default::default()
            },
            status,
            runs_today: 2,
            pending_needs_you_count: usize::from(status == BotStatus::NeedsYou),
            last_gate_denial: (status == BotStatus::BlockedByGate)
                .then_some(GateDenyReason::QuotaDepletedOrBankedTrap),
            ..Default::default()
        }
    }

    fn sample_needs_you(id: &str) -> NeedsYouItem {
        NeedsYouItem {
            id: id.into(),
            bot_id: "bot-alpha-1234567890".into(),
            bot_name: "Health <Watch>".into(),
            run_id: "run-9876543210".into(),
            provider: ProviderKind::Claude,
            status: NeedsYouStatus::Pending,
            title: "Merge isolated worktree <fix>&test".into(),
            summary: "Found token sk-proj-ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890abcdefgh in log".into(),
            diff_preview: Some("+ let key = \"sk-ant-api03-ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890abcdefghijkl\";".into()),
            worktree_branch: Some("nocap/bot-alpha-fix".into()),
            suggested_actions: vec![
                NeedsYouAction {
                    id: "merge_worktree".into(),
                    label_en: "Merge worktree".into(),
                    label_ko: "워크트리 병합".into(),
                    style: NeedsYouActionStyle::Primary,
                },
                NeedsYouAction {
                    id: "discard_worktree".into(),
                    label_en: "Discard worktree".into(),
                    label_ko: "워크트리 폐기".into(),
                    style: NeedsYouActionStyle::Danger,
                },
            ],
            created_at: Utc::now(),
            expires_at: Some(Utc::now() + chrono::Duration::hours(12)),
            ..Default::default()
        }
    }

    #[test]
    fn bot_times_use_the_offset_at_the_displayed_date() {
        use chrono::TimeZone;
        for month in [1, 7] {
            let dt = Utc.with_ymd_and_hms(2030, month, 15, 12, 0, 0).unwrap();
            let tz = advisor::local_tz_short_for_offset(dt.with_timezone(&Local).offset().local_minus_utc());
            for ko in [false, true] {
                assert!(fmt_local_time(dt, ko).ends_with(&format!(" {tz}")));
            }
        }
    }

    #[test]
    fn only_pending_worktrees_warn_that_changes_will_be_deleted() {
        let mut list = NeedsYouListResponse { items: vec![sample_needs_you("pending")], pending_count: 1 };
        let dt = list.items[0].expires_at.unwrap();
        let ko_suffix = format!(" 뒤 변경 사항 자동 삭제 ({})", fmt_local_time(dt, true));
        let en = format_needs_you_text(&list, "en");
        assert!(en.contains(" · changes deleted in ") && en.contains(&format!("({})", fmt_local_time(dt, false))));
        assert!(format_needs_you_text(&list, "ko").contains(&ko_suffix));
        let (html, _) = format_needs_you_telegram_html_and_keyboard(&list, false);
        assert!(html.contains(" · ⏳ ") && html.contains(&ko_suffix));
        list.items[0].expires_at = Some(Utc::now());
        assert!(format_needs_you_text(&list, "en").contains(" · changes about to be deleted ("));
        assert!(format_needs_you_text(&list, "ko").contains(" · 곧 변경 사항 자동 삭제 ("));
        list.items[0].expires_at = Some(dt);

        list.items[0].worktree_branch = None;
        assert!(format_needs_you_telegram_html_and_keyboard(&list, false).0.contains(" 남음 ("));
        assert!(format_needs_you_text(&list, "en").contains(" · expires in "));
        assert!(format_needs_you_text(&list, "ko").contains(" 남음 ("));
        list.items[0].worktree_path = Some("fixture".into());
        list.items[0].status = NeedsYouStatus::Resolved;
        list.pending_count = 0;
        assert!(format_needs_you_text(&list, "en").contains(" · expires in "));
        assert!(format_needs_you_text(&list, "ko").contains(" 남음 ("));
    }

    #[test]
    fn bot_run_exit_status_requires_an_actual_launch() {
        for (code, body, launched) in [
            (StatusCode::ACCEPTED, json!({"status":"started","run_id":"r"}), true),
            (StatusCode::OK, json!({"status":"denied","gate":{"admitted":false,"evaluated_at":"2026-12-25T00:00:00Z"}}), false),
            (StatusCode::CONFLICT, json!({"status":"already_running"}), false),
            (StatusCode::CONFLICT, json!({"status":"concurrency_limited"}), false),
        ] {
            assert_eq!(bot_run_succeeded(&decode_trigger_run_response(code, body).unwrap()), launched);
        }
    }

    #[test]
    fn bot_registration_uses_the_desktop_contract_and_rejects_unknown_fields() {
        let raw = r#"{"name":"Memo","cwd":"/work","prompt":"List new notes","schedule":{"schedule":{"kind":"interval","every_mins":15}},"gate":{"max_runs_per_day":96}}"#;
        let req = read_bot_draft(raw.as_bytes()).unwrap();
        assert_eq!(req.gate.max_runs_per_day, 96);
        assert_eq!(json!(req)["permission_mode"], "read_only");
        assert_eq!(json!(req)["schedule"]["schedule"]["every_mins"], 15);
        for invalid in [raw.replace("every_mins", "minutes"), raw.replace("schedule", "schedules"),
            raw.replace("96", "97"), raw.replace("List new notes", " "), raw.replace("prompt", "instructions")] {
            assert!(read_bot_draft(invalid.as_bytes()).is_err());
        }
    }

    #[test]
    fn cli_parser_supports_all_subcommands_languages_and_rejects_bad_flags() {
        let parse = |raw: &str| {
            let v: Vec<String> = raw.split_whitespace().map(str::to_owned).collect();
            parse_bots_cli_args(&v, "en")
        };
        assert_eq!(
            parse("").unwrap(),
            ParsedBotsCli {
                command: BotsSubcommand::List,
                json: false,
                lang: "en".into()
            }
        );
        assert_eq!(
            parse("templates --ko --json").unwrap(),
            ParsedBotsCli {
                command: BotsSubcommand::Templates,
                json: true,
                lang: "ko".into()
            }
        );
        assert_eq!(
            parse("dry-run bot-1 --lang ko").unwrap().command,
            BotsSubcommand::DryRun { id: "bot-1".into() }
        );
        assert_eq!(
            parse("run bot-1 --bypass-schedule").unwrap().command,
            BotsSubcommand::Run {
                id: "bot-1".into(),
                bypass_schedule: true
            }
        );
        assert_eq!(
            parse("runs bot-1 --limit 10").unwrap().command,
            BotsSubcommand::Runs {
                id: "bot-1".into(),
                limit: 10
            }
        );
        assert_eq!(
            parse("needs-you --all").unwrap().command,
            BotsSubcommand::NeedsYou { include_all: true }
        );
        assert_eq!(
            parse("respond ny-1 merge_worktree --note LGTM").unwrap().command,
            BotsSubcommand::Respond {
                item_id: "ny-1".into(),
                action_id: "merge_worktree".into(),
                note: Some("LGTM".into())
            }
        );
        assert_eq!(
            parse("needs-you respond ny-2 dismiss").unwrap().command,
            BotsSubcommand::Respond {
                item_id: "ny-2".into(),
                action_id: "dismiss".into(),
                note: None
            }
        );
        assert!(matches!(
            parse("respond ny-1 dismiss --note -1").unwrap().command,
            BotsSubcommand::Respond { note: Some(note), .. } if note == "-1"
        ));
        assert_eq!(parse("create --dry-run --json").unwrap().command, BotsSubcommand::Create { dry_run: true });
        assert_eq!(parse("add").unwrap().command, BotsSubcommand::Create { dry_run: false });
        for bad in [
            "create --bypass-schedule", "create extra", "run test --dry-run",
            "unknown",
            "run bot-1 --limit 10",
            "run bot-1 --all",
            "run bot-1 --note test",
            "dry-run bot-1 --bypass-schedule",
            "respond ny-1 merge_worktree --note --help",
            "respond ny-1 dismiss --note -h",
            "respond ny-1 dismiss --note -l",
            "needs-you respond ny-1 dismiss --note --json",
            "needs-you respond ny-1 dismiss --all",
            "dry-run",
            "run",
            "runs bot-1 --limit 0",
            "runs bot-1 --limit 51",
            "respond only-one",
            "needs-you respond only-one",
            "--lang jp",
            "--bogus",
        ] {
            assert!(parse(bad).is_err(), "expected error for: {bad}");
        }
    }

    #[test]
    fn gate_deny_reason_deserializes_both_session5h_variants_and_formats_en_ko() {
        let a: GateDenyReason = serde_json::from_value(json!("session5h_headroom_low")).unwrap();
        let b: GateDenyReason = serde_json::from_value(json!("session_5h_headroom_low")).unwrap();
        let trap: GateDenyReason =
            serde_json::from_value(json!("quota_depleted_or_banked_trap")).unwrap();
        assert_eq!(a, GateDenyReason::Session5hHeadroomLow);
        assert_eq!(b, GateDenyReason::Session5hHeadroomLow);
        assert_eq!(serde_json::to_value(&a).unwrap(), json!("session_5h_headroom_low"));
        assert!(trap.describe(false).contains("1% quota or less"));
        assert!(trap.describe(true).contains("남은 한도 1% 이하"));
        assert!(GateDenyReason::StaleQuota.describe(false).contains("real run refreshes quota first"));
        assert!(GateDenyReason::StaleQuota.describe(true).contains("실제 실행 시 먼저"));

        let t1: QuotaTriggerMode = serde_json::from_value(json!({"kind": "idle_5h"})).unwrap();
        let t2: QuotaTriggerMode = serde_json::from_value(json!({"kind": "idle5h"})).unwrap();
        assert_eq!(t1, QuotaTriggerMode::Idle5h);
        assert_eq!(t2, QuotaTriggerMode::Idle5h);
        assert_eq!(serde_json::to_value(&t1).unwrap(), json!({"kind": "idle_5h"}));

        assert_eq!(
            parse_loopback_base_url("http://127.0.0.1:4747/"),
            Some("http://127.0.0.1:4747".into())
        );
        assert_eq!(
            parse_loopback_base_url("http://localhost:14747"),
            Some("http://localhost:14747".into())
        );
        assert_eq!(
            parse_loopback_base_url("http://[::1]:4747"),
            Some("http://[::1]:4747".into())
        );
        for non_loopback in [
            "https://127.0.0.1:4747",
            "http://evil.example:4747",
            "http://10.0.0.1:4747",
            "http://127.0.0.2:4747",
            "http://user@127.0.0.1:4747",
            "http://127.0.0.1:4747/subpath",
        ] {
            assert!(
                parse_loopback_base_url(non_loopback).is_none(),
                "must reject non-loopback override {non_loopback}"
            );
        }
    }

    #[test]
    fn concurrency_limited_manual_run_is_not_queued() {
        let message = format_trigger_run_text("Docs", "bot-1", &TriggerBotRunResult::ConcurrencyLimited, "ko");
        assert!(message.contains("전역 동시 실행 한도에 도달해 실행하지 않았습니다. 다른 봇의 실행이 끝난 뒤 다시 시도해 주세요."));
        assert!(!message.contains("대기 중"));
    }

    #[test]
    fn telegram_needs_confirmation_for_merge_and_worktree_deletion_only() {
        let mut item = sample_needs_you("ny-1");
        for has_worktree in [true, false] {
            if !has_worktree {
                item.worktree_branch = None;
            }
            for (action, expected) in [
                ("merge_worktree", true),
                ("dismiss", has_worktree),
                ("discard_worktree", has_worktree),
                ("acknowledge", false),
                ("snooze_4h", false),
            ] {
                assert_eq!(telegram_worktree_confirmation(&item, action, false).is_some(), expected);
            }
        }
    }

    #[test]
    fn a_paused_bot_stays_running_in_clients_until_its_run_finishes() {
        let spec = crate::bots::BotSpec { id: "bot-1".into(), enabled: false, ..Default::default() };
        let mut rt = crate::bots::BotRuntimeState { active_run_id: Some("run-1".into()), ..Default::default() };
        for (status, label) in [(BotStatus::Running, "[running]"), (BotStatus::Paused, "[paused]")] {
            let bot: BotView = serde_json::from_value(json!(rt.to_view(spec.clone(), 0))).unwrap();
            assert!(!bot.spec.enabled);
            assert_eq!(bot.status, status);
            let list = BotsListResponse { bots: vec![bot], ..Default::default() };
            assert!(format_bots_list_text(&list, "en").contains(label));
            let (_, keyboard) = format_bots_telegram_html_and_keyboard(&list, true);
            assert!(!keyboard.unwrap().to_string().contains(&bot_run_callback_data("bot-1")));
            rt.active_run_id = None;
        }
    }

    #[test]
    fn secret_redaction_html_escaping_and_64b_callbacks_hold_under_large_inputs() {
        let long_bot_id = format!("bot-uuid-{}", "abcdef0123456789".repeat(6));
        let long_item_id = format!("ny-uuid-{}", "9876543210fedcba".repeat(6));
        let bots = vec![
            sample_bot(&long_bot_id, "Audit <Script>&Co", BotStatus::BlockedByGate),
            sample_bot("bot-2", "Docs Drift", BotStatus::Idle),
        ];
        let list = BotsListResponse {
            bots,
            active_run_count: 0,
            pending_needs_you_count: 1,
        };
        let (bots_html, bots_kb) = format_bots_telegram_html_and_keyboard(&list, true);
        assert!(bots_html.contains("Audit &lt;Script&gt;&amp;Co"));
        assert!(!bots_html.contains("fixture_user"), "Telegram must not leak home username");
        assert!(bots_html.contains("secret-project"));
        assert!(bots_html.contains("남은 한도 1% 이하"));
        assert!(bots_html.chars().count() <= 4000);

        let kb = bots_kb.unwrap();
        for row in kb["inline_keyboard"].as_array().unwrap() {
            for btn in row.as_array().unwrap() {
                let cb = btn["callback_data"].as_str().unwrap();
                assert!(cb.len() <= TELEGRAM_CALLBACK_DATA_MAX_BYTES, "cb too long: {cb}");
            }
        }
        let run_cb = kb["inline_keyboard"][0][0]["callback_data"].as_str().unwrap();
        assert_eq!(
            resolve_bot_run_callback(&list.bots, run_cb).unwrap().spec.id,
            long_bot_id
        );
        assert_eq!(
            resolve_bot_run_callback(&list.bots, "bot_run:bot-2").unwrap().spec.id,
            "bot-2"
        );

        let mut items: Vec<NeedsYouItem> = (0..10)
            .map(|i| sample_needs_you(&format!("{long_item_id}-{i}")))
            .collect();
        items[0].summary.push_str(&"가나다라마바사 ".repeat(300));
        let ny_list = NeedsYouListResponse {
            pending_count: items.len(),
            items,
        };
        let (ny_html, ny_kb) = format_needs_you_telegram_html_and_keyboard(&ny_list, true);
        assert!(ny_html.chars().count() <= 4000);
        assert!(!ny_html.contains("sk-proj-ABCDEFGHIJKLMNOPQRSTUVWXYZ"));
        assert!(!ny_html.contains("sk-ant-api03-ABCDEFGHIJKLMNOPQRSTUVWXYZ"));
        assert!(ny_html.contains("&lt;fix&gt;&amp;test"));

        let ny_kb_val = ny_kb.unwrap();
        for row in ny_kb_val["inline_keyboard"].as_array().unwrap() {
            for btn in row.as_array().unwrap() {
                let cb = btn["callback_data"].as_str().unwrap();
                assert!(cb.len() <= TELEGRAM_CALLBACK_DATA_MAX_BYTES, "ny cb too long: {cb}");
            }
        }
        let first_cb = ny_kb_val["inline_keyboard"][0][0]["callback_data"]
            .as_str()
            .unwrap();
        let (matched_item, matched_action) =
            resolve_needs_you_callback(&ny_list.items, first_cb).unwrap();
        assert_eq!(matched_item.id, format!("{long_item_id}-0"));
        assert_eq!(matched_action, "merge_worktree");
    }

    #[tokio::test]
    async fn slow_or_failed_version_check_never_holds_up_the_command() {
        let app = Router::new().route("/api/health", get(std::future::pending::<Json<Value>>));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hung = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let refused = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);

        for base_url in [hung.as_str(), refused.as_str(), "not a url"] {
            let started = std::time::Instant::now();
            let out = with_version_drift_note(&Client::new(), base_url, async { 7 }).await;
            assert_eq!(out, (7, None), "{base_url}");
            // Well under the check's own 1200 ms request timeout.
            assert!(started.elapsed() < Duration::from_millis(1000), "{base_url}");
        }
    }

    #[tokio::test]
    async fn a_refused_merge_says_why_in_words() {
        let answer = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let error = answer.clone();
        let app = Router::new()
            .route("/api/bots/needs-you", get(|| async {
                Json(NeedsYouListResponse { items: vec![sample_needs_you("ny-item-0001")], pending_count: 1 })
            }))
            .route("/api/bots/needs-you/{item_id}/respond", post(move || async move {
                (StatusCode::CONFLICT, Json(json!({ "error": *error.lock().unwrap() })))
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { let _ = axum::serve(listener, app).await; });
        let cfg = TelegramSettings { enabled: true, chat_id: Some(4242), allow_remote_commands: true, ..Default::default() };
        let press = needs_you_callback_data("ny-item-0001", "confirm:merge_worktree");
        let respond = ["respond", "ny-item-0001", "merge_worktree"].map(str::to_owned);
        let client = Client::new();
        for (raw, ko, en) in [
            ("worktree_sensitive_commit",
                "민감 파일을 변경한 커밋이 있어 병합하지 않았습니다. 워크트리에서 커밋 내역을 확인해 주세요.",
                "Merge stopped because a commit changed a sensitive file. Review the worktree history."),
            ("merge_abort_failed",
                "Git이 병합을 중단하지 못했습니다. 다시 시도하기 전에 병합 대상 폴더에서 git status를 실행해 주세요.",
                "Git could not abort the merge. Run git status in the destination folder before retrying."),
            ("merge_conflict: app.ts, lib.ts; merge aborted, main is unchanged",
                "충돌이 있어 병합을 취소했습니다. Git에서 충돌을 해결한 뒤 다시 시도해 주세요. · app.ts, lib.ts",
                "Merge canceled. Resolve the conflicts in Git and retry. · app.ts, lib.ts"),
            ("merge_conflict: [path] merge aborted, main is unchanged",
                "충돌이 있어 병합을 취소했습니다. Git에서 충돌을 해결한 뒤 다시 시도해 주세요.",
                "Merge canceled. Resolve the conflicts in Git and retry."),
            ("base_branch_not_checked_out: check out feature first",
                "먼저 feature 브랜치를 체크아웃해 주세요.", "Check out feature first."),
            ("git_unavailable",
                "Git을 사용할 수 없어 병합하지 않았습니다. Git이 정상적으로 실행되는지 확인한 뒤 다시 시도해 주세요.",
                "Not merged: Git is unavailable. Check that Git runs and retry."),
            ("Item is already resolved", "HTTP 409 Conflict · Item is already resolved", "HTTP 409 Conflict: Item is already resolved"),
        ] {
            *answer.lock().unwrap() = raw.to_owned();
            let (html, _) = try_handle_telegram_bot_callback_at(&client, &base_url, &cfg, 4242, &press).await.unwrap();
            assert_eq!(html, format!("❌ 결정 처리 실패: {ko}"));
            let cli = execute_bots_cli_at(&client, &base_url, &parse_bots_cli_args(&respond, "en").unwrap()).await;
            assert_eq!(cli.unwrap_err(), en);
        }
        server.abort();
    }

    #[tokio::test]
    async fn loopback_cli_mcp_and_telegram_dispatch_end_to_end() {
        let bot = sample_bot("bot-health-01", "Test & Build Health", BotStatus::Idle);
        let mut ny = sample_needs_you("ny-item-0001");
        ny.suggested_actions.push(NeedsYouAction {
            id: "dismiss".into(),
            label_en: "Dismiss".into(),
            label_ko: "닫기".into(),
            style: NeedsYouActionStyle::Secondary,
        });
        let (responded, mut responses) = tokio::sync::mpsc::unbounded_channel();

        let bot_for_list = bot.clone();
        let ny_for_list = ny.clone();
        let ny_for_resp = ny.clone();

        let app = Router::new()
            .route(
                "/api/health",
                get(|| async {
                    Json(json!({
                        "ok": true,
                        "app": "nocap",
                        "version": "1.9.3",
                    }))
                }),
            )
            .route(
                "/api/bots",
                get(move || {
                    let b = bot_for_list.clone();
                    async move {
                        Json(BotsListResponse {
                            bots: vec![b],
                            active_run_count: 0,
                            pending_needs_you_count: 1,
                        })
                    }
                }),
            )
            .route(
                "/api/bots/templates",
                get(|| async {
                    Json(vec![BotTemplate {
                        id: "test_build_health".into(),
                        name_en: "Test & Build Health".into(),
                        name_ko: "테스트 및 빌드 상태 점검".into(),
                        summary_en: "Runs read-only test checks".into(),
                        summary_ko: "읽기 전용으로 테스트 및 빌드를 점검합니다".into(),
                        default_permission: BotPermissionMode::ReadOnly,
                        default_schedule: BotSchedule::default(),
                        default_gate: QuotaGatePolicy::default(),
                        prompt_en: "Check cargo test".into(),
                        prompt_ko: "cargo test 확인".into(),
                    }])
                }),
            )
            .route(
                "/api/bots/{id}/dry-run",
                post(|AxumPath(id): AxumPath<String>| async move {
                    Json(DryRunResponse {
                        gate: GateDecision {
                            admitted: false,
                            deny_reason: Some(GateDenyReason::QuotaDepletedOrBankedTrap),
                            selected_account_id: None,
                            selected_account_label: None,
                            selected_provider: None,
                            candidates: vec![GateCandidateEval {
                                account_id: format!("acc-for-{id}"),
                                label: "Codex Pro".into(),
                                provider: ProviderKind::Codex,
                                remaining_pct: Some(0.0),
                                protected_pct: 20.0,
                                safety_margin_pct: 10.0,
                                surplus_pct: Some(-30.0),
                                session_5h_remaining_pct: Some(0.0),
                                quota_age_secs: Some(30),
                                admitted: false,
                                deny_reason: Some(GateDenyReason::QuotaDepletedOrBankedTrap),
                                detail: "0% remaining with 1 expiring banked reset".into(),
                            }],
                            evaluated_at: Utc::now(),
                        },
                        next_scheduled_runs: vec![],
                    })
                }),
            )
            .route(
                "/api/bots/{id}/run",
                post(|AxumPath(id): AxumPath<String>, Json(req): Json<RunNowRequest>| async move {
                    if req.bypass_schedule {
                        return (StatusCode::OK, Json(json!({
                            "status": "denied", "started": false, "ok": false,
                            "gate": { "admitted": false, "evaluated_at": Utc::now() }
                        })));
                    }
                    (
                        StatusCode::ACCEPTED,
                        Json(json!({
                            "status": "started",
                            "run_id": format!("run-for-{id}"),
                        })),
                    )
                }),
            )
            .route(
                "/api/bots/{id}/runs",
                get(|AxumPath(id): AxumPath<String>, AxumQuery(q): AxumQuery<HashMap<String, String>>| async move {
                    let _ = q.get("limit");
                    Json(BotRunsResponse {
                        bot_id: id.clone(),
                        total: 1,
                        runs: vec![BotRunRecord {
                            id: "run-01".into(),
                            bot_id: id,
                            bot_name: "Test & Build Health".into(),
                            trigger: BotRunTrigger::Manual,
                            outcome: BotRunOutcome::Success,
                            provider: Some(ProviderKind::Codex),
                            duration_ms: Some(4200),
                            exit_code: Some(0),
                            summary: "All tests green (key sk-proj-ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890abcdefgh)".into(),
                            redactions_applied: 1,
                            ..Default::default()
                        }],
                    })
                }),
            )
            .route(
                "/api/bots/needs-you",
                get(move || {
                    let item = ny_for_list.clone();
                    async move {
                        Json(NeedsYouListResponse {
                            items: vec![item],
                            pending_count: 1,
                        })
                    }
                }),
            )
            .route(
                "/api/bots/needs-you/{item_id}/respond",
                post(
                    move |AxumPath(item_id): AxumPath<String>, Json(req): Json<RespondNeedsYouRequest>| {
                        responded.send((item_id.clone(), req.action_id.clone())).unwrap();
                        let mut item = ny_for_resp.clone();
                        async move {
                            item.id = item_id;
                            item.status = NeedsYouStatus::Resolved;
                            item.resolved_action = Some(req.action_id);
                            item.note = req.note;
                            Json(RespondNeedsYouResponse {
                                ok: true,
                                item,
                                message: Some("Merged cleanly".into()),
                            })
                        }
                    },
                ),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = Client::new();

        // 1. CLI execution (EN & KO + prefix matching + secret redaction in --json)
        let list_ko = execute_bots_cli_at(
            &client,
            &base_url,
            &parse_bots_cli_args(&["list".into(), "--ko".into()], "en").unwrap(),
        )
        .await
        .unwrap();
        assert!(list_ko.contains("쿼터 게이트 봇") && list_ko.contains("Test & Build Health"));

        let dry_en = execute_bots_cli_at(
            &client,
            &base_url,
            &parse_bots_cli_args(&["dry-run".into(), "bot-health".into()], "en").unwrap(),
        )
        .await
        .unwrap();
        assert!(dry_en.contains("DENIED") && dry_en.contains("1% quota or less"));

        for (args, expected, status) in [
            ("run bot-health --json", true, "started"),
            ("run bot-health --bypass-schedule --json", false, "denied"),
        ] {
            let words = args.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
            let parsed = parse_bots_cli_args(&words, "en").unwrap();
            let (output, succeeded) = bots_cli_result(&client, &base_url, &parsed).await.unwrap();
            assert_eq!(succeeded, expected);
            assert_eq!(serde_json::from_str::<Value>(&output).unwrap()["status"], status);
        }

        let runs_json = execute_bots_cli_at(
            &client,
            &base_url,
            &parse_bots_cli_args(&["runs".into(), "bot-health".into(), "--json".into()], "en").unwrap(),
        )
        .await
        .unwrap();
        assert!(!runs_json.contains("sk-proj-ABCDEFGHIJKLMNOPQRSTUVWXYZ"));
        assert!(serde_json::from_str::<Value>(&runs_json).is_ok());

        // The version-drift note is returned apart from the command output, so JSON stdout stays clean.
        assert_eq!(
            format_daemon_version_drift_note(
                "1.10.0",
                &json!({"ok": true, "app": "nocap", "version": "1.10.0"}),
            ),
            None
        );
        assert_eq!(
            format_daemon_version_drift_note(
                "1.10.0",
                &json!({"ok": true, "app": "nocap", "version": "v1.10.0"}),
            ),
            None
        );
        assert_eq!(
            format_daemon_version_drift_note(
                "1.10.0",
                &json!({"ok": true, "app": "other", "version": "0.1.0"}),
            ),
            None
        );
        assert_eq!(
            format_daemon_version_drift_note(
                "1.10.0",
                &json!({"ok": true, "app": "nocap", "version": "1.9.3"}),
            ),
            Some(
                "note: nocap CLI v1.10.0 talking to daemon v1.9.3 — re-link or restart nocap.app if needed"
                    .into()
            )
        );
        let (out, live_drift) = with_version_drift_note(&client, &base_url, async { "out" }).await;
        assert_eq!(out, "out");
        assert_eq!(
            live_drift,
            format_daemon_version_drift_note(
                env!("CARGO_PKG_VERSION"),
                &json!({"app": "nocap", "version": "1.9.3"}),
            )
        );
        assert!(live_drift.is_some());

        // 2. MCP read-only status tool
        let mcp_out = mcp_bots_status_at(
            &client,
            &base_url,
            BotsStatusToolArgs {
                view: Some("templates".into()),
                lang: Some("ko".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(mcp_out.contains("테스트 및 빌드 상태 점검"));

        // 3. Telegram authorization enforcement + commands + 22B hashed callbacks
        let mut cfg = TelegramSettings {
            enabled: true,
            bot_token: Some("dummy".into()),
            chat_id: Some(4242),
            allow_remote_commands: true,
            ..Default::default()
        };
        let denied_unauth =
            try_handle_telegram_bot_command_at(&client, &base_url, &cfg, 9999, "/bots")
                .await
                .unwrap();
        assert!(denied_unauth.0.contains("인증되지 않은"));

        let (tg_bots_html, tg_bots_kb) =
            try_handle_telegram_bot_command_at(&client, &base_url, &cfg, 4242, "/bots@nocap_bot")
                .await
                .unwrap();
        assert!(tg_bots_html.contains("Test &amp; Build Health"));
        let br_cb = tg_bots_kb.unwrap()["inline_keyboard"][0][0]["callback_data"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(br_cb.starts_with("cb:br:") && br_cb.len() == 22);

        let (br_reply, _) =
            try_handle_telegram_bot_callback_at(&client, &base_url, &cfg, 4242, &br_cb)
                .await
                .unwrap();
        assert!(br_reply.contains("봇 실행 시작됨") && br_reply.contains("run-for-"));

        // Multi-word `/bot_run <name with spaces>` resolves full bot name cleanly
        let (multi_word_reply, _) = try_handle_telegram_bot_command_at(
            &client,
            &base_url,
            &cfg,
            4242,
            "/bot_run Test & Build Health",
        )
        .await
        .unwrap();
        assert!(
            multi_word_reply.contains("봇 실행 시작됨")
                && multi_word_reply.contains("bot-heal")
                && multi_word_reply.contains("run-for-"),
            "multi-word /bot_run failed: {multi_word_reply}"
        );

        let notif_kb = telegram_needs_you_notification_keyboard_at(
            &client,
            &base_url,
            "bot_needs_you:bot-alpha-1234567890:ny-item-0001",
            true,
        )
        .await
        .unwrap();
        let ny_cb = notif_kb["inline_keyboard"][0][0]["callback_data"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(ny_cb.starts_with("cb:ny:") && ny_cb.len() == 22);

        // Fallback notification keyboard for unknown/worktree item MUST omit `acknowledge`
        let fallback_kb = telegram_needs_you_notification_keyboard_at(
            &client,
            &base_url,
            "bot_needs_you:bot-alpha-1234567890:ny-unknown-worktree",
            true,
        )
        .await
        .unwrap();
        let fallback_str = fallback_kb.to_string();
        assert!(
            !fallback_str.contains(&needs_you_callback_data("ny-unknown-worktree", "acknowledge")),
            "fallback keyboard must never offer acknowledge: {fallback_str}"
        );
        assert!(fallback_str.contains("cb:needs_you"));

        // Worktree-bearing NeedsYouItem must omit `acknowledge` even if injected into suggested_actions
        let mut wt_item = sample_needs_you("ny-wt-no-ack");
        wt_item.worktree_path = Some("/tmp/repo/.nocap-worktrees/ny-wt".into());
        wt_item.suggested_actions.push(NeedsYouAction {
            id: "acknowledge".into(),
            label_en: "Acknowledge".into(),
            label_ko: "확인".into(),
            style: NeedsYouActionStyle::Secondary,
        });
        let wt_kb = build_needs_you_item_keyboard(&wt_item).unwrap().to_string();
        let ack_cb = needs_you_callback_data("ny-wt-no-ack", "acknowledge");
        assert!(
            !wt_kb.contains(&ack_cb),
            "worktree item keyboard must omit acknowledge: {wt_kb}"
        );
        assert!(
            resolve_needs_you_callback(&[wt_item], &ack_cb).is_none(),
            "worktree item callback resolver must reject acknowledge hash"
        );

        let (_, inbox) = try_handle_telegram_bot_command_at(&client, &base_url, &cfg, 4242, "/needs_you")
            .await.unwrap();
        assert_eq!(inbox.unwrap()["inline_keyboard"][1][0]["text"], "#1 🗑️ 닫고 삭제");
        assert_eq!(notif_kb["inline_keyboard"][1][0]["text"], "🗑️ 닫고 삭제");
        for (action, first_cb) in [
            ("merge_worktree", ny_cb),
            ("dismiss", needs_you_callback_data(&ny.id, "dismiss")),
            ("discard_worktree", format!("bot_ny:{}:discard_worktree", ny.id)),
        ] {
            let (question, keyboard) =
                try_handle_telegram_bot_callback_at(&client, &base_url, &cfg, 4242, &first_cb)
                    .await.unwrap();
            assert!(responses.try_recv().is_err(), "{action} acted on the first press");
            assert!(question.contains("&lt;fix&gt;&amp;test") && question.contains("nocap/bot-alpha-fix"));
            assert!(question.contains(if action == "merge_worktree" { "민감 파일" } else { "병합되지 않은 변경" }));
            let keyboard = keyboard.unwrap();
            let row = &keyboard["inline_keyboard"][0];
            let confirm = row[0]["callback_data"].as_str().unwrap();
            assert_eq!(confirm, needs_you_callback_data(&ny.id, &format!("confirm:{action}")));
            assert_eq!(row[1]["text"], "취소");
            assert_eq!(row[1]["callback_data"], "cb:needs_you");
            let (ny_reply, _) = try_handle_telegram_bot_callback_at(&client, &base_url, &cfg, 4242, confirm)
                .await
                .unwrap();
            assert_eq!(responses.try_recv().unwrap(), (ny.id.clone(), action.to_owned()));
            assert!(responses.try_recv().is_err());
            assert!(ny_reply.contains("결정 처리 완료") && ny_reply.contains(action));
        }

        cfg.allow_remote_commands = false;
        assert!(
            telegram_needs_you_notification_keyboard_at(
                &client,
                &base_url,
                "bot_needs_you:ny-item-0001",
                false,
            )
            .await
            .is_none()
        );

        server.abort();
    }
}
