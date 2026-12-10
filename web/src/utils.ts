import type { ProviderKind, PublicAccount, QuotaWindow, Session5hMode } from './types';
import type { Lang } from './i18n';

export function isScopedSecondaryWindow(w: QuotaWindow): boolean {
  return /spark|fable|overage_included|sonnet|opus|oauth[ _]apps|cowork/i.test(`${w.id} ${w.label}`);
}

export function is5hSessionWindow(w: QuotaWindow): boolean {
  return !isScopedSecondaryWindow(w) && (
    w.id.toLowerCase() === 'five_hour' ||
    (w.window_seconds !== null && w.window_seconds <= 21600) ||
    /5h|session/i.test(w.label)
  );
}

export function isAggregateWeeklyWindow(w: QuotaWindow): boolean {
  return !isScopedSecondaryWindow(w) && !is5hSessionWindow(w) && (
    w.id.toLowerCase() === 'seven_day' ||
    (w.window_seconds !== null && w.window_seconds >= 86400) ||
    /weekly|7d/i.test(w.label)
  );
}

export function isWeeklyOnlyManualPlan(provider: ProviderKind, plan: string): boolean {
  return (provider === 'claude' && /ultra/i.test(plan)) ||
    (provider === 'codex' && /^(?:chatgpt\s+|codex\s+)?pro(?:\s+max)?$/i.test(plan.trim()));
}

export function resolveSession5hMode(
  acc: Pick<PublicAccount, 'provider' | 'plan' | 'billing' | 'windows' | 'session_5h_mode' | 'last_error'>,
): Session5hMode {
  if (acc.session_5h_mode != null) return acc.session_5h_mode;
  if (acc.windows.some(w => w.id !== 'manual-session' && is5hSessionWindow(w))) return 'capped';
  if (acc.provider === 'claude' && [acc.plan, acc.billing.plan_name].some(plan =>
    plan && isWeeklyOnlyManualPlan('claude', plan))) return 'weekly_only';
  if (acc.provider === 'codex' && acc.windows.some(isAggregateWeeklyWindow) &&
      !acc.windows.some(is5hSessionWindow)) return 'weekly_only';
  return 'unknown';
}

export function hasAccountWeeklyRoom(
  acc: Pick<PublicAccount, 'provider' | 'windows'>,
  targetWindow: QuotaWindow,
): boolean {
  const thirdPartyPool = /3p|claude/i;
  return !acc.windows.some(w => isAggregateWeeklyWindow(w) &&
    w.remaining_percent !== null && w.remaining_percent <= 1 &&
    (acc.provider !== 'antigravity' || thirdPartyPool.test(w.label) === thirdPartyPool.test(targetWindow.label)));
}

const IANA_SHORT_TZ: Record<string, string> = {
  'Asia/Seoul': 'KST',
  'Asia/Tokyo': 'JST',
  'Asia/Shanghai': 'CST',
  'Asia/Chongqing': 'CST',
  'Asia/Harbin': 'CST',
  'Asia/Taipei': 'CST',
  'Asia/Hong_Kong': 'HKT',
  'Asia/Singapore': 'SGT',
  'Asia/Kuala_Lumpur': 'MYT',
  'Asia/Manila': 'PHT',
  'Asia/Bangkok': 'ICT',
  'Asia/Ho_Chi_Minh': 'ICT',
  'Asia/Jakarta': 'WIB',
  'Asia/Kolkata': 'IST',
  'Asia/Calcutta': 'IST',
  'Asia/Dubai': 'GST',
};

export function getLocalTimeZoneShort(): string {
  try {
    const iana = Intl.DateTimeFormat().resolvedOptions().timeZone;
    if (iana && IANA_SHORT_TZ[iana]) {
      return IANA_SHORT_TZ[iana];
    }
  } catch {
    // continue to Intl short name
  }
  try {
    const parts = new Intl.DateTimeFormat('en-US', { timeZoneName: 'short' }).formatToParts(
      new Date(),
    );
    const tz = parts.find((p) => p.type === 'timeZoneName')?.value;
    if (tz) return tz;
  } catch {
    // fallback below
  }
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || 'Local';
  } catch {
    return 'Local';
  }
}

