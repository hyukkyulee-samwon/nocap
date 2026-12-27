import { useSyncExternalStore } from 'react';
import type { ProviderKind, PublicAccount, QuotaWindow, Session5hMode } from './types';
import type { Lang } from './i18n';

type WindowKind = 'scoped' | 'session' | 'weekly' | 'other';
/** Quota windows are immutable API rows, so each one is classified once. */
const windowKinds = new WeakMap<QuotaWindow, WindowKind>();
function windowKind(w: QuotaWindow): WindowKind {
  let kind = windowKinds.get(w);
  if (!kind) {
    const id = w.id.toLowerCase();
    kind = /spark|fable|overage_included|sonnet|opus|oauth[ _]apps|cowork/i.test(`${w.id} ${w.label}`) ? 'scoped'
      : id === 'five_hour' || (w.window_seconds !== null && w.window_seconds <= 21600) || /5h|session/i.test(w.label) ? 'session'
      : id === 'seven_day' || (w.window_seconds !== null && w.window_seconds >= 86400) || /weekly|7d/i.test(w.label) ? 'weekly'
      : 'other';
    windowKinds.set(w, kind);
  }
  return kind;
}

export function isScopedSecondaryWindow(w: QuotaWindow): boolean {
  return windowKind(w) === 'scoped';
}

export function is5hSessionWindow(w: QuotaWindow): boolean {
  return windowKind(w) === 'session';
}

export function isAggregateWeeklyWindow(w: QuotaWindow): boolean {
  return windowKind(w) === 'weekly';
}

const EXTRA_USAGE_RE = /^claude-extra-usage$|extra usage/i;
const DISPLAY_SECONDARY_RE = /spark|fable|overage_included|sonnet|opus|haiku|oauth[ _]apps|cowork|claude|3p|gpt-oss/i;
const AGY_GROUP_RE = /^agy-(\d+)-\d+-/i;
const CODEX_ADD_RE = /^codex-add-(\d+)-/i;
const PAREN_CADENCE_SUFFIX_RE = /[\s\-_:/·]*\((?:5h|7d|5[- ]hour|7[- ]day|session|weekly)\)[\s\-_:/·]*$/i;
const WORD_CADENCE_SUFFIX_RE = /(^|[\s\-_:/·)])(?:five_hour|seven_day|5[-_ ]hour|7[-_ ]day|session|weekly|5h|7d)[\s\-_:/·]*$/i;
const LEADING_ID_CADENCE_RE = /^(?:five[_-]hour|seven[_-]day|session|weekly)[_-]+/i;

export function has5hShape(w: QuotaWindow): boolean {
  return /^five_hour$/i.test(w.id) || (w.window_seconds !== null && w.window_seconds <= 21600) || /5h|session/i.test(w.label);
}

export function hasWeeklyShape(w: QuotaWindow): boolean {
  return /^seven_day$/i.test(w.id) || (w.window_seconds !== null && w.window_seconds >= 86400) || /weekly|7d/i.test(w.label);
}

// Keep model-specific limits and the two independent Antigravity pools separate.
export function quotaPool(account: Pick<PublicAccount, 'provider' | 'windows'>, weeklyOnly: boolean, threshold?: number, now?: number, model?: string | null): { pool?: string; windows: QuotaWindow[] } {
  const text = (w: QuotaWindow) => `${w.id} ${w.label}`;
  const windows = account.windows.filter(w => !(weeklyOnly && has5hShape(w)) && !EXTRA_USAGE_RE.test(w.id) && !EXTRA_USAGE_RE.test(w.label));
  const primary = (w: QuotaWindow) => is5hSessionWindow(w) || isAggregateWeeklyWindow(w);
  const scope = (name: string) => name.toLowerCase().replace('overage_included', 'fable').match(/sonnet|opus|haiku|fable/)?.[0];
  if (account.provider === 'claude') {
    const tag = scope(model ?? '');
    return { windows: windows.filter(w => scope(text(w)) ? scope(text(w)) === tag : primary(w)) };
  }
  if (account.provider === 'codex') {
    return { windows: windows.filter(w => /spark/i.test(model ?? '') ? /spark/i.test(text(w)) : !w.id.startsWith('codex-add-') && primary(w)) };
  }

  const family = (name: string) => /gemini/i.test(name) ? 'Gemini' : /claude|3p/i.test(name) || scope(name) ? 'Claude' : undefined;
  const bucket = (pool: string) => {
    const meters = windows.filter(w => family(text(w)) === pool);
    const useModels = !meters.some(has5hShape);
    return { pool, windows: meters.filter(w => model || has5hShape(w) || hasWeeklyShape(w) || (useModels && w.window_seconds == null)) };
  };
  const requested = model && family(model);
  if (requested) return bucket(requested);
  const pools = [bucket('Gemini'), bucket('Claude')].filter(p => p.windows.length);
  const rank = (p: typeof pools[number]) => {
    const values = p.windows.map(w => {
      const n = w.remaining_percent;
      if (now != null && isWindowResetElapsed(w, now)) return threshold == null ? 100 : n != null && n >= 99 ? n : null;
      return n;
    });
    const lowest = Math.min(...values.map(n => n == null || !Number.isFinite(n) ? Infinity : n > 0 && n < 1 ? 1 : Math.round(n)));
    const limit = threshold ?? 1;
    if (lowest <= limit) return 2 + limit - lowest;
    return values.every(Number.isFinite) ? 0 : 1;
  };
  return pools.sort((a, b) => rank(a) - rank(b))[0] ?? { windows: windows.filter(primary) };
}

