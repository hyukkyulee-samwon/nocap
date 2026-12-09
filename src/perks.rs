//! December 2026 subscription entitlements. Billing country determines eligibility.
//! Renewal dates follow the local billing calendar independently of that country.
use crate::models::*;
use chrono::{DateTime, Local, NaiveDate, Utc};
use url::Url;

pub const PERKS_CATALOG_UPDATED: &str = "2026-12";

pub const SUPPORTED_COUNTRIES: &[&str] = &["KR", "US", "JP", "UK", "DE", "CA", "AU", "OTHER"];

pub const ALLOWED_ACTION_HOSTS: &[&str] = &[
    "aistudio.google.com",
    "console.cloud.google.com",
    "me.developers.google.com",
    "one.google.com",
    "colab.research.google.com",
    "flow.google.com",
    "labs.google",
    "home.google.com",
    "store.google.com",
    "platform.openai.com",
    "chatgpt.com",
    "claude.ai",
    "platform.claude.com",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PerkTier {
    GoogleFree,
    GoogleAiPlus,
    GoogleAiPro,
    GoogleUltra5x,
    GoogleUltra20x,
    GoogleEnterprise,
    OpenAiFree,
    OpenAiGo,
    OpenAiPlus,
    OpenAiBusiness,
    OpenAiPro100,
    OpenAiPro200,
    OpenAiPro500,
    OpenAiEnterpriseEdu,
    ClaudeFree,
    ClaudePro,
    ClaudeTeam,
    ClaudeMax,
    ClaudeUltra,
    ClaudeEnterprise,
}

impl PerkTier {
    fn display_name(self) -> &'static str {
        use PerkTier::*;
        match self {
            GoogleFree | OpenAiFree | ClaudeFree => "Free",
            GoogleAiPlus => "Google AI Plus",
            GoogleAiPro => "Google AI Pro",
            GoogleUltra5x => "Ultra 5x",
            GoogleUltra20x => "Ultra 20x",
            GoogleEnterprise | ClaudeEnterprise => "Enterprise",
            OpenAiGo => "Go",
            OpenAiPlus => "Plus",
            OpenAiBusiness => "Business",
            OpenAiPro100 => "Pro 100",
            OpenAiPro200 => "Pro 200",
            OpenAiPro500 => "Pro 500",
            OpenAiEnterpriseEdu => "Enterprise / Edu",
            ClaudePro => "Pro",
            ClaudeTeam => "Team",
            ClaudeMax => "Max 5x",
            ClaudeUltra => "Ultra",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::GoogleFree => "google_free",
            Self::GoogleAiPlus => "google_ai_plus",
            Self::GoogleAiPro => "google_ai_pro",
            Self::GoogleUltra5x => "google_ultra_5x",
            Self::GoogleUltra20x => "google_ultra_20x",
            Self::GoogleEnterprise => "google_enterprise",
            Self::OpenAiFree => "openai_free",
            Self::OpenAiGo => "openai_go",
            Self::OpenAiPlus => "openai_plus",
            Self::OpenAiBusiness => "openai_business",
            Self::OpenAiPro100 => "openai_pro_100",
            Self::OpenAiPro200 => "openai_pro_200",
            Self::OpenAiPro500 => "openai_pro_500",
            Self::OpenAiEnterpriseEdu => "openai_enterprise_edu",
            Self::ClaudeFree => "claude_free",
            Self::ClaudePro => "claude_pro",
            Self::ClaudeTeam => "claude_team",
            Self::ClaudeMax => "claude_max",
            Self::ClaudeUltra => "claude_ultra",
            Self::ClaudeEnterprise => "claude_enterprise",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PerkError {
    UnknownPerk,
    NotEligibleForAccount,
    UnavailableInRegion,
    NoActionUrl,
}

pub fn normalize_country_code(raw: &str) -> Option<&'static str> {
    let code = raw.trim();
    if code.eq_ignore_ascii_case("GB") {
        return Some("UK");
    }
    SUPPORTED_COUNTRIES
        .iter()
        .copied()
        .find(|c| code.eq_ignore_ascii_case(c))
}

pub fn detect_host_iana_tz() -> Option<String> {
    let target = std::fs::read_link("/etc/localtime").ok()?;
    // Both Linux and macOS put the IANA identifier after a zoneinfo directory.
    let mut parts = target.iter().skip_while(|part| *part != "zoneinfo");
    parts.next()?;
    let suffix: std::path::PathBuf = parts.collect();
    let zone = suffix.to_str()?;
    let zone = zone
        .strip_prefix("posix/")
        .or_else(|| zone.strip_prefix("right/"))
        .unwrap_or(zone);
    (!zone.is_empty()).then(|| zone.to_owned())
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
        ("America", "Toronto" | "Vancouver" | "Montreal" | "Edmonton" | "Winnipeg" | "Halifax") => {
            Some("CA")
        }
        ("Australia", _) => Some("AU"),
        ("Europe", _) => Some("DE"),
        ("US", _) | ("Pacific", "Honolulu") => Some("US"),
        (
            "America",
            "New_York" | "Chicago" | "Denver" | "Los_Angeles" | "Phoenix" | "Anchorage" | "Detroit"
            | "Boise" | "Juneau" | "Sitka" | "Yakutat" | "Nome" | "Adak" | "Menominee",
        ) => Some("US"),
        ("America", zone)
            if ["Indiana/", "Kentucky/", "North_Dakota/"]
                .iter()
                .any(|prefix| zone.starts_with(prefix)) =>
        {
            Some("US")
        }
        _ => None,
    }
}

pub fn infer_country(
    billing_country: Option<&str>,
    currency: Option<&str>,
    default_country: Option<&str>,
    tz_iana: Option<&str>,
) -> (&'static str, &'static str) {
    if let Some(country) = billing_country.and_then(normalize_country_code) {
        return (country, "account");
    }
    let currency_country = match currency
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "KRW" | "₩" => Some("KR"),
        "JPY" | "¥" => Some("JP"),
        "GBP" | "£" => Some("UK"),
        "CAD" => Some("CA"),
        "AUD" => Some("AU"),
        "EUR" | "€" => Some("DE"),
        _ => None,
    };
    if let Some(country) = currency_country {
        (country, "currency")
    } else if let Some(country) = default_country.and_then(normalize_country_code) {
        (country, "global")
    } else if let Some(country) = infer_country_from_tz(tz_iana) {
        (country, "timezone")
    } else {
        ("OTHER", "fallback")
    }
}

pub fn resolve_default_country(
    default_country: Option<&str>,
    tz_iana: Option<&str>,
) -> &'static str {
    infer_country(None, None, default_country, tz_iana).0
}

type LocalizedText = (&'static str, &'static str);

fn localized((en, korean): LocalizedText, ko: bool) -> &'static str {
    if ko { korean } else { en }
}

