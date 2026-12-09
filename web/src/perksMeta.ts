import type { CountryCode } from './types';
import type { Lang } from './i18n';

export interface CountryOption {
  code: CountryCode;
  flag: string;
  ko: string;
  en: string;
}

export const COUNTRY_OPTIONS: CountryOption[] = [
  { code: 'KR', flag: '🇰🇷', ko: '한국 (KR)', en: 'South Korea (KR)' },
  { code: 'US', flag: '🇺🇸', ko: '미국 (US)', en: 'United States (US)' },
  { code: 'JP', flag: '🇯🇵', ko: '일본 (JP)', en: 'Japan (JP)' },
  { code: 'UK', flag: '🇬🇧', ko: '영국 (UK)', en: 'United Kingdom (UK)' },
  { code: 'DE', flag: '🇩🇪', ko: '독일 / EU (DE)', en: 'Germany / EU (DE)' },
  { code: 'CA', flag: '🇨🇦', ko: '캐나다 (CA)', en: 'Canada (CA)' },
  { code: 'AU', flag: '🇦🇺', ko: '호주 (AU)', en: 'Australia (AU)' },
  { code: 'OTHER', flag: '🌐', ko: '기타 지역', en: 'Other Region' },
];

export function countryOption(code?: string | null): CountryOption {
  const norm = (code ?? 'OTHER').trim().toUpperCase();
  const mapped = norm === 'GB' ? 'UK' : norm;
  return COUNTRY_OPTIONS.find((c) => c.code === mapped) ?? COUNTRY_OPTIONS[COUNTRY_OPTIONS.length - 1];
}

export function countryLabel(code: string | null | undefined, lang: Lang): string {
  const opt = countryOption(code);
  return `${opt.flag} ${lang === 'ko' ? opt.ko : opt.en}`;
}

export function countryShortBadge(code: string | null | undefined): string {
  const opt = countryOption(code);
  return `${opt.flag} ${opt.code === 'OTHER' ? 'GLB' : opt.code}`;
}

export function countrySourceLabel(source: string | undefined, lang: Lang): string {
  const ko = lang === 'ko';
  switch (source) {
    case 'override':
      return ko ? '미리보기 국가' : 'Preview country';
    case 'account':
      return ko ? '계정 지정' : 'Account override';
    case 'currency':
      return ko ? '결제 통화 추론' : 'Inferred from currency';
    case 'global':
      return ko ? '전역 기본값' : 'Global default';
    case 'timezone':
      return ko ? '시스템 시간대' : 'System timezone';
    default:
      return ko ? '기본값' : 'Default';
  }
}

export const ALLOWED_PERK_ACTION_HOSTS = new Set([
  'aistudio.google.com',
  'console.cloud.google.com',
  'me.developers.google.com',
  'one.google.com',
  'colab.research.google.com',
  'flow.google.com',
  'labs.google',
  'home.google.com',
  'store.google.com',
  'platform.openai.com',
  'chatgpt.com',
  'claude.ai',
  'platform.claude.com',
]);

export type PerkActionTarget = 'claim' | 'keys' | 'balance' | 'playground';

export interface ApiCreditUsageGuide {
  headline: string;
  spendOrder: string;
  steps: string[];
  covers: string[];
  excludes: string[];
  snippetLabel: string;
  snippet: string;
  actions: { target: Exclude<PerkActionTarget, 'claim'>; label: string }[];
}

