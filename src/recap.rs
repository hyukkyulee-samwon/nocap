use crate::{
    analytics::{
        claude_speed_multiplier, clean_model_name, codex_tier_multiplier, estimate_cost_usd,
    },
    models::ProviderKind,
    sessions::CodexCards,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Instant, SystemTime},
};

pub const DEFAULT_SHARE_BASE_URL: &str = "https://hyukkyulee-samwon.github.io/nocap/recap/";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecapRange {
    Year,
    Days30,
    Days90,
    Days365,
    All,
}

impl RecapRange {
    pub fn from_str_lossy(raw: Option<&str>) -> Self {
        Self::parse_strict(&raw.unwrap_or("year").trim().to_ascii_lowercase()).unwrap_or(Self::Year)
    }

    pub fn parse_strict(raw: &str) -> Option<Self> {
        Some(match raw {
            "year" => Self::Year,
            "30d" | "30" | "1m" => Self::Days30,
            "90d" | "90" | "3m" => Self::Days90,
            "365d" | "365" | "1y" => Self::Days365,
            "all" | "max" | "lifetime" => Self::All,
            _ => return None,
        })
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Year => "year",
            Self::Days30 => "30d",
            Self::Days90 => "90d",
            Self::Days365 => "365d",
            Self::All => "all",
        }
    }
}

