import { memo, useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import {
  Activity, AlertCircle, AppWindow, ArrowLeftRight, ChevronDown, ChevronUp, CreditCard, ExternalLink, KeyRound,
  Loader2, LoaderCircle, MoreHorizontal, Play, RefreshCw, Settings2, Ticket, Trash2, WifiOff, Zap,
} from 'lucide-react';
import type { ApiCreditAccountSummary, ProviderKind, PublicAccount } from '../types';
import { TEXT, tr, type Lang } from '../i18n';
import {
  computeHeatLevel, computeWindowPacePin, Countdown, formatBurnDeadlineReason, formatCalendarDate, formatMoney,
  formatShortDate, formatTokens, formatAccountError, hasAccountWeeklyRoom, is5hSessionWindow, isAuthError,
  isAggregateWeeklyWindow, isWindowResetElapsed, maskIdentity, orderQuotaWindows, providerMeta, RelativeTime, resolveSession5hMode,
} from '../utils';
import { AccountPerksStrip, fmtUsd } from './AccountPerksStrip';
import { notificationMasker } from './modalShared';
import { HardwareLed, LedMeter, MiniSpectrumMeter, SegmentedControl, ToneChip } from './InstrumentPrimitives';

export interface AccountCardActions {
  onRefresh: (id: string) => void; onEdit: (acc: PublicAccount) => void; onToggleAutoRenew: (acc: PublicAccount) => void;
  onDelete: (acc: PublicAccount) => void; onActivate: (acc: PublicAccount) => void; onOpenClaudeApp: (acc: PublicAccount) => void;
  onProbeReset: (acc: PublicAccount) => void; onOpenUsage: (acc: PublicAccount) => void;
  onUseBankedReset: (acc: PublicAccount, creditId: string) => void; onStart5hWindow: (acc: PublicAccount, windowId: string) => void;
  onOpenPerks: (accountId: string) => void; onOpenPerkUrl: (accountId: string, perkId: string) => void;
  onLaunchApiSession: (acc: PublicAccount) => void; onSetupApiKey: (accountId: string) => void;
}

// The mixer and account cards are siblings. Share only mounted 5h actions, including
// the app's existing refresh, busy and error handling, without issuing a second request.
type TimerAction = { start: AccountCardActions['onStart5hWindow']; starting: string };
const timers = new Map<string, TimerAction>();
const timerListeners = new Set<() => void>();
function subscribeTimers(listener: () => void) {
  timerListeners.add(listener);
  return () => { timerListeners.delete(listener); };
}

export function useAccountTimer(id: string) {
  return useSyncExternalStore(subscribeTimers, () => timers.get(id));
}

// View-only reset clock: one 30s interval shared by every mounted card. It pauses while the page is hidden and
// ticks at once on visibility/focus, so waking from sleep never shows a pre-reset 0% until the next poll.
let resetClockNow = Date.now();
let resetClockTimer: ReturnType<typeof setInterval> | undefined;
const resetClockListeners = new Set<() => void>();
function tickResetClock() {
  resetClockNow = Date.now();
  resetClockListeners.forEach(notify => notify());
}
function syncResetClock() {
  clearInterval(resetClockTimer);
  resetClockTimer = undefined;
  if (!resetClockListeners.size || document.hidden) return;
  resetClockTimer = setInterval(tickResetClock, 30_000);
  tickResetClock();
}
function onResetClockFocus() { if (!document.hidden) tickResetClock(); }
function subscribeResetClock(listener: () => void) {
  resetClockListeners.add(listener);
  if (resetClockListeners.size === 1) {
    document.addEventListener('visibilitychange', syncResetClock);
    window.addEventListener('focus', onResetClockFocus);
    syncResetClock();
  }
  return () => {
    resetClockListeners.delete(listener);
    if (resetClockListeners.size) return;
    document.removeEventListener('visibilitychange', syncResetClock);
    window.removeEventListener('focus', onResetClockFocus);
    syncResetClock();
  };
}
export function useResetExpiryClock() {
  return useSyncExternalStore(subscribeResetClock, () => resetClockNow);
}

export function canStartTimer(account: PublicAccount, w: PublicAccount['windows'][number], now: number) {
  return account.enabled && resolveSession5hMode(account) !== 'weekly_only' && w.id !== 'manual-session'
    && is5hSessionWindow(w) && (!w.resets_at || Date.parse(w.resets_at) <= now)
    && hasAccountWeeklyRoom(account, w, now) && (account.has_credentials || account.provider === 'antigravity')
    && w.remaining_percent !== null && w.remaining_percent >= 99;
}

interface Props {
  account: PublicAccount; rank?: number; lang: Lang; privacy: boolean; refreshing: boolean;
  activating?: boolean; activatingAny?: boolean; probingReset?: boolean; redeemingCreditId?: string | null;
  starting5hIds?: string; autoStart5hEnabled?: boolean; autoRedeemLeadMins?: number | null;
  togglingAutoRenew?: boolean; claimingPerkId?: string | null; openingPerkId?: string | null;
  apiCredit?: ApiCreditAccountSummary | null; apiPinned?: boolean; apiBusy?: boolean; actions: AccountCardActions;
}

const BROWSER_NAMES: Record<string, string> = {
  comet: 'Comet', firefox: 'Firefox', chrome: 'Chrome', brave: 'Brave', safari: 'Safari',
  ego_lite: 'ego lite', arc: 'Arc', dia: 'Dia', edge: 'Edge', zen: 'Zen',
};
const SWITCH_LABEL: Record<ProviderKind, string> = { codex: 'Codex CLI', claude: 'Claude CLI', antigravity: 'Antigravity' };
const RENEWAL_SRC_TIP: Record<string, [string, string]> = {
  api: ['OpenAI 구독 API 자동 동기화 (클릭해서 편집)', 'Auto-synced from OpenAI subscription API (click to edit)'],
  api_anchor: ['Claude 구독 시작일 기준 자동 추정 (결제일이 다르면 클릭해서 수정)', 'Inferred from Claude subscription start date (click to edit)'],
  play_store: ['Google Play 정기 결제 자동 동기화 (클릭해서 편집)', 'Auto-synced from Google Play Subscriptions (click to edit)'],
  claude_web: ['Claude 웹 결제 페이지 자동 동기화 (클릭해서 편집)', 'Auto-synced from Claude billing settings (click to edit)'],
};
export function renewalTooltip(billing: PublicAccount['billing'], lang: Lang) {
  const t = tr(lang);
  if (billing.manual_auto_renew) return t('구독 갱신 여부를 직접 설정했습니다. 클릭해서 수정하세요.', 'You chose this renewal setting. Click to edit.');
  const tip = billing.renewal_source && RENEWAL_SRC_TIP[billing.renewal_source];
  return tip ? t(...tip) : undefined;
}
export function renewalLabels(autoRenew: boolean, days: number | null, lang: Lang) {
  const t = tr(lang);
  if (!autoRenew && days !== null && days < 0) return { label: t('구독 종료됨', 'Ended'), badge: t(`· ${-days}일 지남`, `· ${-days}d ago`) };
  return { label: autoRenew ? t('재결제', 'Renews') : t('구독 종료', 'Ends'), badge: days === null ? null : days <= 0 ? 'D-Day' : `D-${days}` };
}
export function autoStartState(enabled: boolean, error: PublicAccount['last_error']) {
  if (!enabled) return 'manual';
  return isAuthError(error) || /429|too many requests|rate limit/i.test(error ?? '') ? 'paused' : 'auto';
}
export function showAutoRedeem(triggerIso: string | null, expiresAt: string | null) {
  return !!triggerIso && !!expiresAt && Date.parse(triggerIso) < Date.parse(expiresAt);
}
const menuItemCls = 'flex w-full cursor-pointer items-center justify-between gap-1 px-3 py-2 text-left font-medium transition-colors hover:bg-[var(--surface-hover)]';

export function extraCreditState(windows: PublicAccount['windows'], isWeeklyOnly: boolean, nowMs: number) {
  let low = false;
  for (const w of windows) {
    if (w.remaining_percent === null || w.remaining_percent > 1 || isWindowResetElapsed(w, nowMs)) continue;
    if (!isAggregateWeeklyWindow(w) && (isWeeklyOnly || !is5hSessionWindow(w))) continue;
    if (Math.round(w.remaining_percent) === 0) return 'overage';
    low = true;
  }
  return low ? 'low' : null;
}

export function promoCreditActive(expires: string | null | undefined, nowMs: number) {
  return !expires || Date.parse(`${expires}T00:00:00`) >= new Date(nowMs).setHours(0, 0, 0, 0);
}

function ExtraCreditsBadge({ account, lang, onEdit, isWeeklyOnly, nowMs }: {
  account: PublicAccount; lang: Lang; onEdit: () => void; isWeeklyOnly: boolean; nowMs: number;
}) {
  const { billing, extra_credits_balance: balance, provider } = account;
  const t = tr(lang);
  const state = extraCreditState(account.windows, isWeeklyOnly, nowMs);
  const baseCls = 'inline-flex items-center gap-1 whitespace-nowrap rounded-[4px] border border-[var(--warn-border)] px-1.5 py-0.5 text-[11px] font-semibold text-[var(--warn-ink)]';
  const filledCls = `${baseCls} bg-[var(--warn-bg)]`;
  const promo = billing.manual_promo_credits_usd ?? 0;

  const exp = billing.manual_promo_credits_expires_at;
  if (!state && promo > 0 && promoCreditActive(exp, nowMs)) {
    return (
      <button type="button" onClick={onEdit} className={`${filledCls} cursor-pointer transition-colors hover:bg-[var(--surface-hover)]`}
        title={`${exp ? `${t('만료일', 'Expires')} ${exp}` : t('만료일 미지정', 'No expiry date set')} · ${t('클릭해서 편집', 'Click to edit')}`}>
        <CreditCard className="h-2.5 w-2.5 shrink-0" aria-hidden />
        <span>{t('선불', 'Prepaid')} ${Math.round(promo)}</span>
      </button>
    );
  }
  if (balance === null || balance <= 0) return null;
  const label = provider === 'claude' ? `$${balance.toFixed(2)}` : `${Math.round(balance).toLocaleString()} cr`;
  if (state) {
    const credits = provider === 'claude' ? 'Claude Extra Usage(USD)' : 'Extra Credits';
    const title = state === 'overage'
      ? t(`한도 0% 도달 — 현재 ${credits}가 차감되고 있습니다!`, `Quota at 0% — drawing down ${credits}!`)
      : t(`1% 이하 남음 · 소진되면 ${credits}에서 차감됩니다`, `1% or less left. ${credits} ${provider === 'claude' ? 'is' : 'are'} used once it reaches 0%`);
    return (
      <span className={filledCls} title={title}>
        <CreditCard className="h-2.5 w-2.5 shrink-0" aria-hidden />
        <span>{label}{state === 'overage' && <> {t('차감 중', 'overage')}</>}</span>
      </span>
    );
  }
  if (billing.auto_renew) return null;
  if (billing.extra_credits_is_prepaid) {
    return (
      <span className={filledCls} title={t('구독 종료 전 소진 권장', 'Use prepaid credits before your subscription ends.')}>
        <CreditCard className="h-2.5 w-2.5 shrink-0" aria-hidden />
        <span>{t('선불', 'Prepaid')} {label}</span>
      </span>
    );
  }
  const checkBal = provider === 'codex';
  return (
    <span className={baseCls} title={checkBal
      ? t('구독 종료 후 크레딧 사용 가능 여부를 Codex 사용량 페이지에서 확인하세요.', 'Check the Codex usage page to confirm credit availability after your subscription ends.')
      : t(`구독 종료 후 ${account.provider_name} 추가 크레딧 사용이 제한될 수 있습니다.`, `Access to ${account.provider_name} extra credits may be suspended when your subscription ends.`)}>
      <CreditCard className="h-2.5 w-2.5 shrink-0" aria-hidden />
      <span>{label} {checkBal ? t('확인', 'Check') : t('동결 주의', 'May freeze')}</span>
    </span>
  );
}

export const AccountCard = memo(function AccountCard({
  account, rank, lang, privacy, refreshing, activating = false, activatingAny = false, probingReset = false,
  redeemingCreditId = null, starting5hIds = '', autoStart5hEnabled = false, autoRedeemLeadMins = null,
  togglingAutoRenew, claimingPerkId = null, openingPerkId = null, apiCredit, apiPinned, apiBusy, actions,
}: Props) {
  const [showResets, setShowResets] = useState(false);
  const [menuOpen, setMenuOpen] = useState(false);
  const menuRef = useRef<HTMLDivElement | null>(null);
  const txt = TEXT[lang];
  const t = tr(lang);
  const meta = providerMeta(account.provider);
  const startingSet = starting5hIds ? new Set(starting5hIds.split('\0')) : null;
  const autoStart = autoStartState(autoStart5hEnabled, account.last_error);
  const renewal = renewalLabels(account.billing.auto_renew, account.renewal_days_left, lang);

  useEffect(() => {
    const timer = { start: actions.onStart5hWindow, starting: starting5hIds };
    timers.set(account.id, timer);
    timerListeners.forEach(notify => notify());
    return () => {
      if (timers.get(account.id) !== timer) return;
      timers.delete(account.id);
      timerListeners.forEach(notify => notify());
    };
  }, [account.id, actions.onStart5hWindow, starting5hIds]);

  const googleBilling = account.provider === 'antigravity' && typeof window !== 'undefined' ? window.webkit?.messageHandlers?.nocapGoogleBilling : undefined;
  const claudeBilling = account.provider === 'claude' && typeof window !== 'undefined' ? window.webkit?.messageHandlers?.nocapClaudeBilling : undefined;
  const canSyncClaudeBilling = Boolean(account.provider === 'claude' && typeof window !== 'undefined' && window.__nocapNativeClaudeBilling && claudeBilling);

  const detectRenewal = () => {
    if (canSyncClaudeBilling) {
      claudeBilling?.postMessage({ accountId: account.id, email: account.email ?? null, interactive: true, expectedOrgUuid: account.external_account_id ?? null });
    } else {
      googleBilling?.postMessage({ accountId: account.id, email: account.email ?? null, interactive: true });
    }
  };
  const browserLabel = account.preferred_browser ? (BROWSER_NAMES[account.preferred_browser] ?? account.preferred_browser) : null;

  useEffect(() => {
    if (!menuOpen) return;
    const onDown = (e: MouseEvent) => { if (menuRef.current && !menuRef.current.contains(e.target as Node)) setMenuOpen(false); };
    const onKey = (e: KeyboardEvent) => { if (e.key === 'Escape') setMenuOpen(false); };
    document.addEventListener('mousedown', onDown);
    window.addEventListener('keydown', onKey);
    return () => { document.removeEventListener('mousedown', onDown); window.removeEventListener('keydown', onKey); };
  }, [menuOpen]);

  const session5hMode = resolveSession5hMode(account);
  const isWeeklyOnly = session5hMode === 'weekly_only';
  const orderedWindows = useMemo(() => orderQuotaWindows(account.windows), [account.windows]);
  const quotaRows = isWeeklyOnly ? orderedWindows.filter(w => w.id !== 'manual-session' && !is5hSessionWindow(w)) : orderedWindows;
  useResetExpiryClock(); // re-render on the shared tick; the exact time is read below so fresh data is never judged by an old tick
  const nowMs = Date.now();
  const depletedWindows = account.windows.filter(w => w.remaining_percent !== null && w.remaining_percent <= 1);
  const primaryCodexAtZero = account.provider === 'codex' && depletedWindows.some(w => isAggregateWeeklyWindow(w) && !isWindowResetElapsed(w, nowMs));
  // Every exhausted window has since reset, so a limit-dependent reset credit is not usable until a sync says so again.
  const limitsAwaitingSync = depletedWindows.length > 0 && depletedWindows.every(w => isWindowResetElapsed(w, nowMs));
  const maskReset = useMemo(() => privacy && showResets ? notificationMasker([account.label, account.email]) : null,
    [privacy, showResets, account.label, account.email]);
  const resets = account.banked_resets.map(br => {
    const canAutoRedeem = Boolean(
      autoRedeemLeadMins && autoRedeemLeadMins > 0 && account.enabled && account.source !== 'manual' && br.expires_at
      && ((account.provider === 'codex' && br.source === 'codex_api')
        || (account.provider === 'claude' && br.source === 'claude_api' && !(br.usable_now === false && br.use_requires_limit !== false))),
    );
    const expiresAt = br.effective_expires_at ?? br.expires_at;
    const triggerIso = canAutoRedeem && br.expires_at ? new Date(Date.parse(br.expires_at) - autoRedeemLeadMins! * 60_000).toISOString() : null;
    return { ...br, expiresAt, triggerIso, canAutoRedeem: showAutoRedeem(triggerIso, expiresAt) };
  });
  let earliestTime = Infinity;
  let earliestExpiry: string | null = null;
  for (const { expiresAt } of resets) {
    if (!expiresAt) continue;
    const ms = Date.parse(expiresAt);
    if (ms < earliestTime) { earliestTime = ms; earliestExpiry = expiresAt; }
  }
  const earliestUrgent = earliestTime - nowMs <= 120 * 3_600_000 || resets.some(br => br.cutoff_by_subscription === true);
  const hasAutoRedeemCredit = resets.some(br => br.canAutoRedeem);

  const pace = account.token_estimate.burn_pace;
  const paceHistory = pace?.daily_history;
  const paceItems = useMemo(() => (paceHistory ?? []).map(b => ({
    key: b.date,
    shortLabel: b.date.slice(5).replace('-', '/'),
    value: b.tokens,
    valueText: b.tokens > 0 ? formatTokens(b.tokens) : '0',
  })), [paceHistory]);
  const openPerks = useCallback(() => actions.onOpenPerks(account.id), [actions, account.id]);
  const openPerkUrl = useCallback((perkId: string) => actions.onOpenPerkUrl(account.id, perkId), [actions, account.id]);
  const burnPlan = account.token_estimate.burn_plan;
  const burnPlanReason = formatBurnDeadlineReason(burnPlan?.deadline_kind, lang);
  let burnPlanDeadlineDay: string | null = null;
  if (burnPlan?.deadline_at) {
    const dlMs = Date.parse(burnPlan.deadline_at);
    if (Number.isFinite(dlMs)) {
      const dl = new Date(dlMs), n = new Date(nowMs);
      const diff = Math.max(0, Math.round((Date.UTC(dl.getFullYear(), dl.getMonth(), dl.getDate()) - Date.UTC(n.getFullYear(), n.getMonth(), n.getDate())) / 86_400_000));
      burnPlanDeadlineDay = `D-${diff}`;
    }
  }
  const { total_available_value_usd: valUsd, total_available_tokens: totalTok } = account.token_estimate;

  const switchLabel = SWITCH_LABEL[account.provider];
  const canSwitch = account.enabled && !account.is_active_local && account.has_credentials;
  const isClaude = account.provider === 'claude';
  const apiCreditExhausted = Boolean(apiCredit?.exhausted || apiCredit?.over_allowance);
  const apiExpiryDays = apiCredit?.days_until_expiry;
  const apiCreditExpired = Boolean(apiCredit?.resets_monthly && (apiExpiryDays ?? 0) < 0);

  const heatLevel = computeHeatLevel(account.burn_score, earliestUrgent);
  const accent = meta.dotColor;

  return (
    <article
      data-active={account.is_active_local ? 'true' : undefined}
      className={`bento-card flex flex-col justify-between overflow-visible ${!account.enabled ? 'opacity-50' : ''}`}
      style={account.is_active_local ? undefined : {
        borderColor: rank === 1
          ? 'var(--signal-border)'
          : heatLevel >= 3
            ? 'var(--border-strong)'
            : 'var(--border)',
      }}
    >
      {/* Hardware Channel Faceplate Strip */}
      <div className="te-faceplate flex flex-wrap items-center justify-between gap-x-2 gap-y-1.5 rounded-t-[9px] border-b border-dashed border-[var(--border)] bg-[var(--surface-subtle)]/55 px-3.5 py-2">
        <div className="flex min-w-0 flex-wrap items-center gap-1.5">
          {rank !== undefined && (
            <span
              className="shrink-0 rounded-[4px] px-1.5 py-0.5 font-mono-num text-[11px] font-bold tracking-wider"
              style={rank === 1
                ? { backgroundColor: 'var(--signal)', color: 'var(--signal-ink)' }
                : { backgroundColor: 'var(--surface)', border: '1px solid var(--border)', color: 'var(--ink-secondary)' }}
            >
              #{String(rank).padStart(2, '0')}
            </span>
          )}
          <span
            data-provider={account.provider}
            className="te-provider-chip inline-flex shrink-0 items-center gap-1 rounded-[4px] border px-1.5 py-0.5 font-mono-num text-[11px] font-bold text-[var(--ink)]"
          >
            <HardwareLed tone="custom" color={accent} size="xs" />
            <span>{meta.short}</span>
          </span>
          <span
            className="max-w-[9.5rem] truncate rounded-[4px] border border-[var(--border)] bg-[var(--surface)] px-1.5 py-0.5 font-mono-num text-[11px] font-semibold text-[var(--ink-secondary)]"
            title={account.token_estimate.tier_label}
          >
            {account.token_estimate.tier_label}
          </span>
          {account.is_active_local && (
            <ToneChip tone="ok" title={t(`현재 활성 ${switchLabel} 계정`, `Currently active in ${switchLabel}`)}
            >
              <HardwareLed tone="ok" size="xs" />
              {t('활성', 'ACTIVE')}
            </ToneChip>
          )}
        </div>

        <div className="ml-auto flex shrink-0 items-center gap-1">
          {canSwitch && (
            <button
              type="button"
              disabled={activating || activatingAny}
              onClick={() => actions.onActivate(account)}
              title={(account.provider === 'codex'
                ? t('~/.codex/auth.json을 이 계정으로 전환하고 로컬 Codex 백그라운드 서버를 재시작합니다', 'Switch ~/.codex/auth.json and restart local Codex background daemon')
                : t(`이 계정으로 ${switchLabel} 전환`, `Switch ${switchLabel} to this account`))
                + (activatingAny && !activating ? t(' (다른 계정 전환 중)', ' (another switch in progress)') : '')}
              className="te-key inline-flex cursor-pointer items-center gap-1 whitespace-nowrap rounded-[5px] px-2 py-1 text-[11px] font-semibold disabled:opacity-45"
            >
              {activating ? <LoaderCircle className="h-3 w-3 animate-spin" /> : <ArrowLeftRight className="h-3 w-3" />}
              {activating ? t('전환 중...', 'Switching...') : t(`${switchLabel} 전환`, `Switch ${switchLabel}`)}
            </button>
          )}
          {isClaude && (
            <button
              type="button"
              onClick={() => actions.onOpenClaudeApp(account)}
              title={t('이 계정 전용 독립 프로필로 Claude 데스크톱 앱 열기 (기존 앱 로그아웃 없음)', 'Open Claude Desktop in a dedicated profile for this account and keep other accounts signed in')}
              className="te-key inline-flex cursor-pointer items-center gap-1 whitespace-nowrap rounded-[5px] px-2 py-1 text-[11px] font-medium text-[var(--ink-secondary)]"
            >
              <AppWindow className="h-3 w-3" />{t('앱 열기', 'App')}
            </button>
          )}
          <button
            type="button"
            onClick={() => actions.onRefresh(account.id)}
            disabled={refreshing}
            title={txt.refresh}
            className="cursor-pointer rounded-[5px] p-1.5 text-[var(--ink-muted)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:opacity-40"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${refreshing ? 'animate-spin' : ''}`} />
          </button>
          <div className="relative" ref={menuRef}>
            <button
              type="button"
              onClick={() => setMenuOpen(v => !v)}
              title={t('계정 메뉴', 'Account options')}
              className="cursor-pointer rounded-[5px] p-1.5 text-[var(--ink-muted)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]"
            >
              <MoreHorizontal className="h-3.5 w-3.5" />
            </button>
            {menuOpen && (
              <div className="absolute right-0 top-8 z-20 w-48 overflow-hidden rounded-[8px] border border-[var(--border-strong)] bg-[var(--surface)] py-1 text-xs shadow-xl">
                {([
                  ...(isClaude ? [[t('전용 Claude 앱 열기 (독립 프로필)', 'Open Dedicated Claude App'), <AppWindow key="c" className="h-3 w-3 shrink-0 opacity-65" />, () => actions.onOpenClaudeApp(account), false] as const] : []),
                  [browserLabel ? t(`${browserLabel} 사용량`, `${browserLabel} Usage`) : t('공식 사용량 페이지 열기', 'Open Usage'), <ExternalLink key="u" className="h-3 w-3 opacity-65" />, () => actions.onOpenUsage(account), false] as const,
                  [t('계정 설정 편집', 'Edit account'), <Settings2 key="e" className="h-3 w-3 opacity-65" />, () => actions.onEdit(account), false] as const,
                  [t('계정 삭제', 'Delete account'), <Trash2 key="d" className="h-3 w-3" />, () => actions.onDelete(account), true] as const,
                ]).map(([label, icon, run, danger]) => (
                  <div key={label}>
                    {danger && <div className="my-1 border-t border-dashed border-[var(--border)]" />}
                    <button
                      type="button"
                      onClick={() => { setMenuOpen(false); run(); }}
                      className={`${menuItemCls} ${danger ? 'text-[var(--danger-ink)]' : 'text-[var(--ink)]'}`}
                    >
                      <span>{label}</span>{icon}
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>
        </div>
      </div>

      {/* Main Module Body */}
      <div className="p-4">
        <div className="flex items-baseline justify-between gap-2">
          <h3 className="truncate text-[15px] font-bold tracking-tight text-[var(--ink)]">{maskIdentity(account.label, privacy)}</h3>
          <span className="shrink-0 font-mono-num text-[11px] text-[var(--ink-muted)]">{meta.name}</span>
        </div>

        {/* Error */}
        {account.last_error && (() => {
          const friendly = formatAccountError(account.last_error, lang);
          const title = privacy && friendly.title === account.last_error ? t('계정 갱신 실패', 'Account refresh failed') : friendly.title;
          return (
            <div
              className="mt-3 flex items-start justify-between gap-2 rounded-[6px] border border-[var(--danger-border)] bg-[var(--danger-bg)] px-2.5 py-2 text-[11px] text-[var(--danger-ink)]"
              title={privacy ? undefined : account.last_error}
            >
              <div className="flex min-w-0 items-start gap-1.5">
                {friendly.isNetwork ? <WifiOff className="mt-0.5 h-3.5 w-3.5 shrink-0" /> : <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0" />}
                <div className="min-w-0">
                  <div className="font-semibold leading-snug">{title}</div>
                  {friendly.hint && <div className="mt-0.5 leading-snug opacity-85">{friendly.hint}</div>}
                </div>
              </div>
              <button
                type="button"
                onClick={() => actions.onRefresh(account.id)}
                disabled={refreshing}
                className="te-key shrink-0 cursor-pointer rounded-[5px] px-2 py-0.5 text-[11px] font-semibold disabled:opacity-40"
              >
                {t('다시 시도', 'Retry')}
              </button>
            </div>
          );
        })()}

        {/* Layer 2: Value ($) + Burn Plan + 7d Hardware Sparkline */}
        {totalTok !== null && (
          <div className="mt-3 flex items-end justify-between gap-3 border-b border-dashed border-[var(--border)] pb-3">
            <div className="min-w-0">
              <div className="flex items-baseline gap-1.5">
                {valUsd !== null && valUsd > 0 ? (
                  <>
                    <span className="font-mono-num text-2xl font-bold leading-none tracking-tight text-[var(--ink)]">≈ {fmtUsd(valUsd)}</span>
                    <span className="font-mono-num text-[11px] text-[var(--ink-muted)]">(~{formatTokens(totalTok)} tok)</span>
                  </>
                ) : (
                  <>
                    <span className="font-mono-num text-2xl font-bold leading-none tracking-tight text-[var(--ink)]">~{formatTokens(totalTok)}</span>
                    <span className="font-mono-num text-xs font-medium text-[var(--ink-muted)]">tok</span>
                  </>
                )}
              </div>
              {burnPlan && burnPlan.must_burn_usd >= 1 && burnPlan.pressure_usd_per_day >= 1 && (
                <div
                  className="mt-1.5 flex flex-wrap items-center gap-x-1.5 gap-y-0.5 font-mono-num text-[11px]"
                  title={t(
                    `${burnPlanDeadlineDay ? `${burnPlanDeadlineDay}까지 ` : ''}소진 대상 ≈ $${Math.round(burnPlan.must_burn_usd)} (~${formatTokens(burnPlan.must_burn_tokens)} tok${burnPlan.conditional_usd >= 1 ? ` · 확정 $${Math.round(burnPlan.firm_usd)} + 재구독 조건부 리셋권 $${Math.round(burnPlan.conditional_usd)}` : burnPlan.banked_included > 0 ? ` · 리셋권 ${burnPlan.banked_included}장 포함` : ''}) · 하루 필요량 $${burnPlan.pressure_usd_per_day.toFixed(1)}/일`,
                    `${burnPlanDeadlineDay ? `By ${burnPlanDeadlineDay}: ` : ''}Burn target ≈ $${Math.round(burnPlan.must_burn_usd)} (~${formatTokens(burnPlan.must_burn_tokens)} tok${burnPlan.conditional_usd >= 1 ? ` · firm $${Math.round(burnPlan.firm_usd)} + resubscribe-conditional $${Math.round(burnPlan.conditional_usd)}` : burnPlan.banked_included > 0 ? ` · incl. ${burnPlan.banked_included} resets` : ''}) · $${burnPlan.pressure_usd_per_day.toFixed(1)}/day`,
                  )}
                >
                  <span className="font-semibold" style={{ color: burnPlan.pressure_usd_per_day >= 30 || !account.billing.auto_renew ? 'var(--danger-ink)' : 'var(--ink-secondary)' }}>
                    {burnPlanDeadlineDay ? `${burnPlanDeadlineDay}${t('까지 ', ' · ')}` : ''}
                    {t('소진 대상', 'Burn')} ${Math.round(burnPlan.must_burn_usd)} · ${Math.round(burnPlan.pressure_usd_per_day)}/{t('일', 'd')}
                    {burnPlanReason ? ` (${burnPlanReason})` : ''}
                  </span>
                  {burnPlan.conditional_usd >= 1 && (
                    <span className="text-[11px] text-[var(--ink-muted)]">
                      ({t(`확정 $${Math.round(burnPlan.firm_usd)} + 조건부 $${Math.round(burnPlan.conditional_usd)}`, `firm $${Math.round(burnPlan.firm_usd)} + cond. $${Math.round(burnPlan.conditional_usd)}`)})
                    </span>
                  )}
                </div>
              )}
              <div className="mt-1 text-[11px] text-[var(--ink-muted)]">
                {pace ? (
                  <span
                    className="font-mono-num"
                    title={t(
                      `최근 7일 로컬 로그 평균(${formatTokens(pace.avg_daily_tokens)}/d)과 이번 주 남은 한도를 리셋 전까지 다 쓰기 위한 일일 권장량(${formatTokens(pace.required_daily_tokens)}/d) 비교입니다. 막대 위 ▼ 핀은 이번 주 남은 시간 비율(%)을 뜻합니다.`,
                      `Compares your 7-day actual daily average (${formatTokens(pace.avg_daily_tokens)}/d) against the daily burn needed (${formatTokens(pace.required_daily_tokens)}/d) to finish this weekly window before reset.`,
                    )}
                  >
                    <span className="font-sans font-medium" style={{ color: pace.status === 'under_burning' ? 'var(--warn-ink)' : pace.status === 'over_burning' ? 'var(--danger-ink)' : 'var(--ok-ink)' }}>
                      {t(`7일 평균 ${formatTokens(pace.avg_daily_tokens)}/d`, `7d avg ${formatTokens(pace.avg_daily_tokens)}/d`)}
                      {pace.status === 'over_burning' ? ` · ${pace.projected_days_to_empty ? t(`~${pace.projected_days_to_empty}일 뒤 소진`, `~${pace.projected_days_to_empty}d left`) : t('조기 소진', 'fast')}`
                        : pace.status !== 'under_burning' ? t(' · 적정', ' · on pace') : ''}
                    </span>
                    {pace.status === 'under_burning' && pace.required_daily_tokens > 0 && (
                      <span> · {t(`권장 ${formatTokens(pace.required_daily_tokens)}/d`, `target ${formatTokens(pace.required_daily_tokens)}/d`)}</span>
                    )}
                  </span>
                ) : !privacy && <span>{account.native_app_note}</span>}
              </div>
            </div>
            {pace && (
              <MiniSpectrumMeter
                provider={account.provider}
                defaultTag="7D"
                items={paceItems}
              />
            )}
          </div>
        )}

        {/* Layer 3: Segmented LED Quota Meters */}
        <div className="mt-3 space-y-2.5">
          {isClaude && isWeeklyOnly && (
            <span
              className="inline-flex rounded-[4px] border border-[var(--border)] bg-[var(--surface-subtle)] px-2 py-0.5 font-mono-num text-[11px] font-medium text-[var(--ink-secondary)]"
              title={t('5시간 롤링 한도 없이 주간 한도 내에서 연속으로 사용할 수 있습니다. 5시간 자동 시동에서 제외됩니다.', 'Use your weekly quota continuously without a 5-hour rolling cap. This plan is excluded from 5h auto-start.')}
            >
              {t('5h 제한 없음 · 주간 한도만 적용', 'No 5h limit · Weekly cap only')}
            </span>
          )}
          {isClaude && session5hMode === 'capped' && account.windows.length > 0 && !account.windows.some(is5hSessionWindow) && (
            <p className="text-[11px] text-[var(--ink-muted)]">{t('5h 한도 데이터 확인 중', '5h quota data unavailable')}</p>
          )}
          {quotaRows.length === 0 ? (
            <div className="py-1 font-mono-num text-xs text-[var(--ink-muted)]">{t('조회된 쿼터 없음', 'No quota windows')}</div>
          ) : quotaRows.map(w => {
            const pct = w.remaining_percent !== null ? Math.round(w.remaining_percent) : null;
            const is5hWin = is5hSessionWindow(w);
            const canStart5h = canStartTimer(account, w, nowMs);
            const resetting = isWindowResetElapsed(w, nowMs) && (w.remaining_percent === null || w.remaining_percent < 99);
            const startingThis = startingSet?.has(w.id) ?? false;
            const pacePin = computeWindowPacePin(w);
            const paceDiff = pacePin !== null && pct !== null ? pct - pacePin : null;
            const tip = w.resets_at
              ? `${t('리셋: ', 'Resets ')}${formatShortDate(w.resets_at, lang, true)}${pacePin !== null && pct !== null
                ? t(` · 이번 주 남은 시간 ${pacePin}% vs 남은 쿼터 ${pct}% (${paceDiff! >= 0 ? `시간 대비 +${paceDiff}% 여유` : `시간 대비 ${Math.abs(paceDiff!)}% 먼저 사용`})`,
                  ` · Time left ${pacePin}% vs Quota left ${pct}% (${paceDiff! >= 0 ? `+${paceDiff}%` : `${paceDiff}%`})`) : ''}`
              : undefined;
            return (
              <div key={w.id} title={tip}>
                <div className="flex items-center justify-between gap-2 text-xs">
                  <span className="min-w-0 truncate text-[11.5px] font-medium text-[var(--ink-secondary)]">{w.label}</span>
                  <div className="flex shrink-0 items-center gap-1.5 font-mono-num">
                    {canStart5h ? (
                      <button
                        type="button"
                        disabled={startingThis}
                        onClick={e => { e.stopPropagation(); actions.onStart5hWindow(account, w.id); }}
                        title={autoStart === 'paused'
                          ? t('로그인 또는 요청 한도 오류로 자동 시동이 보류되었습니다', 'Auto-start is paused because of a sign-in or rate limit error')
                          : autoStart === 'auto'
                            ? t('자동 시동이 켜져 있어 수 초 내 백그라운드에서 자동 시작됩니다 (클릭 시 즉시 실행)', 'Auto-start is enabled and will start automatically within seconds (click to run immediately)')
                            : t('짧은 요청을 보내 5시간 롤링 리셋 시계를 지금 바로 시작합니다', 'Send a short request to start this 5h rolling reset clock right now')}
                        data-tone={autoStart === 'auto' ? 'ok' : undefined}
                        className="te-key inline-flex cursor-pointer items-center gap-1 rounded-[4px] px-2 py-0.5 font-sans text-[11px] font-semibold disabled:opacity-45"
                      >
                        {startingThis || autoStart === 'auto' ? <RefreshCw className="h-2.5 w-2.5 animate-spin" /> : <Play className="h-2.5 w-2.5 fill-current" />}
                        {startingThis ? t('시동 중...', 'Starting...') : autoStart === 'auto' ? t('자동 시동 중...', 'Auto-starting...') : t('5h 시동', 'Start 5h')}
                      </button>
                    ) : resetting ? (
                      <ToneChip tone="ok" title={t('리셋 시각이 지났습니다. 다음 동기화에서 새 잔량을 확인합니다.', 'The reset time has passed. The next sync will confirm the new balance.')}>
                        {t('리셋 중…', 'Resetting…')}
                      </ToneChip>
                    ) : (
                      <>
                        {paceDiff !== null && Math.abs(paceDiff) >= 8 && (
                          <ToneChip tone={paceDiff >= 8 ? 'ok' : 'warn'}>
                            {paceDiff >= 8 ? t(`+${paceDiff}% 여유`, `+${paceDiff}%`) : t(`${paceDiff}% 선행`, `${paceDiff}%`)}
                          </ToneChip>
                        )}
                        {w.resets_at && <span className="text-[11px] text-[var(--ink-muted)]"><Countdown iso={w.resets_at} lang={lang} /></span>}
                      </>
                    )}
                    <span className="w-9 text-right text-xs font-bold text-[var(--ink)]">{resetting ? '—' : w.remaining_percent != null && w.remaining_percent > 0 && w.remaining_percent < 1 ? '<1%' : pct !== null ? `${pct}%` : '—'}</span>
                  </div>
                </div>
                <LedMeter
                  pct={resetting ? null : w.remaining_percent}
                  pacePin={pacePin}
                  provider={account.provider}
                  color={resetting || w.remaining_percent === null ? 'var(--ink-muted)' : undefined}
                  segments={18}
                  height={is5hWin ? 'sm' : 'md'}
                  glow={!resetting && heatLevel >= 3 && (pct ?? 0) > 0}
                  className="mt-1"
                />
              </div>
            );
          })}
        </div>

        {/* Depleted Codex Probe Strip */}
        {primaryCodexAtZero && account.has_credentials && (
          <div className="te-well mt-3 flex flex-wrap items-center justify-between gap-2 px-2.5 py-1.5">
            <span className="text-[11px] text-[var(--ink-secondary)]">{t('CLI 미전환 · 리셋 반영 확인', 'Check reset (CLI untouched)')}</span>
            <div className="flex items-center gap-1.5">
              <button
                type="button"
                onClick={() => actions.onOpenUsage(account)}
                className="te-key inline-flex cursor-pointer items-center gap-1 rounded-[4px] px-2 py-0.5 text-[11px] font-medium text-[var(--ink-secondary)]"
              >
                <ExternalLink className="h-2.5 w-2.5" />{browserLabel ?? 'Usage'}
              </button>
              <button
                type="button"
                disabled={probingReset}
                onClick={() => actions.onProbeReset(account)}
                className="te-key inline-flex cursor-pointer items-center gap-1 rounded-[4px] px-2 py-0.5 text-[11px] font-semibold disabled:opacity-45"
              >
                <Activity className={`h-2.5 w-2.5 ${probingReset ? 'animate-pulse' : ''}`} />
                {probingReset ? t('확인 중...', 'Probing...') : t('짧은 확인 요청', 'Probe Reset')}
              </button>
            </div>
          </div>
        )}

        {/* Banked Resets Capsule */}
        {account.banked_resets.length > 0 && (
          <div
            className="mt-3.5 overflow-hidden rounded-[7px] border"
            style={{ borderColor: earliestUrgent ? 'var(--danger-border)' : 'var(--border)', backgroundColor: earliestUrgent ? 'var(--danger-bg)' : 'var(--surface-subtle)' }}
          >
            <button
              type="button"
              onClick={() => setShowResets(v => !v)}
              aria-expanded={showResets}
              className="flex w-full cursor-pointer items-center justify-between px-3 py-2 text-left text-xs transition-colors hover:bg-[var(--surface-hover)]/60"
            >
              <div className="flex items-center gap-1.5 font-semibold">
                <Ticket className="h-3.5 w-3.5 shrink-0" style={{ color: earliestUrgent ? 'var(--danger-ink)' : 'var(--ink-secondary)' }} />
                <span style={{ color: earliestUrgent ? 'var(--danger-ink)' : 'var(--ink)' }}>
                  {t(`리셋권 ${account.banked_resets.length}장`, `${account.banked_resets.length} Banked Reset${account.banked_resets.length === 1 ? '' : 's'}`)}
                </span>
                {hasAutoRedeemCredit && autoRedeemLeadMins != null && (
                  <ToneChip tone="ok" title={t(`미사용 리셋권 만료 ${autoRedeemLeadMins}분 전 자동 발동 켜짐 (해당 창 사용량 1% 이상 시)`, `Auto-redeem armed ${autoRedeemLeadMins}m before expiry (when covered usage ≥ 1%)`)}
                  >
                    {t(`${autoRedeemLeadMins}분 전 자동`, `Auto -${autoRedeemLeadMins}m`)}
                  </ToneChip>
                )}
              </div>
              <div className="flex items-center gap-1 font-mono-num text-[11px]">
                <span className="font-medium" style={{ color: earliestUrgent ? 'var(--danger-ink)' : 'var(--ink-secondary)' }}>
                  {earliestExpiry ? <>{t('최단', 'Next')} <Countdown iso={earliestExpiry} lang={lang} /></> : t('만료 미지정', 'No expiry')}
                </span>
                {showResets ? <ChevronUp className="h-3.5 w-3.5 text-[var(--ink-muted)]" /> : <ChevronDown className="h-3.5 w-3.5 text-[var(--ink-muted)]" />}
              </div>
            </button>
            {showResets && (
              <div className="space-y-1.5 border-t border-dashed bg-[var(--surface)] px-3 py-2" style={{ borderColor: earliestUrgent ? 'var(--danger-border)' : 'var(--border)' }}>
                {resets.map(br => {
                  const label = maskReset?.(br.label) ?? br.label;
                  const awaitingSync = isClaude && limitsAwaitingSync && br.usable_now === true && br.use_requires_limit !== false;
                  const redeemable = (account.provider === 'codex' && br.source === 'codex_api')
                    || (isClaude && br.source === 'claude_api' && !awaitingSync && (br.usable_now === true || br.use_requires_limit === false));
                  return (
                    <div key={br.id} className="flex flex-wrap items-center justify-between gap-x-2 gap-y-1 text-[11px] text-[var(--ink-secondary)]">
                      <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                        <span className="truncate font-medium" title={label}>{label}</span>
                        {br.cutoff_by_subscription === true ? (
                          <ToneChip tone="danger" title={`${t('원래 만료일', 'Nominal expiry')} ${formatShortDate(br.expires_at, lang, true)} · ${t('구독 종료일', 'Subscription cutoff')} ${formatShortDate(br.effective_expires_at ?? account.next_renewal_iso, lang, true)}`}
                          >
                            {t('구독 종료 시 소멸', 'Forfeits at end')}
                          </ToneChip>
                        ) : !account.billing.auto_renew && br.survival_policy === 'survives_on_resubscribe' && (
                          <ToneChip tone="ok" title={t('구독이 끝나도 Codex 리셋권은 자체 만료일까지 계정에 남아 재구독 시 사용할 수 있습니다.', 'Codex keeps this reset in your account until its own expiry. Resubscribe before then to use it.')}
                          >
                            {t('재구독 시 유지', 'Survives resubscribe')}
                          </ToneChip>
                        )}
                      </div>
                      <div className="ml-auto flex flex-wrap items-center justify-end gap-2">
                        <span className="font-mono-num text-[var(--ink-muted)]">
                          {br.expiresAt ? <><Countdown iso={br.expiresAt} lang={lang} /> · {formatShortDate(br.expiresAt, lang, true)}</> : '—'}
                        </span>
                        {br.canAutoRedeem && autoRedeemLeadMins != null && (
                          <ToneChip tone="ok" title={t(
                              `만료 ${autoRedeemLeadMins}분 전(${br.triggerIso ? formatShortDate(br.triggerIso, lang, true) : ''})에도 미사용이고 해당 창 사용량이 1% 이상이면 자동 발동됩니다 (60분 전부터 Mac 유휴 절전 방지)`,
                              `Auto-redeems ${autoRedeemLeadMins}m before expiry (${br.triggerIso ? formatShortDate(br.triggerIso, lang, true) : ''}) if covered usage ≥ 1% (Mac idle sleep prevented 60m prior)`,
                            )}
                          >
                            {t(`자동 -${autoRedeemLeadMins}분`, `Auto -${autoRedeemLeadMins}m`)}
                          </ToneChip>
                        )}
                        {redeemable && (
                          <button
                            type="button"
                            disabled={redeemingCreditId === br.id}
                            onClick={() => actions.onUseBankedReset(account, br.id)}
                            title={t('이 Banked Reset 크레딧 1개를 즉시 사용하여 현재 한도를 초기화합니다', 'Redeem this Banked Reset credit now to reset current quota')}
                            className="te-key inline-flex cursor-pointer items-center gap-0.5 rounded-[4px] px-1.5 py-0.5 text-[11px] font-semibold disabled:opacity-45"
                            style={isClaude ? { backgroundColor: 'var(--ok-bg)', borderColor: 'var(--ok-border)', color: 'var(--ok-ink)' } : undefined}
                          >
                            <Zap className="h-2.5 w-2.5" />
                            {redeemingCreditId === br.id ? t('적용 중...', 'Applying...') : t('사용', 'Redeem')}
                          </button>
                        )}
                        {isClaude && br.source === 'claude_api' && (br.usable_now !== true || awaitingSync) && br.use_requires_limit !== false && (
                          <span
                            title={isWeeklyOnly ? t('주간 한도 소진 시 사용 가능', 'Available when weekly quota is exhausted') : t('5시간 또는 주간 한도가 0%에 도달하면 자동으로 사용 버튼이 활성화됩니다', 'Unlocks automatically when your 5h or weekly quota hits 0%')}
                            className="rounded-[4px] border border-[var(--border)] bg-[var(--surface-subtle)] px-1.5 py-0.5 text-[11px] font-medium text-[var(--ink-muted)]"
                          >
                            {t('한도 도달 시 사용', 'At limit')}
                          </span>
                        )}
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        )}

        {/* API Credit Strip */}
        {apiCredit && (apiCreditExpired || (apiCredit.monthly_allowance_usd <= 0 && !apiCredit.exhausted && apiCredit.has_key)) && (
          <div className="mt-3.5">
            <ToneChip tone={apiCreditExpired ? 'warn' : 'muted'}>
              {!apiCreditExpired && <KeyRound className="h-3 w-3" aria-hidden />}
              {apiCreditExpired ? t('구독 만료', 'Expired') : t('유료 API 키', 'Paid API key')}
            </ToneChip>
          </div>
        )}
        {apiCredit && !apiCreditExpired && apiCredit.monthly_allowance_usd > 0 && (
          <div className="te-well mt-3.5 flex flex-wrap items-center justify-between gap-2 px-2.5 py-1.5 text-[11px] text-[var(--ink)]">
            <div className="flex flex-wrap items-center gap-1.5">
              <span className="inline-flex items-center gap-1 font-semibold"><KeyRound className="h-3 w-3" aria-hidden />{t('API 크레딧', 'API credits')}</span>
              <span
                className="font-mono-num font-semibold"
                style={{ color: apiCreditExhausted ? 'var(--warn-ink)' : 'var(--ink)' }}
                title={apiCredit.balance_source === 'web_console' ? t('웹 콘솔에서 동기화된 실제 잔여 크레딧', 'Actual remaining credits synced from billing console')
                  : apiCredit.balance_source === 'admin_api' ? t('공식 Admin Costs API 기준 잔여 크레딧', 'Remaining credits synced via official Admin Costs API')
                  : t('추정 잔여 크레딧 (API Studio에서 실제 잔액 동기화 가능)', 'Estimated remaining credits (sync live balance in API Studio)')}
              >
                {apiCreditExhausted ? t('소진됨', 'Exhausted') : `${t('잔여', 'Remaining')} ${fmtUsd(apiCredit.remaining_usd)} / ${fmtUsd(apiCredit.monthly_allowance_usd)}`}
              </span>
              {(apiCredit.balance_source === 'web_console' || apiCredit.balance_source === 'admin_api') && (
                <ToneChip tone="ok" title={apiCredit.live_synced_at ? `${t('마지막 동기화', 'Last synced')}: ${formatShortDate(apiCredit.live_synced_at, lang, true)}` : undefined}
                >
                  {apiCredit.balance_source === 'web_console' ? t('실제', 'Live') : 'API'}
                </ToneChip>
              )}
              {(!apiCredit.resets_monthly || apiExpiryDays != null) && (
                <ToneChip tone={apiCredit.resets_monthly && apiExpiryDays != null && apiExpiryDays <= 7 ? 'warn' : 'muted'}>
                  {!apiCredit.resets_monthly ? t('12개월 누적', '12mo rollover') : `D-${apiExpiryDays}`}
                </ToneChip>
              )}
              {(apiPinned || apiCredit.is_active_api_credit) && (
                <ToneChip tone="ok">{t('API 우선', 'API priority')}</ToneChip>
              )}
            </div>
            {apiCredit.has_key && !apiCreditExhausted ? (
              <button
                type="button"
                onClick={() => actions.onLaunchApiSession(account)}
                disabled={apiBusy || !account.enabled}
                className="te-key-primary ml-auto inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-[5px] px-2 py-1 font-semibold disabled:cursor-default disabled:opacity-50"
                title={t('이 계정을 제공자 내 1순위로 고정하고 API 크레딧 모드로 통합 세션을 엽니다. 실패 시 만료가 가장 가까운 다음 계정으로 자동 전환합니다.',
                  'Pin this account #1 for its provider and open Unified Sessions in API credit mode. On failure, automatically switch to the next soonest-expiring account.')}
              >
                {apiBusy && <Loader2 className="h-3 w-3 animate-spin" aria-hidden />}{t('API로 세션 열기', 'Open API session')}
              </button>
            ) : !apiCredit.has_key && (
              <button
                type="button"
                onClick={() => actions.onSetupApiKey(account.id)}
                className="te-key ml-auto shrink-0 cursor-pointer rounded-[5px] px-2 py-1 font-semibold"
              >
                {t('API 키 설정', 'Set up API key')}
              </button>
            )}
          </div>
        )}

        {/* Perks Strip */}
        {account.perks && account.perks.items.length > 0 && (
          <div className="mt-3.5">
            <AccountPerksStrip
              account={account} lang={lang} claimingPerkId={claimingPerkId} openingPerkId={openingPerkId}
              onOpenModal={openPerks}
              onOpenPerkUrl={openPerkUrl}
            />
          </div>
        )}
      </div>

      {/* Footer Rail */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-t border-dashed border-[var(--border)] bg-[var(--surface-subtle)]/35 px-4 py-2.5 text-[11px] text-[var(--ink-muted)]">
        <div className="flex flex-wrap items-center gap-1.5 font-mono-num">
          {account.next_renewal_iso ? (
            <button
              type="button"
              onClick={() => actions.onEdit(account)}
              className="cursor-pointer text-left hover:text-[var(--ink)] hover:underline"
              style={{ color: account.billing.auto_renew ? undefined : 'var(--danger-ink)' }}
              title={renewalTooltip(account.billing, lang)}
            >
              {renewal.label} {formatCalendarDate(account.next_renewal_iso, lang)}
              {account.renewal_days_left !== null && (
                <> <strong style={{ color: !account.billing.auto_renew ? 'inherit' : account.renewal_days_left <= 5 ? 'var(--warn-ink)' : 'var(--ink)' }}>
                  {renewal.badge}
                </strong></>
              )}
            </button>
          ) : googleBilling || canSyncClaudeBilling ? (
            <button type="button" onClick={detectRenewal} className="cursor-pointer hover:text-[var(--ink)] hover:underline">{t('재결제일 자동 인식', 'Auto-detect renewal')}</button>
          ) : (
            <button type="button" onClick={() => actions.onEdit(account)} className="cursor-pointer hover:text-[var(--ink)] hover:underline">{t('재결제일 설정', 'Set renewal')}</button>
          )}
          {account.next_renewal_iso && (
            <SegmentedControl<'renew' | 'end'>
              ariaLabel={t('구독 갱신 상태', 'Subscription renewal status')}
              value={account.billing.auto_renew ? 'renew' : 'end'}
              onChange={() => actions.onToggleAutoRenew(account)}
              options={[
                { id: 'renew', label: t('자동 갱신', 'Auto-renew'), title: t('nocap에서 자동 갱신으로 표시합니다.', 'Mark as renewing in nocap.'), disabled: togglingAutoRenew },
                { id: 'end', label: t('해지 예정', 'No renew'), title: t('nocap에서 해지 예정으로 표시합니다. 실제 해지는 서비스 웹사이트에서 해야 합니다.', "Mark as not renewing in nocap. Cancel the subscription itself on the provider's site."), disabled: togglingAutoRenew },
              ]}
            />
          )}
          {(account.billing.monthly_cost !== null || Boolean(account.billing.plan_name) || account.billing.custom_weekly_tokens != null) && (
            <button
              type="button"
              onClick={() => actions.onEdit(account)}
              title={t('플랜/가격 수동 고정 중 (클릭해 자동 감지로 전환 가능)', 'Manual plan/price override active (click to switch back to Auto)')}
              className="cursor-pointer rounded-[4px] border border-[var(--warn-border)] bg-[var(--warn-bg)] px-1.5 py-0.5 font-sans text-[11px] font-semibold text-[var(--warn-ink)] transition-colors hover:bg-[var(--surface-hover)]"
            >
              {t('수동', 'Manual')}
            </button>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-2 font-mono-num">
          <ExtraCreditsBadge nowMs={nowMs} isWeeklyOnly={isWeeklyOnly} account={account} lang={lang} onEdit={() => actions.onEdit(account)} />
          {account.billing.monthly_cost !== null && account.billing.currency !== 'USD' && (
            <span>{formatMoney(account.billing.monthly_cost, account.billing.currency)}/mo ·</span>
          )}
          <button
            type="button"
            onClick={() => actions.onOpenUsage(account)}
            className="inline-flex cursor-pointer items-center gap-0.5 font-sans font-medium text-[var(--ink-secondary)] transition-colors hover:text-[var(--ink)] hover:underline"
            title={browserLabel ? t(`${browserLabel}에서 공식 사용량 페이지 열기`, 'Open official Usage page') : t('기본 브라우저에서 공식 사용량 페이지 열기', 'Open official Usage page')}
          >
            {browserLabel ?? 'Usage'}<ExternalLink className="h-2.5 w-2.5" />
          </button>
          <span>·</span>
          <span><RelativeTime iso={account.last_synced_at} lang={lang} /></span>
        </div>
      </div>
    </article>
  );
});
