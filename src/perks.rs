//! December 2026 subscription entitlements. Billing country determines eligibility.
//! Renewal dates follow the local billing calendar independently of that country.
use crate::models::*;
use chrono::{DateTime, Local, NaiveDate, Utc};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};
use url::Url;

pub const PERKS_CATALOG_UPDATED: &str = "2026-12";
pub const SUPPORTED_COUNTRIES: &[&str] = &["KR", "US", "JP", "UK", "DE", "CA", "AU", "OTHER"];
pub const ALLOWED_ACTION_HOSTS: &[&str] = &[
    "aistudio.google.com", "console.cloud.google.com", "me.developers.google.com",
    "one.google.com", "colab.research.google.com", "flow.google.com", "labs.google",
    "home.google.com", "store.google.com", "platform.openai.com", "chatgpt.com",
    "claude.ai", "platform.claude.com",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PerkTier {
    GoogleFree, GoogleAiPlus, GoogleAiPro, GoogleUltra5x, GoogleUltra20x, GoogleEnterprise,
    OpenAiFree, OpenAiGo, OpenAiPlus, OpenAiBusiness, OpenAiPro100, OpenAiPro200, OpenAiPro500, OpenAiEnterpriseEdu,
    ClaudeFree, ClaudePro, ClaudeTeam, ClaudeMax, ClaudeUltra, ClaudeEnterprise,
}

use PerkTier::*;

impl PerkTier {
    #[rustfmt::skip]
    fn info(self) -> (&'static str, &'static str) {
        match self {
            GoogleFree => ("google_free", "Free"), GoogleAiPlus => ("google_ai_plus", "Google AI Plus"),
            GoogleAiPro => ("google_ai_pro", "Google AI Pro"), GoogleUltra5x => ("google_ultra_5x", "Ultra 5x"),
            GoogleUltra20x => ("google_ultra_20x", "Ultra 20x"), GoogleEnterprise => ("google_enterprise", "Enterprise"),
            OpenAiFree => ("openai_free", "Free"), OpenAiGo => ("openai_go", "Go"), OpenAiPlus => ("openai_plus", "Plus"),
            OpenAiBusiness => ("openai_business", "Business"), OpenAiPro100 => ("openai_pro_100", "Pro 100"),
            OpenAiPro200 => ("openai_pro_200", "Pro 200"), OpenAiPro500 => ("openai_pro_500", "Pro 500"),
            OpenAiEnterpriseEdu => ("openai_enterprise_edu", "Enterprise / Edu"), ClaudeFree => ("claude_free", "Free"),
            ClaudePro => ("claude_pro", "Pro"), ClaudeTeam => ("claude_team", "Team"), ClaudeMax => ("claude_max", "Max 5x"),
            ClaudeUltra => ("claude_ultra", "Ultra"), ClaudeEnterprise => ("claude_enterprise", "Enterprise"),
        }
    }

    pub fn as_str(self) -> &'static str { self.info().0 }
    fn display_name(self) -> &'static str { self.info().1 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PerkError { UnknownPerk, NotEligibleForAccount, UnavailableInRegion, NoActionUrl }

pub fn normalize_country_code(raw: &str) -> Option<&'static str> {
    let code = raw.trim();
    if code.eq_ignore_ascii_case("GB") { return Some("UK"); }
    SUPPORTED_COUNTRIES.iter().copied().find(|c| code.eq_ignore_ascii_case(c))
}

pub fn detect_host_iana_tz() -> Option<String> {
    static CACHE: OnceLock<RwLock<(Instant, Option<String>)>> = OnceLock::new();
    let now = Instant::now();
    if let Some(lock) = CACHE.get() && let Ok(g) = lock.read() && now.saturating_duration_since(g.0) < Duration::from_secs(60) {
        return g.1.clone();
    }
    let fresh = (|| {
        let target = std::fs::read_link("/etc/localtime").ok()?;
        let mut parts = target.iter().skip_while(|part| *part != "zoneinfo");
        parts.next()?;
        let suffix: std::path::PathBuf = parts.collect();
        let zone = suffix.to_str()?;
        let zone = zone.strip_prefix("posix/").or_else(|| zone.strip_prefix("right/")).unwrap_or(zone);
        (!zone.is_empty()).then(|| zone.to_owned())
    })();
    let lock = CACHE.get_or_init(|| RwLock::new((now, fresh.clone())));
    if let Ok(mut g) = lock.write() { *g = (now, fresh.clone()); }
    fresh
}

pub fn infer_country_from_tz(tz_iana: Option<&str>) -> Option<&'static str> {
    let (area, zone) = tz_iana?.trim().split_once('/')?;
    if zone.split('/').any(str::is_empty) {
        return None;
    }
    match (area, zone) {
        ("Asia", "Seoul") => Some("KR"),
        ("Asia", "Tokyo") => Some("JP"),
        ("Europe", "London") => Some("UK"),
        ("America", "Toronto" | "Vancouver" | "Montreal" | "Edmonton" | "Winnipeg" | "Halifax") => Some("CA"),
        ("Australia", _) => Some("AU"),
        ("Europe", _) => Some("DE"),
        ("US", _) | ("Pacific", "Honolulu") => Some("US"),
        ("America",
            "New_York" | "Chicago" | "Denver" | "Los_Angeles" | "Phoenix" | "Anchorage" | "Detroit"
            | "Boise" | "Juneau" | "Sitka" | "Yakutat" | "Nome" | "Adak" | "Menominee",
        ) => Some("US"),
        ("America", z) if ["Indiana/", "Kentucky/", "North_Dakota/"].iter().any(|p| z.starts_with(p)) => Some("US"),
        _ => None,
    }
}

pub fn infer_country(
    billing_country: Option<&str>,
    currency: Option<&str>,
    default_country: Option<&str>,
    tz_iana: Option<&str>,
) -> (&'static str, &'static str) {
    let currency_country = match currency.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "KRW" | "₩" => Some("KR"),
        "JPY" | "¥" => Some("JP"),
        "GBP" | "£" => Some("UK"),
        "CAD" => Some("CA"),
        "AUD" => Some("AU"),
        "EUR" | "€" => Some("DE"),
        _ => None,
    };
    billing_country
        .and_then(normalize_country_code)
        .map(|c| (c, "account"))
        .or(currency_country.map(|c| (c, "currency")))
        .or_else(|| default_country.and_then(normalize_country_code).map(|c| (c, "global")))
        .or_else(|| infer_country_from_tz(tz_iana).map(|c| (c, "timezone")))
        .unwrap_or(("OTHER", "fallback"))
}

pub fn resolve_default_country(default_country: Option<&str>, tz_iana: Option<&str>) -> &'static str {
    infer_country(None, None, default_country, tz_iana).0
}

type LocalizedText = (&'static str, &'static str);

fn localized((en, korean): LocalizedText, ko: bool) -> &'static str {
    if ko { korean } else { en }
}

const ULTRA_HINT: LocalizedText = (
    "Set the monthly cost or choose Ultra 5x (20TB, $40 API credit) or Ultra 20x (30TB, $100 API credit).",
    "월 구독료를 입력하거나 Ultra 5x(20TB, API 크레딧 $40) 또는 Ultra 20x(30TB, API 크레딧 $100)를 선택하세요.",
);
const PRO_HINT: LocalizedText = (
    "Set the monthly cost or specify Pro 100, Pro 200 or Pro 500.",
    "월 구독료를 입력하거나 Pro 100, Pro 200, Pro 500 중 하나를 선택하세요.",
);
const MAX_HINT: LocalizedText = (
    "Set the monthly cost or specify Max 5x ($100) or Max 20x ($200).",
    "월 구독료를 입력하거나 Max 5x($100) 또는 Max 20x($200)를 선택하세요.",
);