/// Compact, privacy-safe payload encoded into `#d=<base64url>` for static sharing.
/// Contains strictly aggregate metrics and sanitized short phrases — NEVER emails,
/// account names, file paths, project names, API keys, or raw transcripts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecapPayload {
    pub v: u32,
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<i32>,
    pub range: String,
    pub from: String,
    pub to: String,
    pub days: u32,
    pub sessions: u32,
    pub messages: u32,
    pub tokens: u64,
    pub out_tokens: u64,
    pub tools: u32,
    pub longest: u32,
    pub avg_len: u32,
    pub hours: [u32; 24],
    pub weekdays: [u32; 7],
    pub streak: u32,
    /// `[provider_id, tokens, sessions, messages, tools, anger]`
    pub providers: Vec<(String, u64, u32, u32, u32, u32)>,
    /// Stacked period timeline: `[label, claude_tokens, codex_tokens, antigravity_tokens]`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timeline: Vec<(String, u64, u64, u64)>,
    /// Top models: `[clean_model_name, tokens]`
    pub models: Vec<(String, u64)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_usd: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_usd: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accounts: Option<u32>,
    pub tasks: Vec<(String, u32)>,
    pub anger: u32,
    pub angry_msgs: u32,
    pub anger_words: Vec<(String, u32)>,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub anger_day: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub most_scolded: Option<String>,
    pub thanks: u32,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub say: String,
    pub words: Vec<(String, u32)>,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub shortest: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub quote: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RecapFilesScanned {
    pub claude: usize,
    pub codex: usize,
    pub codex_archived: usize,
    pub antigravity: usize,
    pub antigravity_cli: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecapMeta {
    pub files_scanned: RecapFilesScanned,
    pub scan_ms: u64,
    pub default_share_base_url: String,
    pub encoded: String,
    pub share_url: String,
    pub local_viewer_url: String,
    pub generated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecapResponse {
    pub payload: RecapPayload,
    pub meta: RecapMeta,
}

#[derive(Debug, Clone, Default)]
pub struct RecapAccountContext {
    pub monthly_subscription_usd: f64,
    pub connected_accounts: u32,
    pub omit_chat_text: bool,
    pub own_claude_sessions: HashSet<String>,
    /// Private tokens (account emails, labels, home username) passed ONLY to the scrubber
    /// so they can never appear inside `words`, `say`, `shortest`, or `quote`.
    pub sensitive_terms: Vec<String>,
}

impl RecapAccountContext {
    pub fn from_accounts<'a>(
        accounts: impl IntoIterator<Item = (&'a str, Option<&'a str>, bool)>,
        monthly_usd: f64,
        monthly_krw: f64,
    ) -> Self {
        let mut ctx = Self {
            monthly_subscription_usd: monthly_usd + monthly_krw / crate::models::KRW_PER_USD,
            ..Self::default()
        };
        for (label, email, enabled) in accounts {
            ctx.connected_accounts += u32::from(enabled);
            if let Some(email) = email { ctx.sensitive_terms.push(email.to_owned()); }
            if !label.trim().is_empty() { ctx.sensitive_terms.push(label.to_owned()); }
        }
        ctx
    }

    pub fn from_dashboard(dash: &crate::models::DashboardResponse, account_store_unavailable: bool) -> Self {
        let mut ctx = Self::from_accounts(
            dash.accounts.iter().map(|a| (a.label.as_str(), a.email.as_deref(), a.enabled)),
            dash.summary.monthly_cost_usd, dash.summary.monthly_cost_krw,
        );
        ctx.omit_chat_text = account_store_unavailable;
        ctx
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileStamp {
    pub(crate) modified: SystemTime,
    pub(crate) len: u64,
}

impl FileStamp {
    fn from_metadata(meta: fs::Metadata) -> Option<Self> {
        Some(Self {
            modified: meta.modified().ok()?,
            len: meta.len(),
        })
    }
}

#[derive(Debug, Clone)]
struct TokenEvent {
    ts: DateTime<Utc>,
    total: u64,
    output: u64,
    usd: f64,
    model: Arc<str>,
    message_id: Option<Arc<str>>,
}

#[derive(Debug, Clone)]
struct ToolEvent {
    ts: DateTime<Utc>,
    tool_id: Option<Arc<str>>,
}

#[derive(Debug, Clone)]
struct HumanMsgEvent {
    ts: DateTime<Utc>,
    uuid: Option<Arc<str>>,
    char_len: usize,
    category: Option<u8>,
    anger_hits: Vec<u8>,
    thanks_hits: u32,
    ending: Option<u8>,
    words: Vec<Arc<str>>,
    short_candidate: Option<String>,
    quote_candidate: Option<(u32, String)>,
}

#[derive(Debug, Clone)]
struct CachedRecapFile {
    provider: ProviderKind,
    is_subagent: bool,
    claude_sdk: bool,
    session_key: Arc<str>,
    codex_stem: Option<String>,
    archive_session_day: Option<NaiveDate>,
    token_events: Vec<TokenEvent>,
    tool_events: Vec<ToolEvent>,
    human_messages: Vec<HumanMsgEvent>,
    fallback_estimate: Option<TokenEvent>,
}

struct CacheSlot {
    stamp: FileStamp,
    file: Arc<CachedRecapFile>,
}

#[derive(Default)]
struct RecapCache {
    files: Mutex<HashMap<PathBuf, CacheSlot>>,
    parse_lock: Mutex<()>,
    #[cfg(test)]
    parses: AtomicUsize,
    #[cfg(test)]
    on_miss: Option<std::sync::Barrier>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceBucket {
    Claude,
    Codex,
    CodexArchived,
    Antigravity,
    AntigravityCli,
}

pub(crate) struct DiscoveredFile {
    pub(crate) path: PathBuf,
    pub(crate) provider: ProviderKind,
    pub(crate) bucket: SourceBucket,
    pub(crate) is_zst: bool,
    pub(crate) stamp: FileStamp,
}

// ============================================================================
// Linguistic Dictionaries (Korean + English)
// ============================================================================

const TASK_CATEGORIES: [&str; 7] = [
    "웹·앱 만들기",
    "디버깅·수정",
    "자동화·설정",
    "글·문서·기획",
    "데이터·분석",
    "영상·이미지 작업",
    "공부·질문",
];

const TASK_KEYWORDS: [&[&str]; 7] = [
    // 0: 웹·앱 만들기
    &[
        "react", "next", "vite", "tailwind", "html", "css", "ui", "ux", "컴포넌트", "화면",
        "버튼", "모달", "앱", "웹", "페이지", "프론트", "백엔드", "api", "rust", "swift",
        "typescript", "빌드", "배포", "서버", "로그인", "만들어", "구현", "추가해", "개발",
        "디자인", "레이아웃", "대시보드", "카드", "뷰어", "기능",
    ],
    // 1: 디버깅·수정
    &[
        "에러", "오류", "버그", "안돼", "안됨", "안 되", "수정", "고쳐", "실패", "깨졌",
        "깨지", "원인", "디버그", "테스트", "검증", "확인", "재현", "멈췄", "느려", "먹통",
        "fix", "bug", "error", "crash", "fail", "broken", "debug", "issue", "warning",
    ],
    // 2: 자동화·설정
    &[
        "설정", "자동화", "스킬", "skill", "mcp", "cli", "크론", "cron", "스크립트", "터미널",
        "git", "커밋", "푸시", "브랜치", "설치", "세팅", "워크플로우", "docker", "hook",
        "config", "환경변수", "권한", "ssh", "github", "배포", "업데이트", "연동", "텔레그램",
        "봇", "알림",
    ],
    // 3: 글·문서·기획
    &[
        "정리", "요약", "문서", "readme", "블로그", "글", "대본", "기획", "아이디어", "초안",
        "번역", "메일", "보고서", "계획", "제안", "카피", "문구", "홍보", "소개", "포스팅",
        "스레드", "트윗", "가이드", "매뉴얼", "노션", "markdown",
    ],
    // 4: 데이터·분석
    &[
        "분석", "계산", "토큰", "통계", "리포트", "차트", "그래프", "sql", "sqlite", "db",
        "쿼리", "비교", "벤치마크", "측정", "가격", "비용", "구독", "수익", "결산", "집계",
        "데이터", "엑셀", "csv", "json", "로그", "패턴", "성능", "최적화",
    ],
    // 5: 영상·이미지 작업
    &[
        "이미지", "사진", "영상", "썸네일", "로고", "아이콘", "그림", "렌더링", "비디오",
        "png", "jpg", "svg", "스크린샷", "캡처", "애니메이션", "셰이더", "홀로그램", "배경",
        "편집", "릴스", "쇼츠", "유튜브", "디자인", "색상", "폰트",
    ],
    // 6: 공부·질문
    &[
        "설명", "알려줘", "뭐야", "뭔가", "왜", "어떻게", "이해", "차이", "원리", "개념",
        "공부", "추천", "궁금", "가능해", "맞아", "맞지", "그치", "어때", "어느", "무슨",
        "해석", "뜻", "비교해", "장단점", "방법", "있나", "있어?",
    ],
];

/// Ordered longest-first so overlapping phrases (e.g. "말했잖아" vs "했잖아") match once.
/// `(needle, display_label, sentence_start_only)`
const ANGER_RULES: &[(&str, &str, bool)] = &[
    ("그게 아니라", "그게 아니라", false),
    ("말했잖아", "말했잖아", false),
    ("도대체", "도대체", false),
    ("제대로", "제대로", false),
    ("이상해", "이상해", false),
    ("이상하", "이상해", false),
    ("몇 번", "몇 번", false),
    ("몇번", "몇 번", false),
    ("왜 또", "왜 또", false),
    ("왜 안", "왜 안", false),
    ("안 되", "안돼", false),
    ("안돼", "안돼", false),
    ("안됨", "안돼", false),
    ("했잖아", "했잖아", false),
    ("틀렸", "틀렸어", false),
    ("짜증", "짜증", false),
    ("답답", "답답", false),
    ("별로", "별로", false),
    ("다시", "다시", false),
    ("미쳤", "미쳤", false),
    ("최악", "최악", false),
    ("아니", "아니", true),
    ("!!", "!!", false),
    ("??", "??", false),
];

const THANKS_WORDS: &[&str] = &[
    "고마워",
    "고맙",
    "감사",
    "땡큐",
    "좋아",
    "좋네",
    "좋다",
    "잘했",
    "최고",
    "완벽",
    "대박",
    "굿",
    "멋지",
    "훌륭",
    "천재",
    "깔끔",
    "만족",
    "thank you",
    "thanks",
    "awesome",
    "perfect",
];

/// Ordered longest-first so specific endings win over generic "해줘"/"줘".
const SAY_ENDINGS: &[&str] = &[
    "만들어줘",
    "확인해줘",
    "수정해줘",
    "정리해줘",
    "고쳐줘",
    "알려줘",
    "보여줘",
    "설명해줘",
    "찾아줘",
    "바꿔줘",
    "전달해줘",
    "부탁해",
    "진행해",
    "해줘",
    "해봐",
    "할까",
    "가능해",
    "됐어",
    "맞아",
    "맞지",
    "그치",
    "어때",
    "줘",
    "봐",
];

const STOPWORDS: &[&str] = &[
    // Korean grammar / connectors / fillers
    "그리고", "그래서", "하지만", "그런데", "그러면", "그래도", "그러나", "또는", "혹은",
    "이거", "저거", "그거", "이것", "저것", "그것", "여기", "거기", "저기", "이건", "그건",
    "저건", "이게", "그게", "저게", "하는", "있는", "없는", "되는", "같은", "이런", "저런",
    "그런", "어떤", "모든", "다른", "많은", "위한", "대한", "통해", "에서", "으로", "하고",
    "해서", "하면", "해야", "하고", "입니다", "합니다", "습니다", "있습니다", "없습니다",
    "해주세요", "해줘", "줘", "있어", "없어", "돼", "돼요", "해요", "할게", "볼게", "같아",
    "것도", "것을", "것이", "수는", "수가", "때문", "때문에", "정도", "부분", "경우", "현재",
    "지금", "바로", "그냥", "좀", "더", "잘", "안", "못", "다", "너무", "정말", "진짜",
    "완전", "약간", "조금", "많이", "계속", "전부", "모두", "하나", "있나", "있을까", "어떻게",
    "왜", "뭐", "무슨", "어디", "언제", "누가", "나도", "너도", "우리", "제가", "나는", "내가",
    // English stopwords & generic code words
    "the", "and", "for", "with", "this", "that", "from", "have", "will", "would", "could",
    "should", "what", "when", "where", "which", "there", "their", "about", "into", "your",
    "please", "make", "need", "want", "just", "like", "also", "more", "some", "only", "then",
    "than", "been", "being", "were", "they", "them", "here", "does", "done", "file", "code",
    "true", "false", "null", "none", "const", "return", "function", "import", "export",
];

// ============================================================================
// Privacy & Secret Scrubber
// ============================================================================

struct PrivacyGuard {
    blocked_terms: Vec<String>,
}

impl PrivacyGuard {
    fn new(home: Option<&Path>, extra_terms: &[String]) -> Self {
        let mut blocked = Vec::new();
        if let Some(h) = home
            && let Some(user) = h.file_name().and_then(|s| s.to_str())
        {
            let u = user.trim().to_ascii_lowercase();
            if u.len() >= 3 && u != "user" && u != "admin" {
                blocked.push(u);
            }
        }
        for raw in extra_terms {
            let trimmed = raw.trim().to_ascii_lowercase();
            if trimmed.len() >= 4 {
                blocked.push(trimmed.clone());
            }
            if let Some((local, domain)) = trimmed.split_once('@') {
                if local.len() >= 4 {
                    blocked.push(local.to_owned());
                }
                if let Some(host) = domain.split('.').next()
                    && host.len() >= 4
                    && !matches!(
                        host,
                        "gmail" | "naver" | "kakao" | "daum" | "icloud" | "outlook" | "hotmail" | "yahoo" | "proton"
                    )
                {
                    blocked.push(host.to_owned());
                }
            }
        }
        blocked.sort();
        blocked.dedup();
        Self {
            blocked_terms: blocked,
        }
    }

    fn is_safe_public_text(&self, s: &str) -> bool {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return false;
        }
        let lower = trimmed.to_ascii_lowercase();

        // 1. Secret / credential / token prefixes & keywords
        const SECRET_PATTERNS: &[&str] = &[
            "sk-", "sk_", "pk_", "ghp_", "gho_", "ghu_", "ghs_", "github_pat_", "aiza",
            "akia", "asia", "xoxb-", "xoxp-", "xoxa-", "bearer ", "eyj", "-----begin",
            "npm_", "hf_", "ant-", "ya29.", "password", "passwd", "secret", "apikey",
            "api_key", "access_token", "refresh_token", "private_key", "client_secret",
            "비밀번호", "비번", "계좌", "주민번호", "카드번호", "인증번호", "전화번호",
            "신용카드", "cvc",
        ];
        if SECRET_PATTERNS.iter().any(|pat| lower.contains(pat)) {
            return false;
        }

        // 2. URLs, emails, file paths
        if lower.contains("http://")
            || lower.contains("https://")
            || lower.contains("www.")
            || lower.contains("/users/")
            || lower.contains("/home/")
            || lower.contains("/var/")
            || lower.contains("/tmp/")
            || lower.contains("~/")
            || lower.contains("c:\\")
            || lower.contains(".env")
            || lower.contains(".pem")
            || lower.contains(".key")
            || lower.contains(".sqlite")
            || lower.contains("store.json")
        {
            return false;
        }
        if trimmed.contains('@') && trimmed.contains('.') {
            return false;
        }
        if lower.contains(".com")
            || lower.contains(".co.kr")
            || lower.contains(".net")
            || lower.contains(".org")
            || lower.contains(".io/")
            || lower.contains(".ai/")
            || lower.contains(".dev/")
        {
            return false;
        }

        // 3. Long digit runs (phones, accounts, RRN, ports+IPs)
        let mut digit_run = 0usize;
        let mut total_digits = 0usize;
        for ch in trimmed.chars() {
            if ch.is_ascii_digit() {
                digit_run += 1;
                total_digits += 1;
                if digit_run >= 6 {
                    return false;
                }
            } else {
                digit_run = 0;
            }
        }
        if total_digits >= 8 {
            return false;
        }

        // 4. High-entropy ASCII token-like runs (>= 16 contiguous [A-Za-z0-9_-] with both alpha & digit)
        let mut run_len = 0usize;
        let mut run_alpha = false;
        let mut run_digit = false;
        for ch in trimmed.chars() {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                run_len += 1;
                run_alpha |= ch.is_ascii_alphabetic();
                run_digit |= ch.is_ascii_digit();
                if run_len >= 16 && run_alpha && run_digit {
                    return false;
                }
            } else {
                run_len = 0;
                run_alpha = false;
                run_digit = false;
            }
        }

        // 5. IPv4-like pattern
        if trimmed
            .split(|c: char| !c.is_ascii_digit() && c != '.')
            .any(|tok| {
                let parts: Vec<&str> = tok.split('.').collect();
                parts.len() == 4
                    && parts
                        .iter()
                        .all(|p| !p.is_empty() && p.len() <= 3 && p.chars().all(|c| c.is_ascii_digit()))
            })
        {
            return false;
        }

        // 6. User-specific sensitive terms (OS username, account email local/org domain)
        for term in &self.blocked_terms {
            if lower.contains(term.as_str()) {
                return false;
            }
        }

        true
    }

    fn sanitize_quote(&self, raw: &str) -> Option<String> {
        let collapsed = collapse_whitespace(raw);
        let trimmed = collapsed.trim();
        if trimmed.chars().count() < 6 {
            return None;
        }
        // Reject code blocks, markdown headers, JSON, stack traces, shell commands
        if trimmed.contains("```")
            || trimmed.contains('{')
            || trimmed.contains('}')
            || trimmed.contains("=>")
            || trimmed.contains("::")
            || trimmed.starts_with('#')
            || trimmed.starts_with('$')
            || trimmed.starts_with('/')
            || trimmed.starts_with('<')
        {
            return None;
        }
        if !self.is_safe_public_text(trimmed) {
            return None;
        }
        // Truncate cleanly at 36 Unicode scalar values
        let chars: Vec<char> = trimmed.chars().collect();
        if chars.len() <= 36 {
            Some(trimmed.to_owned())
        } else {
            let mut cut: String = chars[..34].iter().collect();
            while cut.ends_with(' ') {
                cut.pop();
            }
            cut.push('…');
            Some(cut)
        }
    }
}

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(256));
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws && !out.is_empty() {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out.trim().to_owned()
}

// ============================================================================
// Text Extraction & Linguistic Classification
// ============================================================================

fn strip_tag_block(s: &mut String, open_prefix: &str, close_tag: &str) {
    while let Some(start) = s.find(open_prefix) {
        if let Some(rel_end) = s[start..].find(close_tag) {
            let end = start + rel_end + close_tag.len();
            s.replace_range(start..end, " ");
        } else {
            s.truncate(start);
            break;
        }
    }
}

pub(crate) fn clean_human_text(raw: &str) -> Option<String> {
    let mut s = crate::sessions::compose_hangul(raw.trim());
    if s.contains('<') {
        s = strip_injected_markup(s);
    }
    let trimmed = s.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('<')
        || trimmed.starts_with("[Request interrupted")
        || trimmed.starts_with("# AGENTS.md instructions")
        || trimmed.starts_with("Base directory for this skill:")
        || trimmed.starts_with("The following is a <SYSTEM_MESSAGE>")
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn strip_injected_markup(mut s: String) -> String {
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
    for (open, close) in [
        ("<system-reminder>", "</system-reminder>"),
        ("<command-message>", "</command-message>"),
        ("<command-name>", "</command-name>"),
        ("<local-command-caveat>", "</local-command-caveat>"),
        ("<local-command-stdout>", "</local-command-stdout>"),
        ("<task-notification>", "</task-notification>"),
        ("<environment_context>", "</environment_context>"),
        ("<permissions instructions>", "</permissions instructions>"),
        ("<INSTRUCTIONS>", "</INSTRUCTIONS>"),
        ("<CONTEXT_SUMMARY>", "</CONTEXT_SUMMARY>"),
        (
            "<external_codex_apps_open_page",
            "</external_codex_apps_open_page>",
        ),
        ("<recommended_plugins", "</recommended_plugins>"),
        (
            "The following is an <EPHEMERAL_MESSAGE>",
            "</EPHEMERAL_MESSAGE>",
        ),
        ("<EPHEMERAL_MESSAGE>", "</EPHEMERAL_MESSAGE>"),
        ("<USER_SETTINGS_CHANGE>", "</USER_SETTINGS_CHANGE>"),
        ("<message sender=", "</message>"),
    ] {
        strip_tag_block(&mut s, open, close);
    }
    while let Some(start) = s.find("<pasted_content") {
        if let Some(gt) = s[start..].find('>') {
            s.replace_range(start..start + gt + 1, "");
        } else {
            break;
        }
    }
    s.replace("</pasted_content>", "")
}

pub(crate) fn extract_claude_user_text(content: &Value) -> Option<String> {
    if let Some(s) = content.as_str() {
        return clean_human_text(s);
    }
    let arr = content.as_array()?;
    let mut parts = Vec::new();
    for item in arr {
        let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
        if item_type == "text"
            && let Some(txt) = item.get("text").and_then(Value::as_str)
            && let Some(cleaned) = clean_human_text(txt)
        {
            parts.push(cleaned);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

pub(crate) fn codex_user_piece(raw: &str, quote_questions: bool) -> Option<String> {
    let block = raw.trim();
    if !block.starts_with("<send_user_message_question_reply>") {
        return clean_human_text(raw);
    }
    let pairs = crate::sessions::question_answers(block)?;
    let parts: Vec<_> = pairs.into_iter().map(|(question, answer)| {
        if quote_questions && !question.is_empty() {
            format!("> {}\n{answer}", question.lines().collect::<Vec<_>>().join("\n> "))
        } else {
            answer
        }
    }).collect();
    Some(parts.join("\n\n"))
}

fn extract_codex_user_text(content: &Value, clean: impl Fn(&str) -> Option<String>) -> Option<String> {
    if let Some(s) = content.as_str() {
        return clean(s);
    }
    let arr = content.as_array()?;
    let mut parts = Vec::new();
    for item in arr {
        let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
        if matches!(item_type, "tool_use" | "tool_result" | "thinking") {
            continue;
        }
        if let Some(txt) = item.get("text").and_then(Value::as_str)
            && let Some(cleaned) = clean(txt)
        {
            parts.push(cleaned);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

/// `(category, keyword bit within the category, keyword)`
type TaskKeywordEntry = (u8, u64, &'static str);

/// Task keywords bucketed by the low byte of their first character, so a message is scanned once.
fn task_keyword_index() -> &'static [Vec<TaskKeywordEntry>] {
    static INDEX: OnceLock<Vec<Vec<TaskKeywordEntry>>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut buckets: Vec<Vec<TaskKeywordEntry>> = vec![Vec::new(); 256];
        for (category, keywords) in TASK_KEYWORDS.iter().enumerate() {
            for (bit, &keyword) in keywords.iter().enumerate() {
                if let Some(first) = keyword.chars().next() {
                    buckets[(first as usize) & 0xFF].push((category as u8, 1u64 << bit, keyword));
                }
            }
        }
        buckets
    })
}

#[optimize(speed)]
fn classify_task(text_lower: &str) -> Option<u8> {
    let index = task_keyword_index();
    let mut found = [0u64; TASK_KEYWORDS.len()];
    for (pos, ch) in text_lower.char_indices() {
        for &(category, bit, keyword) in &index[(ch as usize) & 0xFF] {
            let seen = &mut found[category as usize];
            if (*seen & bit) == 0 && text_lower[pos..].starts_with(keyword) {
                *seen |= bit;
            }
        }
    }
    let mut best: Option<(u8, u32)> = None;
    for (idx, seen) in found.iter().enumerate() {
        let score = seen.count_ones();
        if score > 0 && best.is_none_or(|(_, b)| score > b) {
            best = Some((idx as u8, score));
        }
    }
    best.map(|(i, _)| i)
}

fn is_standalone_sentence_start_ani(text: &str, byte_idx: usize) -> bool {
    // Must be at start of string or preceded only by whitespace/sentence punctuation
    let prefix = &text[..byte_idx];
    let at_start = prefix.is_empty()
        || prefix
            .chars()
            .rev()
            .find(|c| !c.is_whitespace())
            .is_none_or(|c| matches!(c, '.' | '!' | '?' | '\n' | ',' | '"' | '\''));
    if !at_start {
        return false;
    }
    let after = &text[byte_idx + "아니".len()..];
    match after.chars().next() {
        None => true,
        Some(ch) if ch.is_whitespace() || matches!(ch, ',' | '.' | '!' | '?' | '~' | '…') => true,
        _ => false,
    }
}

#[optimize(speed)]
fn detect_anger_hits(text: &str) -> Vec<u8> {
    let mut hits = Vec::new();
    let bytes = text.as_bytes();
    let mut covered = vec![false; bytes.len()];

    for (rule_idx, (needle, _label, start_only)) in ANGER_RULES.iter().enumerate() {
        let mut search_from = 0usize;
        while search_from < text.len() {
            let Some(rel) = text[search_from..].find(needle) else {
                break;
            };
            let abs = search_from + rel;
            let end = abs + needle.len();
            search_from = end;
            if covered[abs..end].iter().any(|&c| c) {
                continue;
            }
            if *start_only && !is_standalone_sentence_start_ani(text, abs) {
                continue;
            }
            for slot in &mut covered[abs..end] {
                *slot = true;
            }
            hits.push(rule_idx as u8);
        }
    }
    hits
}

fn detect_thanks_hits(text_lower: &str) -> u32 {
    let mut count = 0u32;
    for kw in THANKS_WORDS {
        if text_lower.contains(kw) {
            count += 1;
        }
    }
    count
}

fn detect_ending(text: &str) -> Option<u8> {
    let trimmed = text.trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, '.' | '!' | '?' | '~' | '…' | '"' | '\'' | ')' | 'ㅋ' | 'ㅎ')
    });
    if trimmed.is_empty() {
        return None;
    }
    for (idx, ending) in SAY_ENDINGS.iter().enumerate() {
        if trimmed.ends_with(ending) {
            return Some(idx as u8);
        }
    }
    None
}

fn extract_habit_words(text: &str) -> Vec<Arc<str>> {
    static STOPWORD_SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    let stopwords = STOPWORD_SET.get_or_init(|| STOPWORDS.iter().copied().collect());
    let mut out = Vec::new();
    for raw_tok in text.split_whitespace() {
        let tok = raw_tok.trim_matches(|c: char| {
            matches!(
                c,
                '.' | ',' | '!' | '?' | '~' | '…' | '"' | '\'' | '(' | ')' | '[' | ']' | '{'
                    | '}' | '<' | '>' | ':' | ';' | '-' | '`' | '*' | '·'
            )
        });
        let char_len = tok.chars().count();
        if !(2..=10).contains(&char_len) {
            continue;
        }
        // Keep natural Korean or simple lowercase words, skip code/URLs/paths/numbers
        if tok.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if tok.chars().any(|c| {
            matches!(
                c,
                '/' | '\\' | '_' | '@' | '#' | '$' | '%' | '=' | '+' | '|' | '.' | ':' | '`'
            )
        }) {
            continue;
        }
        let has_hangul = tok.chars().any(|c| ('\u{AC00}'..='\u{D7A3}').contains(&c));
        let all_ascii_alpha = tok.chars().all(|c| c.is_ascii_alphabetic());
        if !has_hangul && !all_ascii_alpha {
            continue;
        }
        let lower = tok.to_ascii_lowercase();
        if stopwords.contains(lower.as_str()) {
            continue;
        }
        out.push(Arc::from(if has_hangul { tok } else { lower.as_str() }));
    }
    out
}

fn build_human_msg_event(
    ts: DateTime<Utc>,
    uuid: Option<Arc<str>>,
    text: &str,
) -> HumanMsgEvent {
    let char_len = text.chars().count();
    let lower = text.to_ascii_lowercase();
    let category = classify_task(&lower);

    // Exclude >600-char messages from tone/habit analysis (likely pasted logs/docs)
    if char_len > 600 {
        return HumanMsgEvent {
            ts,
            uuid,
            char_len,
            category,
            anger_hits: Vec::new(),
            thanks_hits: 0,
            ending: None,
            words: Vec::new(),
            short_candidate: None,
            quote_candidate: None,
        };
    }

    let anger_hits = detect_anger_hits(text);
    let thanks_hits = detect_thanks_hits(&lower);
    let ending = detect_ending(text);
    let words = extract_habit_words(text);
    let short_candidate = if (1..=10).contains(&char_len) {
        Some(collapse_whitespace(text))
    } else {
        None
    };
    let has_strong_anger = anger_hits
        .iter()
        .any(|&idx| ANGER_RULES[idx as usize].1 != "다시");
    let quote_candidate = if has_strong_anger && (6..=90).contains(&char_len) {
        Some((anger_hits.len() as u32, collapse_whitespace(text)))
    } else {
        None
    };

    HumanMsgEvent {
        ts,
        uuid,
        char_len,
        category,
        anger_hits,
        thanks_hits,
        ending,
        words,
        short_candidate,
        quote_candidate,
    }
}

// ============================================================================
// Streaming Line Reader (Plain + Pure-Rust Zstd)
// ============================================================================

/// Feeds every complete line to `on_line`, stopping at the first read error and returning it.
/// Lines delivered before the error are intact, so callers may keep them.
#[optimize(speed)]
pub(crate) fn for_each_line_checked<R: BufRead>(mut reader: R, mut on_line: impl FnMut(&str)) -> io::Result<()> {
    let mut buf = Vec::with_capacity(8192);
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            return Ok(());
        }
        while matches!(buf.last(), Some(b'\n' | b'\r')) {
            buf.pop();
        }
        if buf.is_empty() {
            continue;
        }
        match std::str::from_utf8(&buf) {
            Ok(s) => on_line(s),
            Err(_) => on_line(&String::from_utf8_lossy(&buf)),
        }
    }
}

/// Defer a decode error until the line reader has consumed the decoder's retained window.
struct TranscriptDecoder<R: Read> {
    stream: ruzstd::decoding::StreamingDecoder<R, ruzstd::decoding::FrameDecoder>,
    error: Option<io::Error>,
}

impl<R: Read> Read for TranscriptDecoder<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.error.is_none() {
            match self.stream.read(buf) {
                Ok(n) => return Ok(n),
                Err(e) => self.error = Some(e),
            }
            // ruzstd keeps a window for back-references until the last block. Supply an
            // empty final raw block and optional checksum solely to release those bytes.
            let end = [1, 0, 0, 0, 0, 0, 0];
            let _ = self.stream.decoder.decode_blocks(&end[..], ruzstd::decoding::BlockDecodingStrategy::UptoBlocks(1));
        }
        let n = self.stream.decoder.read(buf)?;
        // An error instead of EOF keeps read_until from delivering a truncated final line.
        if n == 0 && !buf.is_empty() { return Err(self.error.take().unwrap()); }
        Ok(n)
    }
}