pub fn resolve_perk_tier(
    provider: ProviderKind,
    raw_plan: Option<&str>,
    billing_plan: Option<&str>,
    monthly_cost: Option<f64>,
    currency: Option<&str>,
    ko: bool,
) -> (PerkTier, bool, Option<String>) {
    let plan = billing_plan
        .filter(|s| !s.trim().is_empty())
        .or(raw_plan)
        .unwrap_or_default()
        .trim()
        .to_lowercase()
        .replace('×', "x")
        .replace(['_', '-'], " ");
    let plan = plan.split_whitespace().collect::<Vec<_>>().join(" ");
    let currency = currency.unwrap_or("USD").trim();
    let krw = currency == "₩" || currency.eq_ignore_ascii_case("krw");
    let usd_equiv = monthly_cost.and_then(|cost| {
        if !cost.is_finite() || cost < 0.0 {
            return None;
        }
        if krw {
            return Some(cost / 1450.0);
        }
        match currency.to_ascii_uppercase().as_str() {
            "" | "USD" | "$" => Some(cost),
            "JPY" | "¥" => Some(cost / 150.0),
            "GBP" | "£" => Some(cost * 1.27),
            "EUR" | "€" => Some(cost * 1.08),
            "CAD" => Some(cost / 1.38),
            "AUD" => Some(cost / 1.54),
            _ => None,
        }
    });
    let at_least = |won, dollars| {
        if krw {
            monthly_cost.is_some_and(|cost| cost >= won)
        } else {
            usd_equiv.is_some_and(|cost| cost >= dollars)
        }
    };
    let has_comparable_cost = if krw {
        monthly_cost.is_some_and(|cost| cost.is_finite() && cost > 0.0)
    } else {
        usd_equiv.is_some_and(|cost| cost > 0.0)
    };
    let fallback_price = |won, dollars| {
        (krw || currency.is_empty() || currency == "$" || currency.eq_ignore_ascii_case("USD"))
            && at_least(won, dollars)
    };
    let is_trial = plan.contains("trial");
    let ambiguous = |tier, hint| (tier, true, Some(localized(hint, ko).to_owned()));
    let tier = match provider {
        ProviderKind::Antigravity => match plan.as_str() {
            _ if is_trial || plan.contains("free") || plan.contains("legacy tier") => GoogleFree,
            _ if plan.contains("enterprise") || plan.contains("standard tier") => GoogleEnterprise,
            _ if plan.contains("30tb")
                || plan.contains("30 tb")
                || (plan.contains("ultra") && plan.contains("20x"))
                || plan.contains("250") =>
            {
                GoogleUltra20x
            }
            _ if plan.contains("20tb")
                || plan.contains("20 tb")
                || (plan.contains("ultra") && plan.contains("5x")) =>
            {
                GoogleUltra5x
            }
            _ if plan.contains("ultra") => {
                if !has_comparable_cost {
                    return ambiguous(
                        GoogleUltra20x,
                        (
                            "Set the monthly cost or choose Ultra 5x (20TB, $40 API credit) or Ultra 20x (30TB, $100 API credit).",
                            "월 구독료를 입력하거나 Ultra 5x(20TB, API 크레딧 $40) 또는 Ultra 20x(30TB, API 크레딧 $100)를 선택하세요.",
                        ),
                    );
                }
                if at_least(200_000.0, 150.0) {
                    GoogleUltra20x
                } else {
                    GoogleUltra5x
                }
            }
            _ if plan.contains("max") => GoogleUltra5x,
            _ if plan.contains("plus") => GoogleAiPlus,
            _ if plan.contains("pro") || plan.contains("gemini advanced") => GoogleAiPro,
            _ if fallback_price(200_000.0, 150.0) => GoogleUltra20x,
            _ if fallback_price(100_000.0, 80.0) => GoogleUltra5x,
            _ if fallback_price(15_000.0, 12.0) => GoogleAiPro,
            _ if monthly_cost.is_some_and(|c| c > 0.0) => GoogleAiPlus,
            _ => GoogleAiPro,
        },
        ProviderKind::Codex => match plan.as_str() {
            _ if is_trial || plan.contains("free") => OpenAiFree,
            _ if plan.contains("enterprise") || plan.contains("edu") => OpenAiEnterpriseEdu,
            _ if plan.contains("business") || plan.contains("team") => OpenAiBusiness,
            _ if plan.contains("plus") => OpenAiPlus,
            _ if ["promax", "pro max", "500", "20x"]
                .iter()
                .any(|s| plan.contains(s)) =>
            {
                OpenAiPro500
            }
            "100" | "$100" => OpenAiPro100,
            _ if plan.contains("pro") && plan.contains("100") => OpenAiPro100,
            "200" | "$200" => OpenAiPro200,
            _ if plan.contains("pro") && plan.contains("200") => OpenAiPro200,
            _ if plan.contains("pro") => {
                if !has_comparable_cost {
                    return ambiguous(
                        OpenAiPro200,
                        (
                            "Set the monthly cost or specify Pro 100, Pro 200 or Pro 500.",
                            "월 구독료를 입력하거나 Pro 100, Pro 200, Pro 500 중 하나를 선택하세요.",
                        ),
                    );
                }
                if at_least(500_000.0, 350.0) {
                    OpenAiPro500
                } else if at_least(200_000.0, 150.0) {
                    OpenAiPro200
                } else {
                    OpenAiPro100
                }
            }
            _ if plan
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| word == "go") =>
            {
                OpenAiGo
            }
            "" if fallback_price(500_000.0, 350.0) => OpenAiPro500,
            "" if fallback_price(200_000.0, 150.0) => OpenAiPro200,
            "" if fallback_price(100_000.0, 80.0) => OpenAiPro100,
            _ => OpenAiPlus,
        },
        ProviderKind::Claude => match plan.as_str() {
            _ if is_trial || plan.contains("free") => ClaudeFree,
            _ if plan.contains("enterprise") => ClaudeEnterprise,
            _ if plan.contains("team") => ClaudeTeam,
            _ if plan.contains("ultra") || plan.contains("20x") || plan.contains("200") => {
                ClaudeUltra
            }
            _ if plan.contains("5x") || plan.contains("100") => ClaudeMax,
            _ if plan.contains("max") => {
                if !has_comparable_cost {
                    return ambiguous(
                        ClaudeMax,
                        (
                            "Set the monthly cost or specify Max 5x ($100) or Max 20x ($200).",
                            "월 구독료를 입력하거나 Max 5x($100) 또는 Max 20x($200)를 선택하세요.",
                        ),
                    );
                }
                if at_least(250_000.0, 190.0) {
                    ClaudeUltra
                } else {
                    ClaudeMax
                }
            }
            "" if fallback_price(250_000.0, 190.0) => ClaudeUltra,
            "" if fallback_price(100_000.0, 80.0) => ClaudeMax,
            _ => ClaudePro,
        },
    };
    (tier, false, None)
}

use PerkTier::*;

const GOOGLE_PAID: &[PerkTier] = &[GoogleAiPlus, GoogleAiPro, GoogleUltra5x, GoogleUltra20x];
const GOOGLE_PRO_UP: &[PerkTier] = &[GoogleAiPro, GoogleUltra5x, GoogleUltra20x];
const GOOGLE_ULTRA: &[PerkTier] = &[GoogleUltra5x, GoogleUltra20x];
const OPENAI_PRO: &[PerkTier] = &[OpenAiPro100, OpenAiPro200, OpenAiPro500];
const OPENAI_PAID: &[PerkTier] = &[
    OpenAiPlus,
    OpenAiBusiness,
    OpenAiPro100,
    OpenAiPro200,
    OpenAiPro500,
    OpenAiEnterpriseEdu,
];

const AVAILABLE: &str = "available";
const CAVEAT: &str = "caveat";
const UNAVAILABLE: &str = "unavailable_in_region";

#[derive(Clone, Copy)]
enum Markets {
    All,
    Known,
    YoutubeFamily,
    YoutubeLite,
    Colab,
    Home,
    Store,
    UsOnly,
}

impl Markets {
    fn availability(self, country: &str, ko: bool) -> (&'static str, Option<&'static str>) {
        let (status, note) = match (self, country) {
            (Self::YoutubeFamily, "KR") => (
                UNAVAILABLE,
                (
                    "Korea has no YouTube Premium family plan, so the bundle is excluded.",
                    "한국은 YouTube Premium 가족 요금제 미출시로 번들 제외.",
                ),
            ),
            (Self::YoutubeLite, "KR") => (
                UNAVAILABLE,
                (
                    "Korea is outside the YouTube Premium Lite bundle markets.",
                    "한국은 YouTube Premium Lite 번들 지원국 제외.",
                ),
            ),
            (Self::Colab, "KR") => (
                CAVEAT,
                (
                    "After the September 2026 integration, some Korean accounts missing from the backend whitelist show 0 CCU. Check the balance in Colab.",
                    "2026.09 통합 후 한국 계정 백엔드 화이트리스트 누락으로 0 CCU 표시 이슈가 보고되었습니다. Colab 페이지에서 실제 잔액을 확인하세요.",
                ),
            ),
            (Self::Known | Self::YoutubeFamily | Self::YoutubeLite | Self::Colab, "OTHER") => (
                CAVEAT,
                (
                    "Confirm availability for your billing country with the provider.",
                    "결제 국가의 지원 여부를 서비스 제공사에서 확인하세요.",
                ),
            ),
            (Self::Home, "KR" | "OTHER") => (
                UNAVAILABLE,
                (
                    "Home Premium is limited to 20 countries. Korea is outside the supported markets.",
                    "Home Premium은 20개국 한정이며 한국은 미지원입니다.",
                ),
            ),
            (Self::Store, "KR" | "JP" | "OTHER") => (
                UNAVAILABLE,
                (
                    "Store cashback is limited to the US, Canada, UK, Germany and Australia.",
                    "Google Store 적립은 미국·캐나다·영국·독일·호주 5개국 한정입니다.",
                ),
            ),
            (Self::UsOnly, c) if c != "US" => (
                UNAVAILABLE,
                ("Available only in the US.", "미국에서만 제공됩니다."),
            ),
            _ => return (AVAILABLE, None),
        };
        (status, Some(localized(note, ko)))
    }
}

enum Description {
    Fixed(LocalizedText),
    ByTier(fn(PerkTier) -> LocalizedText),
    ApiCredit,
}