function windowCadenceRank(w: QuotaWindow): number {
  if (w.window_seconds !== null) {
    return w.window_seconds <= 21600 ? 0 : w.window_seconds >= 86400 ? 2 : 1;
  }
  return has5hShape(w) ? 0 : hasWeeklyShape(w) ? 2 : 3;
}

function stripTrailingCadence(raw: string): string {
  let cur = raw.trim().replace(/^[\-_:/·]+|[\-_:/·]+$/g, '');
  while (cur) {
    const next = cur
      .replace(PAREN_CADENCE_SUFFIX_RE, '')
      .replace(WORD_CADENCE_SUFFIX_RE, (_, sep: string) => (sep === ')' ? ')' : ''))
      .trim()
      .replace(/[\-_:/·]+$/g, '');
    if (next === cur) break;
    cur = next;
  }
  return cur.toLowerCase();
}

/**
 * Canonical quota window display ordering:
 * - Primary `5h` before primary aggregate `7d`
 * - Scoped/secondary windows stay after primary windows in first-seen family order,
 *   with `5h`/session before `7d`/weekly within each family.
 */
export function orderQuotaWindows(windows: readonly QuotaWindow[]): QuotaWindow[] {
  if (windows.length <= 1) return windows.slice();
  const families = new Map<string, number>();
  const keys = windows.map((w, idx) => {
    const cadence = windowCadenceRank(w);
    if (EXTRA_USAGE_RE.test(w.id) || EXTRA_USAGE_RE.test(w.label)) {
      return { tier: 2, fam: 0, cadence, idx };
    }
    const agyMatch = AGY_GROUP_RE.exec(w.id);
    const agySecondary = agyMatch !== null && Number(agyMatch[1]) > 0 && !/gemini/i.test(`${w.id} ${w.label}`);
    const isSecondary = DISPLAY_SECONDARY_RE.test(`${w.id} ${w.label}`) || /^codex-add-/i.test(w.id) || agySecondary;
    if (!isSecondary && (is5hSessionWindow(w) || isAggregateWeeklyWindow(w))) {
      return { tier: 0, fam: 0, cadence, idx };
    }
    const strippedLabel = stripTrailingCadence(w.label);
    const codexAddMatch = CODEX_ADD_RE.exec(w.id);
    const famKey = agyMatch ? `agy:${Number(agyMatch[1])}`
      : codexAddMatch ? `codex-add:${Number(codexAddMatch[1])}`
      : strippedLabel ? `lbl:${strippedLabel}`
      : `id:${stripTrailingCadence(w.id.replace(LEADING_ID_CADENCE_RE, ''))}`;
    let fam = families.get(famKey);
    if (fam === undefined) {
      fam = families.size;
      families.set(famKey, fam);
    }
    return { tier: 1, fam, cadence, idx };
  });
  return keys
    .slice()
    .sort((a, b) => (a.tier - b.tier) || (a.fam - b.fam) || (a.cadence - b.cadence) || (a.idx - b.idx))
    .map(k => windows[k.idx]);
}

export function isWeeklyOnlyManualPlan(provider: ProviderKind, plan: string): boolean {
  return (provider === 'claude' && /ultra/i.test(plan)) ||
    (provider === 'codex' && /^(?:chatgpt\s+|codex\s+)?pro(?:\s+max)?$/i.test(plan.trim()));
}