/// Streams transcript lines and reports mid-stream I/O, zstd decode, and zstd checksum failures.
/// Damaged zstd data is always reported as `InvalidData`.
pub(crate) fn read_transcript_lines_checked(path: &Path, is_zst: bool, on_line: impl FnMut(&str)) -> io::Result<()> {
    let file = File::open(path)?;
    if !is_zst {
        return for_each_line_checked(BufReader::with_capacity(256 * 1024, file), on_line);
    }
    let corrupt = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
    let stream = ruzstd::decoding::StreamingDecoder::new(BufReader::with_capacity(256 * 1024, file))
        .map_err(|e| corrupt(&format!("zstd init: {e}")))?;
    let mut decoder = TranscriptDecoder { stream, error: None };
    for_each_line_checked(BufReader::with_capacity(256 * 1024, &mut decoder), on_line)
        .map_err(|e| corrupt(&format!("zstd decode: {e}")))?;
    // ruzstd reads the frame checksum but leaves comparing it to the caller.
    let expected = decoder.stream.decoder.get_checksum_from_data();
    if expected.is_some() && expected != decoder.stream.decoder.get_calculated_checksum() {
        return Err(corrupt("zstd checksum mismatch"));
    }
    Ok(())
}

/// Best-effort variant for live summaries: keeps what was readable and only fails if nothing was.
pub(crate) fn read_transcript_lines(path: &Path, is_zst: bool, on_line: impl FnMut(&str)) -> io::Result<()> {
    let mut read_any = false;
    let mut on_line = on_line;
    let result = read_transcript_lines_checked(path, is_zst, |line| {
        read_any = true;
        on_line(line);
    });
    if read_any { Ok(()) } else { result }
}

pub(crate) fn transcript_reader(file: File, is_zst: bool) -> io::Result<Box<dyn BufRead>> {
    let reader = BufReader::with_capacity(64 * 1024, file);
    if !is_zst { return Ok(Box::new(reader)); }

    struct Checked(TranscriptDecoder<BufReader<File>>);
    impl Read for Checked {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.read(buf)?;
            if n == 0 && !buf.is_empty() {
                let decoder = &self.0.stream.decoder;
                let expected = decoder.get_checksum_from_data();
                if expected.is_some() && expected != decoder.get_calculated_checksum() {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "zstd checksum mismatch"));
                }
            }
            Ok(n)
        }
    }
    let stream = ruzstd::decoding::StreamingDecoder::new(reader)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    let checked = Checked(TranscriptDecoder { stream, error: None });
    Ok(Box::new(BufReader::with_capacity(64 * 1024, checked)))
}

pub(crate) fn parse_rfc3339_utc(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

/// Zero-allocation fast extractor for simple ASCII JSON string fields like `"created_at":"..."`.
#[inline]
#[optimize(speed)]
fn fast_json_str<'a>(line: &'a str, key_quoted: &str) -> Option<&'a str> {
    let idx = line.find(key_quoted)?;
    let rest = line[idx + key_quoted.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(&rest[..end])
}

/// Zero-allocation fast extractor for unsigned integer JSON fields like `"input_tokens":1234`.
#[inline]
#[optimize(speed)]
fn fast_json_u64(line: &str, key_quoted: &str) -> u64 {
    let Some(idx) = line.find(key_quoted) else {
        return 0;
    };
    let rest = line[idx + key_quoted.len()..].trim_start();
    let Some(rest) = rest.strip_prefix(':') else {
        return 0;
    };
    let rest = rest.trim_start();
    let digits_end = rest
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digits_end == 0 {
        return 0;
    }
    rest[..digits_end].parse::<u64>().unwrap_or(0)
}

// ============================================================================
// Per-Provider Parsers
// ============================================================================

pub(crate) fn transcript_key(provider: &str, path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_suffix(".jsonl.zst").or_else(|| name.strip_suffix(".jsonl"))?;
    let uuid = |s: &str| s.len() == 36 && uuid::Uuid::try_parse(s).is_ok();
    match provider {
        "claude" if uuid(stem) => Some(format!("claude:{stem}")),
        "codex" => {
            let rest = stem.strip_prefix("rollout-")?;
            let len = if rest.as_bytes().get(rest.len().checked_sub(37)?) == Some(&b'_') { 73 } else { 36 };
            let (prefix, id) = rest.split_at_checked(rest.len().checked_sub(len)?)?;
            if prefix.len() <= 1 || !prefix.ends_with('-') {
                return None;
            }
            let valid = match id.split_once('_') {
                Some((thread, segment)) => uuid(thread) && uuid(segment),
                None => uuid(id),
            };
            valid.then(|| format!("codex:{id}"))
        }
        _ => None,
    }
}

fn parse_claude_recap_file(path: &Path, stamp: FileStamp) -> io::Result<CachedRecapFile> {
    let fallback_ts = DateTime::<Utc>::from(stamp.modified);
    let in_subagents = path.components().any(|c| c.as_os_str() == "subagents");
    let mut is_subagent = in_subagents;
    let mut saw_main_message = false;
    let mut saw_sdk = false;
    let mut saw_human = false;
    let mut saw_sidechain = false;
    let mut session_id: Option<String> = None;
    let mut token_events = Vec::new();
    let mut tool_events = Vec::new();
    let mut human_messages = Vec::new();

    read_transcript_lines(path, false, |line| {
        let is_user_line =
            line.contains("\"type\":\"user\"") || line.contains("\"type\": \"user\"");
        let is_asst_line =
            line.contains("\"type\":\"assistant\"") || line.contains("\"type\": \"assistant\"");
        let only_result = is_user_line && (line.contains("\"type\":\"tool_result\"") || line.contains("\"type\": \"tool_result\""))
            && !line.contains("\"text\"");
        let skip = (is_user_line && is_subagent) || only_result
            || (is_asst_line && !line.contains("\"usage\"") && !line.contains("\"tool_use\""))
            || (!is_user_line && !is_asst_line && !line.contains("\"attachment\""));
        let origin_fields = || line.contains("\"entrypoint\"") || line.contains("\"turnOrigin\"") || line.contains("\"promptSource\"");
        if skip && (saw_human || !origin_fields()) {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let ep = v.get("entrypoint").and_then(Value::as_str)
            .or_else(|| v.pointer("/attachment/entrypoint").and_then(Value::as_str));
        let origin = v.get("turnOrigin").and_then(Value::as_str);
        saw_sdk |= ep == Some("sdk-cli") || origin == Some("sdk") || v.get("promptSource").and_then(Value::as_str) == Some("sdk");
        saw_human |= origin == Some("human") || matches!(ep, Some("cli" | "claude-desktop"));
        if skip {
            return;
        }
        if session_id.is_none()
            && let Some(sid) = v.get("sessionId").and_then(Value::as_str)
            && !sid.is_empty()
        {
            session_id = Some(sid.to_owned());
        }
        let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
        let queued = if kind == "attachment" && !is_subagent {
            crate::sessions::queued_prompt(&v)
        } else {
            None
        };
        if !matches!(kind, "user" | "assistant") && queued.is_none() {
            return;
        }
        let ts = v
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_utc)
            .unwrap_or(fallback_ts);
        let sidechain = v.get("isSidechain").and_then(Value::as_bool) == Some(true);
        let is_meta = v.get("isMeta").and_then(Value::as_bool) == Some(true);
        if sidechain {
            saw_sidechain = true;
        } else if !is_meta {
            saw_main_message = true;
        }

        if kind == "assistant" {
            let Some(msg) = v.get("message") else { return };
            // 1. Token usage
            if let Some(usage) = msg.get("usage").and_then(Value::as_object) {
                let raw_model = msg
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("claude-sonnet");
                if !raw_model.starts_with('<') {
                    let count = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
                    let input = count("input_tokens");
                    let output = count("output_tokens");
                    let read = count("cache_read_input_tokens");
                    let write = count("cache_creation_input_tokens");
                    let total = input + output + read + write;
                    if total > 0 {
                        let model = clean_model_name(raw_model);
                        let (speed, _) = claude_speed_multiplier(
                            usage.get("speed").and_then(Value::as_str),
                            usage.get("service_tier").and_then(Value::as_str),
                            usage.get("inference_geo").and_then(Value::as_str),
                        );
                        let usd = estimate_cost_usd(
                            ProviderKind::Claude,
                            &model,
                            [input, output, read, write],
                            speed,
                            false,
                        );
                        token_events.push(TokenEvent {
                            ts,
                            total,
                            output,
                            usd,
                            model: Arc::from(model),
                            message_id: msg.get("id").and_then(Value::as_str).map(Arc::from),
                        });
                    }
                }
            }

            // 2. Tool calls
            if let Some(arr) = msg.get("content").and_then(Value::as_array) {
                for block in arr {
                    if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                        tool_events.push(ToolEvent {
                            ts,
                            tool_id: block.get("id").and_then(Value::as_str).map(Arc::from),
                        });
                    }
                }
            }
        } else if !sidechain && !is_meta && !is_subagent
            && v.get("isCompactSummary").and_then(Value::as_bool) != Some(true)
            && let Some(text) = queued.or_else(|| v.pointer("/message/content").and_then(extract_claude_user_text))
        {
            let uuid = v.get("uuid").and_then(Value::as_str).map(Arc::from);
            human_messages.push(build_human_msg_event(ts, uuid, &text));
        }
    })?;

    if saw_sidechain && !saw_main_message {
        is_subagent = true;
    }

    let session_key = Arc::from(transcript_key("claude", path).unwrap_or_else(|| {
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("unknown");
        format!("claude:{}", session_id.as_deref().unwrap_or(stem))
    }));

    Ok(CachedRecapFile {
        provider: ProviderKind::Claude,
        is_subagent,
        claude_sdk: saw_sdk && !saw_human,
        session_key,
        codex_stem: None,
        archive_session_day: token_events.first().filter(|_| !in_subagents).map(|ev| ev.ts.date_naive()),
        token_events,
        tool_events,
        human_messages,
        fallback_estimate: None,
    })
}

pub(crate) fn codex_payload_is_headless(payload: &Value) -> bool {
    let is_sub = |s: &str| s.to_ascii_lowercase().contains("subagent");
    payload.get("source").is_some_and(|src| {
        src.as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("exec") || is_sub(s))
            || src.as_object().is_some_and(|m| m.contains_key("subagent"))
    }) || payload
        .get("originator")
        .and_then(Value::as_str)
        .is_some_and(|o| o.eq_ignore_ascii_case("codex_exec") || is_sub(o))
        || payload
            .get("thread_source")
            .and_then(Value::as_str)
            .is_some_and(is_sub)
}

/// Only the canonical prefix can identify a row without parsing the whole payload.
fn codex_response_kind(line: &str) -> Option<&str> {
    line.strip_prefix("{\"timestamp\":\"")
        .and_then(|rest| rest.split_once('"'))
        .and_then(|(_, rest)| {
            rest.strip_prefix(",\"type\":\"response_item\",\"payload\":{\"type\":\"")
        })
        .and_then(|rest| rest.split_once('"').map(|(kind, _)| kind))
}

// Consume the preceding row even on a mirror so a third identical prompt starts a new pair.
pub(crate) fn codex_prompt(
    previous: Option<(bool, String)>,
    is_event: bool,
    text: String,
) -> Option<(bool, String)> {
    if previous.is_some_and(|(event, prev)| event != is_event && prev == text) {
        None
    } else {
        Some((is_event, text))
    }
}