impl Description {
    fn render(&self, tier: PerkTier, ko: bool) -> (String, Option<f64>) {
        match self {
            Self::Fixed(copy) => (localized(*copy, ko).into(), None),
            Self::ByTier(copy) => (localized(copy(tier), ko).into(), None),
            Self::ApiCredit => {
                let usd = match tier {
                    GoogleAiPro => 10,
                    GoogleUltra5x => 40,
                    OpenAiPro100 | ClaudeMax | GoogleUltra20x => 100,
                    OpenAiPro200 | ClaudeUltra => 200,
                    OpenAiPro500 => 500,
                    OpenAiBusiness | ClaudeTeam => return (localized((
                        "$20/Standard seat or $100/Premium seat in pooled API credits (up to $500/mo).",
                        "좌석당 월 $20(Standard) / $100(Premium) 공유 API 크레딧(팀 합산 최대 $500/월).",
                    ), ko).into(), None),
                    _ => unreachable!("API credit catalog tier"),
                };
                let text = if ko {
                    format!("월 ${usd} API 크레딧")
                } else {
                    format!("${usd}/mo in API credits")
                };
                (text, Some(f64::from(usd)))
            }
        }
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

const fn included(
    id: &'static str,
    tiers: &'static [PerkTier],
    category: &'static str,
    title: LocalizedText,
    description: Description,
) -> Definition {
    Definition {
        id,
        tiers,
        category,
        title,
        description,
        markets: Markets::All,
        requires_claim: false,
        resets_monthly: false,
        family_shareable: false,
        url: None,
        setup: None,
        kr_setup: None,
    }
}

use Description::{ApiCredit, ByTier, Fixed};

static CATALOG: &[Definition] = &[
    Definition {
        requires_claim: true,
        url: Some("https://me.developers.google.com/benefits"),
        setup: Some((
            "First join Google Developer Program (Join Program) at me.developers.google.com/benefits with your personal @gmail.com subscriber account—credits are not granted retroactively before joining. Then link Cloud Billing (Prepay requires a $5 non-refundable minimum deposit for AI Studio) and check ‘Always use this billing account’ (auto-apply future credits). Credits are deposited on your monthly anniversary and each grant is valid for 12 months.",
            "먼저 구독 중인 개인 @gmail.com 계정으로 me.developers.google.com/benefits에서 Google Developer Program ‘프로그램 참여’를 완료해야 크레딧 카드가 표시됩니다(참여 이전 기간은 소급 미지급). 이후 Cloud Billing을 연결하고 ‘Always use this billing account’(향후 크레딧 자동 적용)를 체크하세요. AI Studio 선불 계정은 환불 불가 최소 $5 선결제가 필요하며, 매월 최초 청구 기념일에 자동 적립되어 각 지급분은 12개월간 누적 사용할 수 있습니다.",
        )),
        ..included(
            "google_api_credits",
            GOOGLE_PRO_UP,
            "api_credits",
            ("Google API credits", "Google API 크레딧"),
            ApiCredit,
        )
    },
    Definition {
        family_shareable: true,
        url: Some("https://one.google.com/storage"),
        ..included(
            "google_one_storage",
            GOOGLE_PAID,
            "storage",
            ("Google One storage", "Google One 저장공간"),
            ByTier(|tier| match tier {
                GoogleAiPlus => (
                    "200GB–2TB of family storage",
                    "가족 공유 저장공간 200GB~2TB",
                ),
                GoogleAiPro => ("5TB of family storage", "가족 공유 저장공간 5TB"),
                GoogleUltra5x => ("20TB of family storage", "가족 공유 저장공간 20TB"),
                GoogleUltra20x => ("30TB of family storage", "가족 공유 저장공간 30TB"),
                _ => unreachable!(),
            }),
        )
    },
    Definition {
        markets: Markets::YoutubeFamily,
        requires_claim: true,
        family_shareable: true,
        url: Some("https://one.google.com/benefits"),
        setup: Some((
            "The Family Manager activates the bundle. Family members must have the same billing country.",
            "가족 관리자(Family Manager)가 활성화하며 가족 구성원의 결제 국가가 같아야 합니다.",
        )),
        ..included(
            "google_yt_premium_family",
            GOOGLE_ULTRA,
            "media",
            ("YouTube Premium Family", "YouTube Premium 가족 요금제"),
            Fixed((
                "YouTube Premium for the family group",
                "가족 그룹의 YouTube Premium 이용권",
            )),
        )
    },
    Definition {
        markets: Markets::YoutubeLite,
        requires_claim: true,
        url: Some("https://one.google.com/benefits"),
        ..included(
            "google_yt_premium_lite",
            &[GoogleAiPro],
            "media",
            ("YouTube Premium Lite", "YouTube Premium Lite"),
            Fixed(("Individual Premium Lite bundle", "개인용 Premium Lite 번들")),
        )
    },
    Definition {
        markets: Markets::Colab,
        url: Some("https://colab.research.google.com/signup"),
        setup: Some((
            "Unused compute units carry over for 90 days.",
            "미사용 컴퓨팅 단위는 90일간 이월됩니다.",
        )),
        ..included(
            "google_colab_ccu",
            GOOGLE_PRO_UP,
            "compute",
            ("Colab compute units", "Colab 컴퓨팅 단위"),
            ByTier(|tier| match tier {
                GoogleAiPro => ("200 CCU/mo", "월 200 CCU"),
                GoogleUltra5x => ("1,000 CCU/mo", "월 1,000 CCU"),
                GoogleUltra20x => ("2,000 CCU/mo", "월 2,000 CCU"),
                _ => unreachable!(),
            }),
        )
    },
    Definition {
        resets_monthly: true,
        url: Some("https://flow.google.com/"),
        kr_setup: Some((
            "Use a personal @gmail.com account and verify your age (18+). If Flow is hidden, change the Google account or service language to English (US). In Korea, all tiers except Ultra 20x have a visible watermark.",
            "개인 @gmail.com 계정과 만 18세 이상 성인 연령 인증이 필수입니다. 메뉴가 보이지 않으면 Google 계정 또는 서비스 언어를 English (US)로 변경하세요. 한국은 Ultra 20x 외 등급에 가시적 워터마크가 적용됩니다.",
        )),
        ..included(
            "google_flow_credits",
            GOOGLE_PAID,
            "media",
            ("Flow credits", "Flow 크레딧"),
            ByTier(|tier| match tier {
                GoogleAiPlus => ("200 credits/mo", "월 200 크레딧"),
                GoogleAiPro => ("1,000 credits/mo", "월 1,000 크레딧"),
                GoogleUltra5x => ("10,000 credits/mo", "월 10,000 크레딧"),
                GoogleUltra20x => ("25,000 credits/mo", "월 25,000 크레딧"),
                _ => unreachable!(),
            }),
        )
    },
    Definition {
        url: Some("https://labs.google/projectgenie/"),
        setup: Some((
            "Verify your age (18+). Ultra 20x has direct access.",
            "만 18세 이상 연령 인증이 필요합니다. Ultra 20x는 바로 이용할 수 있습니다.",
        )),
        kr_setup: Some((
            "Verify your age (18+). If the menu is hidden, switch your account language to English (US). Ultra 20x has direct access.",
            "만 18세 이상 연령 인증 후 메뉴가 보이지 않으면 계정 언어를 English (US)로 변경하세요. Ultra 20x는 바로 이용할 수 있습니다.",
        )),
        ..included(
            "google_project_genie",
            GOOGLE_ULTRA,
            "media",
            ("Project Genie", "Project Genie"),
            ByTier(|tier| match tier {
                GoogleUltra5x => ("Priority access", "우선 이용"),
                GoogleUltra20x => ("Direct access", "즉시 이용"),
                _ => unreachable!(),
            }),
        )
    },
    Definition {
        markets: Markets::Known,
        ..included(
            "google_health_premium",
            GOOGLE_PRO_UP,
            "ecosystem",
            ("Google Health Premium", "Google Health Premium"),
            Fixed(("Premium health features", "프리미엄 건강 기능")),
        )
    },
    Definition {
        markets: Markets::Home,
        url: Some("https://home.google.com"),
        ..included(
            "google_home_premium",
            GOOGLE_PRO_UP,
            "ecosystem",
            ("Google Home Premium", "Google Home Premium"),
            ByTier(|tier| {
                if tier == GoogleAiPro {
                    ("Standard subscription", "Standard 구독")
                } else {
                    ("Advanced subscription", "Advanced 구독")
                }
            }),
        )
    },
    Definition {
        markets: Markets::Store,
        url: Some("https://store.google.com"),
        ..included(
            "google_store_cashback",
            GOOGLE_PRO_UP,
            "ecosystem",
            ("Google Store 10% cashback", "Google Store 10% 적립"),
            Fixed((
                "10% back in Google Store credit on eligible purchases",
                "대상 스토어 구매 시 Google Store 크레딧 10% 적립",
            )),
        )
    },
    included(
        "google_workspace_perks",
        GOOGLE_PRO_UP,
        "productivity",
        ("Google Workspace", "Google Workspace"),
        Fixed((
            "24-hour Meet calls, recordings in Drive, Calendar booking pages, Workspace AI and NotebookLM",
            "Meet 24시간 통화와 Drive 녹화 저장, Calendar 예약 페이지, Workspace AI 및 NotebookLM",
        )),
    ),
    Definition {
        markets: Markets::UsOnly,
        ..included(
            "google_us_experimental",
            GOOGLE_PRO_UP,
            "ecosystem",
            ("Search and Wallet experiments", "검색·Wallet 실험 기능"),
            Fixed((
                "AI Search calls to local businesses and Wallet finance insights",
                "AI 검색의 지역 업체 전화 문의 및 Wallet 금융 인사이트",
            )),
        )
    },
    Definition {
        markets: Markets::Known,
        requires_claim: true,
        resets_monthly: true,
        url: Some("https://chatgpt.com/settings/billing"),
        setup: Some((
            "Open Settings → Billing at chatgpt.com/settings/billing (or platform.openai.com/settings/organization/billing/overview) and link once using the same owner email after the 7-day wait. Switching Pro tiers (e.g. Pro 200 → Pro 500) can reset the 7-day timer, and availability also depends on OpenAI's enabled country/cohort rollout. Credits deposit automatically at each renewal and expire each cycle.",
            "chatgpt.com/settings/billing(또는 platform.openai.com/settings/organization/billing/overview)에서 7일 대기 후 구독자와 동일한 이메일의 소유자가 조직을 한 번 연결하세요. Pro 200→500 등 요금제 변경 시 7일 대기가 초기화될 수 있으며, 국가·코호트별 순차 적용에 따라 버튼이 아직 미노출일 수 있습니다. 연결 후 갱신 때마다 자동 지급되며 미사용 크레딧은 매 주기 만료됩니다.",
        )),
        ..included(
            "openai_api_credits",
            &[OpenAiPro100, OpenAiPro200, OpenAiPro500, OpenAiBusiness],
            "api_credits",
            ("OpenAI API credits", "OpenAI API 크레딧"),
            ApiCredit,
        )
    },
    included(
        "openai_ad_free",
        OPENAI_PAID,
        "productivity",
        ("Ad-free ChatGPT", "광고 없는 ChatGPT"),
        Fixed(("Use ChatGPT without ads", "광고 없이 ChatGPT 이용")),
    ),
    Definition {
        kr_setup: Some((
            "Dots supports the Korean local commerce ecosystem.",
            "Dots는 한국 지역 상거래 생태계를 지원합니다.",
        )),
        ..included(
            "openai_dots_agent",
            OPENAI_PAID,
            "productivity",
            ("Dots agent", "Dots 에이전트"),
            Fixed((
                "Access the Dots agent in ChatGPT",
                "ChatGPT에서 Dots 에이전트 이용",
            )),
        )
    },
    Definition {
        markets: Markets::UsOnly,
        setup: Some((
            "Requires a US card and a US billing address.",
            "미국 카드 및 미국 청구지 주소가 필요합니다.",
        )),
        ..included(
            "openai_wallet_checkout",
            OPENAI_PRO,
            "ecosystem",
            ("Wallet checkout", "Wallet 결제"),
            Fixed(("Pay using Wallet checkout", "Wallet으로 결제")),
        )
    },
    Definition {
        markets: Markets::UsOnly,
        ..included(
            "openai_chatgpt_health",
            &[OpenAiPlus, OpenAiPro100, OpenAiPro200, OpenAiPro500],
            "ecosystem",
            ("ChatGPT Health", "ChatGPT 건강"),
            Fixed(("Access ChatGPT Health", "ChatGPT 건강 기능 이용")),
        )
    },
    Definition {
        markets: Markets::Known,
        requires_claim: true,
        resets_monthly: true,
        url: Some("https://claude.ai/settings/billing"),
        setup: Some((
            "After the 7-day wait, link the organization in a web browser at claude.ai/settings/billing, including for mobile-billed subscriptions (the API credits section may not appear yet if under 7 days or during staged rollout). Warning: this is a permanent one-way link. Contact Support to change it. Credits appear at platform.claude.com/settings/billing, deposit monthly after linking, and expire each cycle. Interactive Claude Code, Bedrock and Vertex are excluded.",
            "7일 대기 후 모바일 결제 구독도 반드시 웹 브라우저(claude.ai/settings/billing)에서 조직을 연결하세요(7일 미만 또는 순차 롤아웃 중이면 ‘API credits’ 영역이 아직 보이지 않을 수 있음). 주의: 영구적인 단방향 연결이며 변경하려면 고객 지원에 문의해야 합니다. 연결 후 platform.claude.com/settings/billing에서 확인되며 매월 자동 지급·매 주기 만료됩니다. 대화형 Claude Code, Bedrock, Vertex는 제외됩니다.",
        )),
        ..included(
            "claude_api_credits",
            &[ClaudeMax, ClaudeUltra, ClaudeTeam],
            "api_credits",
            ("Claude API credits", "Claude API 크레딧"),
            ApiCredit,
        )
    },
    included(
        "claude_office_browser_suite",
        &[
            ClaudePro,
            ClaudeTeam,
            ClaudeMax,
            ClaudeUltra,
            ClaudeEnterprise,
        ],
        "productivity",
        (
            "Claude office and browser tools",
            "Claude 업무·브라우저 도구",
        ),
        Fixed((
            "Claude for Excel (M365), Claude in Chrome with the Cowork side panel, Cowork background agents, Fable and Claude Code",
            "Claude for Excel(M365), Chrome용 Claude와 Cowork 사이드 패널, Cowork 백그라운드 에이전트, Fable 및 Claude Code",
        )),
    ),
    Definition {
        markets: Markets::UsOnly,
        ..included(
            "claude_health_integrations",
            &[ClaudePro, ClaudeMax, ClaudeUltra],
            "ecosystem",
            ("Claude health integrations", "Claude 건강 연동"),
            Fixed((
                "Connect Apple Health, Health Connect, HealthEx and Function Health",
                "Apple Health, Health Connect, HealthEx 및 Function Health 연동",
            )),
        )
    },
];

#[cfg_attr(not(test), allow(dead_code))]
pub fn catalog_perk_ids() -> &'static [&'static str] {
    const IDS: [&str; CATALOG.len()] = {
        let mut ids = [""; CATALOG.len()];
        let mut index = 0;
        while index < CATALOG.len() {
            ids[index] = CATALOG[index].id;
            index += 1;
        }
        ids
    };
    &IDS
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn is_valid_perk_id(perk_id: &str) -> bool {
    catalog_perk_ids().contains(&perk_id)
}

pub fn validate_action_url(raw: &str) -> Result<String, String> {
    // Reject ambiguous authority syntax before WHATWG URL normalization can repair it.
    let invalid = || "Expected an HTTPS URL on an allowed action host".to_owned();
    let (scheme, rest) = raw.split_once("://").ok_or_else(invalid)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if !scheme.eq_ignore_ascii_case("https")
        || authority.is_empty()
        || authority.contains(['@', '%', ':'])
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(invalid());
    }
    let url = Url::parse(raw).map_err(|_| invalid())?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || !url
            .host_str()
            .is_some_and(|host| ALLOWED_ACTION_HOSTS.contains(&host))
    {
        return Err(invalid());
    }
    Ok(url.to_string())
}

impl Definition {
    fn action(&self) -> Option<&'static str> {
        self.url.filter(|url| validate_action_url(url).is_ok())
    }