/** What the server decides once a manual account's plan becomes `plan` (AccountRecord::session_5h_mode in src/models.rs). */
export function changedPlanIsWeeklyOnly(account: Pick<PublicAccount, 'provider' | 'windows'>, plan: string): boolean {
  const name = plan.trim().toLowerCase().replaceAll('×', 'x');
  if (account.provider === 'claude' && name.includes('ultra')) return true;
  if (account.windows.some(is5hSessionWindow) || !account.windows.some(isAggregateWeeklyWindow)) return false;
  if (account.provider === 'claude') return /20x|200/.test(name);
  return account.provider === 'codex' && !name.includes('plus')
    && (/promax|pro[ _]max|500|200|codex pro/.test(name) || /^pro(?: |$)| pro$/.test(name));
}

export function resolveSession5hMode(
  acc: Pick<PublicAccount, 'provider' | 'plan' | 'billing' | 'windows' | 'session_5h_mode' | 'last_error'>,
): Session5hMode {
  if (acc.session_5h_mode != null) return acc.session_5h_mode;
  if (acc.windows.some(w => w.id !== 'manual-session' && is5hSessionWindow(w))) return 'capped';
  if (acc.provider === 'claude' && [acc.plan, acc.billing.plan_name].some(p => p && isWeeklyOnlyManualPlan('claude', p))) return 'weekly_only';
  if (acc.provider === 'codex' && acc.windows.some(isAggregateWeeklyWindow) && !acc.windows.some(is5hSessionWindow)) return 'weekly_only';
  return 'unknown';
}

/** Same rule as `is_auth_error` in src/models.rs: the saved login stopped working, not a busy or unreachable server. */
export function isAuthError(error: string | null | undefined): boolean {
  return !!error && !/429|too many requests|rate limit/i.test(error)
    && !/http 5|시간이 초과|연결할 수 없습니다|timed out|timeout|connection refused|dns error/i.test(error)
    && /401|403|토큰|refresh|unauthorized/i.test(error);
}

/** View-only: the window's reset time has passed, so its last polled reading predates the reset. */
export function isWindowResetElapsed(w: QuotaWindow, nowMs: number): boolean {
  if (!w.resets_at) return false;
  const at = Date.parse(w.resets_at);
  return Number.isFinite(at) && at <= nowMs;
}

/** With `nowMs`, a depleted weekly window whose reset time has passed no longer blocks (its 0% is pre-reset). */
export function hasAccountWeeklyRoom(acc: Pick<PublicAccount, 'provider' | 'windows'>, targetWindow: QuotaWindow, nowMs?: number): boolean {
  const pool = /3p|claude/i;
  return !acc.windows.some(w => isAggregateWeeklyWindow(w) && w.remaining_percent !== null && w.remaining_percent <= 1 &&
    !(nowMs !== undefined && isWindowResetElapsed(w, nowMs)) &&
    (acc.provider !== 'antigravity' || pool.test(w.label) === pool.test(targetWindow.label)));
}

const IANA_SHORT_TZ: Record<string, string> = {
  'Asia/Seoul': 'KST', 'Asia/Tokyo': 'JST', 'Asia/Shanghai': 'CST', 'Asia/Chongqing': 'CST', 'Asia/Harbin': 'CST',
  'Asia/Taipei': 'CST', 'Asia/Hong_Kong': 'HKT', 'Asia/Singapore': 'SGT', 'Asia/Kuala_Lumpur': 'MYT', 'Asia/Manila': 'PHT',
  'Asia/Bangkok': 'ICT', 'Asia/Ho_Chi_Minh': 'ICT', 'Asia/Jakarta': 'WIB', 'Asia/Kolkata': 'IST', 'Asia/Calcutta': 'IST',
  'Asia/Dubai': 'GST',
};

const zoneNames = new Map<string, string>();
let localZone: string | undefined;
export function shortTimeZoneName(date: Date, zone: string, offsetMinutes: number): string {
  if (IANA_SHORT_TZ[zone]) return IANA_SHORT_TZ[zone];
  const key = `${zone}:${offsetMinutes}`;
  const cached = zoneNames.get(key);
  if (cached) return cached;
  const name = new Intl.DateTimeFormat('en-US', { timeZone: zone, timeZoneName: 'short' })
    .formatToParts(date).find(p => p.type === 'timeZoneName')?.value || zone || 'Local';
  zoneNames.set(key, name);
  return name;
}