export function formatCountdown(iso: string | null | undefined, lang: Lang = 'en'): string {
  if (!iso) return '—';
  const diffMs = new Date(iso).getTime() - Date.now();
  if (Number.isNaN(diffMs)) return '—';
  if (diffMs <= 0) return lang === 'ko' ? '곧 리셋' : 'Resetting';
  const totalMins = Math.floor(diffMs / 60000);
  if (totalMins < 1) return lang === 'ko' ? '1분 미만' : '<1m';
  const days = Math.floor(totalMins / 1440);
  const hours = Math.floor((totalMins % 1440) / 60);
  const mins = totalMins % 60;
  if (lang === 'ko') {
    if (days > 0) return `${days}일 ${hours}시간`;
    if (hours > 0) return `${hours}시간 ${mins}분`;
    return `${mins}분`;
  }
  if (days > 0) return `${days}d ${hours}h`;
  if (hours > 0) return `${hours}h ${mins}m`;
  return `${mins}m`;
}

export function formatShortDate(
  iso: string | null | undefined,
  lang: Lang = 'en',
  showTz = false,
): string {
  if (!iso) return '—';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const opts: Intl.DateTimeFormatOptions = {
    month: lang === 'ko' ? 'numeric' : 'short',
    day: 'numeric',
    weekday: 'short',
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
  };
  const formatted = d.toLocaleString(lang === 'ko' ? 'ko-KR' : 'en-US', opts);
  return showTz ? `${formatted} ${getLocalTimeZoneShort()}` : formatted;
}

export function formatCalendarDate(iso: string | null | undefined, lang: Lang = 'en'): string {
  if (!iso) return '—';
  const raw = iso.slice(0, 10);
  const [y, m, d] = raw.split('-').map(Number);
  if (!y || !m || !d) return iso;
  const local = new Date(y, m - 1, d);
  return local.toLocaleDateString(lang === 'ko' ? 'ko-KR' : 'en-US', {
    month: lang === 'ko' ? 'numeric' : 'short',
    day: 'numeric',
    weekday: 'short',
  });
}

export function formatRelativeTime(iso: string | null | undefined, lang: Lang = 'en'): string {
  if (!iso) return lang === 'ko' ? '미동기화' : 'Not synced';
  const diffSec = Math.floor((Date.now() - new Date(iso).getTime()) / 1000);
  if (Number.isNaN(diffSec) || diffSec < 0) return lang === 'ko' ? '방금' : 'just now';
  if (diffSec < 60) return lang === 'ko' ? '방금 전' : 'just now';
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return lang === 'ko' ? `${mins}분 전` : `${mins}m ago`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return lang === 'ko' ? `${hrs}시간 전` : `${hrs}h ago`;
  return lang === 'ko' ? `${Math.floor(hrs / 24)}일 전` : `${Math.floor(hrs / 24)}d ago`;
}

export function maskIdentity(text: string | null | undefined, privacy: boolean): string {
  if (!text) return '';
  if (!privacy) return text;
  let hash = 0;
  for (let i = 0; i < text.length; i++) {
    hash = (hash * 31 + text.charCodeAt(i)) >>> 0;
  }
  if (text.includes('@')) {
    // Deterministic 100% anonymous placeholder — zero characters of real email or domain
    const aliases = [
      'work@example.com',
      'personal@example.com',
      'studio@example.com',
      'dev@example.com',
      'main@example.com',
    ];
    return aliases[hash % aliases.length];
  }
  const labelAliases = ['Account #1', 'Account #2', 'Account #3', 'Account #4', 'Account #5'];
  return labelAliases[hash % labelAliases.length];
}

export function formatTokens(tokens: number | null | undefined): string {
  if (tokens === null || tokens === undefined) return '—';
  if (tokens >= 999_500_000) return `${(tokens / 1_000_000_000).toFixed(1)}B`;
  if (tokens >= 999_500) return `${Math.round(tokens / 1_000_000)}M`;
  if (tokens >= 1_000) return `${Math.round(tokens / 1_000)}K`;
  return `${tokens}`;
}

export function formatMoney(amount: number, currency: string | null | undefined): string {
  if (currency === 'KRW' || currency === '₩') {
    return `₩${Math.round(amount).toLocaleString('ko-KR')}`;
  }
  return `$${amount.toLocaleString('en-US', { maximumFractionDigits: 2 })}`;
}

// The one place provider accent colours are defined. Component styles derive
// their tints from these through the `--accent` custom property.
export const providerAccent: Record<ProviderKind, string> = {
  codex: '#10b981',
  claude: '#c77750',
  antigravity: '#6366f1',
};

/** 5-step color saturation (%) for Timeline bars & card accent stripes */
export const TIMELINE_HEAT_STEPS = [14, 30, 50, 74, 92] as const;

/** 5-step color saturation (%) for thin Bento card progress bars so calm tiers stay crisp */
export const CARD_BAR_HEAT_STEPS = [38, 54, 70, 86, 100] as const;