    fn item(&self, tier: PerkTier, country: &str, claimed: bool, ko: bool) -> SubscriptionPerk {
        let (availability, note) = self.markets.availability(country, ko);
        let (summary, estimated_monthly_usd) = self.description.render(tier, ko);
        let setup = if country == "KR" {
            self.kr_setup.or(self.setup)
        } else {
            self.setup
        };
        let action = self.action();
        SubscriptionPerk {
            id: self.id.into(),
            category: self.category.into(),
            title: localized(self.title, ko).into(),
            summary,
            availability: availability.into(),
            availability_note: note.map(str::to_owned),
            claim_cadence: if self.requires_claim {
                "one_time_auto_renew"
            } else {
                "automatic"
            }
            .into(),
            requires_claim: self.requires_claim,
            claimed,
            resets_monthly: self.resets_monthly,
            family_shareable: self.family_shareable,
            setup_note: setup.map(|s| localized(s, ko).into()),
            action_url: action.map(str::to_owned),
            action_label: action.map(|_| localized(("Open benefit", "혜택 열기"), ko).into()),
            estimated_monthly_usd,
        }
    }
}

fn account_tier(
    provider: ProviderKind,
    plan: Option<&str>,
    billing: &BillingInfo,
    ko: bool,
) -> (PerkTier, bool, Option<String>) {
    resolve_perk_tier(
        provider,
        plan,
        billing.plan_name.as_deref(),
        billing.monthly_cost,
        billing.currency.as_deref(),
        ko,
    )
}

fn account_country(
    account: &AccountRecord,
    default_country: Option<&str>,
    tz_iana: Option<&str>,
) -> (&'static str, &'static str) {
    infer_country(
        account.billing.country.as_deref(),
        account.billing.currency.as_deref(),
        default_country,
        tz_iana,
    )
}

pub fn resolve_account_perks(
    account: &AccountRecord,
    default_country: Option<&str>,
    tz_iana: Option<&str>,
    country_override: Option<&str>,
    ko: bool,
) -> AccountPerksSummary {
    let (tier, tier_ambiguous, tier_hint) = account_tier(
        account.provider,
        account.plan.as_deref(),
        &account.billing,
        ko,
    );
    let (country, source) = country_override
        .and_then(normalize_country_code)
        .map(|c| (c, "override"))
        .unwrap_or_else(|| account_country(account, default_country, tz_iana));
    let mut summary = AccountPerksSummary {
        tier_key: tier.as_str().into(),
        tier_ambiguous,
        tier_hint,
        effective_country: country.into(),
        country_source: source.into(),
        catalog_updated: PERKS_CATALOG_UPDATED.into(),
        ..Default::default()
    };
    for def in CATALOG.iter().filter(|def| def.tiers.contains(&tier)) {
        let claimed = account.claimed_perks.iter().any(|id| id == def.id);
        let item = def.item(tier, country, claimed, ko);
        match item.availability.as_str() {
            AVAILABLE => summary.available_count += 1,
            CAVEAT => summary.caveat_count += 1,
            UNAVAILABLE => summary.unavailable_count += 1,
            _ => unreachable!(),
        }
        if item.availability != UNAVAILABLE {
            summary.unclaimed_action_count += usize::from(item.requires_claim && !item.claimed);
            if item.category == "api_credits" {
                let value = item.estimated_monthly_usd.unwrap_or_default();
                summary.monthly_api_credit_usd += value;
                if item.resets_monthly {
                    summary.expiring_monthly_credit_usd += value;
                }
            }
        }
        summary.items.push(item);
    }
    summary
}

fn eligible_perk(
    account: &AccountRecord,
    perk_id: &str,
    default_country: Option<&str>,
    tz_iana: Option<&str>,
    check_region: bool,
) -> Result<&'static Definition, PerkError> {
    let def = CATALOG
        .iter()
        .find(|def| def.id == perk_id)
        .ok_or(PerkError::UnknownPerk)?;
    let tier = account_tier(
        account.provider,
        account.plan.as_deref(),
        &account.billing,
        false,
    )
    .0;
    if !def.tiers.contains(&tier) {
        return Err(PerkError::NotEligibleForAccount);
    }
    if check_region {
        let (country, _) = account_country(account, default_country, tz_iana);
        if def.markets.availability(country, false).0 == UNAVAILABLE {
            return Err(PerkError::UnavailableInRegion);
        }
    }
    Ok(def)
}

#[allow(dead_code)]
pub fn lookup_account_perk_action(
    account: &AccountRecord,
    perk_id: &str,
    default_country: Option<&str>,
    tz_iana: Option<&str>,
) -> Result<(&'static str, &'static str), PerkError> {
    let def = eligible_perk(account, perk_id, default_country, tz_iana, true)?;
    Ok((def.id, def.action().ok_or(PerkError::NoActionUrl)?))
}

fn api_credit_target_url(perk_id: &str, target: &str) -> Option<&'static str> {
    let url = match (perk_id, target) {
        ("openai_api_credits", "keys") => "https://platform.openai.com/api-keys",
        ("openai_api_credits", "balance") => {
            "https://platform.openai.com/settings/organization/billing/credit-grants"
        }
        ("openai_api_credits", "playground") => "https://platform.openai.com/playground",
        ("claude_api_credits", "keys") => "https://platform.claude.com/keys/api-keys",
        ("claude_api_credits", "balance") => "https://platform.claude.com/spending/billing",
        ("claude_api_credits", "playground") => "https://platform.claude.com/playground",
        ("google_api_credits", "keys") => "https://aistudio.google.com/api-keys",
        ("google_api_credits", "balance") => "https://console.cloud.google.com/billing",
        ("google_api_credits", "playground") => "https://aistudio.google.com/prompts/new_chat",
        _ => return None,
    };
    validate_action_url(url).ok().map(|_| url)
}

pub fn lookup_account_perk_target_action(
    account: &AccountRecord,
    perk_id: &str,
    target: Option<&str>,
    default_country: Option<&str>,
    tz_iana: Option<&str>,
) -> Result<(&'static str, &'static str), PerkError> {
    let def = eligible_perk(account, perk_id, default_country, tz_iana, true)?;
    let normalized = target.map(str::trim).filter(|s| !s.is_empty());
    let url = match normalized {
        None | Some("claim") => def.action(),
        Some(other) => api_credit_target_url(def.id, other),
    };
    Ok((def.id, url.ok_or(PerkError::NoActionUrl)?))
}

pub fn toggle_claimed_perk(
    account: &mut AccountRecord,
    perk_id: &str,
    claimed: bool,
    default_country: Option<&str>,
    tz_iana: Option<&str>,
) -> Result<(&'static str, bool), PerkError> {
    let id = eligible_perk(account, perk_id, default_country, tz_iana, claimed)?.id;
    let before = account.claimed_perks.len();
    let mut kept = false;
    account.claimed_perks.retain(|entry| {
        if entry != id {
            return true;
        }
        if claimed && !kept {
            kept = true;
            true
        } else {
            false
        }
    });
    if claimed && !kept {
        account.claimed_perks.push(id.to_owned());
    }
    Ok((id, account.claimed_perks.len() != before))
}