export function getLocalTimeZoneShort(date = new Date()): string {
  try {
    localZone ??= Intl.DateTimeFormat().resolvedOptions().timeZone;
    return shortTimeZoneName(date, localZone, date.getTimezoneOffset());
  } catch { return 'Local'; }
}

const ko = (lang: Lang) => lang === 'ko';
const fmtCache = new Map<string, Intl.DateTimeFormat>();
function dtf(lang: Lang, calendarOnly: boolean): Intl.DateTimeFormat {
  const key = `${lang}${calendarOnly}`;
  let f = fmtCache.get(key);
  if (!f) {
    f = new Intl.DateTimeFormat(ko(lang) ? 'ko-KR' : 'en-US', {
      month: ko(lang) ? 'numeric' : 'short', day: 'numeric', weekday: 'short',
      ...(calendarOnly ? {} : { hour: '2-digit', minute: '2-digit', hour12: false }),
    });
    fmtCache.set(key, f);
  }
  return f;
}

export function formatCountdown(iso: string | null | undefined, lang: Lang = 'en', now = Date.now()): string {
  if (!iso) return '—';
  const diffMs = new Date(iso).getTime() - now;
  if (Number.isNaN(diffMs)) return '—';
  const k = ko(lang);
  if (diffMs <= 0) return k ? '곧 리셋' : 'Resetting';
  const total = Math.floor(diffMs / 60000);
  if (total < 1) return k ? '1분 미만' : '<1m';
  const d = Math.floor(total / 1440), h = Math.floor((total % 1440) / 60), m = total % 60;
  if (d > 0) return k ? `${d}일 ${h}시간` : `${d}d ${h}h`;
  if (h > 0) return k ? `${h}시간 ${m}분` : `${h}h ${m}m`;
  return k ? `${m}분` : `${m}m`;
}

export function formatShortDate(iso: string | null | undefined, lang: Lang = 'en', showTz = false): string {
  if (!iso) return '—';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const s = dtf(lang, false).format(d);
  return showTz ? `${s} ${getLocalTimeZoneShort(d)}` : s;
}

export function formatCalendarDate(iso: string | null | undefined, lang: Lang = 'en'): string {
  if (!iso) return '—';
  const [y, m, d] = iso.slice(0, 10).split('-').map(Number);
  return !y || !m || !d ? iso : dtf(lang, true).format(new Date(y, m - 1, d));
}

export function formatRelativeTime(iso: string | null | undefined, lang: Lang = 'en', now = Date.now()): string {
  const k = ko(lang);
  if (!iso) return k ? '미동기화' : 'Not synced';
  const sec = Math.floor((now - new Date(iso).getTime()) / 1000);
  if (Number.isNaN(sec) || sec < 60) return k ? (sec < 0 || Number.isNaN(sec) ? '방금' : '방금 전') : 'just now';
  const mins = Math.floor(sec / 60), hrs = Math.floor(mins / 60);
  if (mins < 60) return k ? `${mins}분 전` : `${mins}m ago`;
  if (hrs < 24) return k ? `${hrs}시간 전` : `${hrs}h ago`;
  return k ? `${Math.floor(hrs / 24)}일 전` : `${Math.floor(hrs / 24)}d ago`;
}

export function privateChatTitle(providerName: string, ko: boolean) {
  return ko ? `${providerName} 대화` : `${providerName} chat`;
}

const ALIAS_WORDS = ['work', 'personal', 'studio', 'dev', 'main', 'team', 'lab', 'ops', 'home', 'desk', 'pixel', 'cloud', 'north', 'river', 'maple', 'orbit'];
const ALIAS_RE = new RegExp(`^(?:Account #\\d\\d|(?:${ALIAS_WORDS.join('|')})\\d\\d@example\\.com)$`);
const pad2 = (n: number) => String(n).padStart(2, '0');
/** Deterministic placeholder that leaks zero characters of the real email/label. */
export function maskIdentity(text: string | null | undefined, privacy: boolean): string {
  if (!text) return '';
  if (!privacy || ALIAS_RE.test(text)) return text; // masking twice keeps the same alias
  let hash = 0;
  for (let i = 0; i < text.length; i++) hash = (hash * 31 + text.charCodeAt(i)) >>> 0;
  hash = Math.imul(hash ^ (hash >>> 16), 0x45d9f3b);
  hash = (hash ^ (hash >>> 16)) >>> 0;
  return text.includes('@')
    ? `${ALIAS_WORDS[hash % 16]}${pad2((hash >>> 4) % 100)}@example.com`
    : `Account #${pad2((hash % 32) + 1)}`;
}