export function apiCreditUsageGuide(perkId: string, lang: Lang): ApiCreditUsageGuide | null {
  const ko = lang === 'ko';
  switch (perkId) {
    case 'openai_api_credits':
      return ko
        ? {
            headline: '연동된 API 조직의 키로 바로 사용',
            spendOrder: '무료 크레딧 먼저 차감 · 결제 수단 불필요 · 매 주기 미사용분 소멸',
            steps: [
              '위 [API 키 발급]에서 연동된 조직(예: Personal)의 Project API 키를 만드세요.',
              '앱·스크립트·자동화 도구에 OPENAI_API_KEY로 넣거나, 코드 없이 [Playground]에서 바로 테스트하세요.',
              '남은 잔액과 만료일은 [크레딧 잔액]에서 확인하세요. (월말 이월 불가)',
            ],
            covers: [
              'Responses · Chat Completions API',
              'Agents API (호스팅 샌드박스 포함)',
              'Decisions · Realtime · Images · 웹/파일 검색',
              'API Platform Playground',
            ],
            excludes: [
              'API 키를 통한 Codex 호출 (공식 제외)',
              'ChatGPT 웹/앱 · 로그인 Codex 개인 한도',
            ],
            snippetLabel: '환경변수 / 커스텀 앱·자동화 연결',
            snippet: 'export OPENAI_API_KEY="sk-proj-..."\n# Python · Node · n8n · 에이전트 스크립트에서 바로 호출',
            actions: [
              { target: 'keys', label: 'API 키 발급' },
              { target: 'balance', label: '크레딧 잔액' },
              { target: 'playground', label: 'Playground' },
            ],
          }
        : {
            headline: 'Spend with an API key from your linked org',
            spendOrder: 'Free credits spend first · no card needed · unused balance expires each cycle',
            steps: [
              'Open [API Keys] above and create a project key inside your linked organization (e.g. Personal).',
              'Export OPENAI_API_KEY for your apps/scripts, or test immediately with no code in [Playground].',
              'Track remaining balance and expiry in [Credit Grants] before your billing cycle ends.',
            ],
            covers: [
              'Responses & Chat Completions API',
              'Agents API (including hosted sandboxes)',
              'Decisions, Realtime, Images & built-in tools',
              'API Platform Playground',
            ],
            excludes: [
              'Codex usage via API keys (excluded)',
              'ChatGPT or signed-in Codex usage limits',
            ],
            snippetLabel: 'Environment / SDK quickstart',
            snippet: 'export OPENAI_API_KEY="sk-proj-..."\n# Use with OpenAI SDK, scripts, or custom agents',
            actions: [
              { target: 'keys', label: 'API Keys' },
              { target: 'balance', label: 'Credit Grants' },
              { target: 'playground', label: 'Playground' },
            ],
          };
    case 'claude_api_credits':
      return ko
        ? {
            headline: '연동된 Claude Console 조직의 키로 바로 사용',
            spendOrder: '프로모션 크레딧 먼저 차감 · 카드 등록 불필요 · 소진 시 중단(구독 추가 청구 없음)',
            steps: [
              '위 [API 키 발급]에서 연동된 Claude Console 조직의 API 키를 생성하세요.',
              'SDK·자동화 또는 터미널에서 ANTHROPIC_API_KEY=... claude -p "..." 로 헤드리스 실행하세요.',
              '남은 잔액과 만료일은 [크레딧 잔액]에서 확인하세요. (매 결제 주기 말 소멸)',
            ],
            covers: [
              'Claude Messages · Message Batches API',
              'claude -p (API 키 지정 헤드리스 실행)',
              'Claude Agent SDK · Managed Agents',
              'Console Playground (코드 없이 테스트)',
            ],
            excludes: [
              '대화형 Claude Code (터미널·IDE·데스크톱·웹)',
              'Claude / Cowork 플랜 초과 사용량',
              'AWS Bedrock · Google Vertex AI · Foundry',
            ],
            snippetLabel: 'claude -p 헤드리스 실행 (API 크레딧 차감)',
            snippet: 'ANTHROPIC_API_KEY="sk-ant-..." claude -p "변경사항을 핵심만 요약해줘"',
            actions: [
              { target: 'keys', label: 'API 키 발급' },
              { target: 'balance', label: '크레딧 잔액' },
              { target: 'playground', label: 'Playground' },
            ],
          }
        : {
            headline: 'Spend with a key from your linked Console org',
            spendOrder: 'Promo credits spend first · no card needed · stops at $0 (never billed to plan)',
            steps: [
              'Open [API Keys] above and create a key inside your linked Claude Console organization.',
              'Use it in your SDK/apps, test in [Playground], or run headless CLI with ANTHROPIC_API_KEY + claude -p.',
              'Check balance and cycle expiry in [Billing] (unused credits expire each billing cycle).',
            ],
            covers: [
              'Claude Messages & Message Batches API',
              'claude -p when run with your org API key',
              'Claude Agent SDK & Managed Agents',
              'Console Playground',
            ],
            excludes: [
              'Interactive Claude Code (CLI / IDE / desktop / web)',
              'Extra usage in Claude, Claude Code, or Cowork',
              'AWS Bedrock, Google Vertex AI, or Foundry',
            ],
            snippetLabel: 'Headless claude -p (uses API credits)',
            snippet: 'ANTHROPIC_API_KEY="sk-ant-..." claude -p "Summarize recent changes"',
            actions: [
              { target: 'keys', label: 'API Keys' },
              { target: 'balance', label: 'Billing' },
              { target: 'playground', label: 'Playground' },
            ],
          };
    case 'google_api_credits':
      return ko
        ? {
            headline: '크레딧이 적용된 Cloud 결제 계정의 프로젝트로 사용',
            spendOrder: '프로모션 크레딧 먼저 차감 · 각 지급분 12개월 유효(매월 누적!) · 선불 계정은 잔액 > $0 유지',
            steps: [
              '위 [API 키 발급]에서 크레딧이 들어간 결제 계정(My Billing Account)에 연결된 프로젝트로 키를 만드세요.',
              'GEMINI_API_KEY로 Gemini API를 호출하거나 [AI Studio] Playground·Build 모드에서 바로 쓰세요.',
              'Gemini API 외에도 Vertex AI · Firebase · Google Cloud · Maps API에 폭넓게 사용할 수 있습니다.',
            ],
            covers: [
              'Gemini API · Google AI Studio (Playground / Build)',
              'Vertex AI · Gemini Enterprise Agent Platform',
              'Firebase · Cloud Run 등 Google Cloud 제품',
              'Google Maps Platform API (12개월 누적 사용)',
            ],
            excludes: [
              '결제 계정이 연결되지 않은 무료(Free) 프로젝트 키',
              '선불(Prepay) 잔액 $0 도달 시 크레딧 차감 일시 정지',
              '여러 구독 크레딧을 한 결제 계정에 합산 불가',
            ],
            snippetLabel: 'Gemini API 환경변수',
            snippet: 'export GEMINI_API_KEY="AIza..."\n# Google GenAI SDK · AI Studio · Vertex AI에서 바로 사용',
            actions: [
              { target: 'keys', label: 'API 키 발급' },
              { target: 'balance', label: 'Cloud 잔액' },
              { target: 'playground', label: 'AI Studio' },
            ],
          }
        : {
            headline: 'Use a project linked to the credited Billing Account',
            spendOrder: 'Promo credits spend first · each monthly grant lasts 12 months (stacks!) · Prepay needs > $0 balance',
            steps: [
              'Open [API Keys] and create/link a key under a Cloud project tied to your credited Billing Account.',
              'Call Gemini API via GEMINI_API_KEY or build directly inside [AI Studio] Playground & Build mode.',
              'Also usable across Vertex AI, Firebase, Google Cloud services, and Google Maps Platform.',
            ],
            covers: [
              'Gemini API & Google AI Studio (Playground / Build)',
              'Vertex AI & Gemini Enterprise Agent Platform',
              'Firebase & Google Cloud services',
              'Google Maps Platform (12-month rolling accumulation)',
            ],
            excludes: [
              'Free-tier projects not attached to the Billing Account',
              'Prepay accounts pause credit draw if prepaid balance hits $0',
              'Cannot stack credits from multiple subscriptions onto one Billing Account',
            ],
            snippetLabel: 'Gemini API environment',
            snippet: 'export GEMINI_API_KEY="AIza..."\n# Use with Google GenAI SDK, AI Studio, or Vertex AI',
            actions: [
              { target: 'keys', label: 'API Keys' },
              { target: 'balance', label: 'Cloud Billing' },
              { target: 'playground', label: 'AI Studio' },
            ],
          };
    default:
      return null;
  }
}

export function perkCategoryLabel(category: string, lang: Lang): string {
  const ko = lang === 'ko';
  switch (category) {
    case 'api_credits':
      return ko ? 'API 크레딧' : 'API Credits';
    case 'storage':
      return ko ? '스토리지' : 'Storage';
    case 'media':
      return ko ? '미디어 · 창작' : 'Media & Creative';
    case 'compute':
      return ko ? '컴퓨트' : 'Compute';
    case 'ecosystem':
      return ko ? '생태계 · 생활' : 'Ecosystem';
    case 'productivity':
      return ko ? '생산성 · 도구' : 'Productivity';
    default:
      return category;
  }
}

export function isSafeHttpsUrl(raw?: string | null): raw is string {
  if (!raw) return false;
  try {
    const u = new URL(raw);
    return (
      u.protocol === 'https:' &&
      !u.username &&
      !u.password &&
      !u.port &&
      ALLOWED_PERK_ACTION_HOSTS.has(u.hostname.toLowerCase())
    );
  } catch {
    return false;
  }
}