fn parse_codex_recap_file(
    path: &Path,
    is_zst: bool,
    stamp: FileStamp,
) -> io::Result<CachedRecapFile> {
    let fallback_ts = DateTime::<Utc>::from(stamp.modified);
    let mut is_subagent = false;
    let mut session_id: Option<String> = None;
    let mut cur_model: Arc<str> = Arc::from("gpt-6-codex");
    let mut cur_tier = "default".to_owned();

    let mut session_day = None;
    let mut history = crate::analytics::CodexHistory::default();
    let mut copied_through = None;
    let mut fallback_copied_through = None;
    let mut prev = None;
    let mut rec_prev = None;
    let mut saw_token_count = false;
    let counts = |usage: &Value| {
        let count = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
        let input = count("input_tokens");
        let output = count("output_tokens");
        let total = usage.get("total_tokens").and_then(Value::as_u64)
            .unwrap_or_else(|| input.saturating_add(output));
        [total, input, count("cached_input_tokens"), output]
    };
    let mut fallback_token_events: Vec<TokenEvent> = Vec::new();

    let mut token_events = Vec::new();
    let mut tool_events = Vec::new();
    let mut human_messages = Vec::new();
    let mut last_user = None;
    let mut cards = CodexCards::default();
    let mut seen_cards = HashSet::new();

    read_transcript_lines(path, is_zst, |line| {
        history.observe_start(line);
        let kind = codex_response_kind(line);
        let card_reply = !cards.is_empty()
            && line.contains("\"function_call_output\"")
            && cards.contains(fast_json_str(line, "\"call_id\""));
        if matches!(kind, Some("custom_tool_call_output" | "function_call_output")) && !card_reply {
            return;
        }
        // Only the canonical prefix proves this is a call. A user may literally
        // type "function_call". Check other layouts through the parsed row.
        let call = matches!(kind, Some("custom_tool_call" | "function_call" | "local_shell_call" | "web_search_call" | "mcp_tool_call"));
        let card = kind == Some("function_call")
            && matches!(fast_json_str(line, "\"name\""), Some("request_user_input" | "request_user_input_async"));
        if call && !card {
            let ts = fast_json_str(line, "\"timestamp\"")
                .and_then(parse_rfc3339_utc)
                .unwrap_or(fallback_ts);
            let tool_id = fast_json_str(line, "\"call_id\"").map(Arc::from);
            tool_events.push(ToolEvent { ts, tool_id });
            return;
        }

        let is_response_item = line.contains("\"response_item\"");
        let is_user_response = is_response_item
            && (line.contains("\"role\":\"user\"") || line.contains("\"role\": \"user\""));
        let other_call = kind.is_none() && is_response_item && line.contains("_call\"");
        if !card && !other_call && !card_reply && !is_user_response
            && !line.contains("\"token_count\"")
            && !line.contains("\"token_usage_record\"")
            && !line.contains("\"session_meta\"")
            && !line.contains("\"turn_context\"")
            && !line.contains("\"thread_settings_applied\"")
            && !line.contains("\"user_message\"")
        {
            // Bookkeeping rows may stand between a prompt and its mirror, a reply may not.
            if last_user.is_some()
                && (line.contains("\"agent_message\"") || (is_response_item && line.contains("\"assistant\"")))
            {
                last_user = None;
            }
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let timestamp = v.get("timestamp").and_then(Value::as_str).and_then(parse_rfc3339_utc);
        let ts = timestamp.unwrap_or(fallback_ts);
        let top_type = v.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = v.get("payload").unwrap_or(&v);
        let payload_type = payload.get("type").and_then(Value::as_str).unwrap_or("");

        if session_day.is_none() && (matches!(top_type, "session_meta" | "turn_context")
            || matches!(payload_type, "thread_settings_applied" | "token_count"))
        {
            session_day = timestamp.map(|t| t.date_naive());
        }
        match (top_type, payload_type) {
            ("session_meta", _) => {
                history.inherited.get_or_insert_with(|| {
                    ["history_base", "forked_from_id", "parent_thread_id", "subagent_history_start_ordinal"]
                        .iter().any(|key| payload.get(*key).is_some_and(|v| !v.is_null()))
                });
                if session_id.is_none() {
                    session_id = payload
                        .get("id")
                        .or_else(|| payload.get("session_id"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                is_subagent |= codex_payload_is_headless(payload);
            }
            ("turn_context", _) => {
                if let Some(m) = payload.get("model").and_then(Value::as_str) {
                    cur_model = Arc::from(clean_model_name(m));
                }
                if let Some(st) = payload.get("service_tier").and_then(Value::as_str) {
                    cur_tier = st.to_owned();
                }
            }
            ("event_msg", "thread_settings_applied") => {
                if let Some(ts_obj) = payload.get("thread_settings").and_then(Value::as_object) {
                    if let Some(m) = ts_obj.get("model").and_then(Value::as_str) {
                        cur_model = Arc::from(clean_model_name(m));
                    }
                    if let Some(st) = ts_obj.get("service_tier").and_then(Value::as_str) {
                        cur_tier = st.to_owned();
                    }
                }
            }
            ("event_msg", "token_count") | ("token_usage_record", _) => {
                if top_type == "token_usage_record" && saw_token_count {
                    return;
                }
                let fallback = top_type == "token_usage_record";
                let (total, last, previous, through) = if fallback {
                    (payload.get("thread_token_usage"), payload.get("last_token_usage"), &mut rec_prev, &mut fallback_copied_through)
                } else {
                    (payload.pointer("/info/total_token_usage"), payload.pointer("/info/last_token_usage"), &mut prev, &mut copied_through)
                };
                let has_usage = |usage: &&Value| ["total_tokens", "input_tokens", "output_tokens"]
                    .iter().any(|key| usage.get(*key).and_then(Value::as_u64).is_some());
                let Some(total) = total.filter(has_usage) else { return };
                saw_token_count |= !fallback;
                let current = counts(total);
                if history.is_copy(timestamp) {
                    *previous = Some(current);
                    *through = Some(ts);
                    last_user = None;
                    return;
                }
                let last = last.filter(has_usage).map(counts);
                let base = previous.get_or_insert_with(|| {
                    if history.inherited == Some(true) && let Some(last) = last {
                        std::array::from_fn(|i| current[i].saturating_sub(last[i]))
                    } else {
                        [0; 4]
                    }
                });
                if current[0] <= base[0] {
                    return;
                }
                let [d_tt, d_inp, d_cached, d_out] = std::array::from_fn(|i| current[i].saturating_sub(base[i]));
                *base = current;
                let d_fresh = d_inp.saturating_sub(d_cached);
                let is_long_ctx = !fallback && last.is_some_and(|usage| usage[1] > 272_000);
                let (tier_mult, _) = codex_tier_multiplier(&cur_tier);
                let usd = if fallback || d_fresh + d_cached + d_out > 0 {
                    estimate_cost_usd(
                        ProviderKind::Codex,
                        &cur_model,
                        [d_fresh, d_out, d_cached, 0],
                        tier_mult,
                        is_long_ctx,
                    )
                } else {
                    (d_tt as f64 / 1_000_000.0) * 0.40 * tier_mult
                };

                let events = if fallback { &mut fallback_token_events } else { &mut token_events };
                events.push(TokenEvent {
                    ts,
                    total: d_tt,
                    output: d_out,
                    usd,
                    model: Arc::clone(&cur_model),
                    message_id: None,
                });
            }
            ("response_item", "custom_tool_call" | "function_call" | "local_shell_call" | "web_search_call" | "mcp_tool_call") => {
                if !is_subagent && payload_type == "function_call"
                    && matches!(payload.get("name").and_then(Value::as_str), Some("request_user_input" | "request_user_input_async"))
                    && let Some(id) = payload.get("call_id").and_then(Value::as_str)
                    && !id.is_empty() && seen_cards.insert(id.to_owned())
                    && cards.observe_call(payload).is_some()
                {
                    last_user = None;
                }
                tool_events.push(ToolEvent {
                    ts,
                    tool_id: payload.get("call_id").and_then(Value::as_str).map(Arc::from),
                });
            }
            _ => {}
        }

        if !is_subagent {
            let text = match (top_type, payload_type) {
                ("response_item", "function_call_output") => {
                    if let Some(text) = cards.reply(payload, false) {
                        let id = payload.get("call_id").and_then(Value::as_str).map(Arc::from);
                        human_messages.push(build_human_msg_event(ts, id, &text));
                        last_user = None;
                    }
                    return;
                }
                ("response_item", "message") if payload.get("role").and_then(Value::as_str) == Some("user") =>
                    payload.get("content").and_then(|c| extract_codex_user_text(c, |s| codex_user_piece(s, false))),
                ("event_msg", "user_message") => payload.get("message").and_then(Value::as_str).and_then(|s| codex_user_piece(s, false)),
                _ => None,
            };
            if let Some(text) = text {
                // A copied prompt can follow the counter at the very same time.
                // It cannot be the mirror of the child's next prompt.
                let through = if saw_token_count { copied_through } else { fallback_copied_through };
                if through.is_some_and(|end| ts > end && human_messages.last().is_some_and(|m| m.ts <= end)) {
                    last_user = None;
                }
                last_user = codex_prompt(last_user.take(), top_type == "event_msg", text);
                if let Some((_, text)) = &last_user {
                    human_messages.push(build_human_msg_event(ts, None, text));
                }
            }
        }
    })?;

    if !saw_token_count {
        token_events = fallback_token_events;
        copied_through = fallback_copied_through;
    }
    // The child's prompt can follow the last copied usage by only a few
    // milliseconds. Filter before global tool-id deduplication.
    if let Some(end) = copied_through {
        human_messages.retain(|m| m.ts > end);
        tool_events.retain(|t| t.ts > end);
    }

    if is_subagent {
        human_messages.clear();
    }

    let raw_stem = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .trim_end_matches(".zst")
        .trim_end_matches(".jsonl")
        .to_owned();
    let session_key: Arc<str> = Arc::from(format!("codex:{}", session_id.as_deref().unwrap_or(&raw_stem)));

    Ok(CachedRecapFile {
        provider: ProviderKind::Codex,
        is_subagent,
        claude_sdk: false,
        session_key,
        codex_stem: Some(raw_stem),
        archive_session_day: session_day.filter(|d| token_events.iter().any(|e| e.ts.date_naive() == *d))
            .or_else(|| token_events.first().map(|ev| ev.ts.date_naive())),
        token_events,
        tool_events,
        human_messages,
        fallback_estimate: None,
    })
}

fn parse_antigravity_recap_file(path: &Path, stamp: FileStamp) -> io::Result<CachedRecapFile> {
    let fallback_ts = DateTime::<Utc>::from(stamp.modified);
    let mut token_events = Vec::new();
    let mut tool_events = Vec::new();
    let mut calls = Vec::new();
    let mut human_messages = Vec::new();
    let mut saw_activity = false;
    let mut saw_user_input = false;

    read_transcript_lines(path, false, |line| {
        let has_tokens = line.contains("_tokens");
        let is_user = line.contains("\"USER_INPUT\"");
        let is_generic = line.contains("\"GENERIC\"");

        // Fast-path huge GENERIC tool-output lines (multi-GB across transcripts) without DOM parsing
        if is_generic && !is_user && !has_tokens
            && (line.contains("\"type\":\"GENERIC\"") || line.contains("\"type\": \"GENERIC\""))
        {
            if calls.is_empty() && (line.contains("\"source\":\"MODEL\"") || line.contains("\"source\": \"MODEL\"")) {
                saw_activity = true;
                let ts = fast_json_str(line, "\"created_at\"")
                    .and_then(parse_rfc3339_utc)
                    .unwrap_or(fallback_ts);
                tool_events.push(ToolEvent { ts, tool_id: None });
            }
            return;
        }

        let is_planner = line.contains("\"PLANNER_RESPONSE\"");
        if !is_user && !is_generic && !is_planner && !has_tokens {
            return;
        }

        // Fast-path large PLANNER_RESPONSE lines without parsing multi-KB markdown content
        if is_planner && !is_user && line.len() > 4096 {
            if line.contains("\"tool_calls\"") {
                #[derive(Deserialize)]
                struct Planner {
                    tool_calls: Vec<serde::de::IgnoredAny>,
                }
                if let Ok(row) = serde_json::from_str::<Planner>(line) && !row.tool_calls.is_empty() {
                    saw_activity = true;
                    let ts = fast_json_str(line, "\"created_at\"").and_then(parse_rfc3339_utc).unwrap_or(fallback_ts);
                    for _ in row.tool_calls {
                        calls.push(ToolEvent { ts, tool_id: None });
                    }
                }
            }
            let input = fast_json_u64(line, "\"input_tokens\"");
            let output = fast_json_u64(line, "\"output_tokens\"");
            let read = fast_json_u64(line, "\"cache_read_tokens\"");
            let write = fast_json_u64(line, "\"cache_write_tokens\"");
            let total = input + output + read + write;
            if total > 0 {
                saw_activity = true;
                let ts = fast_json_str(line, "\"created_at\"")
                    .and_then(parse_rfc3339_utc)
                    .unwrap_or(fallback_ts);
                let model = clean_model_name(
                    fast_json_str(line, "\"model\"").unwrap_or("gemini-4-neon"),
                );
                let usd = estimate_cost_usd(
                    ProviderKind::Antigravity,
                    &model,
                    [input, output, read, write],
                    1.0,
                    false,
                );
                token_events.push(TokenEvent {
                    ts,
                    total,
                    output,
                    usd,
                    model: Arc::from(model),
                    message_id: None,
                });
            }
            return;
        }

        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
        let ts = v
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_utc)
            .unwrap_or(fallback_ts);

        if kind == "USER_INPUT" {
            saw_activity = true;
            let explicit = v.get("source").and_then(Value::as_str).is_none_or(|src| src == "USER_EXPLICIT");
            saw_user_input |= explicit;
            if explicit
                && let Some(content) = v.get("content")
                && let Some(text) = extract_codex_user_text(content, clean_human_text)
            {
                human_messages.push(build_human_msg_event(ts, None, &text));
            }
        } else if kind == "PLANNER_RESPONSE" && let Some(tools) = v.get("tool_calls").and_then(Value::as_array) {
            saw_activity |= !tools.is_empty();
            for _ in tools {
                calls.push(ToolEvent { ts, tool_id: None });
            }
        } else if kind == "GENERIC" && calls.is_empty()
            && v.get("source").and_then(Value::as_str) == Some("MODEL")
        {
            saw_activity = true;
            tool_events.push(ToolEvent { ts, tool_id: None });
        }

        // Token telemetry on PLANNER_RESPONSE (or any line with *_tokens)
        let count = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
        let input = count("input_tokens");
        let output = count("output_tokens");
        let read = count("cache_read_tokens");
        let write = count("cache_write_tokens");
        let total = input + output + read + write;
        if total > 0 {
            saw_activity = true;
            let model = clean_model_name(
                v.get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("gemini-4-neon"),
            );
            let usd = estimate_cost_usd(
                ProviderKind::Antigravity,
                &model,
                [input, output, read, write],
                1.0,
                false,
            );
            token_events.push(TokenEvent {
                ts,
                total,
                output,
                usd,
                model: Arc::from(model),
                message_id: None,
            });
        }
    })?;

    // Older logs have only the GENERIC results. Progress rows can outnumber actual calls.
    if !calls.is_empty() {
        tool_events = calls;
    }
    let fallback_estimate = if token_events.is_empty() && saw_activity && stamp.len > 0 {
        let total = (stamp.len / 3).max(500);
        let output = total / 5;
        let model = "gemini-3-pro";
        let usd = estimate_cost_usd(
            ProviderKind::Antigravity,
            model,
            [total * 8 / 10, output, 0, 0],
            1.0,
            false,
        );
        Some(TokenEvent {
            ts: fallback_ts,
            total,
            output,
            usd,
            model: Arc::from(model),
            message_id: None,
        })
    } else {
        None
    };

    // Conversation UUID is 3 directories up: brain/<uuid>/.system_generated/logs/transcript.jsonl
    let conv_id = path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .unwrap_or("unknown");

    Ok(CachedRecapFile {
        provider: ProviderKind::Antigravity,
        is_subagent: !saw_user_input,
        claude_sdk: false,
        session_key: Arc::from(format!("antigravity:{conv_id}")),
        codex_stem: None,
        archive_session_day: token_events.first().or(fallback_estimate.as_ref()).map(|ev| ev.ts.date_naive()),
        token_events,
        tool_events,
        human_messages,
        fallback_estimate,
    })
}

// ============================================================================
// File Discovery Across All Local Accounts & Archives
// ============================================================================

fn collect_matching_files(
    root: &Path,
    depth: usize,
    provider: ProviderKind,
    bucket: SourceBucket,
    allow_zst: bool,
    out: &mut Vec<DiscoveredFile>,
) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            collect_matching_files(&path, depth - 1, provider, bucket, allow_zst, out);
        } else if ft.is_file() {
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let is_jsonl = name.ends_with(".jsonl");
            let is_zst = allow_zst && name.ends_with(".jsonl.zst");
            if (is_jsonl || is_zst)
                && let Some(stamp) = fs::metadata(&path).ok().and_then(FileStamp::from_metadata)
            {
                out.push(DiscoveredFile {
                    path,
                    provider,
                    bucket,
                    is_zst,
                    stamp,
                });
            }
        }
    }
}

fn collect_antigravity_store(
    brain_root: &Path,
    bucket: SourceBucket,
    out: &mut Vec<DiscoveredFile>,
) {
    let Ok(entries) = fs::read_dir(brain_root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry
            .path()
            .join(".system_generated/logs/transcript.jsonl");
        if let Some(stamp) = fs::metadata(&path).ok().and_then(FileStamp::from_metadata) {
            out.push(DiscoveredFile {
                path,
                provider: ProviderKind::Antigravity,
                bucket,
                is_zst: false,
                stamp,
            });
        }
    }
}

pub(crate) fn discover_local_transcripts(home: &Path) -> Vec<DiscoveredFile> {
    let mut out = Vec::new();

    // 1. Claude Code (primary + desktop local-agent + isolated nocap claude-profiles)
    collect_matching_files(
        &home.join(".claude/projects"),
        6,
        ProviderKind::Claude,
        SourceBucket::Claude,
        false,
        &mut out,
    );
    let support = home.join("Library/Application Support");
    collect_matching_files(
        &support.join("Claude/local-agent-mode-sessions"),
        6,
        ProviderKind::Claude,
        SourceBucket::Claude,
        false,
        &mut out,
    );
    collect_matching_files(
        &support.join("nocap/claude-profiles"),
        6,
        ProviderKind::Claude,
        SourceBucket::Claude,
        false,
        &mut out,
    );

    // 2. OpenAI Codex (active and archived .jsonl / .jsonl.zst)
    collect_matching_files(
        &home.join(".codex/sessions"),
        5,
        ProviderKind::Codex,
        SourceBucket::Codex,
        true,
        &mut out,
    );
    collect_matching_files(
        &home.join(".codex/archived_sessions"),
        4,
        ProviderKind::Codex,
        SourceBucket::CodexArchived,
        true,
        &mut out,
    );

    // During compression or restore both names may be visible, including across the two roots.
    let plain: HashSet<_> = out.iter()
        .filter(|f| f.provider == ProviderKind::Codex && !f.is_zst)
        .filter_map(|f| f.path.file_name().map(|s| s.to_owned()))
        .collect();
    out.retain(|f| !f.is_zst || f.path.file_stem().is_none_or(|s| !plain.contains(s)));

    // 3. Antigravity (IDE + CLI stores)
    collect_antigravity_store(
        &home.join(".gemini/antigravity/brain"),
        SourceBucket::Antigravity,
        &mut out,
    );
    collect_antigravity_store(
        &home.join(".gemini/antigravity-cli/brain"),
        SourceBucket::AntigravityCli,
        &mut out,
    );

    out
}

// ============================================================================
// Aggregation Engine
// ============================================================================

pub(crate) fn provider_id(p: ProviderKind) -> &'static str {
    match p {
        ProviderKind::Claude => "claude",
        ProviderKind::Codex => "codex",
        ProviderKind::Antigravity => "antigravity",
    }
}