// Billing uses the earliest local 23:59. For a skipped local time, use noon UTC,
// matching the other billing timeline events.
fn renewal_deadline(date: &str) -> Option<DateTime<Utc>> {
    if date.len() != 10 {
        return None;
    }
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    day.and_hms_opt(23, 59, 0)?
        .and_local_timezone(Local)
        .earliest()
        .map(|t| t.to_utc())
        .or_else(|| Some(day.and_hms_opt(12, 0, 0)?.and_utc()))
}

pub fn perk_credit_expiry_events(
    account: &AccountRecord,
    summary: &AccountPerksSummary,
    next_renewal_date: Option<&str>,
    now: DateTime<Utc>,
    ko: bool,
) -> Vec<TimelineEvent> {
    if !account.enabled {
        return Vec::new();
    }
    let Some(date) = next_renewal_date.map(str::trim) else {
        return Vec::new();
    };
    let Some(at) = renewal_deadline(date) else {
        return Vec::new();
    };
    let remaining = at - now;
    if !(chrono::Duration::zero()..=chrono::Duration::days(35)).contains(&remaining) {
        return Vec::new();
    }
    let days = remaining.as_seconds_f64() / 86_400.0;
    summary
        .items
        .iter()
        .filter(|item| item.resets_monthly && item.availability != UNAVAILABLE)
        .map(|item| {
            let name = CATALOG
                .iter()
                .find(|def| def.id == item.id)
                .map(|def| localized(def.title, ko))
                .unwrap_or(localized(("Monthly credit", "월간 크레딧"), ko));
            let title = if ko {
                format!("{name} 월간 잔액 만료")
            } else {
                format!("{name} balance expires")
            };
            let detail = if ko {
                format!("{date} 현지 시각 23:59에 미사용 크레딧이 만료됩니다.")
            } else {
                format!("Unused credits expire on {date} at 23:59 local time.")
            };
            TimelineEvent {
                id: format!("tl-perk-{}-{}-{date}", account.id, item.id),
                kind: "perk_credit_expiry".into(),
                at,
                days_from_now: days,
                provider: Some(account.provider),
                account_id: Some(account.id.clone()),
                account_label: account.provider.display_name().into(),
                title,
                detail,
                urgent: remaining <= chrono::Duration::days(3),
                nominal_at: None,
                value_usd: item.estimated_monthly_usd,
                tokens: None,
                remaining_percent: None,
                policy_tag: Some("perk_monthly_reset".into()),
                policy_note: None,
            }
        })
        .collect()
}