export function formatTokens(tokens: number | null | undefined): string {
  if (tokens == null) return '—';
  if (tokens >= 999_500_000) return `${(tokens / 1e9).toFixed(1)}B`;
  if (tokens >= 999_500) return `${Math.round(tokens / 1e6)}M`;
  if (tokens >= 1_000) return `${Math.round(tokens / 1e3)}K`;
  return `${tokens}`;
}

const usdFormat = new Intl.NumberFormat('en-US', { maximumFractionDigits: 2 });
export function formatMoney(amount: number, currency: string | null | undefined): string {
  return currency === 'KRW' || currency === '₩'
    ? `₩${Math.round(amount).toLocaleString('ko-KR')}`
    : `$${usdFormat.format(amount)}`;
}

/** The one place provider accent colours live; components derive tints via `--accent`. */
export const providerAccent: Record<ProviderKind, string> = {
  codex: 'var(--provider-codex)',
  claude: 'var(--provider-claude)',
  antigravity: 'var(--provider-antigravity)',
};

/** 5-step colour saturation (%) for Timeline bars. */
export const TIMELINE_HEAT_STEPS = [14, 30, 50, 74, 92] as const;

/** Remaining cycle time (%) for a weekly quota window — drives the LedMeter pace pin. */
export function computeWindowPacePin(w?: QuotaWindow): number | null {
  if (!w || !isAggregateWeeklyWindow(w) || !w.resets_at) return null;
  const totalSec = w.window_seconds && w.window_seconds >= 86400 ? w.window_seconds : 7 * 86400;
  const remSec = (Date.parse(w.resets_at) - Date.now()) / 1000;
  return Number.isFinite(remSec) && remSec > 0 && remSec < totalSec ? Math.max(0.5, Math.min(99.5, Math.round((remSec / totalSec) * 100))) : null;
}

/** Shared 0..4 heat level from advisor burn_score, floored at 2 for urgent markers. */
export function computeHeatLevel(burnScore: number, hasUrgentMarker: boolean): 0 | 1 | 2 | 3 | 4 {
  const level = burnScore >= 65 ? 4 : burnScore >= 48 ? 3 : burnScore >= 32 ? 2 : burnScore >= 20 ? 1 : 0;
  return hasUrgentMarker && level < 2 ? 2 : level;
}

const DEADLINE_REASON: Record<string, [string, string]> = {
  banked_expiry: ['리셋권 만료', 'reset expiry'],
  banked_and_weekly: ['리셋권+주간', 'reset+weekly'],
  subscription_end: ['구독 종료', 'sub end'],
  credit_expiry: ['크레딧 만료', 'credit expiry'],
  weekly_reset: ['주간 리셋', 'weekly reset'],
};
export function formatBurnDeadlineReason(kind: string | null | undefined, lang: Lang): string {
  const pair = kind ? DEADLINE_REASON[kind] : undefined;
  return pair ? pair[ko(lang) ? 0 : 1] : '';
}

const PROVIDER_NAMES: Record<ProviderKind, [string, string]> = {
  antigravity: ['Antigravity', 'AGY'], codex: ['Codex', 'CDX'], claude: ['Claude', 'CLD'],
};
export function providerMeta(provider: ProviderKind) {
  const [name, short] = PROVIDER_NAMES[provider];
  return { dotColor: providerAccent[provider], name, short };
}

export interface FriendlyError { title: string; hint?: string; isNetwork: boolean }