fn longest_streak(dates: &BTreeSet<NaiveDate>) -> u32 {
    let mut best = 0u32;
    let mut cur = 0u32;
    let mut prev: Option<NaiveDate> = None;
    for &d in dates {
        if prev.is_some_and(|p| d.signed_duration_since(p).num_days() == 1) {
            cur += 1;
        } else {
            cur = 1;
        }
        best = best.max(cur);
        prev = Some(d);
    }
    best
}

#[optimize(size)]
pub fn encode_recap_payload(payload: &RecapPayload) -> String {
    let json = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    URL_SAFE_NO_PAD.encode(json)
}

pub fn build_share_url(base_url: &str, encoded: &str) -> String {
    let trimmed = base_url.trim();
    let base = if trimmed.is_empty() {
        DEFAULT_SHARE_BASE_URL
    } else {
        trimmed
    };
    format!("{base}#d={encoded}")
}

pub fn compute_local_recap(
    range: RecapRange,
    ctx: &RecapAccountContext,
) -> RecapResponse {
    let Some(home) = dirs::home_dir() else {
        return compute_local_recap_in(Path::new("/nonexistent"), range, ctx, Local::now());
    };
    static CACHE: OnceLock<RecapCache> = OnceLock::new();
    let cache = CACHE.get_or_init(RecapCache::default);
    compute_local_recap_with_cache(&home, range, ctx, Local::now(), cache)
}

pub fn compute_local_recap_in(
    home: &Path,
    range: RecapRange,
    ctx: &RecapAccountContext,
    now_local: DateTime<Local>,
) -> RecapResponse {
    let cache = RecapCache::default();
    compute_local_recap_with_cache(home, range, ctx, now_local, &cache)
}

#[optimize(size)]
fn compute_local_recap_with_cache(
    home: &Path,
    range: RecapRange,
    ctx: &RecapAccountContext,
    now_local: DateTime<Local>,
    cache: &RecapCache,
) -> RecapResponse {
    let started = Instant::now();
    let discovered = discover_local_transcripts(home);
    let mut scanned = RecapFilesScanned::default();

    let mut slots: Vec<Option<Arc<CachedRecapFile>>> = vec![None; discovered.len()];
    let mut to_parse = Vec::new();
    let cached = |files: &HashMap<PathBuf, CacheSlot>, item: &DiscoveredFile| {
        files.get(&item.path).filter(|slot| slot.stamp == item.stamp).map(|slot| Arc::clone(&slot.file))
    };
    {
        let files = cache.files.lock().unwrap_or_else(|e| e.into_inner());
        for (idx, item) in discovered.iter().enumerate() {
            match item.bucket {
                SourceBucket::Claude => scanned.claude += 1,
                SourceBucket::Codex => scanned.codex += 1,
                SourceBucket::CodexArchived => scanned.codex_archived += 1,
                SourceBucket::Antigravity => scanned.antigravity += 1,
                SourceBucket::AntigravityCli => scanned.antigravity_cli += 1,
            }
            scanned.total += 1;

            let modified = last_written_day(item.stamp.modified.into(), &now_local.timezone());
            if modified < now_local.date_naive() && !date_in_range(modified, range, now_local.date_naive()) {
                continue;
            }
            slots[idx] = cached(&files, item);
            if slots[idx].is_none() {
                to_parse.push((idx, item));
            }
        }
    }

    if !to_parse.is_empty() {
        #[cfg(test)]
        if let Some(barrier) = &cache.on_miss { barrier.wait(); }
        // Only misses wait. Another range may have populated some or all of them meanwhile.
        let _parse = cache.parse_lock.lock().unwrap_or_else(|e| e.into_inner());
        {
            let files = cache.files.lock().unwrap_or_else(|e| e.into_inner());
            to_parse.retain(|(idx, item)| {
                slots[*idx] = cached(&files, item);
                slots[*idx].is_none()
            });
        }
        type ParsedRecapSlot = (usize, PathBuf, FileStamp, Arc<CachedRecapFile>);
        // LPT scheduling: parse largest transcripts first across worker threads
        to_parse.sort_by_key(|a| std::cmp::Reverse(a.1.stamp.len));
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8)
            .min(to_parse.len());
        let cursor = AtomicUsize::new(0);
        let parsed_results: Mutex<Vec<ParsedRecapSlot>> =
            Mutex::new(Vec::with_capacity(to_parse.len()));

        std::thread::scope(|s| {
            for _ in 0..workers {
                let cursor_ref = &cursor;
                let work = &to_parse;
                let out = &parsed_results;
                s.spawn(move || {
                    let mut local_out = Vec::new();
                    loop {
                        let i = cursor_ref.fetch_add(1, Ordering::Relaxed);
                        if i >= work.len() {
                            break;
                        }
                        let (slot_idx, item) = &work[i];
                        #[cfg(test)]
                        cache.parses.fetch_add(1, Ordering::Relaxed);
                        let parsed = match item.provider {
                            ProviderKind::Claude => parse_claude_recap_file(&item.path, item.stamp),
                            ProviderKind::Codex => {
                                parse_codex_recap_file(&item.path, item.is_zst, item.stamp)
                            }
                            ProviderKind::Antigravity => {
                                parse_antigravity_recap_file(&item.path, item.stamp)
                            }
                        };
                        if let Ok(file) = parsed {
                            local_out.push((*slot_idx, item.path.clone(), item.stamp, Arc::new(file)));
                        }
                    }
                    if !local_out.is_empty() {
                        out.lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .extend(local_out);
                    }
                });
            }
        });

        let paths: HashSet<_> = discovered.iter().map(|f| f.path.as_path()).collect();
        let mut files = cache.files.lock().unwrap_or_else(|e| e.into_inner());
        files.retain(|path, _| paths.contains(path.as_path()));
        for (slot_idx, path, stamp, arc) in parsed_results
            .into_inner()
            .unwrap_or_else(|e| e.into_inner())
        {
            slots[slot_idx] = Some(Arc::clone(&arc));
            files.insert(path, CacheSlot { stamp, file: arc });
        }
    }

    let parsed_files: Vec<Arc<CachedRecapFile>> = slots.into_iter().flatten().collect();

    let guard = PrivacyGuard::new(Some(home), &ctx.sensitive_terms);
    let payload = aggregate_recap(home, &parsed_files, range, ctx, now_local, &guard);
    let encoded = encode_recap_payload(&payload);
    let share_url = build_share_url(DEFAULT_SHARE_BASE_URL, &encoded);
    let local_viewer_url = format!("/recap#d={encoded}");

    RecapResponse {
        payload,
        meta: RecapMeta {
            files_scanned: scanned,
            scan_ms: started.elapsed().as_millis() as u64,
            default_share_base_url: DEFAULT_SHARE_BASE_URL.to_owned(),
            encoded,
            share_url,
            local_viewer_url,
            generated_at: Utc::now(),
        },
    }
}

#[derive(Default)]
struct ProviderTotals {
    tokens: u64,
    out_tokens: u64,
    api_usd: f64,
    sessions: HashSet<Arc<str>>,
    archived_extra_sessions: u32,
    messages: u32,
    tools: u32,
    anger: u32,
}

fn date_in_range(date: NaiveDate, range: RecapRange, today: NaiveDate) -> bool {
    match range {
        RecapRange::Year => date.year() == today.year(),
        RecapRange::Days30 => date >= today - Duration::days(29),
        RecapRange::Days90 => date >= today - Duration::days(89),
        RecapRange::Days365 => date >= today - Duration::days(364),
        RecapRange::All => true,
    }
}

/// The later of the local and the UTC day, because the archive is compared by UTC days.
fn last_written_day<Tz: chrono::TimeZone>(modified: DateTime<Utc>, zone: &Tz) -> NaiveDate {
    modified.date_naive().max(modified.with_timezone(zone).date_naive())
}

fn provider_from_str(s: &str) -> Option<ProviderKind> {
    match s.trim().to_ascii_lowercase().as_str() {
        "claude" => Some(ProviderKind::Claude),
        "codex" => Some(ProviderKind::Codex),
        "antigravity" => Some(ProviderKind::Antigravity),
        _ => None,
    }
}

type DayTokens = HashMap<(NaiveDate, ProviderKind), u64>;
type TimelineBucket = (String, u64, u64, u64);

#[derive(Default)]
struct UtcUsage {
    providers: HashMap<(NaiveDate, ProviderKind), (u64, f64, usize)>,
    models: HashMap<(NaiveDate, ProviderKind, Arc<str>), u64>,
}

/// Merges rotated/deleted daily local rollups preserved in `nocap/history.json`
/// taking strictly positive per-(day, provider) deltas so nothing is ever double-counted.
#[allow(clippy::too_many_arguments)]
fn merge_archived_history(
    home: &Path,
    range: RecapRange,
    today: NaiveDate,
    scanned: &UtcUsage,
    local_tokens: &mut DayTokens,
    by_provider: &mut HashMap<ProviderKind, ProviderTotals>,
    by_model: &mut HashMap<Arc<str>, u64>,
    any_dates: &mut BTreeSet<NaiveDate>,
) {
    let history_path = home.join("Library/Application Support/nocap/history.json");
    let Ok(raw) = fs::read_to_string(&history_path) else {
        return;
    };
    let Ok(root) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    let Some(days_map) = root.get("days").and_then(Value::as_object) else {
        return;
    };

    for (day_str, day_val) in days_map {
        let Ok(date) = NaiveDate::parse_from_str(day_str, "%Y-%m-%d") else {
            continue;
        };
        if !date_in_range(date, range, today) {
            continue;
        }
        let mut recovered_providers: HashSet<ProviderKind> = HashSet::new();
        if let Some(provs) = day_val.get("providers").and_then(Value::as_object) {
            for (prov_key, pv) in provs {
                let Some(kind) = provider_from_str(prov_key) else {
                    continue;
                };
                let arch_tok = pv.get("local_tokens").and_then(Value::as_u64).unwrap_or(0);
                let arch_usd = pv.get("local_api_usd").and_then(Value::as_f64).unwrap_or(0.0);
                let arch_sess = pv.get("sessions").and_then(Value::as_u64).unwrap_or(0) as usize;
                if arch_tok == 0 && arch_sess == 0 {
                    continue;
                }
                let (scan_tok, scan_usd, scan_sess) = scanned.providers
                    .get(&(date, kind))
                    .copied()
                    .unwrap_or((0, 0.0, 0));

                if arch_tok > scan_tok {
                    let delta_tok = arch_tok - scan_tok;
                    let delta_usd = (arch_usd - scan_usd).max(0.0);
                    let delta_sess = arch_sess.saturating_sub(scan_sess) as u32;
                    let p = by_provider.entry(kind).or_default();
                    p.tokens = p.tokens.saturating_add(delta_tok);
                    p.api_usd += delta_usd;
                    p.archived_extra_sessions = p.archived_extra_sessions.saturating_add(delta_sess);
                    let dp = local_tokens.entry((date, kind)).or_default();
                    *dp = dp.saturating_add(delta_tok);
                    any_dates.insert(date);
                    recovered_providers.insert(kind);
                }
            }
        }
        if !recovered_providers.is_empty()
            && let Some(models_obj) = day_val.get("models").and_then(Value::as_object)
        {
            let mut archived_models = HashMap::<(ProviderKind, Arc<str>), u64>::new();
            for mv in models_obj.values() {
                let Some(kind) = mv
                    .get("provider")
                    .and_then(Value::as_str)
                    .and_then(provider_from_str)
                else {
                    continue;
                };
                if !recovered_providers.contains(&kind) {
                    continue;
                }
                let Some(model_raw) = mv.get("model").and_then(Value::as_str) else {
                    continue;
                };
                let arch_m_tok = mv.get("tokens").and_then(Value::as_u64).unwrap_or(0);
                let model_name: Arc<str> = Arc::from(clean_model_name(model_raw));
                *archived_models.entry((kind, model_name)).or_default() += arch_m_tok;
            }
            for ((kind, model_name), arch_m_tok) in archived_models {
                let scan_m_tok = scanned.models
                    .get(&(date, kind, Arc::clone(&model_name)))
                    .copied()
                    .unwrap_or(0);
                if arch_m_tok > scan_m_tok {
                    *by_model.entry(model_name).or_default() += arch_m_tok - scan_m_tok;
                }
            }
        }
    }
}

fn build_provider_timeline(
    day_prov: &DayTokens,
) -> Vec<TimelineBucket> {
    let mut min_date: Option<NaiveDate> = None;
    let mut max_date: Option<NaiveDate> = None;
    for (&(d, _), tok) in day_prov {
        if *tok == 0 {
            continue;
        }
        min_date = Some(min_date.map_or(d, |m| m.min(d)));
        max_date = Some(max_date.map_or(d, |m| m.max(d)));
    }
    let (Some(first), Some(last)) = (min_date, max_date) else {
        return Vec::new();
    };
    let span_days = (last.signed_duration_since(first).num_days() + 1).max(1);

    // Adaptive bucketing:
    //  <= 16 days  -> daily ("12/01")
    //  17..=84     -> weekly ("11/10")
    //  85..=210    -> half-month ("7월 상", "7월 하", ..., "12월 상") -> ~10-12 crisp bars!
    //  > 210       -> monthly ("26.07" or "7월")
    let mut buckets: BTreeMap<(i32, u32, u32), TimelineBucket> = BTreeMap::new();
    let multi_year = first.year() != last.year();

    for (&(d, prov), tok) in day_prov {
        if *tok == 0 {
            continue;
        }
        let (key, label) = if span_days <= 16 {
            (
                (d.year(), d.month(), d.day()),
                format!("{}/{}", d.month(), d.day()),
            )
        } else if span_days <= 84 {
            let offset = d.weekday().num_days_from_monday() as i64;
            let mon = d - Duration::days(offset);
            (
                (mon.year(), mon.month(), mon.day()),
                format!("{}/{}", mon.month(), mon.day()),
            )
        } else if span_days <= 210 {
            let half = if d.day() <= 15 { 0u32 } else { 1u32 };
            let suffix = if half == 0 { "초" } else { "말" };
            (
                (d.year(), d.month(), half),
                format!("{}월{}", d.month(), suffix),
            )
        } else {
            let lbl = if multi_year {
                format!("{:02}.{:02}", d.year() % 100, d.month())
            } else {
                format!("{}월", d.month())
            };
            ((d.year(), d.month(), 0), lbl)
        };

        let entry = buckets.entry(key).or_insert_with(|| (label, 0, 0, 0));
        match prov {
            ProviderKind::Claude => entry.1 = entry.1.saturating_add(*tok),
            ProviderKind::Codex => entry.2 = entry.2.saturating_add(*tok),
            ProviderKind::Antigravity => entry.3 = entry.3.saturating_add(*tok),
        }
    }

    let mut out: Vec<(String, u64, u64, u64)> = buckets.into_values().collect();
    if out.len() > 14 {
        let drop_n = out.len() - 14;
        out.drain(0..drop_n);
    }
    out
}