pub fn format_perks_text(
    accounts: &[PublicAccount],
    resolved_default_country: &str,
    country_override: Option<&str>,
    ko: bool,
) -> String {
    let preview = country_override.and_then(normalize_country_code);
    let default_country = normalize_country_code(resolved_default_country).unwrap_or("OTHER");
    let heading = localized(("Subscription perks", "구독 혜택"), ko);
    let region = localized(("Region", "지역"), ko);
    let mut lines = vec![format!(
        "{heading} · {region} {}",
        preview.unwrap_or(default_country)
    )];
    if accounts.is_empty() {
        lines.push(localized(("No accounts.", "등록된 계정이 없습니다."), ko).into());
    }
    for (index, account) in accounts.iter().enumerate() {
        let (tier, _, hint) = account_tier(
            account.provider,
            account.plan.as_deref(),
            &account.billing,
            ko,
        );
        let country = preview
            .or_else(|| normalize_country_code(&account.perks.effective_country))
            .unwrap_or_else(|| {
                infer_country(
                    account.billing.country.as_deref(),
                    account.billing.currency.as_deref(),
                    Some(default_country),
                    None,
                )
                .0
            });
        lines.push(String::new());
        lines.push(format!(
            "{}. {} · {} · {country}",
            index + 1,
            account.provider.display_name(),
            tier.display_name()
        ));
        if let Some(hint) = hint {
            lines.push(hint);
        }
        let mut perks = CATALOG
            .iter()
            .filter(|def| def.tiers.contains(&tier))
            .peekable();
        if perks.peek().is_none() {
            lines.push(
                localized(
                    (
                        "No catalog perks for this tier.",
                        "이 등급에 등록된 혜택이 없습니다.",
                    ),
                    ko,
                )
                .into(),
            );
        }
        for def in perks {
            let claimed = account
                .perks
                .items
                .iter()
                .any(|p| p.id == def.id && p.claimed);
            let item = def.item(tier, country, claimed, ko);
            let status = match item.availability.as_str() {
                UNAVAILABLE => localized(("Excluded", "지역 제외"), ko),
                _ if item.category == "api_credits" && !claimed => {
                    localized(("Unclaimed API credit", "미신청 API 크레딧"), ko)
                }
                CAVEAT => localized(("Check availability", "확인 필요"), ko),
                _ if item.requires_claim && !claimed => {
                    localized(("Claim once", "최초 신청 필요"), ko)
                }
                _ => localized(("Available", "이용 가능"), ko),
            };
            lines.push(format!("  [{status}] {} — {}", item.title, item.summary));
            if let Some(note) = item.availability_note {
                lines.push(format!("    {note}"));
            }
            if item.availability != UNAVAILABLE
                && (item.requires_claim && !claimed || country == "KR" && def.kr_setup.is_some())
            {
                if let Some(note) = item.setup_note {
                    lines.push(format!("    {note}"));
                }
                if item.requires_claim
                    && !claimed
                    && let Some(url) = item.action_url
                {
                    lines.push(format!("    {url}"));
                }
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
            native_app_note: None,
            preferred_browser: None,
            task_tags: vec![],
            manual_banked_resets: vec![],
            api_banked_resets: vec![],
            windows: vec![],
            extra_credits_balance: None,
            profile_stats: None,
            last_synced_at: None,
            last_error: None,
            credentials: None,
            claimed_perks: vec![],
        }
    }

    fn public_account(account: &AccountRecord) -> PublicAccount {
        PublicAccount {
            id: account.id.clone(),
            provider: account.provider,
            provider_name: "PRIVATE_PROVIDER_SENTINEL".into(),
            source: account.source,
            label: account.label.clone(),
            email: account.email.clone(),
            external_account_id: None,
            plan: account.plan.clone(),
            native_app_note: String::new(),
            preferred_browser: None,
            task_tags: vec![],
            billing: account.billing.clone(),
            next_renewal_iso: None,
            renewal_days_left: None,
            banked_resets: vec![],
            earliest_banked_expiry_hours: None,
            windows: vec![],
            session_5h_mode: None,
            extra_credits_balance: None,
            token_estimate: TokenEstimate {
                tier_label: String::new(),
                effective_monthly_usd: 0.0,
                price_inferred: false,
                weekly_capacity_tokens: 0,
                remaining_weekly_tokens: None,
                banked_reset_tokens: 0,
                banked_reset_value_usd: 0.0,
                total_available_tokens: None,
                remaining_weekly_value_usd: None,
                total_available_value_usd: None,
                expiring_banked_7d_count: 0,
                expiring_banked_7d_tokens: 0,
                expiring_banked_7d_value_usd: 0.0,
                daily_burn_target_usd: None,
                actual_7d_tokens: None,
                estimation_source: String::new(),
                burn_pace: None,
                burn_plan: None,
            },
            perks: resolve_account_perks(account, None, Some("Asia/Seoul"), None, false),
            api_credit_vault: None,
            last_synced_at: None,
            last_error: None,
            has_credentials: false,
            is_active_local: false,
            is_active_api_credit: false,
            enabled: true,
            burn_score: 0.0,
            burn_reasons: vec![],
        }
    }

    #[test]
    fn country_precedence_and_canonical_codes() {
        assert_eq!(
            SUPPORTED_COUNTRIES,
            &["KR", "US", "JP", "UK", "DE", "CA", "AU", "OTHER"]
        );
        for code in SUPPORTED_COUNTRIES {
            assert_eq!(
                normalize_country_code(&format!(" {} ", code.to_lowercase())),
                Some(*code)
            );
        }
        for (input, expected) in [
            (" gB ", Some("UK")),
            ("", None),
            ("XX", None),
            ("K R", None),
        ] {
            assert_eq!(normalize_country_code(input), expected);
        }
        assert_eq!(
            infer_country(Some("GB"), Some("krw"), Some("AU"), Some("Asia/Tokyo")),
            ("UK", "account")
        );
        for (currency, country) in [
            ("₩", "KR"),
            (" krw ", "KR"),
            ("JPY", "JP"),
            ("¥", "JP"),
            ("gbp", "UK"),
            ("£", "UK"),
            ("CAD", "CA"),
            ("AUD", "AU"),
            ("EUR", "DE"),
            ("€", "DE"),
        ] {
            assert_eq!(
                infer_country(
                    Some("xx"),
                    Some(currency),
                    Some("OTHER"),
                    Some("US/Eastern")
                ),
                (country, "currency")
            );
        }
        for currency in [Some("USD"), Some("$"), Some("XYZ"), None] {
            assert_eq!(
                infer_country(None, currency, Some("other"), Some("US/Eastern")),
                ("OTHER", "global")
            );
            assert_eq!(
                infer_country(None, currency, Some("xx"), Some("Asia/Tokyo")),
                ("JP", "timezone")
            );
            assert_eq!(
                infer_country(None, currency, None, Some("UTC")),
                ("OTHER", "fallback")
            );
        }
        assert_eq!(
            resolve_default_country(Some(" gB "), Some("Australia/Perth")),
            "UK"
        );
        assert_eq!(
            resolve_default_country(Some("XX"), Some("Australia/Perth")),
            "AU"
        );
        assert_eq!(resolve_default_country(None, None), "OTHER");
    }

    #[test]
    fn timezone_rules_distinguish_countries_within_continents() {
        for (zone, country) in [
            ("Asia/Seoul", "KR"),
            ("Asia/Tokyo", "JP"),
            ("Europe/London", "UK"),
            ("Europe/Berlin", "DE"),
            ("Europe/Paris", "DE"),
            ("Australia/Brisbane", "AU"),
            ("US/Arizona", "US"),
            ("Pacific/Honolulu", "US"),
        ] {
            assert_eq!(infer_country_from_tz(Some(zone)), Some(country));
        }
        for (zones, country) in [
            ("Toronto Vancouver Montreal Edmonton Winnipeg Halifax", "CA"),
            (
                "New_York Chicago Denver Los_Angeles Phoenix Anchorage Detroit Boise Juneau Sitka Yakutat Nome Adak Menominee Indiana/Knox Kentucky/Louisville North_Dakota/Center",
                "US",
            ),
        ] {
            for zone in zones.split_whitespace() {
                assert_eq!(
                    infer_country_from_tz(Some(&format!("America/{zone}"))),
                    Some(country)
                );
            }
        }
        for zone in [
            "UTC",
            "Asia/Singapore",
            "America/Mexico_City",
            "America/Indiana",
            "US/",
            "Australia/",
            "",
        ] {
            assert_eq!(infer_country_from_tz(Some(zone)), None);
        }
        assert_eq!(infer_country_from_tz(None), None);
    }

    #[test]
    fn explicit_tiers_and_billing_plan_precedence() {
        for (provider, plans, tier) in [
            (Antigravity, "30 TB|30tb|Ultra-20×|250", GoogleUltra20x),
            (Antigravity, "20_TB|20tb|Ultra-5×|Max", GoogleUltra5x),
            (Antigravity, "Plus", GoogleAiPlus),
            (Antigravity, "standard_tier|Enterprise", GoogleEnterprise),
            (Antigravity, "legacy-tier|Free", GoogleFree),
            (Antigravity, "AI Pro|Gemini Advanced", GoogleAiPro),
            (Codex, "promax|PRO_MAX|pro- max|500|20×", OpenAiPro500),
            (Codex, "Pro $100|100|$100", OpenAiPro100),
            (Codex, "Pro 200|200|$200", OpenAiPro200),
            (Codex, "Team|Business", OpenAiBusiness),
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
        ] {
            for plan in plans.split('|') {
                let input_cost = Some(1_000.0);
                for (raw, billing) in [(Some(plan), Some("  ")), (Some("Free"), Some(plan))] {
                    assert_eq!(
                        resolve_perk_tier(provider, raw, billing, input_cost, None, false),
                        (tier, false, None),
                        "{provider:?} {plan}"
                    );
                }
            }
        }
    }

    #[test]
    fn price_thresholds_are_inclusive_in_native_currency() {
        for (provider, plan, usd, won, below, at) in [
            (
                Antigravity,
                "Ultra",
                150.0,
                200_000.0,
                GoogleUltra5x,
                GoogleUltra20x,
            ),
            (
                Antigravity,
                "unexpected",
                150.0,
                200_000.0,
                GoogleUltra5x,
                GoogleUltra20x,
            ),
            (Antigravity, "", 80.0, 100_000.0, GoogleAiPro, GoogleUltra5x),
            (Antigravity, "", 12.0, 15_000.0, GoogleAiPlus, GoogleAiPro),
            (Codex, "Pro", 350.0, 500_000.0, OpenAiPro200, OpenAiPro500),
            (Codex, "Pro", 150.0, 200_000.0, OpenAiPro100, OpenAiPro200),
            (Claude, "Max", 190.0, 250_000.0, ClaudeMax, ClaudeUltra),
            (Claude, "", 190.0, 250_000.0, ClaudeMax, ClaudeUltra),
            (Claude, "", 80.0, 100_000.0, ClaudePro, ClaudeMax),
        ] {
            for (threshold, currency) in [(usd, "USD"), (won, " krw "), (won, "₩")] {
                for (cost, expected) in [(threshold - 0.01, below), (threshold, at)] {
                    assert_eq!(
                        resolve_perk_tier(
                            provider,
                            Some(plan),
                            None,
                            Some(cost),
                            Some(currency),
                            true
                        ),
                        (expected, false, None)
                    );
                }
            }
        }
        for (provider, tier) in [
            (Antigravity, GoogleAiPro),
            (Codex, OpenAiPlus),
            (Claude, ClaudePro),
        ] {
            assert_eq!(
                resolve_perk_tier(provider, None, None, None, None, false),
                (tier, false, None)
            );
        }
        assert_eq!(
            resolve_perk_tier(Antigravity, None, None, Some(0.0), None, false).0,
            GoogleAiPro
        );
    }

    #[test]
    fn price_only_fallbacks_do_not_treat_yen_as_dollars() {
        for (provider, plan, expected) in [
            (Antigravity, "", GoogleAiPlus),
            (Claude, "", ClaudePro),
            (Antigravity, "Ultra", GoogleUltra5x),
            (Claude, "Max", ClaudeMax),
            (Codex, "Pro", OpenAiPro100),
        ] {
            assert_eq!(
                resolve_perk_tier(
                    provider,
                    Some(plan),
                    None,
                    Some(1_500.0),
                    Some("JPY"),
                    false
                ),
                (expected, false, None)
            );
        }
        // High yen amounts (~$500 / ~$200) still resolve cleanly after FX conversion
        assert_eq!(
            resolve_perk_tier(Codex, Some("Pro"), None, Some(75_000.0), Some("JPY"), false).0,
            OpenAiPro500
        );
        assert_eq!(
            resolve_perk_tier(Antigravity, Some("Ultra"), None, Some(30_000.0), Some("JPY"), false).0,
            GoogleUltra20x
        );
        // Trial, enterprise, team, and plus labels take precedence over seat/price numbers
        assert_eq!(
            resolve_perk_tier(Codex, Some("Enterprise (500 seats)"), None, None, None, false).0,
            OpenAiEnterpriseEdu
        );
        assert_eq!(
            resolve_perk_tier(Codex, Some("Plus (¥3,500)"), None, None, None, false).0,
            OpenAiPlus
        );
        assert_eq!(
            resolve_perk_tier(Codex, Some("Pro 100 (free trial)"), None, None, None, false).0,
            OpenAiFree
        );
        assert_eq!(
            resolve_perk_tier(Claude, Some("Team Premium ($100/seat)"), None, None, None, false).0,
            ClaudeTeam
        );
    }

    #[test]
    fn ambiguous_tiers_offer_a_localized_way_to_resolve_them() {
        for (provider, plan, tier, markers) in [
            (
                Antigravity,
                "Ultra",
                GoogleUltra20x,
                &["5x", "20TB", "$40", "20x", "30TB", "$100"][..],
            ),
            (Codex, "Pro", OpenAiPro200, &["100", "200", "500"]),
            (Claude, "Max", ClaudeMax, &["5x", "20x"]),
        ] {
            for ko in [true, false] {
                let (resolved, ambiguous, hint) =
                    resolve_perk_tier(provider, Some(plan), None, None, None, ko);
                assert_eq!(resolved, tier);
                assert!(ambiguous);
                let hint = hint.unwrap();
                assert!(hint.contains(if ko { "월 구독료" } else { "monthly cost" }));
                assert!(markers.iter().all(|m| hint.contains(m)));
            }
        }
    }

    // Independent expectations for each tier. Suffixes keep the table readable.
    const TIERS: &[(ProviderKind, &str, &str, &str)] = &[
        (Antigravity, "Free", "google", ""),
        (Antigravity, "Enterprise", "google", ""),
        (Antigravity, "Plus", "google", "one_storage flow_credits"),
        (
            Antigravity,
            "Pro",
            "google",
            "api_credits one_storage yt_premium_lite colab_ccu flow_credits health_premium home_premium store_cashback workspace_perks us_experimental",
        ),
        (
            Antigravity,
            "Ultra 5x",
            "google",
            "api_credits one_storage yt_premium_family colab_ccu flow_credits project_genie health_premium home_premium store_cashback workspace_perks us_experimental",
        ),
        (
            Antigravity,
            "Ultra 20x",
            "google",
            "api_credits one_storage yt_premium_family colab_ccu flow_credits project_genie health_premium home_premium store_cashback workspace_perks us_experimental",
        ),
        (Codex, "Free", "openai", ""),
        (Codex, "Go", "openai", ""),
        (Codex, "Plus", "openai", "ad_free dots_agent chatgpt_health"),
        (
            Codex,
            "Business",
            "openai",
            "api_credits ad_free dots_agent",
        ),
        (Codex, "Edu", "openai", "ad_free dots_agent"),
        (
            Codex,
            "Pro 100",
            "openai",
            "api_credits ad_free dots_agent wallet_checkout chatgpt_health",
        ),
        (
            Codex,
            "Pro 200",
            "openai",
            "api_credits ad_free dots_agent wallet_checkout chatgpt_health",
        ),
        (
            Codex,
            "Pro 500",
            "openai",
            "api_credits ad_free dots_agent wallet_checkout chatgpt_health",
        ),
        (Claude, "Free", "claude", ""),
        (
            Claude,
            "Pro",
            "claude",
            "office_browser_suite health_integrations",
        ),
        (Claude, "Team", "claude", "api_credits office_browser_suite"),
        (Claude, "Enterprise", "claude", "office_browser_suite"),
        (
            Claude,
            "Max 5x",
            "claude",
            "api_credits office_browser_suite health_integrations",
        ),
        (
            Claude,
            "Ultra",
            "claude",
            "api_credits office_browser_suite health_integrations",
        ),
    ];

    fn expected_availability(id: &str, country: &str) -> &'static str {
        match (id, country) {
            ("google_colab_ccu", "KR" | "OTHER") => CAVEAT,
            ("google_yt_premium_family" | "google_yt_premium_lite", "KR") => UNAVAILABLE,
            (
                "google_yt_premium_family"
                | "google_yt_premium_lite"
                | "google_health_premium"
                | "openai_api_credits"
                | "claude_api_credits",
                "OTHER",
            ) => CAVEAT,
            ("google_home_premium", "KR" | "OTHER")
            | ("google_store_cashback", "KR" | "JP" | "OTHER") => UNAVAILABLE,
            (
                "google_us_experimental"
                | "openai_wallet_checkout"
                | "openai_chatgpt_health"
                | "claude_health_integrations",
                c,
            ) if c != "US" => UNAVAILABLE,
            _ => AVAILABLE,
        }
    }

    #[test]
    fn exact_catalog_by_tier_country_and_language() {
        let mut all = BTreeSet::new();
        for &(provider, plan, prefix, suffixes) in TIERS {
            let expected: Vec<_> = suffixes
                .split_whitespace()
                .map(|s| format!("{prefix}_{s}"))
                .collect();
            all.extend(expected.iter().cloned());
            let acc = account(provider, plan);
            for &country in SUPPORTED_COUNTRIES {
                for ko in [false, true] {
                    let s = resolve_account_perks(&acc, Some(country), None, None, ko);
                    assert_eq!(
                        s.items.iter().map(|p| &p.id).collect::<Vec<_>>(),
                        expected.iter().collect::<Vec<_>>(),
                        "{plan}"
                    );
                    assert_eq!(
                        (
                            s.catalog_updated.as_str(),
                            s.country_source.as_str(),
                            s.effective_country.as_str()
                        ),
                        ("2026-12", "global", country)
                    );
                    let mut counts = [0; 4];
                    for p in &s.items {
                        let id = p.id.as_str();
                        let status = expected_availability(id, country);
                        assert_eq!(p.availability, status, "{id} {country}");
                        assert_eq!(p.availability_note.is_some(), status != AVAILABLE);
                        let claim = id.ends_with("_api_credits") || id.starts_with("google_yt_");
                        assert_eq!(p.requires_claim, claim);
                        assert_eq!(
                            p.claim_cadence,
                            if claim {
                                "one_time_auto_renew"
                            } else {
                                "automatic"
                            }
                        );
                        assert_eq!(
                            p.resets_monthly,
                            matches!(
                                id,
                                "openai_api_credits" | "claude_api_credits" | "google_flow_credits"
                            )
                        );
                        assert_eq!(
                            p.family_shareable,
                            matches!(id, "google_one_storage" | "google_yt_premium_family")
                        );
                        assert!(!p.claimed && !p.title.is_empty() && !p.summary.is_empty());
                        assert_eq!(p.action_label.is_some(), p.action_url.is_some());
                        if let Some(url) = &p.action_url {
                            validate_action_url(url).unwrap();
                        }
                        counts[match status {
                            AVAILABLE => 0,
                            CAVEAT => 1,
                            _ => 2,
                        }] += 1;
                        counts[3] += usize::from(claim && status != UNAVAILABLE);
                    }
                    assert_eq!(
                        [
                            s.available_count,
                            s.caveat_count,
                            s.unavailable_count,
                            s.unclaimed_action_count
                        ],
                        counts
                    );
                }
            }
        }
        assert_eq!(all.len(), 20);
        assert_eq!(catalog_perk_ids().len(), 20);
        assert_eq!(
            all,
            catalog_perk_ids().iter().map(|s| s.to_string()).collect()
        );
    }

    #[test]
    fn api_credit_amounts_separate_rollover_and_pooled_seats() {
        for (provider, plan, estimate, expires) in [
            (Antigravity, "Pro", Some(10.0), 0.0),
            (Antigravity, "Ultra 5x", Some(40.0), 0.0),
            (Antigravity, "Ultra 20x", Some(100.0), 0.0),
            (Codex, "Pro 100", Some(100.0), 100.0),
            (Codex, "Pro 200", Some(200.0), 200.0),
            (Codex, "Pro 500", Some(500.0), 500.0),
            (Codex, "Business", None, 0.0),
            (Claude, "Max 5x", Some(100.0), 100.0),
            (Claude, "Ultra", Some(200.0), 200.0),
            (Claude, "Team", None, 0.0),
        ] {
            let acc = account(provider, plan);
            let s = resolve_account_perks(&acc, None, None, None, false);
            let p = s
                .items
                .iter()
                .find(|p| p.category == "api_credits")
                .unwrap();
            assert_eq!(p.estimated_monthly_usd, estimate);
            assert_eq!(s.monthly_api_credit_usd, estimate.unwrap_or(0.0));
            assert_eq!(s.expiring_monthly_credit_usd, expires);
            assert!(
                p.summary
                    .contains(&format!("${}/mo", estimate.unwrap_or(500.0)))
            );
            assert_eq!(
                p.availability,
                if provider == Antigravity {
                    AVAILABLE
                } else {
                    CAVEAT
                }
            );
        }
    }

    #[test]
    fn action_validation_requires_an_exact_https_origin() {
        for url in [
            "https://one.google.com/storage",
            "https://me.developers.google.com/benefits",
            "HTTPS://CLAUDE.AI/settings/billing",
            "https://chatgpt.com/settings/billing",
            "https://flow.google.com/",
        ] {
            assert!(validate_action_url(url).is_ok());
        }
        for url in [
            "",
            "one.google.com",
            "//claude.ai",
            "http://claude.ai",
            "file:///claude.ai",
            "https:claude.ai",
            "https:///claude.ai",
            "https://evil.invalid",
            "https://one.google.com.evil.invalid",
            "https://x.claude.ai",
            "https://claude.ai:443",
            "https://claude.ai:444",
            "https://claude.ai@else.invalid",
            "https://else.invalid@claude.ai",
            "https://@claude.ai",
            "https://claude.ai./",
            "https://claude.ai\\@else.invalid",
            "https://claude.ai\n",
            "https://%63laude.ai",
        ] {
            assert!(validate_action_url(url).is_err(), "{url:?}");
        }
    }

    #[test]
    fn lookup_and_claim_use_the_same_eligibility_in_error_order() {
        let mut acc = account(Antigravity, "Ultra 5x");
        acc.billing.country = Some("KR".into());
        let yt = "google_yt_premium_family";
        for (id, expected) in [
            ("made_up", PerkError::UnknownPerk),
            ("openai_wallet_checkout", PerkError::NotEligibleForAccount),
            ("google_yt_premium_lite", PerkError::NotEligibleForAccount),
            (yt, PerkError::UnavailableInRegion),
        ] {
            assert_eq!(
                lookup_account_perk_action(&acc, id, Some("US"), None),
                Err(expected)
            );
            assert_eq!(
                toggle_claimed_perk(&mut acc, id, true, Some("US"), None),
                Err(expected)
            );
            assert!(acc.claimed_perks.is_empty());
        }
        assert_eq!(
            lookup_account_perk_action(&acc, "google_health_premium", None, None),
            Err(PerkError::NoActionUrl)
        );
        acc.billing.country = Some("US".into());
        assert_eq!(
            lookup_account_perk_action(&acc, yt, None, None),
            Ok((yt, "https://one.google.com/benefits"))
        );
        assert_eq!(
            toggle_claimed_perk(&mut acc, yt, true, None, None),
            Ok((yt, true))
        );
        assert_eq!(
            toggle_claimed_perk(&mut acc, yt, true, None, None),
            Ok((yt, false))
        );
        acc.claimed_perks
            .extend([yt.into(), "google_api_credits".into()]);
        assert_eq!(
            toggle_claimed_perk(&mut acc, yt, true, None, None),
            Ok((yt, true))
        );
        assert_eq!(acc.claimed_perks, [yt, "google_api_credits"]);
        assert_eq!(
            resolve_account_perks(&acc, None, None, None, false).unclaimed_action_count,
            0
        );
        acc.billing.country = Some("KR".into());
        assert_eq!(
            toggle_claimed_perk(&mut acc, yt, false, None, None),
            Ok((yt, true))
        );
        assert_eq!(
            toggle_claimed_perk(&mut acc, yt, false, None, None),
            Ok((yt, false))
        );
        assert_eq!(acc.claimed_perks, ["google_api_credits"]);
        let uk = resolve_account_perks(&acc, None, None, Some("gb"), false);
        assert_eq!(uk.effective_country, "UK");
        assert_eq!(uk.unclaimed_action_count, 1);
        assert_eq!(
            resolve_account_perks(&acc, None, None, Some("xx"), false).effective_country,
            "KR"
        );
    }

    #[test]
    fn timeline_uses_local_billing_deadline_and_exact_time_bounds() {
        // In North America this renewal falls after the autumn DST transition.
        let date = "2026-11-01";
        let deadline = Local
            .with_ymd_and_hms(2026, 11, 1, 23, 59, 0)
            .earliest()
            .unwrap()
            .to_utc();
        let mut acc = account(Codex, "Pro 200");
        let s = resolve_account_perks(&acc, None, None, None, false);
        for (until, expected) in [
            (-Duration::nanoseconds(1), None),
            (Duration::zero(), Some(true)),
            (Duration::days(3), Some(true)),
            (Duration::days(3) + Duration::nanoseconds(1), Some(false)),
            (Duration::days(35), Some(false)),
            (Duration::days(35) + Duration::nanoseconds(1), None),
        ] {
            let events = perk_credit_expiry_events(&acc, &s, Some(date), deadline - until, true);
            assert_eq!(events.len(), usize::from(expected.is_some()));
            if let Some(urgent) = expected {
                let event = &events[0];
                assert_eq!(event.id, "tl-perk-fixture-1-openai_api_credits-2026-11-01");
                assert_eq!(event.at, deadline);
                assert_eq!(event.days_from_now, until.as_seconds_f64() / 86_400.0);
                assert_eq!(event.kind, "perk_credit_expiry");
                assert_eq!(event.policy_tag.as_deref(), Some("perk_monthly_reset"));
                assert_eq!(event.value_usd, Some(200.0));
                assert_eq!(event.urgent, urgent);
                assert!(event.title.contains("크레딧") && event.detail.contains("23:59"));
                assert_ne!(event.account_label, acc.label);
            }
        }
        for invalid in [
            None,
            Some(""),
            Some("2026-11-31"),
            Some("2026-1-1"),
            Some("x"),
        ] {
            assert!(perk_credit_expiry_events(&acc, &s, invalid, deadline, false).is_empty());
        }
        acc.enabled = false;
        assert!(perk_credit_expiry_events(&acc, &s, Some(date), deadline, false).is_empty());
    }

    #[test]
    fn timeline_includes_flow_and_pooled_credits_and_skips_rollover() {
        let date = "2026-12-08";
        let now = Local
            .with_ymd_and_hms(2026, 12, 8, 12, 0, 0)
            .unwrap()
            .to_utc();
        for (provider, plan, id) in [
            (Antigravity, "Ultra 20x", "google_flow_credits"),
            (Claude, "Team", "claude_api_credits"),
        ] {
            let mut acc = account(provider, plan);
            acc.claimed_perks.push(id.to_owned());
            let mut s = resolve_account_perks(&acc, None, None, None, false);
            let events = perk_credit_expiry_events(&acc, &s, Some(date), now, false);
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].id, format!("tl-perk-fixture-1-{id}-{date}"));
            assert_eq!(events[0].value_usd, None);
            s.items
                .iter_mut()
                .find(|p| p.id == id)
                .unwrap()
                .availability = UNAVAILABLE.into();
            assert!(perk_credit_expiry_events(&acc, &s, Some(date), now, false).is_empty());
        }
    }

    #[test]
    fn quantities_categories_setup_and_action_destinations() {
        let item = |provider, plan: &str, id: &str, ko| {
            resolve_account_perks(&account(provider, plan), Some("KR"), None, None, ko)
                .items
                .into_iter()
                .find(|p| p.id == id)
                .unwrap()
        };
        for (plan, storage, ccu, flow, home) in [
            ("Plus", "200GB–2TB", None, "200", None),
            ("Pro", "5TB", Some("200 CCU"), "1,000", Some("Standard")),
            (
                "Ultra 5x",
                "20TB",
                Some("1,000 CCU"),
                "10,000",
                Some("Advanced"),
            ),
            (
                "Ultra 20x",
                "30TB",
                Some("2,000 CCU"),
                "25,000",
                Some("Advanced"),
            ),
        ] {
            assert!(
                item(Antigravity, plan, "google_one_storage", false)
                    .summary
                    .contains(storage)
            );
            assert!(
                item(Antigravity, plan, "google_flow_credits", false)
                    .summary
                    .starts_with(flow)
            );
            if let Some(ccu) = ccu {
                assert!(
                    item(Antigravity, plan, "google_colab_ccu", false)
                        .summary
                        .starts_with(ccu)
                );
            }
            if let Some(home) = home {
                assert!(
                    item(Antigravity, plan, "google_home_premium", false)
                        .summary
                        .starts_with(home)
                );
            }
        }
        for (id, category, url) in [
            (
                "google_api_credits",
                "api_credits",
                Some("https://me.developers.google.com/benefits"),
            ),
            (
                "google_one_storage",
                "storage",
                Some("https://one.google.com/storage"),
            ),
            (
                "google_yt_premium_family",
                "media",
                Some("https://one.google.com/benefits"),
            ),
            (
                "google_yt_premium_lite",
                "media",
                Some("https://one.google.com/benefits"),
            ),
            (
                "google_colab_ccu",
                "compute",
                Some("https://colab.research.google.com/signup"),
            ),
            (
                "google_flow_credits",
                "media",
                Some("https://flow.google.com/"),
            ),
            (
                "google_project_genie",
                "media",
                Some("https://labs.google/projectgenie/"),
            ),
            ("google_health_premium", "ecosystem", None),
            (
                "google_home_premium",
                "ecosystem",
                Some("https://home.google.com"),
            ),
            (
                "google_store_cashback",
                "ecosystem",
                Some("https://store.google.com"),
            ),
            ("google_workspace_perks", "productivity", None),
            ("google_us_experimental", "ecosystem", None),
            (
                "openai_api_credits",
                "api_credits",
                Some("https://chatgpt.com/settings/billing"),
            ),
            ("openai_ad_free", "productivity", None),
            ("openai_dots_agent", "productivity", None),
            ("openai_wallet_checkout", "ecosystem", None),
            ("openai_chatgpt_health", "ecosystem", None),
            (
                "claude_api_credits",
                "api_credits",
                Some("https://claude.ai/settings/billing"),
            ),
            ("claude_office_browser_suite", "productivity", None),
            ("claude_health_integrations", "ecosystem", None),
        ] {
            let definition = CATALOG.iter().find(|d| d.id == id).unwrap();
            let p = definition.item(definition.tiers[0], "US", false, false);
            assert_eq!(p.category, category);
            assert_eq!(p.action_url.as_deref(), url);
            assert!(is_valid_perk_id(id));
        }
        assert!(!is_valid_perk_id(" GOOGLE_API_CREDITS "));
        for (provider, plan, id, ko, terms) in [
            (
                Antigravity,
                "Pro",
                "google_api_credits",
                false,
                &[
                    "me.developers.google.com/benefits",
                    "Join Program",
                    "Cloud Billing",
                    "$5",
                    "non-refundable",
                    "Always use this billing account",
                    "monthly anniversary",
                    "12 months",
                ][..],
            ),
            (
                Antigravity,
                "Pro",
                "google_flow_credits",
                true,
                &[
                    "만 18세",
                    "인증",
                    "English (US)",
                    "워터마크",
                    "개인 @gmail.com",
                ],
            ),
            (
                Antigravity,
                "Ultra 20x",
                "google_project_genie",
                false,
                &["18+", "English (US)", "direct access"],
            ),
            (
                Antigravity,
                "Ultra 5x",
                "google_yt_premium_family",
                false,
                &["Family Manager", "same billing country"],
            ),
            (
                Codex,
                "Pro 200",
                "openai_api_credits",
                false,
                &[
                    "7-day",
                    "same owner email",
                    "once",
                    "each renewal",
                    "expire each cycle",
                ],
            ),
            (
                Claude,
                "Ultra",
                "claude_api_credits",
                false,
                &[
                    "7-day",
                    "web browser",
                    "mobile-billed",
                    "permanent one-way",
                    "Support",
                    "monthly",
                    "Claude Code",
                    "Bedrock",
                    "Vertex",
                ],
            ),
        ] {
            let setup = item(provider, plan, id, ko).setup_note.unwrap();
            for term in terms {
                assert!(setup.contains(term), "{id}: {term}");
            }
        }
    }

    #[test]
    fn text_localizes_region_preview_claim_state_and_exclusions_without_identity() {
        let mut acc = account(Antigravity, "Pro");
        let public = public_account(&acc);
        let ko = format_perks_text(std::slice::from_ref(&public), "KR", None, true);
        for term in [
            "지역 KR",
            "미신청 API 크레딧",
            "월 $10",
            "[지역 제외]",
            "0 CCU",
            "만 18세",
            "워터마크",
        ] {
            assert!(ko.contains(term), "{term}");
        }
        let en = format_perks_text(&[public], "KR", Some("GB"), false);
        assert!(
            en.contains("Region UK")
                && en.contains("Unclaimed API credit")
                && en.contains("[Claim once] YouTube Premium Lite")
        );
        assert!(!en.contains("0 CCU 표시") && !en.contains("whitelist"));
        for output in [&ko, &en] {
            for private in [&acc.label, acc.email.as_ref().unwrap(), &acc.id] {
                assert!(!output.contains(private));
            }
            assert!(!output.contains("PRIVATE_PROVIDER_SENTINEL"));
        }
        acc.claimed_perks.push("google_api_credits".into());
        let claimed = format_perks_text(&[public_account(&acc)], "KR", None, false);
        assert!(!claimed.contains("Unclaimed API credit"));
        assert!(claimed.contains("[Available] Google API credits"));
        assert!(format_perks_text(&[], "US", None, false).contains("No accounts"));
        assert!(
            format_perks_text(&[public_account(&account(Codex, "Go"))], "US", None, false)
                .contains("No catalog perks")
        );
    }

    #[test]
    fn api_credit_usage_targets_resolve_safely_and_reject_unknown_targets() {
        for (provider, plan, perk_id, expected) in [
            (
                Codex,
                "Pro 500",
                "openai_api_credits",
                [
                    ("claim", "https://chatgpt.com/settings/billing"),
                    ("keys", "https://platform.openai.com/api-keys"),
                    (
                        "balance",
                        "https://platform.openai.com/settings/organization/billing/credit-grants",
                    ),
                    ("playground", "https://platform.openai.com/playground"),
                ],
            ),
            (
                Claude,
                "Ultra",
                "claude_api_credits",
                [
                    ("claim", "https://claude.ai/settings/billing"),
                    ("keys", "https://platform.claude.com/keys/api-keys"),
                    ("balance", "https://platform.claude.com/spending/billing"),
                    ("playground", "https://platform.claude.com/playground"),
                ],
            ),
            (
                Antigravity,
                "Ultra 20x",
                "google_api_credits",
                [
                    ("claim", "https://me.developers.google.com/benefits"),
                    ("keys", "https://aistudio.google.com/api-keys"),
                    ("balance", "https://console.cloud.google.com/billing"),
                    ("playground", "https://aistudio.google.com/prompts/new_chat"),
                ],
            ),
        ] {
            let acc = account(provider, plan);
            for (target, url) in expected {
                let (id, got) = lookup_account_perk_target_action(
                    &acc,
                    perk_id,
                    Some(target),
                    Some("KR"),
                    None,
                )
                .unwrap();
                assert_eq!(id, perk_id);
                assert_eq!(got, url);
                assert!(validate_action_url(got).is_ok());
            }
            assert_eq!(
                lookup_account_perk_target_action(&acc, perk_id, None, Some("KR"), None).unwrap().1,
                expected[0].1
            );
            assert_eq!(
                lookup_account_perk_target_action(&acc, perk_id, Some("evil"), Some("KR"), None),
                Err(PerkError::NoActionUrl)
            );
        }
        let google = account(Antigravity, "Ultra 20x");
        assert_eq!(
            lookup_account_perk_target_action(
                &google,
                "google_one_storage",
                Some("keys"),
                Some("KR"),
                None
            ),
            Err(PerkError::NoActionUrl)
        );
    }
}