type ErrorRule = [RegExp, boolean, string, string, string, string];
const SIGN_IN_EXPIRED: ErrorRule = [
  /http 401|401 unauthorized|재로그인/i, false, '로그인 인증이 만료되었습니다', 'Sign-in session expired',
  '해당 앱에 다시 로그인한 뒤 [로컬 감지] 또는 계정을 재연결해 주세요.', 'Sign in again in the app, then run Discover Local or reconnect the account.',
];
const ERROR_RULES: ErrorRule[] = [
  [/^No compatible download for this Mac\./, false, '이 Mac과 호환되는 다운로드 파일이 없습니다', 'No compatible download for this Mac',
    '새 버전의 macOS 파일이 올라오면 다시 확인해 주세요.', 'Check again when a compatible macOS build is available.'],
  [/timed out|timeout|응답 시간이 초과/i, true, '서버 응답 시간이 초과되었습니다', 'Connection timed out',
    '인터넷 연결이나 VPN 상태를 확인한 뒤 다시 시도해 주세요.', 'Check your internet connection or VPN and try again.'],
  [/error sending request|dns error|failed to lookup address|connection refused|connection reset|network is unreachable|failed to fetch|networkerror|서버에 연결할 수 없습니다/i,
    true, '인터넷 연결을 확인해 주세요', 'Check your internet connection',
    '서버에 연결하지 못했습니다. Wi-Fi · 네트워크 · VPN 상태를 확인한 뒤 다시 시도해 주세요.', 'Could not reach the server. Check your Wi-Fi, network, or VPN and retry.'],
  SIGN_IN_EXPIRED,
  [/http 429|too many requests/i, false, '요청 한도를 잠시 초과했습니다 (429)', 'Rate limited (429)',
    '잠시 후 다시 새로고침해 주세요.', 'Too many requests — please retry in a moment.'],
  [/http 5[02][0-9]/i, false, '서비스 서버 일시 장애', 'Upstream server temporarily unavailable',
    '상대방 서버가 일시적으로 응답하지 않습니다. 잠시 후 다시 시도해 주세요.', 'The provider returned a temporary server error. Please retry shortly.'],
];
function friendlyError([, isNetwork, tk, te, hk, he]: ErrorRule, lang: Lang): FriendlyError {
  return ko(lang) ? { isNetwork, title: tk, hint: hk } : { isNetwork, title: te, hint: he };
}
/** Translates raw Rust/reqwest/HTTP errors into clear Korean or English messages. */
export function formatUserFriendlyError(raw: string, lang: Lang): FriendlyError {
  const rule = ERROR_RULES.find(([re]) => re.test(raw));
  return rule ? friendlyError(rule, lang) : { isNetwork: false, title: raw };
}

export function formatAccountError(raw: string, lang: Lang): FriendlyError {
  return /토큰 갱신 거부 \(HTTP 400\b|OAuth 토큰이 없습니다|Claude API HTTP 403\b/i.test(raw)
    ? friendlyError(SIGN_IN_EXPIRED, lang) : formatUserFriendlyError(raw, lang);
}

// ── Shared clock ────────────────────────────────────────────────────────────
// One interval per cadence for the whole app; only the leaf components that
// read `useNow` re-render on a tick, and ticks pause while the tab is hidden.
const tickers = new Map<number, ReturnType<typeof createTicker>>();
const hidden = () => typeof document !== 'undefined' && document.visibilityState === 'hidden';

function createTicker(ms: number) {
  let now = Date.now(), id: ReturnType<typeof setInterval> | undefined;
  const subs = new Set<() => void>();
  const emit = () => { now = Date.now(); subs.forEach(fn => fn()); };
  const subscribe = (fn: () => void) => {
    if (!subs.size) {
      now = Date.now();
      id = setInterval(() => { if (!hidden()) emit(); }, ms);
    }
    subs.add(fn);
    return () => { if (subs.delete(fn) && !subs.size) clearInterval(id); };
  };
  return { subscribe, getSnapshot: () => now, emit };
}
export function ticker(ms: number) {
  let t = tickers.get(ms);
  if (!t) tickers.set(ms, (t = createTicker(ms)));
  return t;
}
if (typeof document !== 'undefined') {
  document.addEventListener('visibilitychange', () => { if (!hidden()) tickers.forEach(t => t.emit()); });
}

/** Current time (ms), refreshed every `ms` while the tab is visible. */
export function useNow(ms = 60_000): number {
  const { subscribe, getSnapshot } = ticker(ms);
  return useSyncExternalStore(subscribe, getSnapshot);
}

/** Leaf countdown text: the only thing that re-renders on each tick. */
export function Countdown({ iso, lang, tickMs = 30_000 }: { iso: string | null | undefined; lang: Lang; tickMs?: number }) {
  return formatCountdown(iso, lang, useNow(tickMs));
}

/** Leaf relative-time text ("3m ago"). */
export function RelativeTime({ iso, lang }: { iso: string | null | undefined; lang: Lang }) {
  return formatRelativeTime(iso, lang, useNow(30_000));
}