/** Shared 0..4 priority heat level from advisor burn_score with a 3/5 floor for urgent markers */
export function computeHeatLevel(
  burnScore: number,
  hasUrgentMarker: boolean,
): 0 | 1 | 2 | 3 | 4 {
  let level: 0 | 1 | 2 | 3 | 4 =
    burnScore >= 65 ? 4 : burnScore >= 48 ? 3 : burnScore >= 32 ? 2 : burnScore >= 20 ? 1 : 0;
  if (hasUrgentMarker && level < 2) {
    level = 2;
  }
  return level;
}

export function formatBurnDeadlineReason(
  kind: string | null | undefined,
  lang: Lang,
): string {
  const ko = lang === 'ko';
  switch (kind) {
    case 'banked_expiry':
      return ko ? '리셋권 만료' : 'reset expiry';
    case 'banked_and_weekly':
      return ko ? '리셋권+주간' : 'reset+weekly';
    case 'subscription_end':
      return ko ? '구독 종료' : 'sub end';
    case 'credit_expiry':
      return ko ? '크레딧 만료' : 'credit expiry';
    case 'weekly_reset':
      return ko ? '주간 리셋' : 'weekly reset';
    default:
      return '';
  }
}

export function providerMeta(provider: ProviderKind) {
  const dotColor = providerAccent[provider];
  switch (provider) {
    case 'antigravity':
      return { dotColor, name: 'Antigravity', short: 'AGY' };
    case 'codex':
      return { dotColor, name: 'Codex', short: 'CDX' };
    case 'claude':
      return { dotColor, name: 'Claude', short: 'CLD' };
  }
}

export interface FriendlyError {
  title: string;
  hint?: string;
  isNetwork: boolean;
}

/**
 * Translates raw Rust/reqwest/HTTP errors (including cached store.json errors) into
 * clear, user-friendly messages in Korean or English.
 */
export function formatUserFriendlyError(raw: string, lang: Lang): FriendlyError {
  const ko = lang === 'ko';
  const lower = raw.toLowerCase();

  if (
    lower.includes('timed out') ||
    lower.includes('timeout') ||
    raw.includes('응답 시간이 초과')
  ) {
    return {
      isNetwork: true,
      title: ko ? '서버 응답 시간이 초과되었습니다' : 'Connection timed out',
      hint: ko
        ? '인터넷 연결이나 VPN 상태를 확인한 뒤 다시 시도해 주세요.'
        : 'Check your internet connection or VPN and try again.',
    };
  }

  if (
    lower.includes('error sending request') ||
    lower.includes('dns error') ||
    lower.includes('failed to lookup address') ||
    lower.includes('connection refused') ||
    lower.includes('connection reset') ||
    lower.includes('network is unreachable') ||
    lower.includes('failed to fetch') ||
    lower.includes('networkerror') ||
    raw.includes('서버에 연결할 수 없습니다')
  ) {
    return {
      isNetwork: true,
      title: ko ? '인터넷 연결을 확인해 주세요' : 'Check your internet connection',
      hint: ko
        ? '서버에 연결하지 못했습니다. Wi-Fi · 네트워크 · VPN 상태를 확인한 뒤 다시 시도해 주세요.'
        : 'Could not reach the server. Check your Wi-Fi, network, or VPN and retry.',
    };
  }

  if (lower.includes('http 401') || lower.includes('401 unauthorized') || raw.includes('재로그인')) {
    return {
      isNetwork: false,
      title: ko ? '로그인 인증이 만료되었습니다' : 'Sign-in session expired',
      hint: ko
        ? '해당 앱에 다시 로그인한 뒤 [로컬 감지] 또는 계정을 재연결해 주세요.'
        : 'Sign in again in the app, then run Discover Local or reconnect the account.',
    };
  }

  if (lower.includes('http 429') || lower.includes('too many requests')) {
    return {
      isNetwork: false,
      title: ko ? '요청 한도를 잠시 초과했습니다 (429)' : 'Rate limited (429)',
      hint: ko
        ? '잠시 후 다시 새로고침해 주세요.'
        : 'Too many requests — please retry in a moment.',
    };
  }

  if (/http 50[0-9]|http 52[0-9]/i.test(raw)) {
    return {
      isNetwork: false,
      title: ko ? '서비스 서버 일시 장애' : 'Upstream server temporarily unavailable',
      hint: ko
        ? '상대방 서버가 일시적으로 응답하지 않습니다. 잠시 후 다시 시도해 주세요.'
        : 'The provider returned a temporary server error. Please retry shortly.',
    };
  }

  return {
    isNetwork: false,
    title: raw,
  };
}