/// Single-pass normalization: lowercase, `×` -> `x`, `_`/`-`/whitespace collapsed to single `' '`.
fn normalize_plan(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_space = false;
    for ch in raw.chars() {
        if ch == '_' || ch == '-' || ch.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        if ch == '×' {
            out.push('x');
        } else if ch.is_ascii() {
            out.push(ch.to_ascii_lowercase());
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

pub fn resolve_perk_tier(
    provider: ProviderKind,
    raw_plan: Option<&str>,
    billing_plan: Option<&str>,
    monthly_cost: Option<f64>,
    currency: Option<&str>,
    ko: bool,
) -> (PerkTier, bool, Option<String>) {
    let plan = normalize_plan(
        billing_plan.filter(|s| !s.trim().is_empty()).or(raw_plan).unwrap_or_default(),
    );
    let has = |s: &str| plan.contains(s);
    let any = |list: &[&str]| list.iter().any(|s| plan.contains(s));
    let currency = currency.unwrap_or("USD").trim();
    let krw = currency == "₩" || currency.eq_ignore_ascii_case("krw");
    let usd_equiv = monthly_cost.filter(|c| c.is_finite() && *c >= 0.0).and_then(|cost| {
        let rate = match currency.to_ascii_uppercase().as_str() {
            _ if krw => 1.0 / 1450.0,
            "" | "USD" | "$" => 1.0,
            "JPY" | "¥" => 1.0 / 150.0,
            "GBP" | "£" => 1.27,
            "EUR" | "€" => 1.08,
            "CAD" => 1.0 / 1.38,
            "AUD" => 1.0 / 1.54,
            _ => return None,
        };
        Some(cost * rate)
    });
    let at_least = |won: f64, dollars: f64| {
        if krw { monthly_cost.is_some_and(|c| c >= won) } else { usd_equiv.is_some_and(|c| c >= dollars) }
    };
    let has_cost = if krw {
        monthly_cost.is_some_and(|c| c.is_finite() && c > 0.0)
    } else {
        usd_equiv.is_some_and(|c| c > 0.0)
    };
    // Multi-currency blank-plan fallback: `at_least` uses exact KRW thresholds or `usd_equiv` (JPY/EUR/GBP/CAD/AUD/USD).
    let fallback = |won, dollars| at_least(won, dollars);
    let free = has("trial") || has("free");
    let ambiguous = |tier, hint| (tier, true, Some(localized(hint, ko).to_owned()));
    let tier = match provider {
        ProviderKind::Antigravity => match () {
            _ if free || has("legacy tier") => GoogleFree,
            _ if has("enterprise") || has("standard tier") => GoogleEnterprise,
            _ if any(&["30tb", "30 tb", "250"]) || (has("ultra") && has("20x")) => GoogleUltra20x,
            _ if any(&["20tb", "20 tb"]) || (has("ultra") && has("5x")) => GoogleUltra5x,
            _ if has("ultra") && !has_cost => return ambiguous(GoogleUltra20x, ULTRA_HINT),
            _ if has("ultra") && at_least(200_000.0, 150.0) => GoogleUltra20x,
            _ if has("ultra") || has("max") => GoogleUltra5x,
            _ if has("plus") => GoogleAiPlus,
            _ if has("pro") || has("gemini advanced") => GoogleAiPro,
            _ if fallback(200_000.0, 150.0) => GoogleUltra20x,
            _ if fallback(100_000.0, 80.0) => GoogleUltra5x,
            _ if fallback(15_000.0, 12.0) => GoogleAiPro,
            _ if monthly_cost.is_some_and(|c| c > 0.0) => GoogleAiPlus,
            _ => GoogleAiPro,
        },
        ProviderKind::Codex => match plan.as_str() {
            _ if free => OpenAiFree,
            _ if has("enterprise") || has("edu") => OpenAiEnterpriseEdu,
            _ if has("business") || has("team") => OpenAiBusiness,
            _ if has("plus") => OpenAiPlus,
            _ if any(&["promax", "pro max", "500", "20x"]) => OpenAiPro500,
            "100" | "$100" => OpenAiPro100,
            _ if (has("pro") && has("100")) || crate::models::codex_plan_is_pro_100(&plan) => OpenAiPro100,
            "200" | "$200" => OpenAiPro200,
            _ if has("pro") && has("200") => OpenAiPro200,
            _ if has("pro") && !has_cost => return ambiguous(OpenAiPro200, PRO_HINT),
            _ if has("pro") && at_least(500_000.0, 350.0) => OpenAiPro500,
            _ if has("pro") && at_least(200_000.0, 150.0) => OpenAiPro200,
            _ if has("pro") => OpenAiPro100,
            _ if plan.split(|c: char| !c.is_alphanumeric()).any(|w| w == "go") => OpenAiGo,
            "" if fallback(500_000.0, 350.0) => OpenAiPro500,
            "" if fallback(200_000.0, 150.0) => OpenAiPro200,
            "" if fallback(100_000.0, 80.0) => OpenAiPro100,
            _ => OpenAiPlus,
        },
        ProviderKind::Claude => match plan.as_str() {
            _ if free => ClaudeFree,
            _ if has("enterprise") => ClaudeEnterprise,
            _ if has("team") => ClaudeTeam,
            _ if any(&["ultra", "20x", "200"]) => ClaudeUltra,
            _ if any(&["5x", "100"]) => ClaudeMax,
            _ if has("max") && !has_cost => return ambiguous(ClaudeMax, MAX_HINT),
            _ if has("max") && at_least(250_000.0, 190.0) => ClaudeUltra,
            _ if has("max") => ClaudeMax,
            "" if fallback(250_000.0, 190.0) => ClaudeUltra,
            "" if fallback(100_000.0, 80.0) => ClaudeMax,
            _ => ClaudePro,
        },
    };
    (tier, false, None)
}

const GOOGLE_PAID: &[PerkTier] = &[GoogleAiPlus, GoogleAiPro, GoogleUltra5x, GoogleUltra20x];
const GOOGLE_PRO_UP: &[PerkTier] = &[GoogleAiPro, GoogleUltra5x, GoogleUltra20x];
const GOOGLE_ULTRA: &[PerkTier] = &[GoogleUltra5x, GoogleUltra20x];
const OPENAI_PRO: &[PerkTier] = &[OpenAiPro100, OpenAiPro200, OpenAiPro500];
const OPENAI_PAID: &[PerkTier] = &[OpenAiPlus, OpenAiBusiness, OpenAiPro100, OpenAiPro200, OpenAiPro500, OpenAiEnterpriseEdu];

const AVAILABLE: &str = "available";
const CAVEAT: &str = "caveat";
const UNAVAILABLE: &str = "unavailable_in_region";

#[derive(Clone, Copy)]
enum Markets { All, Known, YoutubeFamily, YoutubeLite, Colab, Home, Store, UsOnly }

impl Markets {
    #[rustfmt::skip]
    fn availability(self, country: &str, ko: bool) -> (&'static str, Option<&'static str>) {
        use Markets::*;
        let (status, note) = match (self, country) {
            (YoutubeFamily, "KR") => (UNAVAILABLE, (
                "Korea has no YouTube Premium family plan, so the bundle is excluded.",
                "한국은 YouTube Premium 가족 요금제 미출시로 번들 제외.",
            )),
            (YoutubeLite, "KR") => (UNAVAILABLE, (
                "Korea is outside the YouTube Premium Lite bundle markets.",
                "한국은 YouTube Premium Lite 번들 지원국 제외.",
            )),
            (Colab, "KR") => (CAVEAT, (
                "After the September 2026 integration, some Korean accounts missing from the backend whitelist show 0 CCU. Check the balance in Colab.",
                "2026.09 통합 후 한국 계정 백엔드 화이트리스트 누락으로 0 CCU 표시 이슈가 보고되었습니다. Colab 페이지에서 실제 잔액을 확인하세요.",
            )),
            (Known | YoutubeFamily | YoutubeLite | Colab, "OTHER") => (CAVEAT, (
                "Confirm availability for your billing country with the provider.",
                "결제 국가의 지원 여부를 서비스 제공사에서 확인하세요.",
            )),
            (Home, "KR" | "OTHER") => (UNAVAILABLE, (
                "Home Premium is limited to 20 countries. Korea is outside the supported markets.",
                "Home Premium은 20개국 한정이며 한국은 미지원입니다.",
            )),
            (Store, "KR" | "JP" | "OTHER") => (UNAVAILABLE, (
                "Store cashback is limited to the US, Canada, UK, Germany and Australia.",
                "Google Store 적립은 미국·캐나다·영국·독일·호주 5개국 한정입니다.",
            )),
            (UsOnly, c) if c != "US" => (UNAVAILABLE, ("Available only in the US.", "미국에서만 제공됩니다.")),
            _ => return (AVAILABLE, None),
        };
        (status, Some(localized(note, ko)))
    }
}

enum Description {
    Fixed(LocalizedText),
    Tiered(&'static [(PerkTier, LocalizedText)]),
    ApiCredit,
}

impl Description {
    fn render(&self, tier: PerkTier, ko: bool) -> (String, Option<f64>) {
        let text = match self {
            Self::Fixed(copy) => *copy,
            Self::Tiered(rows) => rows.iter().find(|(t, _)| *t == tier).expect("tier row").1,
            Self::ApiCredit => {
                if matches!(tier, OpenAiBusiness | ClaudeTeam) {
                    return (
                        localized((
                            "$20/Standard seat or $100/Premium seat in pooled API credits (up to $500/mo).",
                            "좌석당 월 $20(Standard) / $100(Premium) 공유 API 크레딧(팀 합산 최대 $500/월).",
                        ), ko).into(),
                        None,
                    );
                }
                let usd: u32 = match tier {
                    GoogleAiPro => 10,
                    GoogleUltra5x => 40,
                    OpenAiPro100 | ClaudeMax | GoogleUltra20x => 100,
                    OpenAiPro200 | ClaudeUltra => 200,
                    OpenAiPro500 => 500,
                    _ => unreachable!("API credit catalog tier"),
                };
                let text = if ko { format!("월 ${usd} API 크레딧") } else { format!("${usd}/mo in API credits") };
                return (text, Some(f64::from(usd)));
            }
        };
        (localized(text, ko).into(), None)
    }
}

struct Definition {
    id: &'static str,
    tiers: &'static [PerkTier],
    category: &'static str,
    title: LocalizedText,
    description: Description,
    markets: Markets,
    requires_claim: bool,
    resets_monthly: bool,
    family_shareable: bool,
    url: Option<&'static str>,
    setup: Option<LocalizedText>,
    kr_setup: Option<LocalizedText>,
}

const fn perk(
    id: &'static str,
    tiers: &'static [PerkTier],
    category: &'static str,
    title: LocalizedText,
    description: Description,
) -> Definition {
    Definition {
        id, tiers, category, title, description,
        markets: Markets::All, requires_claim: false, resets_monthly: false,
        family_shareable: false, url: None, setup: None, kr_setup: None,
    }
}

impl Definition {
    const fn markets(mut self, markets: Markets) -> Self { self.markets = markets; self }
    const fn claim(mut self) -> Self { self.requires_claim = true; self }
    const fn monthly(mut self) -> Self { self.resets_monthly = true; self }
    const fn family(mut self) -> Self { self.family_shareable = true; self }
    const fn url(mut self, url: &'static str) -> Self { self.url = Some(url); self }
    const fn setup(mut self, text: LocalizedText) -> Self { self.setup = Some(text); self }
    const fn kr_setup(mut self, text: LocalizedText) -> Self { self.kr_setup = Some(text); self }
}

use Description::{ApiCredit, Fixed, Tiered};

#[rustfmt::skip]
static CATALOG: &[Definition] = &[
    perk("google_api_credits", GOOGLE_PRO_UP, "api_credits", ("Google API credits", "Google API 크레딧"), ApiCredit)
        .claim().url("https://me.developers.google.com/benefits").setup((
            "First join Google Developer Program (Join Program) at me.developers.google.com/benefits with your personal @gmail.com subscriber account—credits are not granted retroactively before joining. Then link Cloud Billing (Prepay requires a $5 non-refundable minimum deposit for AI Studio) and check ‘Always use this billing account’ (auto-apply future credits). Credits are deposited on your monthly anniversary and each grant is valid for 12 months.",
            "먼저 구독 중인 개인 @gmail.com 계정으로 me.developers.google.com/benefits에서 Google Developer Program ‘프로그램 참여’를 완료해야 크레딧 카드가 표시됩니다(참여 이전 기간은 소급 미지급). 이후 Cloud Billing을 연결하고 ‘Always use this billing account’(향후 크레딧 자동 적용)를 체크하세요. AI Studio 선불 계정은 환불 불가 최소 $5 선결제가 필요하며, 매월 최초 청구 기념일에 자동 적립되어 각 지급분은 12개월간 누적 사용할 수 있습니다.",
        )),
    perk("google_one_storage", GOOGLE_PAID, "storage", ("Google One storage", "Google One 저장공간"), Tiered(&[
        (GoogleAiPlus, ("200GB–2TB of family storage", "가족 공유 저장공간 200GB~2TB")),
        (GoogleAiPro, ("5TB of family storage", "가족 공유 저장공간 5TB")),
        (GoogleUltra5x, ("20TB of family storage", "가족 공유 저장공간 20TB")),
        (GoogleUltra20x, ("30TB of family storage", "가족 공유 저장공간 30TB")),
    ])).family().url("https://one.google.com/storage"),
    perk("google_yt_premium_family", GOOGLE_ULTRA, "media", ("YouTube Premium Family", "YouTube Premium 가족 요금제"),
        Fixed(("YouTube Premium for the family group", "가족 그룹의 YouTube Premium 이용권")))
        .markets(Markets::YoutubeFamily).claim().family().url("https://one.google.com/benefits").setup((
            "The Family Manager activates the bundle. Family members must have the same billing country.",
            "가족 관리자(Family Manager)가 활성화하며 가족 구성원의 결제 국가가 같아야 합니다.",
        )),
    perk("google_yt_premium_lite", &[GoogleAiPro], "media", ("YouTube Premium Lite", "YouTube Premium Lite"),
        Fixed(("Individual Premium Lite bundle", "개인용 Premium Lite 번들")))
        .markets(Markets::YoutubeLite).claim().url("https://one.google.com/benefits"),
    perk("google_colab_ccu", GOOGLE_PRO_UP, "compute", ("Colab compute units", "Colab 컴퓨팅 단위"), Tiered(&[
        (GoogleAiPro, ("200 CCU/mo", "월 200 CCU")),
        (GoogleUltra5x, ("1,000 CCU/mo", "월 1,000 CCU")),
        (GoogleUltra20x, ("2,000 CCU/mo", "월 2,000 CCU")),
    ])).markets(Markets::Colab).url("https://colab.research.google.com/signup")
        .setup(("Unused compute units carry over for 90 days.", "미사용 컴퓨팅 단위는 90일간 이월됩니다.")),
    perk("google_flow_credits", GOOGLE_PAID, "media", ("Flow credits", "Flow 크레딧"), Tiered(&[
        (GoogleAiPlus, ("200 credits/mo", "월 200 크레딧")),
        (GoogleAiPro, ("1,000 credits/mo", "월 1,000 크레딧")),
        (GoogleUltra5x, ("10,000 credits/mo", "월 10,000 크레딧")),
        (GoogleUltra20x, ("25,000 credits/mo", "월 25,000 크레딧")),
    ])).monthly().url("https://flow.google.com/").kr_setup((
        "Use a personal @gmail.com account and verify your age (18+). If Flow is hidden, change the Google account or service language to English (US). In Korea, all tiers except Ultra 20x have a visible watermark.",
        "개인 @gmail.com 계정과 만 18세 이상 성인 연령 인증이 필수입니다. 메뉴가 보이지 않으면 Google 계정 또는 서비스 언어를 English (US)로 변경하세요. 한국은 Ultra 20x 외 등급에 가시적 워터마크가 적용됩니다.",
    )),
    perk("google_project_genie", GOOGLE_ULTRA, "media", ("Project Genie", "Project Genie"), Tiered(&[
        (GoogleUltra5x, ("Priority access", "우선 이용")),
        (GoogleUltra20x, ("Direct access", "즉시 이용")),
    ])).url("https://labs.google/projectgenie/")
        .setup(("Verify your age (18+). Ultra 20x has direct access.", "만 18세 이상 연령 인증이 필요합니다. Ultra 20x는 바로 이용할 수 있습니다."))
        .kr_setup((
            "Verify your age (18+). If the menu is hidden, switch your account language to English (US). Ultra 20x has direct access.",
            "만 18세 이상 연령 인증 후 메뉴가 보이지 않으면 계정 언어를 English (US)로 변경하세요. Ultra 20x는 바로 이용할 수 있습니다.",
        )),
    perk("google_health_premium", GOOGLE_PRO_UP, "ecosystem", ("Google Health Premium", "Google Health Premium"),
        Fixed(("Premium health features", "프리미엄 건강 기능"))).markets(Markets::Known),
    perk("google_home_premium", GOOGLE_PRO_UP, "ecosystem", ("Google Home Premium", "Google Home Premium"), Tiered(&[
        (GoogleAiPro, ("Standard subscription", "Standard 구독")),
        (GoogleUltra5x, ("Advanced subscription", "Advanced 구독")),
        (GoogleUltra20x, ("Advanced subscription", "Advanced 구독")),
    ])).markets(Markets::Home).url("https://home.google.com"),
    perk("google_store_cashback", GOOGLE_PRO_UP, "ecosystem", ("Google Store 10% cashback", "Google Store 10% 적립"),
        Fixed(("10% back in Google Store credit on eligible purchases", "대상 스토어 구매 시 Google Store 크레딧 10% 적립")))
        .markets(Markets::Store).url("https://store.google.com"),
    perk("google_workspace_perks", GOOGLE_PRO_UP, "productivity", ("Google Workspace", "Google Workspace"), Fixed((
        "24-hour Meet calls, recordings in Drive, Calendar booking pages, Workspace AI and NotebookLM",
        "Meet 24시간 통화와 Drive 녹화 저장, Calendar 예약 페이지, Workspace AI 및 NotebookLM",
    ))),
    perk("google_us_experimental", GOOGLE_PRO_UP, "ecosystem", ("Search and Wallet experiments", "검색·Wallet 실험 기능"), Fixed((
        "AI Search calls to local businesses and Wallet finance insights",
        "AI 검색의 지역 업체 전화 문의 및 Wallet 금융 인사이트",
    ))).markets(Markets::UsOnly),
    perk("openai_api_credits", &[OpenAiPro100, OpenAiPro200, OpenAiPro500, OpenAiBusiness], "api_credits", ("OpenAI API credits", "OpenAI API 크레딧"), ApiCredit)
        .markets(Markets::Known).claim().monthly().url("https://chatgpt.com/settings/billing").setup((
            "Open Settings → Billing at chatgpt.com/settings/billing (or platform.openai.com/settings/organization/billing/overview) and link once using the same owner email after the 7-day wait. Switching Pro tiers (e.g. Pro 200 → Pro 500) can reset the 7-day timer, and availability also depends on OpenAI's enabled country/cohort rollout. Credits deposit automatically at each renewal and expire each cycle.",
            "chatgpt.com/settings/billing(또는 platform.openai.com/settings/organization/billing/overview)에서 7일 대기 후 구독자와 동일한 이메일의 소유자가 조직을 한 번 연결하세요. Pro 200→500 등 요금제 변경 시 7일 대기가 초기화될 수 있으며, 국가·코호트별 순차 적용에 따라 버튼이 아직 미노출일 수 있습니다. 연결 후 갱신 때마다 자동 지급되며 미사용 크레딧은 매 주기 만료됩니다.",
        )),
    perk("openai_ad_free", OPENAI_PAID, "productivity", ("Ad-free ChatGPT", "광고 없는 ChatGPT"),
        Fixed(("Use ChatGPT without ads", "광고 없이 ChatGPT 이용"))),
    perk("openai_dots_agent", OPENAI_PAID, "productivity", ("Dots agent", "Dots 에이전트"),
        Fixed(("Access the Dots agent in ChatGPT", "ChatGPT에서 Dots 에이전트 이용")))
        .kr_setup(("Dots supports the Korean local commerce ecosystem.", "Dots는 한국 지역 상거래 생태계를 지원합니다.")),
    perk("openai_wallet_checkout", OPENAI_PRO, "ecosystem", ("Wallet checkout", "Wallet 결제"),
        Fixed(("Pay using Wallet checkout", "Wallet으로 결제")))
        .markets(Markets::UsOnly).setup(("Requires a US card and a US billing address.", "미국 카드 및 미국 청구지 주소가 필요합니다.")),
    perk("openai_chatgpt_health", &[OpenAiPlus, OpenAiPro100, OpenAiPro200, OpenAiPro500], "ecosystem", ("ChatGPT Health", "ChatGPT 건강"),
        Fixed(("Access ChatGPT Health", "ChatGPT 건강 기능 이용"))).markets(Markets::UsOnly),
    perk("claude_api_credits", &[ClaudeMax, ClaudeUltra, ClaudeTeam], "api_credits", ("Claude API credits", "Claude API 크레딧"), ApiCredit)
        .markets(Markets::Known).claim().monthly().url("https://claude.ai/settings/billing").setup((
            "After the 7-day wait, link the organization in a web browser at claude.ai/settings/billing, including for mobile-billed subscriptions (the API credits section may not appear yet if under 7 days or during staged rollout). Warning: this is a permanent one-way link. Contact Support to change it. Credits appear at platform.claude.com/settings/billing, deposit monthly after linking, and expire each cycle. Interactive Claude Code, Bedrock and Vertex are excluded.",
            "7일 대기 후 모바일 결제 구독도 반드시 웹 브라우저(claude.ai/settings/billing)에서 조직을 연결하세요(7일 미만 또는 순차 롤아웃 중이면 ‘API credits’ 영역이 아직 보이지 않을 수 있음). 주의: 영구적인 단방향 연결이며 변경하려면 고객 지원에 문의해야 합니다. 연결 후 platform.claude.com/settings/billing에서 확인되며 매월 자동 지급·매 주기 만료됩니다. 대화형 Claude Code, Bedrock, Vertex는 제외됩니다.",
        )),
    perk("claude_office_browser_suite", &[ClaudePro, ClaudeTeam, ClaudeMax, ClaudeUltra, ClaudeEnterprise], "productivity",
        ("Claude office and browser tools", "Claude 업무·브라우저 도구"), Fixed((
            "Claude for Excel (M365), Claude in Chrome with the Cowork side panel, Cowork background agents, Fable and Claude Code",
            "Claude for Excel(M365), Chrome용 Claude와 Cowork 사이드 패널, Cowork 백그라운드 에이전트, Fable 및 Claude Code",
        ))),
    perk("claude_health_integrations", &[ClaudePro, ClaudeMax, ClaudeUltra], "ecosystem", ("Claude health integrations", "Claude 건강 연동"), Fixed((
        "Connect Apple Health, Health Connect, HealthEx and Function Health",
        "Apple Health, Health Connect, HealthEx 및 Function Health 연동",
    ))).markets(Markets::UsOnly),
];

#[cfg_attr(not(test), allow(dead_code))]
pub fn catalog_perk_ids() -> &'static [&'static str] {
    const IDS: [&str; CATALOG.len()] = {
        let mut ids = [""; CATALOG.len()];
        let mut i = 0;
        while i < CATALOG.len() {
            ids[i] = CATALOG[i].id;
            i += 1;
        }
        ids
    };
    &IDS
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn is_valid_perk_id(perk_id: &str) -> bool {
    catalog_perk_ids().contains(&perk_id)
}

fn find_definition(perk_id: &str) -> Option<&'static Definition> {
    CATALOG.iter().find(|def| def.id == perk_id)
}

pub fn validate_action_url(raw: &str) -> Result<String, String> {
    let invalid = || "Expected an HTTPS URL on an allowed action host".to_owned();
    let (scheme, rest) = raw.split_once("://").ok_or_else(invalid)?;
    let auth = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if !scheme.eq_ignore_ascii_case("https") || auth.is_empty() || auth.contains(['@', '%', ':'])
        || raw.contains('\\') || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(invalid());
    }
    let url = Url::parse(raw).map_err(|_| invalid())?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some()
        || url.port().is_some() || !url.host_str().is_some_and(|h| ALLOWED_ACTION_HOSTS.contains(&h))
    {
        return Err(invalid());
    }
    Ok(url.to_string())
}

fn trusted(url: &'static str) -> &'static str {
    debug_assert!(validate_action_url(url).is_ok(), "{url}");
    url
}

impl Definition {
    fn action(&self) -> Option<&'static str> { self.url.map(trusted) }

    fn item(&self, tier: PerkTier, country: &str, claimed: bool, ko: bool) -> SubscriptionPerk {
        let (availability, note) = self.markets.availability(country, ko);
        let (summary, estimated_monthly_usd) = self.description.render(tier, ko);
        let setup = if country == "KR" { self.kr_setup.or(self.setup) } else { self.setup };
        let action = self.action();
        SubscriptionPerk {
            id: self.id.into(), category: self.category.into(), title: localized(self.title, ko).into(),
            summary, availability: availability.into(), availability_note: note.map(str::to_owned),
            claim_cadence: if self.requires_claim { "one_time_auto_renew" } else { "automatic" }.into(),
            requires_claim: self.requires_claim, claimed, resets_monthly: self.resets_monthly,
            family_shareable: self.family_shareable, setup_note: setup.map(|s| localized(s, ko).into()),
            action_url: action.map(str::to_owned),
            action_label: action.map(|_| localized(("Open benefit", "혜택 열기"), ko).into()),
            estimated_monthly_usd,
        }
    }
}

fn account_tier(provider: ProviderKind, plan: Option<&str>, b: &BillingInfo, ko: bool) -> (PerkTier, bool, Option<String>) {
    resolve_perk_tier(provider, plan, b.plan_name.as_deref(), b.monthly_cost, b.currency.as_deref(), ko)
}

fn account_country(acc: &AccountRecord, default_country: Option<&str>, tz: Option<&str>) -> (&'static str, &'static str) {
    infer_country(acc.billing.country.as_deref(), acc.billing.currency.as_deref(), default_country, tz)
}

pub fn resolve_account_perks(
    account: &AccountRecord,
    default_country: Option<&str>,
    tz_iana: Option<&str>,
    country_override: Option<&str>,
    ko: bool,
) -> AccountPerksSummary {
    let (tier, tier_ambiguous, tier_hint) = account_tier(account.provider, account.plan.as_deref(), &account.billing, ko);
    let (country, source) = country_override
        .and_then(normalize_country_code)
        .map(|c| (c, "override"))
        .unwrap_or_else(|| account_country(account, default_country, tz_iana));
    let mut s = AccountPerksSummary {
        tier_key: tier.as_str().into(), tier_ambiguous, tier_hint,
        effective_country: country.into(), country_source: source.into(),
        catalog_updated: PERKS_CATALOG_UPDATED.into(), ..Default::default()
    };
    for def in CATALOG.iter().filter(|def| def.tiers.contains(&tier)) {
        let item = def.item(tier, country, account.claimed_perks.iter().any(|id| id == def.id), ko);
        match item.availability.as_str() {
            AVAILABLE => s.available_count += 1,
            CAVEAT => s.caveat_count += 1,
            _ => s.unavailable_count += 1,
        }
        if item.availability != UNAVAILABLE {
            s.unclaimed_action_count += usize::from(item.requires_claim && !item.claimed);
            if item.category == "api_credits" {
                let value = item.estimated_monthly_usd.unwrap_or_default();
                s.monthly_api_credit_usd += value;
                if item.resets_monthly { s.expiring_monthly_credit_usd += value; }
            }
        }
        s.items.push(item);
    }
    s
}

fn eligible_perk(acc: &AccountRecord, perk_id: &str, default_country: Option<&str>, tz: Option<&str>, check_region: bool) -> Result<&'static Definition, PerkError> {
    let def = find_definition(perk_id).ok_or(PerkError::UnknownPerk)?;
    let tier = account_tier(acc.provider, acc.plan.as_deref(), &acc.billing, false).0;
    if !def.tiers.contains(&tier) { return Err(PerkError::NotEligibleForAccount); }
    if check_region && def.markets.availability(account_country(acc, default_country, tz).0, false).0 == UNAVAILABLE {
        return Err(PerkError::UnavailableInRegion);
    }
    Ok(def)
}

#[allow(dead_code)]
pub fn lookup_account_perk_action(acc: &AccountRecord, perk_id: &str, default_country: Option<&str>, tz: Option<&str>) -> Result<(&'static str, &'static str), PerkError> {
    lookup_account_perk_target_action(acc, perk_id, None, default_country, tz)
}

#[rustfmt::skip]
const API_CREDIT_TARGETS: &[(&str, &str, &str)] = &[
    ("openai_api_credits", "keys", "https://platform.openai.com/api-keys"),
    ("openai_api_credits", "balance", "https://platform.openai.com/settings/organization/billing/credit-grants"),
    ("openai_api_credits", "playground", "https://platform.openai.com/playground"),
    ("claude_api_credits", "keys", "https://platform.claude.com/keys/api-keys"),
    ("claude_api_credits", "balance", "https://platform.claude.com/spending/billing"),
    ("claude_api_credits", "playground", "https://platform.claude.com/playground"),
    ("google_api_credits", "keys", "https://aistudio.google.com/api-keys"),
    ("google_api_credits", "balance", "https://console.cloud.google.com/billing"),
    ("google_api_credits", "playground", "https://aistudio.google.com/prompts/new_chat"),
];

pub fn lookup_account_perk_target_action(
    acc: &AccountRecord, perk_id: &str, target: Option<&str>, default_country: Option<&str>, tz: Option<&str>,
) -> Result<(&'static str, &'static str), PerkError> {
    let def = eligible_perk(acc, perk_id, default_country, tz, true)?;
    let url = match target.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("claim") => def.action(),
        Some(target) => API_CREDIT_TARGETS.iter().find(|(id, t, _)| *id == def.id && *t == target).map(|&(_, _, u)| trusted(u)),
    };
    Ok((def.id, url.ok_or(PerkError::NoActionUrl)?))
}

pub fn toggle_claimed_perk(
    acc: &mut AccountRecord, perk_id: &str, claimed: bool, default_country: Option<&str>, tz: Option<&str>,
) -> Result<(&'static str, bool), PerkError> {
    let id = eligible_perk(acc, perk_id, default_country, tz, claimed)?.id;
    let before = acc.claimed_perks.len();
    let mut kept = false;
    acc.claimed_perks.retain(|entry| {
        let keep = entry != id || (claimed && !kept);
        kept |= entry == id && keep;
        keep
    });
    if claimed && !kept { acc.claimed_perks.push(id.to_owned()); }
    Ok((id, acc.claimed_perks.len() != before))
}

fn renewal_deadline(date: &str) -> Option<DateTime<Utc>> {
    if date.len() != 10 { return None; }
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    day.and_hms_opt(23, 59, 0)?.and_local_timezone(Local).earliest().map(|t| t.to_utc())
        .or_else(|| Some(day.and_hms_opt(12, 0, 0)?.and_utc()))
}

pub fn perk_credit_expiry_events(
    account: &AccountRecord, summary: &AccountPerksSummary, next_renewal_date: Option<&str>, now: DateTime<Utc>, ko: bool,
) -> Vec<TimelineEvent> {
    let Some((date, at)) = next_renewal_date.filter(|_| account.enabled).map(str::trim).and_then(|d| Some((d, renewal_deadline(d)?))) else {
        return Vec::new();
    };
    let remaining = at - now;
    if !(chrono::Duration::zero()..=chrono::Duration::days(35)).contains(&remaining) { return Vec::new(); }
    summary.items.iter().filter(|item| item.resets_monthly && item.availability != UNAVAILABLE).map(|item| {
        let name = localized(find_definition(&item.id).map_or(("Monthly credit", "월간 크레딧"), |d| d.title), ko);
        let (title, detail) = if ko {
            (format!("{name} 월간 잔액 만료"), format!("{date} 현지 시각 23:59에 미사용 크레딧이 만료됩니다."))
        } else {
            (format!("{name} balance expires"), format!("Unused credits expire on {date} at 23:59 local time."))
        };
        TimelineEvent {
            id: format!("tl-perk-{}-{}-{date}", account.id, item.id), kind: "perk_credit_expiry".into(),
            at, days_from_now: remaining.as_seconds_f64() / 86_400.0, provider: Some(account.provider),
            account_id: Some(account.id.clone()), account_label: account.provider.display_name().into(),
            title, detail, urgent: remaining <= chrono::Duration::days(3), nominal_at: None,
            value_usd: item.estimated_monthly_usd, tokens: None, remaining_percent: None,
            policy_tag: Some("perk_monthly_reset".into()), policy_note: None,
        }
    }).collect()
}

/// Anniversary deposit & 12-month rolling grant expiry reminders for Google API credits (`!resets_monthly`).
pub fn google_api_grant_reminder_events(
    account: &AccountRecord, summary: &AccountPerksSummary, next_renewal_date: Option<&str>, now: DateTime<Utc>, ko: bool,
) -> Vec<TimelineEvent> {
    if !account.enabled || account.provider != ProviderKind::Antigravity { return Vec::new(); }
    let Some((date, at)) = next_renewal_date.map(str::trim).and_then(|d| Some((d, renewal_deadline(d)?))) else {
        return Vec::new();
    };
    let remaining = at - now;
    if !(chrono::Duration::zero()..=chrono::Duration::days(35)).contains(&remaining) { return Vec::new(); }
    summary.items.iter().filter(|item| item.id == "google_api_credits" && item.availability != UNAVAILABLE).map(|item| {
        let (title, detail) = match (item.claimed, ko) {
            (true, true) => ("Google API 크레딧 월간 적립 · 12개월 만료 점검".into(), format!("{date} 기념일에 신규 크레딧이 적립되며, 12개월 전 지급분이 만료됩니다. Cloud Billing 잔액을 확인하세요.")),
            (true, false) => ("Google API grant renewal & 12-month expiry check".into(), format!("New monthly grant deposits on {date}; any grant from 12 months ago expires. Check Cloud Billing balance.")),
            (false, true) => ("Google API 크레딧 미신청 — 기념일 적립 전 등록".into(), format!("{date} 청구 기념일 전 Google Developer Program에 참여해야 이번 달 크레딧(12개월 유효)을 놓치지 않습니다.")),
            (false, false) => ("Google API credits unclaimed — enroll before anniversary".into(), format!("Join Google Developer Program before {date} to avoid forfeiting this cycle's 12-month API grant.")),
        };
        TimelineEvent {
            id: format!("tl-perk-grant-{}-google_api_credits-{date}", account.id), kind: "perk_grant_expiry".into(),
            at, days_from_now: remaining.as_seconds_f64() / 86_400.0, provider: Some(account.provider),
            account_id: Some(account.id.clone()), account_label: account.provider.display_name().into(),
            title, detail, urgent: remaining <= chrono::Duration::days(if item.claimed { 3 } else { 7 }),
            nominal_at: None, value_usd: item.estimated_monthly_usd, tokens: None, remaining_percent: None,
            policy_tag: Some("perk_12m_grant".into()),
            policy_note: Some(localized((
                "Each monthly Google API credit grant stacks and expires 12 months after deposit.",
                "Google API 크레딧은 매월 적립되며 각 지급분은 지급일로부터 12개월 뒤 만료됩니다.",
            ), ko).into()),
        }
    }).collect()
}

pub fn format_perks_text(
    accounts: &[PublicAccount], resolved_default_country: &str, country_override: Option<&str>, ko: bool,
) -> String {
    let l = |text| localized(text, ko);
    let preview = country_override.and_then(normalize_country_code);
    let default_country = normalize_country_code(resolved_default_country).unwrap_or("OTHER");
    let mut lines = vec![format!("{} · {} {}", l(("Subscription perks", "구독 혜택")), l(("Region", "지역")), preview.unwrap_or(default_country))];
    if accounts.is_empty() { lines.push(l(("No accounts.", "등록된 계정이 없습니다.")).into()); }
    for (index, account) in accounts.iter().enumerate() {
        let (tier, _, hint) = account_tier(account.provider, account.plan.as_deref(), &account.billing, ko);
        let country = preview.or_else(|| normalize_country_code(&account.perks.effective_country)).unwrap_or_else(|| {
            let b = &account.billing;
            infer_country(b.country.as_deref(), b.currency.as_deref(), Some(default_country), None).0
        });
        lines.push(String::new());
        lines.push(format!("{}. {} · {} · {country}", index + 1, account.provider.display_name(), tier.display_name()));
        lines.extend(hint);
        let mut perks = CATALOG.iter().filter(|def| def.tiers.contains(&tier)).peekable();
        if perks.peek().is_none() {
            lines.push(l(("No catalog perks for this tier.", "이 등급에 등록된 혜택이 없습니다.")).into());
        }
        for def in perks {
            let claimed = account.perks.items.iter().any(|p| p.id == def.id && p.claimed);
            let item = def.item(tier, country, claimed, ko);
            let unclaimed = item.requires_claim && !claimed;
            let status = match item.availability.as_str() {
                UNAVAILABLE => l(("Excluded", "지역 제외")),
                _ if item.category == "api_credits" && !claimed => l(("Unclaimed API credit", "미신청 API 크레딧")),
                CAVEAT => l(("Check availability", "확인 필요")),
                _ if unclaimed => l(("Claim once", "최초 신청 필요")),
                _ => l(("Available", "이용 가능")),
            };
            lines.push(format!("  [{status}] {} — {}", item.title, item.summary));
            lines.extend(item.availability_note.map(|n| format!("    {n}")));
            if item.availability != UNAVAILABLE && (unclaimed || country == "KR" && def.kr_setup.is_some()) {
                lines.extend(item.setup_note.map(|n| format!("    {n}")));
                if unclaimed { lines.extend(item.action_url.map(|u| format!("    {u}"))); }
            }
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ProviderKind::{Antigravity, Claude, Codex};
    use chrono::{Duration, TimeZone};
    use std::collections::BTreeSet;

    fn account(provider: ProviderKind, plan: &str) -> AccountRecord {
        AccountRecord {
            id: "fixture-1".into(),
            provider,
            source: AccountSource::Manual,
            label: "PRIVATE_LABEL_SENTINEL".into(),
            email: Some("private-fixture@example.invalid".into()),
            plan: Some(plan.into()),
            billing: BillingInfo::default(),
            enabled: true,
            native_app_note: None, preferred_browser: None, task_tags: vec![],
            manual_banked_resets: vec![], api_banked_resets: vec![], windows: vec![],
            extra_credits_balance: None, profile_stats: None, last_synced_at: None,
            last_error: None, credentials: None, claimed_perks: vec![],
        }
    }

    fn public_account(a: &AccountRecord) -> PublicAccount {
        PublicAccount {
            id: a.id.clone(), provider: a.provider, provider_name: "PRIVATE_PROVIDER_SENTINEL".into(),
            source: a.source, label: a.label.clone(), email: a.email.clone(),
            external_account_id: None, plan: a.plan.clone(), native_app_note: String::new(),
            preferred_browser: None, task_tags: vec![], billing: a.billing.clone(),
            next_renewal_iso: None, renewal_days_left: None, banked_resets: vec![],
            earliest_banked_expiry_hours: None, windows: vec![], session_5h_mode: None,
            extra_credits_balance: None,
            token_estimate: TokenEstimate {
                tier_label: String::new(), effective_monthly_usd: 0.0, price_inferred: false,
                weekly_capacity_tokens: 0, remaining_weekly_tokens: None, banked_reset_tokens: 0,
                banked_reset_value_usd: 0.0, total_available_tokens: None, remaining_weekly_value_usd: None,
                total_available_value_usd: None, expiring_banked_7d_count: 0, expiring_banked_7d_tokens: 0,
                expiring_banked_7d_value_usd: 0.0, daily_burn_target_usd: None, actual_7d_tokens: None,
                estimation_source: String::new(), burn_pace: None, burn_plan: None,
            },
            perks: resolve_account_perks(a, None, Some("Asia/Seoul"), None, false),
            api_credit_vault: None, last_synced_at: None, last_error: None,
            has_credentials: false, is_active_local: false, is_active_api_credit: false,
            enabled: true, burn_score: 0.0, burn_reasons: vec![],
        }
    }

    #[test]
    fn catalog_urls_are_safe_actions() {
        for def in CATALOG {
            if let Some(url) = def.url {
                validate_action_url(url).expect(url);
            }
        }
        for &(_, _, url) in API_CREDIT_TARGETS {
            validate_action_url(url).expect(url);
        }
    }

    #[test]
    fn country_precedence_and_canonical_codes() {
        assert_eq!(SUPPORTED_COUNTRIES, &["KR", "US", "JP", "UK", "DE", "CA", "AU", "OTHER"]);
        for code in SUPPORTED_COUNTRIES {
            assert_eq!(normalize_country_code(&format!(" {} ", code.to_lowercase())), Some(*code));
        }
        for (input, expected) in [(" gB ", Some("UK")), ("", None), ("XX", None), ("K R", None)] {
            assert_eq!(normalize_country_code(input), expected);
        }
        assert_eq!(infer_country(Some("GB"), Some("krw"), Some("AU"), Some("Asia/Tokyo")), ("UK", "account"));
        for (cur, country) in [
            ("₩", "KR"), (" krw ", "KR"), ("JPY", "JP"), ("¥", "JP"), ("gbp", "UK"),
            ("£", "UK"), ("CAD", "CA"), ("AUD", "AU"), ("EUR", "DE"), ("€", "DE"),
        ] {
            assert_eq!(infer_country(Some("xx"), Some(cur), Some("OTHER"), Some("US/Eastern")), (country, "currency"));
        }
        for cur in [Some("USD"), Some("$"), Some("XYZ"), None] {
            assert_eq!(infer_country(None, cur, Some("other"), Some("US/Eastern")), ("OTHER", "global"));
            assert_eq!(infer_country(None, cur, Some("xx"), Some("Asia/Tokyo")), ("JP", "timezone"));
            assert_eq!(infer_country(None, cur, None, Some("UTC")), ("OTHER", "fallback"));
        }
        assert_eq!(resolve_default_country(Some(" gB "), Some("Australia/Perth")), "UK");
        assert_eq!(resolve_default_country(Some("XX"), Some("Australia/Perth")), "AU");
        assert_eq!(resolve_default_country(None, None), "OTHER");
    }

    #[test]
    fn timezone_rules_distinguish_countries_within_continents() {
        for (zone, country) in [
            ("Asia/Seoul", "KR"), ("Asia/Tokyo", "JP"), ("Europe/London", "UK"), ("Europe/Berlin", "DE"),
            ("Europe/Paris", "DE"), ("Australia/Brisbane", "AU"), ("US/Arizona", "US"), ("Pacific/Honolulu", "US"),
        ] {
            assert_eq!(infer_country_from_tz(Some(zone)), Some(country));
        }
        for (zones, country) in [
            ("Toronto Vancouver Montreal Edmonton Winnipeg Halifax", "CA"),
            ("New_York Chicago Denver Los_Angeles Phoenix Anchorage Detroit Boise Juneau Sitka Yakutat Nome Adak Menominee Indiana/Knox Kentucky/Louisville North_Dakota/Center", "US"),
        ] {
            for z in zones.split_whitespace() {
                assert_eq!(infer_country_from_tz(Some(&format!("America/{z}"))), Some(country));
            }
        }
        for z in ["UTC", "Asia/Singapore", "America/Mexico_City", "America/Indiana", "US/", "Australia/", ""] {
            assert_eq!(infer_country_from_tz(Some(z)), None);
        }
        assert_eq!(infer_country_from_tz(None), None);
    }

    #[test]
    fn explicit_tiers_prices_and_ambiguity() {
        #[rustfmt::skip]
        let explicit = [
            (Antigravity, "30 TB|30tb|Ultra-20×|250", GoogleUltra20x),
            (Antigravity, "20_TB|20tb|Ultra-5×|Max", GoogleUltra5x),
            (Antigravity, "Plus", GoogleAiPlus),
            (Antigravity, "standard_tier|Enterprise", GoogleEnterprise),
            (Antigravity, "legacy-tier|Free", GoogleFree),
            (Antigravity, "AI Pro|Gemini Advanced", GoogleAiPro),
            (Codex, "promax|PRO_MAX|pro- max|500|20×", OpenAiPro500),
            (Codex, "Pro $100|100|$100|prolite|Pro Lite", OpenAiPro100),
            (Codex, "Pro 200|200|$200", OpenAiPro200),
            (Codex, "Team|Business|self_serve_business_prolite", OpenAiBusiness),
            (Codex, "Enterprise|Edu", OpenAiEnterpriseEdu),
            (Codex, "plus|indigo|unknown", OpenAiPlus),
            (Codex, "ChatGPT-Go|ChatGPT (Go)", OpenAiGo),
            (Codex, "Free", OpenAiFree),
            (Claude, "Ultra|Max 20×|200", ClaudeUltra),
            (Claude, "Max_5×|100", ClaudeMax),
            (Claude, "Team", ClaudeTeam),
            (Claude, "Enterprise", ClaudeEnterprise),
            (Claude, "free", ClaudeFree),
            (Claude, "Pro|unrecognized", ClaudePro),
        ];
        for (provider, plans, tier) in explicit {
            for plan in plans.split('|') {
                for (raw, billing) in [(Some(plan), Some("  ")), (Some("Free"), Some(plan))] {
                    assert_eq!(resolve_perk_tier(provider, raw, billing, Some(1_000.0), None, false), (tier, false, None), "{provider:?} {plan}");
                }
            }
        }
        #[rustfmt::skip]
        let thresholds = [
            (Antigravity, "Ultra", 150.0, 200_000.0, GoogleUltra5x, GoogleUltra20x),
            (Antigravity, "unexpected", 150.0, 200_000.0, GoogleUltra5x, GoogleUltra20x),
            (Antigravity, "", 80.0, 100_000.0, GoogleAiPro, GoogleUltra5x),
            (Antigravity, "", 12.0, 15_000.0, GoogleAiPlus, GoogleAiPro),
            (Codex, "Pro", 350.0, 500_000.0, OpenAiPro200, OpenAiPro500),
            (Codex, "Pro", 150.0, 200_000.0, OpenAiPro100, OpenAiPro200),
            (Claude, "Max", 190.0, 250_000.0, ClaudeMax, ClaudeUltra),
            (Claude, "", 190.0, 250_000.0, ClaudeMax, ClaudeUltra),
            (Claude, "", 80.0, 100_000.0, ClaudePro, ClaudeMax),
        ];
        for (provider, plan, usd, won, below, at) in thresholds {
            for (th, cur) in [(usd, "USD"), (won, " krw "), (won, "₩")] {
                for (cost, expected) in [(th - 0.01, below), (th, at)] {
                    assert_eq!(resolve_perk_tier(provider, Some(plan), None, Some(cost), Some(cur), true), (expected, false, None));
                }
            }
        }
        for (p, t) in [(Antigravity, GoogleAiPro), (Codex, OpenAiPlus), (Claude, ClaudePro)] {
            assert_eq!(resolve_perk_tier(p, None, None, None, None, false), (t, false, None));
        }
        assert_eq!(resolve_perk_tier(Antigravity, None, None, Some(0.0), None, false).0, GoogleAiPro);
        // Yen/FX and label precedence
        for (p, plan, cost, cur, expected) in [
            (Antigravity, "", Some(1_500.0), Some("JPY"), GoogleAiPlus),
            (Claude, "", Some(1_500.0), Some("JPY"), ClaudePro),
            (Antigravity, "Ultra", Some(1_500.0), Some("JPY"), GoogleUltra5x),
            (Claude, "Max", Some(1_500.0), Some("JPY"), ClaudeMax),
            (Codex, "Pro", Some(1_500.0), Some("JPY"), OpenAiPro100),
            (Codex, "Pro", Some(75_000.0), Some("JPY"), OpenAiPro500),
            (Antigravity, "Ultra", Some(30_000.0), Some("JPY"), GoogleUltra20x),
            (Codex, "Enterprise (500 seats)", None, None, OpenAiEnterpriseEdu),
            (Codex, "Plus (¥3,500)", None, None, OpenAiPlus),
            (Codex, "Pro 100 (free trial)", None, None, OpenAiFree),
            (Claude, "Team Premium ($100/seat)", None, None, ClaudeTeam),
        ] {
            assert_eq!(resolve_perk_tier(p, Some(plan), None, cost, cur, false), (expected, false, None));
        }
        // Ambiguous hints
        for (p, plan, tier, markers) in [
            (Antigravity, "Ultra", GoogleUltra20x, &["5x", "20TB", "$40", "20x", "30TB", "$100"][..]),
            (Codex, "Pro", OpenAiPro200, &["100", "200", "500"]),
            (Claude, "Max", ClaudeMax, &["5x", "20x"]),
        ] {
            for ko in [true, false] {
                let (resolved, ambiguous, hint) = resolve_perk_tier(p, Some(plan), None, None, None, ko);
                assert_eq!((resolved, ambiguous), (tier, true));
                let hint = hint.unwrap();
                assert!(hint.contains(if ko { "월 구독료" } else { "monthly cost" }));
                assert!(markers.iter().all(|m| hint.contains(m)));
            }
        }
    }

    #[rustfmt::skip]
    const TIERS: &[(ProviderKind, &str, &str, &str)] = &[
        (Antigravity, "Free", "google", ""),
        (Antigravity, "Enterprise", "google", ""),
        (Antigravity, "Plus", "google", "one_storage flow_credits"),
        (Antigravity, "Pro", "google", "api_credits one_storage yt_premium_lite colab_ccu flow_credits health_premium home_premium store_cashback workspace_perks us_experimental"),
        (Antigravity, "Ultra 5x", "google", "api_credits one_storage yt_premium_family colab_ccu flow_credits project_genie health_premium home_premium store_cashback workspace_perks us_experimental"),
        (Antigravity, "Ultra 20x", "google", "api_credits one_storage yt_premium_family colab_ccu flow_credits project_genie health_premium home_premium store_cashback workspace_perks us_experimental"),
        (Codex, "Free", "openai", ""), (Codex, "Go", "openai", ""),
        (Codex, "Plus", "openai", "ad_free dots_agent chatgpt_health"),
        (Codex, "Business", "openai", "api_credits ad_free dots_agent"),
        (Codex, "Edu", "openai", "ad_free dots_agent"),
        (Codex, "Pro 100", "openai", "api_credits ad_free dots_agent wallet_checkout chatgpt_health"),
        (Codex, "Pro 200", "openai", "api_credits ad_free dots_agent wallet_checkout chatgpt_health"),
        (Codex, "Pro 500", "openai", "api_credits ad_free dots_agent wallet_checkout chatgpt_health"),
        (Claude, "Free", "claude", ""),
        (Claude, "Pro", "claude", "office_browser_suite health_integrations"),
        (Claude, "Team", "claude", "api_credits office_browser_suite"),
        (Claude, "Enterprise", "claude", "office_browser_suite"),
        (Claude, "Max 5x", "claude", "api_credits office_browser_suite health_integrations"),
        (Claude, "Ultra", "claude", "api_credits office_browser_suite health_integrations"),
    ];

    fn expected_availability(id: &str, country: &str) -> &'static str {
        match (id, country) {
            ("google_colab_ccu", "KR" | "OTHER") => CAVEAT,
            ("google_yt_premium_family" | "google_yt_premium_lite", "KR") => UNAVAILABLE,
            ("google_yt_premium_family" | "google_yt_premium_lite" | "google_health_premium" | "openai_api_credits" | "claude_api_credits", "OTHER") => CAVEAT,
            ("google_home_premium", "KR" | "OTHER") | ("google_store_cashback", "KR" | "JP" | "OTHER") => UNAVAILABLE,
            ("google_us_experimental" | "openai_wallet_checkout" | "openai_chatgpt_health" | "claude_health_integrations", c) if c != "US" => UNAVAILABLE,
            _ => AVAILABLE,
        }
    }

    #[test]
    fn exact_catalog_and_api_credits_by_tier_country_and_language() {
        let mut all = BTreeSet::new();
        for &(provider, plan, prefix, suffixes) in TIERS {
            let expected: Vec<_> = suffixes.split_whitespace().map(|s| format!("{prefix}_{s}")).collect();
            all.extend(expected.iter().cloned());
            let acc = account(provider, plan);
            for &country in SUPPORTED_COUNTRIES {
                for ko in [false, true] {
                    let s = resolve_account_perks(&acc, Some(country), None, None, ko);
                    assert_eq!(s.items.iter().map(|p| &p.id).collect::<Vec<_>>(), expected.iter().collect::<Vec<_>>(), "{plan}");
                    assert_eq!((s.catalog_updated.as_str(), s.country_source.as_str(), s.effective_country.as_str()), ("2026-12", "global", country));
                    let mut counts = [0; 4];
                    for p in &s.items {
                        let id = p.id.as_str();
                        let status = expected_availability(id, country);
                        let claim = id.ends_with("_api_credits") || id.starts_with("google_yt_");
                        assert_eq!((p.availability.as_str(), p.availability_note.is_some(), p.requires_claim), (status, status != AVAILABLE, claim), "{id} {country}");
                        assert_eq!(p.claim_cadence, if claim { "one_time_auto_renew" } else { "automatic" });
                        assert_eq!(p.resets_monthly, matches!(id, "openai_api_credits" | "claude_api_credits" | "google_flow_credits"));
                        assert_eq!(p.family_shareable, matches!(id, "google_one_storage" | "google_yt_premium_family"));
                        assert!(!p.claimed && !p.title.is_empty() && !p.summary.is_empty() && p.action_label.is_some() == p.action_url.is_some());
                        if let Some(url) = &p.action_url { validate_action_url(url).unwrap(); }
                        counts[match status { AVAILABLE => 0, CAVEAT => 1, _ => 2 }] += 1;
                        counts[3] += usize::from(claim && status != UNAVAILABLE);
                    }
                    assert_eq!([s.available_count, s.caveat_count, s.unavailable_count, s.unclaimed_action_count], counts);
                }
            }
        }
        assert_eq!((all.len(), catalog_perk_ids().len()), (20, 20));
        assert_eq!(all, catalog_perk_ids().iter().map(|s| s.to_string()).collect());
        for (provider, plan, est, exp) in [
            (Antigravity, "Pro", Some(10.0), 0.0), (Antigravity, "Ultra 5x", Some(40.0), 0.0), (Antigravity, "Ultra 20x", Some(100.0), 0.0),
            (Codex, "Pro 100", Some(100.0), 100.0), (Codex, "Pro 200", Some(200.0), 200.0), (Codex, "Pro 500", Some(500.0), 500.0),
            (Codex, "Business", None, 0.0), (Claude, "Max 5x", Some(100.0), 100.0), (Claude, "Ultra", Some(200.0), 200.0), (Claude, "Team", None, 0.0),
        ] {
            let s = resolve_account_perks(&account(provider, plan), None, None, None, false);
            let p = s.items.iter().find(|p| p.category == "api_credits").unwrap();
            assert_eq!((p.estimated_monthly_usd, s.monthly_api_credit_usd, s.expiring_monthly_credit_usd), (est, est.unwrap_or(0.0), exp));
            assert!(p.summary.contains(&format!("${}/mo", est.unwrap_or(500.0))));
            assert_eq!(p.availability, if provider == Antigravity { AVAILABLE } else { CAVEAT });
        }
    }

    #[test]
    fn action_validation_and_eligibility_and_targets() {
        for url in [
            "https://one.google.com/storage", "https://me.developers.google.com/benefits",
            "HTTPS://CLAUDE.AI/settings/billing", "https://chatgpt.com/settings/billing", "https://flow.google.com/",
        ] {
            assert!(validate_action_url(url).is_ok());
        }
        for url in [
            "", "one.google.com", "//claude.ai", "http://claude.ai", "file:///claude.ai", "https:claude.ai",
            "https:///claude.ai", "https://evil.invalid", "https://one.google.com.evil.invalid", "https://x.claude.ai",
            "https://claude.ai:443", "https://claude.ai:444", "https://claude.ai@else.invalid", "https://else.invalid@claude.ai",
            "https://@claude.ai", "https://claude.ai./", "https://claude.ai\\@else.invalid", "https://claude.ai\n", "https://%63laude.ai",
        ] {
            assert!(validate_action_url(url).is_err(), "{url:?}");
        }
        let mut acc = account(Antigravity, "Ultra 5x");
        acc.billing.country = Some("KR".into());
        let yt = "google_yt_premium_family";
        for (id, expected) in [
            ("made_up", PerkError::UnknownPerk), ("openai_wallet_checkout", PerkError::NotEligibleForAccount),
            ("google_yt_premium_lite", PerkError::NotEligibleForAccount), (yt, PerkError::UnavailableInRegion),
        ] {
            assert_eq!(lookup_account_perk_action(&acc, id, Some("US"), None), Err(expected));
            assert_eq!(toggle_claimed_perk(&mut acc, id, true, Some("US"), None), Err(expected));
            assert!(acc.claimed_perks.is_empty());
        }
        assert_eq!(lookup_account_perk_action(&acc, "google_health_premium", None, None), Err(PerkError::NoActionUrl));
        acc.billing.country = Some("US".into());
        assert_eq!(lookup_account_perk_action(&acc, yt, None, None), Ok((yt, "https://one.google.com/benefits")));
        assert_eq!(toggle_claimed_perk(&mut acc, yt, true, None, None), Ok((yt, true)));
        assert_eq!(toggle_claimed_perk(&mut acc, yt, true, None, None), Ok((yt, false)));
        acc.claimed_perks.extend([yt.into(), "google_api_credits".into()]);
        assert_eq!(toggle_claimed_perk(&mut acc, yt, true, None, None), Ok((yt, true)));
        assert_eq!(acc.claimed_perks, [yt, "google_api_credits"]);
        assert_eq!(resolve_account_perks(&acc, None, None, None, false).unclaimed_action_count, 0);
        acc.billing.country = Some("KR".into());
        assert_eq!(toggle_claimed_perk(&mut acc, yt, false, None, None), Ok((yt, true)));
        assert_eq!(toggle_claimed_perk(&mut acc, yt, false, None, None), Ok((yt, false)));
        assert_eq!(acc.claimed_perks, ["google_api_credits"]);
        let uk = resolve_account_perks(&acc, None, None, Some("gb"), false);
        assert_eq!((uk.effective_country.as_str(), uk.unclaimed_action_count), ("UK", 1));
        assert_eq!(resolve_account_perks(&acc, None, None, Some("xx"), false).effective_country, "KR");
        for (provider, plan, perk_id, expected) in [
            (Codex, "Pro 500", "openai_api_credits", [
                ("claim", "https://chatgpt.com/settings/billing"), ("keys", "https://platform.openai.com/api-keys"),
                ("balance", "https://platform.openai.com/settings/organization/billing/credit-grants"), ("playground", "https://platform.openai.com/playground"),
            ]),
            (Claude, "Ultra", "claude_api_credits", [
                ("claim", "https://claude.ai/settings/billing"), ("keys", "https://platform.claude.com/keys/api-keys"),
                ("balance", "https://platform.claude.com/spending/billing"), ("playground", "https://platform.claude.com/playground"),
            ]),
            (Antigravity, "Ultra 20x", "google_api_credits", [
                ("claim", "https://me.developers.google.com/benefits"), ("keys", "https://aistudio.google.com/api-keys"),
                ("balance", "https://console.cloud.google.com/billing"), ("playground", "https://aistudio.google.com/prompts/new_chat"),
            ]),
        ] {
            let a = account(provider, plan);
            for (target, url) in expected {
                assert_eq!(lookup_account_perk_target_action(&a, perk_id, Some(target), Some("KR"), None).unwrap(), (perk_id, url));
            }
            assert_eq!(lookup_account_perk_target_action(&a, perk_id, None, Some("KR"), None).unwrap().1, expected[0].1);
            assert_eq!(lookup_account_perk_target_action(&a, perk_id, Some("evil"), Some("KR"), None), Err(PerkError::NoActionUrl));
        }
        assert_eq!(lookup_account_perk_target_action(&account(Antigravity, "Ultra 20x"), "google_one_storage", Some("keys"), Some("KR"), None), Err(PerkError::NoActionUrl));
    }

    #[test]
    fn timeline_bounds_flow_and_pooled_credits() {
        let date = "2026-11-01";
        let deadline = Local.with_ymd_and_hms(2026, 11, 1, 23, 59, 0).earliest().unwrap().to_utc();
        let mut acc = account(Codex, "Pro 200");
        let s = resolve_account_perks(&acc, None, None, None, false);
        for (until, expected) in [
            (-Duration::nanoseconds(1), None), (Duration::zero(), Some(true)), (Duration::days(3), Some(true)),
            (Duration::days(3) + Duration::nanoseconds(1), Some(false)), (Duration::days(35), Some(false)),
            (Duration::days(35) + Duration::nanoseconds(1), None),
        ] {
            let events = perk_credit_expiry_events(&acc, &s, Some(date), deadline - until, true);
            assert_eq!(events.len(), usize::from(expected.is_some()));
            if let Some(urgent) = expected {
                let e = &events[0];
                assert_eq!((e.id.as_str(), e.at, e.kind.as_str(), e.policy_tag.as_deref(), e.value_usd, e.urgent),
                    ("tl-perk-fixture-1-openai_api_credits-2026-11-01", deadline, "perk_credit_expiry", Some("perk_monthly_reset"), Some(200.0), urgent));
                assert_eq!(e.days_from_now, until.as_seconds_f64() / 86_400.0);
                assert!(e.title.contains("크레딧") && e.detail.contains("23:59") && e.account_label != acc.label);
            }
        }
        for invalid in [None, Some(""), Some("2026-11-31"), Some("2026-1-1"), Some("x")] {
            assert!(perk_credit_expiry_events(&acc, &s, invalid, deadline, false).is_empty());
        }
        acc.enabled = false;
        assert!(perk_credit_expiry_events(&acc, &s, Some(date), deadline, false).is_empty());
        let date2 = "2026-12-08";
        let now = Local.with_ymd_and_hms(2026, 12, 8, 12, 0, 0).unwrap().to_utc();
        for (provider, plan, id) in [(Antigravity, "Ultra 20x", "google_flow_credits"), (Claude, "Team", "claude_api_credits")] {
            let mut a = account(provider, plan);
            a.claimed_perks.push(id.to_owned());
            let mut sum = resolve_account_perks(&a, None, None, None, false);
            let ev = perk_credit_expiry_events(&a, &sum, Some(date2), now, false);
            assert_eq!((ev.len(), ev[0].id.as_str(), ev[0].value_usd), (1, format!("tl-perk-fixture-1-{id}-{date2}").as_str(), None));
            sum.items.iter_mut().find(|p| p.id == id).unwrap().availability = UNAVAILABLE.into();
            assert!(perk_credit_expiry_events(&a, &sum, Some(date2), now, false).is_empty());
        }
    }

    #[test]
    fn quantities_categories_setup_and_formatted_text() {
        let item = |p, plan: &str, id: &str, ko| {
            resolve_account_perks(&account(p, plan), Some("KR"), None, None, ko).items.into_iter().find(|x| x.id == id).unwrap()
        };
        for (plan, storage, ccu, flow, home) in [
            ("Plus", "200GB–2TB", None, "200", None),
            ("Pro", "5TB", Some("200 CCU"), "1,000", Some("Standard")),
            ("Ultra 5x", "20TB", Some("1,000 CCU"), "10,000", Some("Advanced")),
            ("Ultra 20x", "30TB", Some("2,000 CCU"), "25,000", Some("Advanced")),
        ] {
            assert!(item(Antigravity, plan, "google_one_storage", false).summary.contains(storage));
            assert!(item(Antigravity, plan, "google_flow_credits", false).summary.starts_with(flow));
            if let Some(c) = ccu { assert!(item(Antigravity, plan, "google_colab_ccu", false).summary.starts_with(c)); }
            if let Some(h) = home { assert!(item(Antigravity, plan, "google_home_premium", false).summary.starts_with(h)); }
        }
        #[rustfmt::skip]
        let meta = [
            ("google_api_credits", "api_credits", Some("https://me.developers.google.com/benefits")),
            ("google_one_storage", "storage", Some("https://one.google.com/storage")),
            ("google_yt_premium_family", "media", Some("https://one.google.com/benefits")),
            ("google_yt_premium_lite", "media", Some("https://one.google.com/benefits")),
            ("google_colab_ccu", "compute", Some("https://colab.research.google.com/signup")),
            ("google_flow_credits", "media", Some("https://flow.google.com/")),
            ("google_project_genie", "media", Some("https://labs.google/projectgenie/")),
            ("google_health_premium", "ecosystem", None),
            ("google_home_premium", "ecosystem", Some("https://home.google.com")),
            ("google_store_cashback", "ecosystem", Some("https://store.google.com")),
            ("google_workspace_perks", "productivity", None), ("google_us_experimental", "ecosystem", None),
            ("openai_api_credits", "api_credits", Some("https://chatgpt.com/settings/billing")),
            ("openai_ad_free", "productivity", None), ("openai_dots_agent", "productivity", None),
            ("openai_wallet_checkout", "ecosystem", None), ("openai_chatgpt_health", "ecosystem", None),
            ("claude_api_credits", "api_credits", Some("https://claude.ai/settings/billing")),
            ("claude_office_browser_suite", "productivity", None), ("claude_health_integrations", "ecosystem", None),
        ];
        for (id, cat, url) in meta {
            let def = find_definition(id).unwrap();
            let p = def.item(def.tiers[0], "US", false, false);
            assert_eq!((p.category.as_str(), p.action_url.as_deref()), (cat, url));
            assert!(is_valid_perk_id(id));
        }
        assert!(!is_valid_perk_id(" GOOGLE_API_CREDITS "));
        for (p, plan, id, ko, terms) in [
            (Antigravity, "Pro", "google_api_credits", false, &["me.developers.google.com/benefits", "Join Program", "Cloud Billing", "$5", "non-refundable", "Always use this billing account", "monthly anniversary", "12 months"][..]),
            (Antigravity, "Pro", "google_flow_credits", true, &["만 18세", "인증", "English (US)", "워터마크", "개인 @gmail.com"]),
            (Antigravity, "Ultra 20x", "google_project_genie", false, &["18+", "English (US)", "direct access"]),
            (Antigravity, "Ultra 5x", "google_yt_premium_family", false, &["Family Manager", "same billing country"]),
            (Codex, "Pro 200", "openai_api_credits", false, &["7-day", "same owner email", "once", "each renewal", "expire each cycle"]),
            (Claude, "Ultra", "claude_api_credits", false, &["7-day", "web browser", "mobile-billed", "permanent one-way", "Support", "monthly", "Claude Code", "Bedrock", "Vertex"]),
        ] {
            let setup = item(p, plan, id, ko).setup_note.unwrap();
            for term in terms { assert!(setup.contains(term), "{id}: {term}"); }
        }
        let mut acc = account(Antigravity, "Pro");
        let public = public_account(&acc);
        let ko = format_perks_text(std::slice::from_ref(&public), "KR", None, true);
        for term in ["지역 KR", "미신청 API 크레딧", "월 $10", "[지역 제외]", "0 CCU", "만 18세", "워터마크"] {
            assert!(ko.contains(term), "{term}");
        }
        let en = format_perks_text(&[public], "KR", Some("GB"), false);
        assert!(en.contains("Region UK") && en.contains("Unclaimed API credit") && en.contains("[Claim once] YouTube Premium Lite"));
        assert!(!en.contains("0 CCU 표시") && !en.contains("whitelist"));
        for out in [&ko, &en] {
            for private in [&acc.label, acc.email.as_ref().unwrap(), &acc.id] { assert!(!out.contains(private)); }
            assert!(!out.contains("PRIVATE_PROVIDER_SENTINEL"));
        }
        acc.claimed_perks.push("google_api_credits".into());
        let claimed = format_perks_text(&[public_account(&acc)], "KR", None, false);
        assert!(!claimed.contains("Unclaimed API credit") && claimed.contains("[Available] Google API credits"));
        assert!(format_perks_text(&[], "US", None, false).contains("No accounts"));
        assert!(format_perks_text(&[public_account(&account(Codex, "Go"))], "US", None, false).contains("No catalog perks"));
    }

    #[test]
    fn blank_plan_fallback_handles_jpy_eur_gbp_and_google_12m_grant_reminders() {
        for (provider, cost, cur, expected) in [
            (Antigravity, 36_000.0, "JPY", GoogleUltra20x),
            (Antigravity, 18_000.0, "¥", GoogleUltra5x),
            (Antigravity, 2_900.0, "JPY", GoogleAiPro),
            (Antigravity, 220.0, "EUR", GoogleUltra20x),
            (Antigravity, 130.0, "GBP", GoogleUltra20x),
            (Codex, 75_000.0, "JPY", OpenAiPro500),
            (Codex, 180.0, "EUR", OpenAiPro200),
            (Codex, 80.0, "GBP", OpenAiPro100),
            (Claude, 180.0, "€", ClaudeUltra),
            (Claude, 160.0, "£", ClaudeUltra),
            (Claude, 15_000.0, "JPY", ClaudeMax),
            // Unknown currency never falsely promotes blank plan.
            (Claude, 999_999.0, "BTC", ClaudePro),
        ] {
            assert_eq!(resolve_perk_tier(provider, None, None, Some(cost), Some(cur), false), (expected, false, None), "{provider:?} {cost} {cur}");
        }

        let date = "2031-04-19";
        let dl = renewal_deadline(date).unwrap();
        let mut acc = account(Antigravity, "Ultra 20x");
        let summary = resolve_account_perks(&acc, Some("US"), None, None, false);
        // Unclaimed urgent within 7d
        let evs = google_api_grant_reminder_events(&acc, &summary, Some(date), dl - Duration::days(5), false);
        assert_eq!(evs.len(), 1);
        assert_eq!((evs[0].kind.as_str(), evs[0].policy_tag.as_deref(), evs[0].value_usd, evs[0].urgent), ("perk_grant_expiry", Some("perk_12m_grant"), Some(100.0), true));
        assert!(evs[0].title.contains("unclaimed"));
        // Claimed urgent only within 3d
        acc.claimed_perks.push("google_api_credits".into());
        let summary_claimed = resolve_account_perks(&acc, Some("US"), None, None, true);
        let evs_c = google_api_grant_reminder_events(&acc, &summary_claimed, Some(date), dl - Duration::days(5), true);
        assert_eq!((evs_c.len(), evs_c[0].urgent), (1, false));
        assert!(evs_c[0].title.contains("12개월"));
        // AI Plus has no google_api_credits; disabled or >35d returns empty.
        let plus = account(Antigravity, "AI Plus");
        assert!(google_api_grant_reminder_events(&plus, &resolve_account_perks(&plus, Some("US"), None, None, false), Some(date), dl - Duration::days(2), false).is_empty());
        assert!(google_api_grant_reminder_events(&acc, &summary_claimed, Some(date), dl - Duration::days(36), false).is_empty());
    }
}