fn aggregate_recap<Tz: chrono::TimeZone>(
    home: &Path,
    files: &[Arc<CachedRecapFile>],
    range: RecapRange,
    ctx: &RecapAccountContext,
    now_local: DateTime<Tz>,
    guard: &PrivacyGuard,
) -> RecapPayload {
    let today = now_local.date_naive();
    let zone = now_local.timezone();
    let in_range = |ts: DateTime<Utc>| {
        let local = ts.with_timezone(&zone);
        date_in_range(local.date_naive(), range, today).then_some(local)
    };

    // Select revisions once, before either UTC archive comparison or local range filtering.
    let mut claude_msg_tokens: HashMap<&str, &TokenEvent> = HashMap::new();
    for file in files.iter().filter(|f| f.provider == ProviderKind::Claude) {
        for ev in &file.token_events {
            if let Some(mid) = ev.message_id.as_deref() {
                let best = claude_msg_tokens.entry(mid).or_insert(ev);
                if ev.output > best.output || ev.total > best.total {
                    *best = ev;
                }
            }
        }
    }
    let mut seen_tool_ids: HashSet<Arc<str>> = HashSet::new();
    let mut seen_msg_uuids: HashSet<Arc<str>> = HashSet::new();
    let mut seen_codex_sessions = HashSet::new();

    let mut by_provider: HashMap<ProviderKind, ProviderTotals> = HashMap::new();
    let mut by_model: HashMap<Arc<str>, u64> = HashMap::new();
    let mut scanned = UtcUsage::default();
    let mut local_tokens = DayTokens::new();
    let mut session_msg_counts: HashMap<Arc<str>, u32> = HashMap::new();

    let mut msg_dates: BTreeSet<NaiveDate> = BTreeSet::new();
    let mut any_dates: BTreeSet<NaiveDate> = BTreeSet::new();
    let mut hours = [0u32; 24];
    let mut weekdays = [0u32; 7];
    let mut total_char_len: u64 = 0;

    let mut task_counts = [0u32; 7];
    let mut anger_total: u32 = 0;
    let mut angry_msgs: u32 = 0;
    let mut anger_word_counts: HashMap<&'static str, u32> = HashMap::new();
    let mut anger_by_day: BTreeMap<NaiveDate, u32> = BTreeMap::new();
    let mut thanks_total: u32 = 0;
    let mut ending_counts = [0u32; SAY_ENDINGS.len()];
    let mut word_counts: HashMap<Arc<str>, u32> = HashMap::new();
    let mut shortest: Option<(usize, String)> = None;
    let mut best_quote: Option<(u32, usize, String)> = None;

    for file in files {
        // A thread may have multiple segments, each mirrored in archived_sessions/.
        if let Some(stem) = &file.codex_stem && !seen_codex_sessions.insert(stem) {
            continue;
        }

        let program = file.claude_sdk && file.human_messages.len() <= 1
            && !file.session_key.strip_prefix("claude:").is_some_and(|id| ctx.own_claude_sessions.contains(id));
        let human_chat = !file.is_subagent && !program;
        let mut file_has_in_range = false;

        // Analytics counts one session per contributing file, including headless runs.
        if let Some(day) = file.archive_session_day {
            scanned.providers.entry((day, file.provider)).or_default().2 += 1;
        }
        for ev in file.token_events.iter().chain(&file.fallback_estimate) {
            let local = in_range(ev.ts);
            file_has_in_range |= local.is_some();
            if let Some(mid) = ev.message_id.as_deref()
                && let Some(best) = claude_msg_tokens.get(mid)
                && !std::ptr::eq(*best, ev)
            {
                continue;
            }
            let utc_day = ev.ts.date_naive();
            let dp = scanned.providers.entry((utc_day, file.provider)).or_default();
            dp.0 = dp.0.saturating_add(ev.total);
            dp.1 += ev.usd;
            *scanned.models.entry((utc_day, file.provider, Arc::clone(&ev.model))).or_default() += ev.total;

            let Some(local) = local else { continue };
            let day = local.date_naive();
            any_dates.insert(day);
            let p = by_provider.entry(file.provider).or_default();
            p.tokens = p.tokens.saturating_add(ev.total);
            p.out_tokens = p.out_tokens.saturating_add(ev.output);
            p.api_usd += ev.usd;
            *by_model.entry(Arc::clone(&ev.model)).or_default() += ev.total;
            let tokens = local_tokens.entry((day, file.provider)).or_default();
            *tokens = tokens.saturating_add(ev.total);
        }

        // 2. Tool calls
        for ev in &file.tool_events {
            let Some(local) = in_range(ev.ts) else {
                continue;
            };
            if let Some(tid) = &ev.tool_id
                && !seen_tool_ids.insert(Arc::clone(tid))
            {
                continue;
            }
            file_has_in_range = true;
            any_dates.insert(local.date_naive());
            by_provider.entry(file.provider).or_default().tools += 1;
        }

        // 3. Human messages (excluded for subagents/background workers)
        if human_chat {
            for msg in &file.human_messages {
                let Some(local) = in_range(msg.ts) else {
                    continue;
                };
                file_has_in_range = true;
                if let Some(uid) = &msg.uuid
                    && !seen_msg_uuids.insert(Arc::clone(uid))
                {
                    continue;
                }
                let date = local.date_naive();
                msg_dates.insert(date);
                any_dates.insert(date);

                let p = by_provider.entry(file.provider).or_default();
                p.messages += 1;
                *session_msg_counts
                    .entry(Arc::clone(&file.session_key))
                    .or_default() += 1;

                hours[local.hour() as usize] += 1;
                weekdays[local.weekday().num_days_from_monday() as usize] += 1;
                total_char_len = total_char_len.saturating_add(msg.char_len.min(2000) as u64);

                if let Some(cat) = msg.category {
                    task_counts[cat as usize] += 1;
                }

                if !msg.anger_hits.is_empty() {
                    let hit_n = msg.anger_hits.len() as u32;
                    anger_total += hit_n;
                    angry_msgs += 1;
                    p.anger += hit_n;
                    *anger_by_day.entry(date).or_default() += hit_n;
                    for &rule_idx in &msg.anger_hits {
                        let label = ANGER_RULES[rule_idx as usize].1;
                        *anger_word_counts.entry(label).or_default() += 1;
                    }
                }

                thanks_total += msg.thanks_hits;
                if ctx.omit_chat_text { continue; }

                if let Some(end_idx) = msg.ending {
                    ending_counts[end_idx as usize] += 1;
                }

                for w in &msg.words {
                    *word_counts.entry(Arc::clone(w)).or_default() += 1;
                }

                if let Some(cand) = &msg.short_candidate {
                    let clen = cand.chars().count();
                    if clen >= 1
                        && shortest.as_ref().is_none_or(|(best_len, _)| clen < *best_len)
                        && guard.is_safe_public_text(cand)
                    {
                        shortest = Some((clen, cand.clone()));
                    }
                }

                if let Some((hits, cand)) = &msg.quote_candidate
                    && best_quote.as_ref().is_none_or(|(best_hits, _, _)| hits >= best_hits)
                    && let Some(clean) = guard.sanitize_quote(cand)
                {
                    let clen = clean.chars().count();
                    let better = match &best_quote {
                        None => true,
                        Some((b_hits, b_len, _)) => {
                            *hits > *b_hits || (*hits == *b_hits && clen < *b_len && clen >= 10)
                        }
                    };
                    if better {
                        best_quote = Some((*hits, clen, clean));
                    }
                }
            }
        }

        if file_has_in_range && human_chat {
            by_provider
                .entry(file.provider)
                .or_default()
                .sessions
                .insert(Arc::clone(&file.session_key));
        }
    }

    // Recover any rotated/deleted local logs preserved in nocap's permanent history.json archive
    merge_archived_history(
        home,
        range,
        today,
        &scanned,
        &mut local_tokens,
        &mut by_provider,
        &mut by_model,
        &mut any_dates,
    );

    // Build compact adaptive stacked timeline: [label, claude_tok, codex_tok, antigravity_tok]
    let timeline = build_provider_timeline(&local_tokens);

    // Combine provider rollups
    let mut providers_vec: Vec<(String, u64, u32, u32, u32, u32)> = by_provider
        .iter()
        .filter(|(_, t)| {
            t.tokens > 0 || t.messages > 0 || t.tools > 0 || !t.sessions.is_empty() || t.archived_extra_sessions > 0
        })
        .map(|(&kind, t)| {
            (
                provider_id(kind).to_owned(),
                t.tokens,
                t.sessions.len() as u32 + t.archived_extra_sessions,
                t.messages,
                t.tools,
                t.anger,
            )
        })
        .collect();
    providers_vec.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.3.cmp(&a.3)));

    let total_tokens: u64 = by_provider.values().map(|t| t.tokens).sum();
    let total_out_tokens: u64 = by_provider.values().map(|t| t.out_tokens).sum();
    let total_api_usd: f64 = by_provider.values().map(|t| t.api_usd).sum();
    let total_sessions: u32 = by_provider
        .values()
        .map(|t| t.sessions.len() as u32 + t.archived_extra_sessions)
        .sum();
    let total_messages: u32 = by_provider.values().map(|t| t.messages).sum();
    let total_tools: u32 = by_provider.values().map(|t| t.tools).sum();
    let longest = session_msg_counts.values().copied().max().unwrap_or(0);
    let avg_len = if total_messages > 0 {
        (total_char_len / total_messages as u64) as u32
    } else {
        0
    };

    let active_dates = if !any_dates.is_empty() {
        &any_dates
    } else {
        &msg_dates
    };
    let from = active_dates
        .first()
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default();
    let to = active_dates
        .last()
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default();
    let days = active_dates.len() as u32;
    let streak = longest_streak(active_dates);

    // Top 4 models
    let mut models: Vec<(String, u64)> = by_model
        .into_iter()
        .filter(|(m, tok)| *tok > 0 && !m.is_empty() && m.as_ref() != "unknown")
        .map(|(m, tok)| (m.to_string(), tok))
        .collect();
    models.sort_by_key(|a| std::cmp::Reverse(a.1));
    models.truncate(4);

    // Only report current monthly subscription on the 30-day window; never back-project
    // today's plans across past months where mid-year upgrades/changes are unknown.
    let sub_usd = if range == RecapRange::Days30 && ctx.monthly_subscription_usd > 0.0 && total_tokens > 0 {
        Some(ctx.monthly_subscription_usd.round() as u64)
    } else {
        None
    };
    let api_usd = if total_api_usd >= 1.0 {
        Some(total_api_usd.round() as u64)
    } else {
        None
    };
    let accounts = (ctx.connected_accounts > 0).then_some(ctx.connected_accounts);

    // Top 5 tasks
    let mut tasks: Vec<(String, u32)> = task_counts
        .iter()
        .enumerate()
        .filter(|(_, c)| **c > 0)
        .map(|(i, &c)| (TASK_CATEGORIES[i].to_owned(), c))
        .collect();
    tasks.sort_by_key(|a| std::cmp::Reverse(a.1));
    tasks.truncate(5);

    // Top 3 anger words
    let mut anger_words: Vec<(String, u32)> = anger_word_counts
        .into_iter()
        .map(|(w, c)| (w.to_owned(), c))
        .collect();
    anger_words.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    anger_words.truncate(3);

    let anger_day = anger_by_day
        .into_iter()
        .max_by_key(|(_, c)| *c)
        .map(|(d, _)| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default();

    let most_scolded = providers_vec
        .iter()
        .filter(|p| p.5 > 0)
        .max_by_key(|p| p.5)
        .map(|p| p.0.clone());

    let say = ending_counts
        .iter()
        .enumerate()
        .filter(|(_, c)| **c >= 2)
        .max_by_key(|(_, c)| **c)
        .map(|(i, _)| SAY_ENDINGS[i].to_owned())
        .unwrap_or_default();

    // Rank first, then scrub: only words that can reach the payload need the privacy scan.
    let mut ranked_words: Vec<(Arc<str>, u32)> = word_counts
        .into_iter()
        .filter(|(_, c)| *c >= 2)
        .collect();
    ranked_words.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let words: Vec<(String, u32)> = ranked_words
        .into_iter()
        .filter(|(w, _)| guard.is_safe_public_text(w))
        .take(5)
        .map(|(w, c)| (w.to_string(), c))
        .collect();

    let year = match range {
        RecapRange::Year => Some(now_local.year()),
        _ => active_dates.last().map(|d| d.year()),
    };

    RecapPayload {
        v: 2,
        scope: "local".to_owned(),
        year,
        range: range.as_str().to_owned(),
        from,
        to,
        days,
        sessions: total_sessions,
        messages: total_messages,
        tokens: total_tokens,
        out_tokens: total_out_tokens,
        tools: total_tools,
        longest,
        avg_len,
        hours,
        weekdays,
        streak,
        providers: providers_vec,
        timeline,
        models,
        sub_usd,
        api_usd,
        accounts,
        tasks,
        anger: anger_total,
        angry_msgs,
        anger_words,
        anger_day,
        most_scolded,
        thanks: thanks_total,
        say,
        words,
        shortest: shortest.map(|(_, s)| s).unwrap_or_default(),
        quote: best_quote.map(|(_, _, q)| q).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn test_home() -> PathBuf {
        let home = std::env::temp_dir().join(format!("nocap-recap-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&home).unwrap();
        home
    }

    fn stamp(path: &Path) -> FileStamp {
        FileStamp::from_metadata(fs::metadata(path).unwrap()).unwrap()
    }

    #[test]
    fn recap_counts_typed_text_cards_and_real_calls_once() {
        let home = test_home();
        let path = home.join("chat.jsonl");
        fs::write(&path, concat!(
            r#"{"type":"user","message":{"content":"tool_result"}}"#, "\n",
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"skip"},{"type":"text","text":"retry"}]}}"#, "\n",
        )).unwrap();
        let claude = parse_claude_recap_file(&path, stamp(&path)).unwrap();
        assert_eq!(claude.human_messages.len(), 2);
        let typed = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":"function_call"}}"#;
        let call = r#"{"timestamp":"2026-07-01T10:00:00Z","type":"response_item","payload":{"type":"function_call","call_id":"c","name":"request_user_input","arguments":{"questions":[{"id":"q","question":"Which?"},{"id":"s","question":"PIN?","isSecret":true}]}}}"#;
        let other = r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"other","output":{"answers":{"q":{"answers":["skip"]}}}}}"#;
        let reply = r#"{"timestamp":"2026-07-01T10:00:01Z","type":"response_item","payload":{"type":"function_call_output","call_id":"c","output":{"answers":{"q":{"answers":["user_note: > blue"]},"s":{"answers":["hidden"]}}}}}"#;
        fs::write(&path, [typed, call, other, reply, call, reply].join("\n")).unwrap();
        let codex = parse_codex_recap_file(&path, false, stamp(&path)).unwrap();
        assert_eq!(codex.human_messages.len(), 2);
        assert_eq!(codex.human_messages[1].short_candidate.as_deref(), Some("> blue"));
        assert_eq!(codex.human_messages[0].char_len, "function_call".len());
        let plan = serde_json::json!({"type":"PLANNER_RESPONSE","tool_calls":[{"name":"run"}],"output_tokens":7,"content":"a".repeat(5000)});
        let progress = r#"{"type":"GENERIC","source":"MODEL","status":"RUNNING"}"#;
        let done = r#"{"type":"GENERIC","source":"MODEL","status":"DONE"}"#;
        fs::write(&path, format!("{plan}\n{progress}\n{done}\n")).unwrap();
        let ag = parse_antigravity_recap_file(&path, stamp(&path)).unwrap();
        let files = [Arc::new(claude), Arc::new(codex), Arc::new(ag)];
        let p = aggregate_recap(&home, &files, RecapRange::All, &RecapAccountContext::default(),
            Local::now(), &PrivacyGuard::new(Some(&home), &[]));
        assert_eq!((p.messages, p.tools, p.tokens, p.out_tokens), (4, 2, 7, 7));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn codex_recap_cuts_prompts_at_the_last_copied_usage_for_both_formats() {
        use serde_json::json;
        let home = test_home();
        let path = home.join("fork.jsonl");
        let read = |rows: &[Value]| {
            fs::write(&path, rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")).unwrap();
            parse_codex_recap_file(&path, false, stamp(&path)).unwrap()
        };
        let at = "2026-12-05T10:00:00.084Z";
        let copy = "2026-12-05T10:00:00.086Z";
        let prompt = "2026-12-05T10:00:00.120Z";
        let later = "2026-12-05T10:00:10Z";
        let meta = |payload: Value| json!({"timestamp":at,"type":"session_meta","payload":payload});
        let header = |n: u64| meta(json!({"forked_from_id":"parent","parent_thread_id":"parent","subagent_history_start_ordinal":n}));
        let user = |ts: &str, text: &str| json!({"timestamp":ts,"type":"event_msg","payload":{"type":"user_message","message":text}});
        let call = |ts: &str, id: &str| json!({"timestamp":ts,"type":"response_item","payload":{"type":"function_call","call_id":id,"name":"shell"}});
        for fallback in [false, true] {
            let usage = |ts: &str, total: u64, last: u64| {
                let counts = |n: u64| json!({"total_tokens":n,"output_tokens":n/10});
                if fallback {
                    json!({"timestamp":ts,"type":"token_usage_record","payload":{"thread_token_usage":counts(total),"last_token_usage":counts(last)}})
                } else {
                    json!({"timestamp":ts,"type":"event_msg","payload":{"type":"token_count","info":{
                        "total_token_usage":counts(total),"last_token_usage":counts(last)}}})
                }
            };
            let a = read(&[header(8), usage(copy, 200, 200), user(copy, "old"), call(copy, "old"),
                usage(copy, 300, 100), user(prompt, "new"), call(prompt, "new"), usage(later, 330, 30)]);
            assert_eq!((a.human_messages.len(), a.tool_events.len(), a.token_events.len()), (1, 1, 1));
            assert_eq!(a.human_messages[0].short_candidate.as_deref(), Some("new"));
            assert_eq!(a.tool_events[0].tool_id.as_deref(), Some("new"));
            assert_eq!((a.token_events[0].total, a.token_events[0].output), (30, 3));

            let b = read(&[header(5), user(at, "old"), usage(at, 480000, 14000), call(at, "old"), usage(at, 500000, 20000)]);
            assert!(b.human_messages.is_empty() && b.tool_events.is_empty() && b.token_events.is_empty());
            assert!(b.archive_session_day.is_none());

            let mirror = json!({"timestamp":prompt,"type":"response_item","payload":{"type":"message","role":"user","content":"again"}});
            let child = read(&[header(5), usage(copy, 300, 100), user(copy, "again"), mirror, usage(later, 350, 20)]);
            assert_eq!((child.human_messages.len(), child.token_events[0].total), (1, 50));

            let fresh = read(&[meta(json!({"forked_from_id":"p"})), meta(json!({"id":"p"})), user(prompt, "new"),
                usage("2026-12-05T10:00:01.084Z", 80, 80)]);
            assert_eq!((fresh.human_messages.len(), fresh.token_events[0].total), (1, 80));
            let base = read(&[meta(json!({"history_base":{"thread_id":"p"}})), user(prompt, "new"), usage(later, 950, 350)]);
            assert_eq!((base.human_messages.len(), base.token_events[0].total, base.token_events[0].output), (1, 350, 35));
        }
        let primary = json!({"timestamp":at,"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":100}}}});
        let record = json!({"timestamp":later,"type":"token_usage_record","payload":{"thread_token_usage":{"total_tokens":200}}});
        assert!(read(&[header(3), record, primary]).token_events.is_empty());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn recap_counts_only_the_matching_card_answer_without_the_question() {
        let home = test_home();
        let path = home.join("card.jsonl");
        let call = r#"{"timestamp":"2026-12-05T10:00:00Z","type":"response_item","payload":{"type":"function_call","name":"request_user_input","call_id":"q","arguments":"{\"questions\":[{\"id\":\"env\",\"question\":\"Target?\"}]}"}}"#;
        let answer = r#"{"timestamp":"2026-12-05T10:00:01Z","type":"response_item","payload":{"type":"function_call_output","call_id":"q","output":"{\"answers\":{\"env\":{\"answers\":[\"dev\",\"user_note: noon\"]}}}"}}"#;
        let other = answer.replace("\"q\"", "\"other\"");
        fs::write(&path, format!("{call}\n{other}\n{answer}\n{answer}\n")).unwrap();
        let f = parse_codex_recap_file(&path, false, stamp(&path)).unwrap();
        assert_eq!((f.human_messages.len(), f.tool_events.len()), (1, 1));
        assert_eq!(f.human_messages[0].short_candidate.as_deref(), Some("dev noon"));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn codex_inherited_usage_only_counts_the_first_request_and_subsequent_deltas() {
        use serde_json::json;
        let home = test_home();
        let path = home.join("rollout.jsonl");
        for fallback in [false, true] {
            for marker in ["forked_from_id", "history_base", "parent_thread_id", "subagent_history_start_ordinal", "other"] {
                for with_last in [true, false] {
                    let meta = json!({"type":"session_meta","payload":{(marker):0}});
                    let row = |n: u64| {
                        let total = json!({"total_tokens":n,"input_tokens":n-20000,"cached_input_tokens":80000,"output_tokens":20000});
                        let last = with_last.then(|| json!({"total_tokens":50000,"input_tokens":45000,"cached_input_tokens":10000,"output_tokens":5000}));
                        if fallback {
                            json!({"type":"token_usage_record","payload":{"thread_token_usage":total,"last_token_usage":last}})
                        } else {
                            json!({"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":total,"last_token_usage":last}}})
                        }
                    };
                    fs::write(&path, format!("{meta}\n{}\n{}\n", row(300000), row(360000))).unwrap();
                    let file = parse_codex_recap_file(&path, false, stamp(&path)).unwrap();
                    let corrected = marker != "other" && with_last;
                    assert_eq!(file.token_events.iter().map(|e| e.total).sum::<u64>(), if corrected { 110000 } else { 360000 });
                    assert_eq!(file.token_events[0].output, if corrected { 5000 } else { 20000 });
                    if corrected {
                        assert_eq!(file.token_events[0].usd, estimate_cost_usd(ProviderKind::Codex, "gpt-6-codex", [35000, 5000, 10000, 0], 1.0, false));
                    }
                }
            }
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn active_compressed_codex_counts_once_and_plain_wins() {
        use ruzstd::encoding::{CompressionLevel, compress_to_vec};
        let home = test_home();
        let active = home.join(".codex/sessions");
        let archive = home.join(".codex/archived_sessions");
        fs::create_dir_all(&active).unwrap();
        fs::create_dir_all(&archive).unwrap();
        let row = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":42}}}}"#;
        let frame = compress_to_vec(row.as_bytes(), CompressionLevel::Fastest);
        let name = "rollout-one.jsonl.zst";
        let tokens = || compute_local_recap_in(&home, RecapRange::All, &RecapAccountContext::default(), Local::now()).payload.tokens;
        fs::write(active.join(name), &frame).unwrap();
        assert_eq!(tokens(), 42);
        fs::write(archive.join(name), &frame).unwrap();
        assert_eq!(tokens(), 42);
        fs::write(active.join("rollout-one.jsonl"), row.replace("42", "65")).unwrap();
        assert_eq!(tokens(), 65);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn codex_segments_count_their_own_tokens_but_share_one_chat() {
        let home = test_home();
        let active = home.join(".codex/sessions");
        fs::create_dir_all(&active).unwrap();
        for (name, tokens) in [("thread", 300), ("thread_segment", 60)] {
            let meta = r#"{"type":"session_meta","payload":{"id":"thread"}}"#;
            let usage = serde_json::json!({"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":tokens}}}});
            fs::write(active.join(format!("rollout-time-{name}.jsonl")), format!("{meta}\n{usage}\n")).unwrap();
        }
        let p = compute_local_recap_in(&home, RecapRange::All, &RecapAccountContext::default(), Local::now()).payload;
        assert_eq!((p.tokens, p.sessions), (360, 1));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn archive_compares_utc_days_and_displays_local_days() {
        use serde_json::json;
        let home = test_home();
        let dir = home.join("Library/Application Support/nocap");
        fs::create_dir_all(&dir).unwrap();
        let codex = home.join("codex.jsonl");
        let claude = home.join("claude.jsonl");
        fs::write(&codex, r#"{"timestamp":"2026-12-31T16:00:00Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":40}}}}"#).unwrap();
        fs::write(&claude, concat!(
            r#"{"timestamp":"2026-12-31T16:00:00Z","type":"assistant","message":{"id":"a","usage":{"output_tokens":10}}}"#, "\n",
            r#"{"timestamp":"2026-12-31T16:00:01Z","type":"assistant","message":{"id":"a","usage":{"output_tokens":20}}}"#, "\n"
        )).unwrap();
        let files = [
            Arc::new(parse_codex_recap_file(&codex, false, stamp(&codex)).unwrap()),
            Arc::new(parse_claude_recap_file(&claude, stamp(&claude)).unwrap()),
        ];
        let zone = chrono::FixedOffset::east_opt(9 * 3600).unwrap();
        let now = zone.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
        let compute = |extra: u64, range| {
            let history = json!({"days":{"2026-12-31":{
                "providers":{"claude":{"local_tokens":20+extra,"sessions":1},"codex":{"local_tokens":40,"sessions":1}},
                "models":{"c":{"provider":"claude","model":"claude-sonnet","tokens":20+extra}}
            }}});
            fs::write(dir.join("history.json"), history.to_string()).unwrap();
            aggregate_recap(&home, &files, range, &RecapAccountContext::default(), now, &PrivacyGuard::new(Some(&home), &[]))
        };
        let p = compute(0, RecapRange::All);
        assert_eq!((p.tokens, p.sessions, p.days), (60, 2, 1));
        assert!(p.providers.iter().all(|row| row.2 == 1));
        assert_eq!(p.timeline, [("1/1".to_owned(), 20, 40, 0)]);
        // Both requests are on New Year's Day locally, but present in the last UTC archive day.
        let prior = compute(0, RecapRange::Year);
        assert_eq!((prior.tokens, prior.sessions, prior.days), (0, 0, 0));
        let p = compute(7, RecapRange::All);
        assert_eq!((p.tokens, p.sessions, p.days), (67, 2, 2));
        assert_eq!(p.timeline[0], ("12/31".to_owned(), 7, 0, 0));
        assert!(p.models.contains(&("claude-sonnet".to_owned(), 27)));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn codex_repeat_prompts_only_drop_adjacent_mirrors() {
        let home = test_home();
        let path = home.join("chat.jsonl");
        let user = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":"계속"}}"#;
        let event = r#"{"type":"event_msg","payload":{"type":"user_message","message":"계속"}}"#;
        let reply = r#"{"type":"event_msg","payload":{"type":"agent_message","message":"네"}}"#;
        let started = r#"{"type":"event_msg","payload":{"type":"task_started"}}"#;
        let context = r#"{"type":"turn_context","payload":{"model":"gpt-6-codex"}}"#;
        for rows in [vec![user], vec![event, user], vec![user, event], vec![user, started, context, event]] {
            let exchange = format!("{}\n{reply}\n", rows.join("\n"));
            fs::write(&path, exchange.repeat(2)).unwrap();
            assert_eq!(parse_codex_recap_file(&path, false, stamp(&path)).unwrap().human_messages.len(), 2);
        }
        fs::write(&path, format!("{user}\n{event}\n{user}\n{user}\n{reply}\n{event}")).unwrap();
        assert_eq!(parse_codex_recap_file(&path, false, stamp(&path)).unwrap().human_messages.len(), 4);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn recap_includes_only_queued_human_prompts_and_codex_answers() {
        let home = test_home();
        let path = home.join("chat.jsonl");
        fs::write(&path, concat!(
            r#"{"type":"user","message":{"content":"first"}}"#, "\n",
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"skip"}]}}"#, "\n",
            r#"{"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt","prompt":[{"type":"text","text":"queued"}]}}"#, "\n",
            r#"{"type":"attachment","attachment":{"type":"queued_command","commandMode":"task-notification","prompt":"skip"}}"#, "\n",
            r#"{"type":"attachment","isSidechain":true,"attachment":{"type":"queued_command","commandMode":"prompt","prompt":"skip"}}"#, "\n",
            r#"{"type":"user","message":{"content":"[Request interrupted by user for tool use]"}}"#, "\n"
        )).unwrap();
        let file = parse_claude_recap_file(&path, stamp(&path)).unwrap();
        assert_eq!(file.human_messages.len(), 2);
        assert_eq!(file.human_messages[1].short_candidate.as_deref(), Some("queued"));
        let block = "<send_user_message_question_reply>\n[{\"question\":\"Which?\",\"answer\":\"one\"},{\"question\":\"Next?\",\"answer\":\"two\"}]\n</send_user_message_question_reply>";
        let row = serde_json::json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":block}]}});
        let bad = serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":"<send_user_message_question_reply>bad</send_user_message_question_reply>"}});
        fs::write(&path, format!("{row}\n{bad}")).unwrap();
        let file = parse_codex_recap_file(&path, false, stamp(&path)).unwrap();
        assert_eq!(file.human_messages.len(), 1);
        assert_eq!(file.human_messages[0].short_candidate.as_deref(), Some("one two"));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn antigravity_only_explicit_input_makes_a_chat() {
        let home = test_home();
        for i in 0..4 {
            let dir = home.join(format!(".gemini/antigravity/brain/{i}/.system_generated/logs"));
            fs::create_dir_all(&dir).unwrap();
            let source = if i == 0 { "USER_EXPLICIT" } else { "MODEL" };
            let row = serde_json::json!({"type":"USER_INPUT","source":source,"content":"hello"});
            fs::write(dir.join("transcript.jsonl"), format!("{row}\n{}\n", r#"{"type":"PLANNER_RESPONSE","input_tokens":30}"#)).unwrap();
        }
        let p = compute_local_recap_in(&home, RecapRange::All, &RecapAccountContext::default(), Local::now()).payload;
        assert_eq!((p.sessions, p.messages, p.tokens), (1, 1, 120));
        let path = home.join(".gemini/antigravity/brain/1/.system_generated/logs/transcript.jsonl");
        for source in ["", r#""source":null,"#] {
            fs::write(&path, format!(r#"{{"type":"USER_INPUT",{source}"content":"<environment_context>cwd</environment_context>"}}"#)).unwrap();
            let file = parse_antigravity_recap_file(&path, stamp(&path)).unwrap();
            assert!(!file.is_subagent && file.human_messages.is_empty());
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn claude_sdk_filter_uses_current_threads_and_excludes_compact_summaries() {
        let home = test_home();
        let dir = home.join(".claude/projects/demo");
        fs::create_dir_all(&dir).unwrap();
        let first = r#"{"type":"user","entrypoint":"sdk-cli","message":{"content":"hello"}}"#;
        let summary = serde_json::json!({"type":"user","isCompactSummary":true,"message":{"content":"x".repeat(9000)}});
        let reply = r#"{"type":"assistant","timestamp":"2026-12-03T16:00:00Z","message":{"usage":{"input_tokens":20},"content":[{"type":"tool_use"}]}}"#;
        let sdk = format!("{first}\n{summary}\n{reply}\n");
        let path = dir.join("script.jsonl");
        fs::write(&path, &sdk).unwrap();
        let cache = RecapCache::default();
        let compute = |ctx: &RecapAccountContext| compute_local_recap_with_cache(&home, RecapRange::All, ctx, Local::now(), &cache).payload;
        let ctx = RecapAccountContext::default();
        let p = compute(&ctx);
        assert_eq!((p.sessions, p.messages, p.tokens, p.tools), (0, 0, 20, 1));
        let mut own = ctx.clone();
        own.own_claude_sessions.insert("script".to_owned());
        let p = compute(&own);
        assert_eq!((p.sessions, p.messages, p.avg_len), (1, 1, 5));
        fs::write(&path, sdk.replace("sdk-cli", "cli")).unwrap();
        let p = compute(&ctx);
        assert_eq!((p.sessions, p.messages, p.avg_len), (1, 1, 5));
        fs::write(&path, format!("{sdk}{first}\n")).unwrap();
        let p = compute(&ctx);
        assert_eq!((p.sessions, p.messages), (1, 2));
        fs::write(&path, &sdk).unwrap();
        fs::write(dir.join("second.jsonl"), &sdk).unwrap();
        let history = home.join("Library/Application Support/nocap");
        fs::create_dir_all(&history).unwrap();
        fs::write(history.join("history.json"), r#"{"days":{"2026-12-03":{"providers":{"claude":{"local_tokens":50,"sessions":2}}}}}"#).unwrap();
        let p = compute(&ctx);
        assert_eq!((p.sessions, p.messages, p.tokens, p.tools), (0, 0, 50, 2));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn claude_fork_uses_its_filename_and_counts_copied_rows_once() {
        let home = test_home();
        let dir = home.join(".claude/projects/demo");
        fs::create_dir_all(&dir).unwrap();
        let original = uuid::Uuid::new_v4().to_string();
        let fork = uuid::Uuid::new_v4().to_string();
        let exchange = |sid: &str| {
            let u = serde_json::json!({"type":"user","sessionId":sid,"uuid":sid,"message":{"content":"hello"}});
            let a = serde_json::json!({"type":"assistant","sessionId":sid,"message":{"id":sid,"usage":{"input_tokens":10}}});
            format!("{u}\n{a}\n")
        };
        let first = exchange(&original);
        fs::write(dir.join(format!("{original}.jsonl")), &first).unwrap();
        fs::write(dir.join(format!("{fork}.jsonl")), format!("{first}{}", exchange(&fork))).unwrap();
        let p = compute_local_recap_in(&home, RecapRange::All, &RecapAccountContext::default(), Local::now()).payload;
        assert_eq!((p.sessions, p.messages, p.tokens), (2, 2, 20));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn simultaneous_ranges_parse_each_file_once_and_keep_older_cache_entries() {
        let home = test_home();
        let dir = home.join(".codex/sessions");
        fs::create_dir_all(&dir).unwrap();
        let now = Local.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap();
        for (i, days) in [0, 1, 60].into_iter().enumerate() {
            let path = dir.join(format!("{i}.jsonl"));
            let ts = now - Duration::days(days);
            let row = serde_json::json!({"type":"event_msg","timestamp":ts.to_rfc3339(),"payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":10}}}});
            fs::write(&path, row.to_string()).unwrap();
            File::options().write(true).open(path).unwrap().set_modified(ts.into()).unwrap();
        }
        let ctx = RecapAccountContext::default();
        let cache = RecapCache { on_miss: Some(std::sync::Barrier::new(2)), ..Default::default() };
        let compute = |range| compute_local_recap_with_cache(&home, range, &ctx, now, &cache).payload.tokens;
        std::thread::scope(|s| {
            let a = s.spawn(|| compute(RecapRange::All));
            let b = s.spawn(|| compute(RecapRange::Days90));
            assert_eq!((a.join().unwrap(), b.join().unwrap()), (30, 30));
        });
        assert_eq!(cache.parses.load(Ordering::Relaxed), 3);

        let cache = RecapCache::default();
        let compute = |range| compute_local_recap_with_cache(&home, range, &ctx, now, &cache).payload.tokens;
        assert_eq!(compute(RecapRange::Days30), 20);
        assert_eq!(cache.parses.load(Ordering::Relaxed), 2);
        assert_eq!(compute(RecapRange::All), 30);
        assert_eq!(compute(RecapRange::Days30), 20);
        assert_eq!(compute(RecapRange::All), 30);
        assert_eq!(cache.parses.load(Ordering::Relaxed), 3);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn files_are_skipped_by_the_later_of_the_local_and_the_utc_day() {
        let day = |ts: &str, hours: i32| {
            last_written_day(ts.parse().unwrap(), &chrono::FixedOffset::east_opt(hours * 3600).unwrap()).to_string()
        };
        assert_eq!(day("2026-12-05T02:00:00Z", -8), "2026-12-05");
        assert_eq!(day("2026-12-04T16:00:00Z", 9), "2026-12-05");
    }

    #[test]
    fn recap_scrubs_even_disabled_accounts_and_uses_dashboard_exchange_rate() {
        let ctx = RecapAccountContext::from_accounts([
            ("예시투자", Some("work@example.test"), true),
            ("Archive", Some("old@example.test"), false),
            ("  ", None, true),
        ], 0.0, 14_500.0);
        assert_eq!(ctx.connected_accounts, 2);
        assert_eq!(ctx.monthly_subscription_usd, 10.0);
        assert_eq!(ctx.sensitive_terms, ["work@example.test", "예시투자", "old@example.test", "Archive"]);
    }

    #[test]
    fn unreadable_accounts_omit_phrases_from_recap_and_share_link() {
        let tmp = std::env::temp_dir().join(format!("nocap-recap-{}", uuid::Uuid::new_v4()));
        let dir = tmp.join(".claude/projects/demo");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("s1.jsonl"), concat!(
            r#"{"type":"user","uuid":"u1","sessionId":"s1","timestamp":"2026-07-27T06:00:00Z","message":{"role":"user","content":"예시투자 확인"}}"#, "\n",
            r#"{"type":"user","uuid":"u2","sessionId":"s1","timestamp":"2026-07-27T06:01:00Z","message":{"role":"user","content":"예시투자 수정해줘"}}"#, "\n",
            r#"{"type":"user","uuid":"u3","sessionId":"s1","timestamp":"2026-07-27T06:02:00Z","message":{"role":"user","content":"아니 제대로 다시 수정해줘"}}"#, "\n"
        )).unwrap();
        let now = Local.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap();
        let compute = |ctx: &RecapAccountContext| compute_local_recap_in(&tmp, RecapRange::Year, ctx, now);
        let original = compute(&RecapAccountContext::default()).payload;
        assert!(original.words.iter().any(|(w, _)| w == "예시투자"));
        assert_eq!(original.shortest, "예시투자 확인");
        assert_eq!(original.say, "수정해줘");
        assert_eq!(original.quote, "아니 제대로 다시 수정해줘");
        let filtered = compute(&RecapAccountContext::from_accounts([("예시투자", None, false)], 0.0, 0.0));
        assert!(!filtered.payload.words.iter().any(|(w, _)| w == "예시투자"));
        assert!(!filtered.payload.shortest.contains("예시투자"));
        let empty = crate::advisor::build_dashboard(&Default::default(), Default::default(), "en");
        assert!(!RecapAccountContext::from_dashboard(&empty, false).omit_chat_text);
        let resp = compute(&RecapAccountContext::from_dashboard(&empty, true));
        let bytes = URL_SAFE_NO_PAD.decode(resp.meta.share_url.split_once("#d=").unwrap().1).unwrap();
        let shared: RecapPayload = serde_json::from_slice(&bytes).unwrap();
        for p in [&resp.payload, &shared] {
            assert_eq!(p.messages, 3);
            assert!(p.words.is_empty() && p.say.is_empty() && p.shortest.is_empty() && p.quote.is_empty());
        }
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn privacy_guard_blocks_secrets_emails_paths_and_usernames() {
        let guard = PrivacyGuard::new(
            Some(Path::new("/Users/sampleuser")),
            &["alice@acmecorp.co.kr".into()],
        );
        assert!(guard.is_safe_public_text("제대로 들어갔는지 다시 한번 확인해줘"));
        assert!(!guard.is_safe_public_text("sk-proj-abc1234567890123456"));
        assert!(!guard.is_safe_public_text("내 이메일은 alice@acmecorp.co.kr 야"));
        assert!(!guard.is_safe_public_text("acmecorp 서버 배포해줘"));
        assert!(!guard.is_safe_public_text("sampleuser 폴더 열어봐"));
        assert!(!guard.is_safe_public_text("전화번호 010-1234-5678"));
        assert!(!guard.is_safe_public_text("https://example.com/secret"));
        assert!(!guard.is_safe_public_text("/Users/someone/.env 확인"));
        assert!(!guard.is_safe_public_text("token abcd1234efgh5678ijkl"));
    }

    #[test]
    fn anger_detection_longest_match_and_ani_rule() {
        // "말했잖아" should NOT double-count "했잖아"
        let hits = detect_anger_hits("아까 말했잖아 다시 해줘");
        let labels: Vec<&str> = hits.iter().map(|&i| ANGER_RULES[i as usize].1).collect();
        assert_eq!(labels, vec!["말했잖아", "다시"]);

        // "아니면" / "아니라" must NOT trigger "아니"
        assert!(detect_anger_hits("아니면 이걸로 해볼까?").is_empty());
        assert!(detect_anger_hits("그건 아니라 다른 걸 써야 해").is_empty());

        // Standalone sentence-start "아니" MUST trigger
        let hits2 = detect_anger_hits("아니 왜 또 깨졌어");
        let labels2: Vec<&str> = hits2.iter().map(|&i| ANGER_RULES[i as usize].1).collect();
        assert!(labels2.contains(&"아니"));
        assert!(labels2.contains(&"왜 또"));
    }

    #[test]
    fn aggregates_claude_codex_and_antigravity_together() {
        let tmp = std::env::temp_dir().join(format!("nocap-recap-test-{}", uuid::Uuid::new_v4()));
        let claude_dir = tmp.join(".claude/projects/demo");
        let codex_dir = tmp.join(".codex/sessions/2026/07/27");
        let ag_dir = tmp.join(".gemini/antigravity/brain/conv-1/.system_generated/logs");
        fs::create_dir_all(&claude_dir).unwrap();
        fs::create_dir_all(&codex_dir).unwrap();
        fs::create_dir_all(&ag_dir).unwrap();

        // 1. Claude transcript (with duplicate assistant message.id revision & tool_use dedup)
        fs::write(
            claude_dir.join("s1.jsonl"),
            concat!(
                r#"{"type":"user","uuid":"u1","sessionId":"s1","timestamp":"2026-07-27T06:00:00Z","message":{"role":"user","content":"웹 앱 버튼 수정해줘"}}"#, "\n",
                r#"{"type":"assistant","sessionId":"s1","timestamp":"2026-07-27T06:00:05Z","message":{"id":"m1","model":"claude-opus-4-6","usage":{"input_tokens":1000,"output_tokens":200,"cache_read_input_tokens":5000},"content":[{"type":"tool_use","id":"t1"}]}}"#, "\n",
                r#"{"type":"assistant","sessionId":"s1","timestamp":"2026-07-27T06:00:06Z","message":{"id":"m1","model":"claude-opus-4-6","usage":{"input_tokens":1000,"output_tokens":500,"cache_read_input_tokens":5000},"content":[{"type":"tool_use","id":"t1"}]}}"#, "\n"
            ),
        )
        .unwrap();

        // 2. Codex transcript
        fs::write(
            codex_dir.join("rollout-1.jsonl"),
            concat!(
                r#"{"type":"session_meta","timestamp":"2026-07-28T07:00:00Z","payload":{"id":"cx1","originator":"codex_cli"}}"#, "\n",
                r#"{"type":"turn_context","timestamp":"2026-07-28T07:00:00Z","payload":{"model":"gpt-6-codex","service_tier":"default"}}"#, "\n",
                r#"{"type":"response_item","timestamp":"2026-07-28T07:00:01Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"아니 제대로 다시 수정해줘"}]}}"#, "\n",
                r#"{"type":"response_item","timestamp":"2026-07-28T07:00:02Z","payload":{"type":"custom_tool_call","call_id":"c1"}}"#, "\n",
                r#"{"type":"event_msg","timestamp":"2026-07-28T07:00:05Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":4000,"cached_input_tokens":2000,"output_tokens":1000,"total_tokens":5000}}}}"#, "\n"
            ),
        )
        .unwrap();

        // 3. Antigravity transcript
        fs::write(
            ag_dir.join("transcript.jsonl"),
            concat!(
                r#"{"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-07-29T08:00:00Z","content":"고마워 완벽하게 수정해줘"}"#, "\n",
                r#"{"type":"GENERIC","source":"MODEL","created_at":"2026-07-29T08:00:02Z","content":"tool"}"#, "\n",
                r#"{"type":"PLANNER_RESPONSE","source":"MODEL","created_at":"2026-07-29T08:00:05Z","model":"gemini-4-neon","input_tokens":3000,"output_tokens":600,"cache_read_tokens":1000}"#, "\n"
            ),
        )
        .unwrap();

        let now = Local.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap();
        let ctx = RecapAccountContext {
            monthly_subscription_usd: 200.0,
            connected_accounts: 3,
            omit_chat_text: false,
            ..Default::default()
        };
        let resp = compute_local_recap_in(&tmp, RecapRange::Year, &ctx, now);
        let p = &resp.payload;

        assert_eq!(p.v, 2);
        assert_eq!(p.scope, "local");
        assert_eq!(p.sessions, 3);
        assert_eq!(p.messages, 3);
        // Claude: 1000+500+5000 = 6500, Codex: 5000, Antigravity: 3000+600+1000 = 4600 => 16100
        assert_eq!(p.tokens, 16100);
        assert_eq!(p.out_tokens, 500 + 1000 + 600);
        assert_eq!(p.tools, 3);
        assert_eq!(p.days, 3);
        assert_eq!(p.streak, 3);
        assert_eq!(p.providers.len(), 3);
        assert_eq!(p.most_scolded.as_deref(), Some("codex"));
        assert!(p.anger >= 3);
        assert!(p.thanks >= 2);
        assert_eq!(p.say, "수정해줘");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn zstd_corruption_flushes_complete_lines_across_the_decode_window() {
        let path = std::env::temp_dir().join(format!("nocap-recap-{}.zst", uuid::Uuid::new_v4()));
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0, 0]; // 1 KiB window
        let first = format!("one\n{}", "x".repeat(1020));
        for raw in [first.as_bytes(), "한글\r\nthree\npartial".as_bytes()] {
            frame.extend_from_slice(&((raw.len() as u32) << 3).to_le_bytes()[..3]);
            frame.extend_from_slice(raw);
        }
        frame.extend_from_slice(&[7, 0, 0]); // reserved block type
        fs::write(&path, frame).unwrap();
        let mut lines = Vec::new();
        let err = read_transcript_lines_checked(&path, true, |line| lines.push(line.to_owned())).unwrap_err();
        fs::remove_file(path).unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(lines, ["one", &format!("{}한글", "x".repeat(1020)), "three"]);
    }

    #[test]
    fn fast_extractors_and_zstd_archive_parsing_work() {
        let sample = r#"{"type":"PLANNER_RESPONSE","created_at":"2026-08-01T09:30:00Z","model":"gemini-4-neon","input_tokens":1234,"output_tokens":567,"cache_read_tokens":8900}"#;
        assert_eq!(
            fast_json_str(sample, "\"created_at\""),
            Some("2026-08-01T09:30:00Z")
        );
        assert_eq!(fast_json_str(sample, "\"model\""), Some("gemini-4-neon"));
        assert_eq!(fast_json_u64(sample, "\"input_tokens\""), 1234);
        assert_eq!(fast_json_u64(sample, "\"output_tokens\""), 567);
        assert_eq!(fast_json_u64(sample, "\"cache_read_tokens\""), 8900);

        // Mild "다시" alone should NOT become the headline angry quote
        let mild = build_human_msg_event(Utc::now(), None, "알림 버튼 다시 누르면 다시 열리게 해줘");
        assert!(mild.quote_candidate.is_none());
        let strong = build_human_msg_event(Utc::now(), None, "아니 제대로 다시 확인해줘");
        assert!(strong.quote_candidate.is_some());

        // Construct a minimal valid Zstandard frame (magic + FHD=0x00 + 1-byte Window_Descriptor + raw block)
        let jsonl = concat!(
            r#"{"type":"session_meta","timestamp":"2026-07-15T05:00:00Z","payload":{"id":"zst1","originator":"codex_cli"}}"#, "\n",
            r#"{"type":"event_msg","timestamp":"2026-07-15T05:00:05Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":2000,"cached_input_tokens":1000,"output_tokens":400,"total_tokens":2400}}}}"#, "\n"
        )
        .as_bytes();
        let mut frame = Vec::new();
        frame.extend_from_slice(&0xFD2F_B528u32.to_le_bytes()); // zstd magic
        frame.push(0x00); // Frame_Header_Descriptor: no FCS, Window_Descriptor present
        frame.push(0x00); // Window_Descriptor: 1KB window
        let block_hdr: u32 = ((jsonl.len() as u32) << 3) | 1; // Last_Block=1, Block_Type=0 (Raw)
        frame.extend_from_slice(&block_hdr.to_le_bytes()[..3]);
        frame.extend_from_slice(jsonl);

        let tmp = std::env::temp_dir().join(format!("nocap-recap-zst-{}", uuid::Uuid::new_v4()));
        let arch = tmp.join(".codex/archived_sessions");
        fs::create_dir_all(&arch).unwrap();
        fs::write(arch.join("rollout-zst1.jsonl.zst"), &frame).unwrap();

        let now = Local.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap();
        let resp = compute_local_recap_in(&tmp, RecapRange::Year, &RecapAccountContext::default(), now);
        assert_eq!(resp.meta.files_scanned.codex_archived, 1);
        assert_eq!(resp.payload.tokens, 2400);
        assert_eq!(resp.payload.out_tokens, 400);
        let _ = fs::remove_dir_all(&tmp);
    }
}
