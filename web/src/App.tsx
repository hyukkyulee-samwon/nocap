import { isViewedCompletion, sessionNotificationRoute, type SessionNotificationRoute } from './sessionVisibility';
import { Component, lazy, memo, Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { AlertTriangle, ArrowLeftRight, ArrowUpCircle, Bell, BellOff, Bot, Brain, Command, Eye, EyeOff, Gauge, KeyRound, Loader2, Moon, Plus, Presentation, Radar, RefreshCw, Search, Settings, Smartphone, Sparkles, Sun, Terminal, X } from 'lucide-react';
import { api, HttpError, invalidateDashboard, type RelayPreviewRequest } from './api';
import type { BotsNavigation } from './components/bots/botsTypes';
import type { BotDraftSnapshot } from './components/bots/BotEditorModal';
import type { BillingSyncResult } from './components/EditAccountModal';
import { CloseButton, isModalOpen, modalBody, modalHeader, ModalShell, notificationPreview, preventRepeatedEnter, useEscape } from './components/modalShared';
import { shortcutOf } from './shortcuts';
import { formatUserFriendlyError, hasAccountWeeklyRoom, is5hSessionWindow, maskIdentity, providerAccent, providerMeta, resolveSession5hMode } from './utils';
import type { SessionsNavigation } from './components/SessionsView';
import { TEXT, tr, type Lang } from './i18n';
import { countryLabel, type PerkActionTarget } from './perksMeta';
import type {
  AnalyticsRange, ApiCreditAccountSummary, ApiCreditBalanceSyncPayload, AutoFailoverSettings, AutoRedeemBankedSettings, AutoStart5hSettings,
  DashboardResponse, HarnessThreadSummary, ProtectedCapacityPolicy, InstalledBrowser, MenuBarMode, NotificationHistoryItem, NotificationSettings, ProviderKind,
  PublicAccount, SetupStatus, UpdateStatus, UsageAnalytics,
} from './types';
import { AlertsStrip, reportRange } from './components/AlertsStrip';
import { AdvisorHero } from './components/AdvisorHero';
import { autoRedeemAttempt, demoAutoRedeem, notificationMasker, TimelineStrip } from './components/TimelineStrip';
import { AccountCard, type AccountCardActions } from './components/AccountCard';
import { LogoMark } from './components/Logo';
import { displayBuild } from './buildVersion';
import { CommandPalette, HardwareLed, type CommandItem } from './components/InstrumentPrimitives';
import { useWindowFileDropGuard } from './components/studio/composerInput';
import type { SettingsTab } from './components/SetupGuideModal';

const NewsPanel = lazy(() => import('./components/NewsPanel').then(m => ({ default: m.NewsPanel })));
const RelayHandoffModal = lazy(() => import('./components/studio/RelayHandoffModal'));
const RemotePairingModal = lazy(() => import('./components/studio/RemotePairingModal'));
const SessionsView = lazy(() => import('./components/SessionsView').then(m => ({ default: memo(m.default) })));
const ApiStudioView = lazy(() => import('./components/ApiStudioView').then(m => ({ default: memo(m.default) })));
const BotsView = lazy(() => import('./components/bots/BotsView').then(m => ({ default: memo(m.default) })));
const SetupGuideModal = lazy(() => import('./components/SetupGuideModal'));
const EditAccountModal = lazy(() => import('./components/EditAccountModal'));
const AddAccountModal = lazy(() => import('./components/AddAccountModal'));
const AnalyticsPanel = lazy(() => import('./components/AnalyticsPanel'));
const PerksModal = lazy(() => import('./components/PerksModal'));
const RecapModal = lazy(() => import('./components/RecapModal'));
const VaultModal = lazy(() => import('./components/VaultModal'));
const NotificationHistoryPanel = lazy(() => import('./components/NotificationHistoryPanel'));

const scopedKey = (accountId: string, itemId: string) => `${accountId}:${itemId}`;
const scopedId = (key: string | null, accountId: string) => {
  const prefix = `${accountId}:`;
  return key && key.startsWith(prefix) ? key.slice(prefix.length) : null;
};

class LazyChunkBoundary extends Component<{ children: ReactNode; lang: Lang }, { failed: boolean }> {
  state = { failed: false };
  static getDerivedStateFromError() { return { failed: true }; }
  render() {
    if (!this.state.failed) return this.props.children;
    const t = tr(this.props.lang);
    return (
      <div className="bento-card mx-auto my-6 max-w-md space-y-2 px-5 py-4 text-center text-xs">
        <p className="font-semibold">{t('앱 업데이트로 화면 모듈이 갱신되었습니다.', 'UI module updated after app upgrade.')}</p>
        <button type="button" onClick={() => window.location.reload()}
          className="cursor-pointer rounded-lg bg-[var(--btn-primary-bg)] px-3 py-1.5 font-semibold text-[var(--btn-primary-ink)]">
          {t('새로고침', 'Reload')}
        </button>
      </div>
    );
  }
}

function LazySlot({ lang, fallback = null, children }: { lang: Lang; fallback?: ReactNode; children: ReactNode }) {
  return <LazyChunkBoundary lang={lang}><Suspense fallback={fallback}>{children}</Suspense></LazyChunkBoundary>;
}

type LiveNotification = Pick<NotificationHistoryItem, 'id' | 'title' | 'body' | 'action' | 'session_target'>;
type LiveAlert = Omit<LiveNotification, 'action'> & { action?: string; tone: 'ok' | 'warn' | 'danger' | 'info' };

declare global {
  interface Window {
    __nocapNativeGoogleBilling?: boolean; __nocapNativeClaudeBilling?: boolean; __nocapNativeApiCreditBalance?: boolean; __nocapNativePickFolder?: boolean;
    __nocapOpenSettings?: (tab?: SettingsTab | 'autoFailover', checkUpdate?: boolean) => void;
    __nocapOpenNotifications?: () => void;
    __nocapOpenCommandPalette?: () => void;
    __nocapOnLiveNotifications?: (items: LiveNotification[]) => void;
    __nocapOpenView?: (view: 'quotas' | 'sessions' | 'api' | 'bots') => void;
    __nocapOpenBots?: (tab?: 'bots' | 'needs_you', id?: string) => void;
    __nocapOpenSession?: (provider: ProviderKind, sessionId: string, resumeId?: string) => void;
    __nocapOpenThread?: (threadId: string) => void; __nocapSwitchAccount?: (accountId: string) => void; __nocapNewChat?: () => void; __nocapOpenPairing?: () => void;
    __nocapOnGoogleBillingSynced?: (payload: BillingSyncResult) => void;
    __nocapOnClaudeBillingSynced?: (payload: BillingSyncResult) => void;
    __nocapOnApiCreditBalanceSynced?: (payload: ApiCreditBalanceSyncPayload) => void;
    webkit?: {
      messageHandlers?: {
        nocapSync?: { postMessage: (msg: string | { action: 'visibleSessions'; keys: string[] } | { action: 'setMenuBarMode'; mode: MenuBarMode } | { action: 'setLanguage'; lang: Lang }) => void };
        nocapGoogleBilling?: { postMessage: (msg: { accountId: string; email?: string | null; interactive?: boolean }) => void };
        nocapClaudeBilling?: { postMessage: (msg: { accountId: string; email?: string | null; interactive?: boolean; expectedOrgUuid?: string | null }) => void };
        nocapApiCreditBalance?: { postMessage: (msg: { accountId: string; provider: ProviderKind; email?: string | null; interactive?: boolean }) => void };
        nocapPickFolder?: { postMessage: (msg: { initialCwd?: string; prompt?: string }) => Promise<{ picked?: string | null; cancelled?: boolean }> };
      };
    };
  }
}

export function syncNativeLanguage(lang: Lang, host: Pick<Window, 'webkit'> = window) {
  try {
    host.webkit?.messageHandlers?.nocapSync?.postMessage({ action: 'setLanguage', lang });
  } catch { /* The web app can also run without a working native bridge. */ }
}

/** Structural equality for parsed JSON; exits on the first difference and allocates no strings. */
function sameJson(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (typeof a !== 'object' || typeof b !== 'object' || a === null || b === null) return false;
  if (Array.isArray(a) || Array.isArray(b)) {
    return Array.isArray(a) && Array.isArray(b) && a.length === b.length && a.every((v, i) => sameJson(v, b[i]));
  }
  const left = a as Record<string, unknown>, right = b as Record<string, unknown>;
  const keys = Object.keys(left);
  return keys.length === Object.keys(right).length && keys.every(k => Object.hasOwn(right, k) && sameJson(left[k], right[k]));
}

function reuseIfUnchanged<T>(prev: T, next: T): T {
  return sameJson(prev, next) ? prev : next;
}

const DASH_KEYS = [
  'summary', 'protected_capacity', 'recommendations', 'timeline', 'news', 'promo_events', 'notifications',
  'auto_start_5h', 'auto_redeem_banked', 'auto_redeem_status', 'auto_failover', 'auto_failover_status', 'service_status', 'api_credit_summaries', 'active_api_accounts',
] as const;
const DASH_SCALARS = ['account_store_unavailable', 'menu_bar_mode', 'sync_interval_mins', 'auto_failover_codex', 'keep_awake_for_banked_redeem', 'default_country', 'resolved_default_country', 'unread_notifications_count', 'bots_active_runs', 'bots_pending_needs_you'] as const;

/** Preserves unchanged panel & per-account references so unchanged memo'd cards skip re-rendering. */
export function reconcileDashboard(prev: DashboardResponse | null, next: DashboardResponse): DashboardResponse {
  if (!prev || prev === next) return next;
  const prevById = new Map(prev.accounts.map(a => [a.id, a]));
  let changed = prev.accounts.length !== next.accounts.length;
  const accounts = next.accounts.map((acc, i) => {
    const old = prevById.get(acc.id);
    const kept = old ? reuseIfUnchanged(old, acc) : acc;
    if (kept !== prev.accounts[i]) changed = true;
    return kept;
  });
  const merged = { ...next, accounts: changed ? accounts : prev.accounts };
  for (const k of DASH_KEYS) {
    const kept = reuseIfUnchanged(prev[k], next[k]);
    (merged as Record<string, unknown>)[k] = kept;
    if (kept !== prev[k]) changed = true;
  }
  if (!changed && DASH_SCALARS.every(k => prev[k] === next[k])) return prev;
  return merged;
}

function readPreference(key: string) {
  try { return localStorage.getItem(key); } catch { return null; }
}
function writePreference(key: string, value: string) {
  try { localStorage.setItem(key, value); } catch { /* Storage blocked or full. Keep the in-window value. */ }
}

function useStoredState<T>(key: string, read: (raw: string | null) => T, serialize: (val: T) => string) {
  const [val, setVal] = useState<T>(() => read(readPreference(key)));
  useEffect(() => { writePreference(key, serialize(val)); }, [key, val, serialize]);
  return [val, setVal] as const;
}

/** `setInterval` that holds no live timer while the tab is hidden. Callers own their catch-up on return. */
function visibleInterval(tick: () => void, ms: number): () => void {
  let id: number | undefined;
  const sync = () => {
    if (document.hidden) { window.clearInterval(id); id = undefined; }
    else id ??= window.setInterval(tick, ms);
  };
  sync();
  document.addEventListener('visibilitychange', sync);
  return () => { window.clearInterval(id); document.removeEventListener('visibilitychange', sync); };
}

const idStr = (s: string) => s;
const boolStr = (b: boolean) => (b ? '1' : '0');
const EMPTY_ACCOUNTS: PublicAccount[] = [];
const EMPTY_RECS: DashboardResponse['recommendations'] = [];
const EMPTY_STATUS: DashboardResponse['service_status'] = [];
const EMPTY_PROMOS: DashboardResponse['promo_events'] = [];

const PaceMarkerPopover = memo(function PaceMarkerPopover({ lang }: { lang: Lang }) {
  const t = tr(lang);
  return (
    <div className="group relative inline-flex">
      <button type="button" className="te-key inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 py-1 text-[11px] font-medium text-[var(--ink-secondary)]">
        <span className="text-[9px] leading-none text-[var(--signal)]">▼</span>
        <span>{t('남은 시간 기준선 ?', 'Time-left marker ?')}</span>
      </button>
      <div className="pointer-events-none invisible absolute right-0 top-8 z-30 w-72 rounded-[8px] border border-[var(--border-strong)] bg-[var(--surface)] p-3.5 text-xs text-[var(--ink)] opacity-0 shadow-xl transition-opacity duration-150 group-focus-within:pointer-events-auto group-focus-within:visible group-focus-within:opacity-100 group-hover:pointer-events-auto group-hover:visible group-hover:opacity-100">
        <div className="font-mono-num text-[11px] font-bold">{t('▼ 남은 시간 기준선 vs 7일 평균 속도', '▼ Time-Left Marker vs 7d Average')}</div>
        <p className="mt-1 text-[11px] leading-relaxed text-[var(--ink-secondary)]">
          {t('막대 위 ▼ 핀은 이번 주 리셋까지 남은 시간 비율(%)입니다. (예: 7일 중 3.5일 남았으면 50% 지점)', 'The ▼ pin marks the % of the current 7-day cycle remaining (e.g. 50% with 3.5 days left).')}
        </p>
        <div className="mt-2.5 space-y-1.5 text-[11px] text-[var(--ink-secondary)]">
          <div className="flex items-start gap-2">
            <span className="shrink-0 rounded-[4px] bg-[var(--ok-bg)] px-1.5 py-0.2 font-semibold text-[var(--ok-ink)]">{t('▼ 오른쪽', 'Right of ▼')}</span>
            <span>{t('이번 주 남은 시간보다 쿼터가 많이 남음 → 리셋 전 더 써도 됩니다.', 'More quota left than time left — burn freely before reset.')}</span>
          </div>
          <div className="flex items-start gap-2">
            <span className="shrink-0 rounded-[4px] bg-[var(--warn-bg)] px-1.5 py-0.2 font-semibold text-[var(--warn-ink)]">{t('▼ 왼쪽', 'Left of ▼')}</span>
            <span>{t('이번 주 시작 후 시간보다 쿼터를 먼저 사용한 상태입니다.', 'Burning ahead of elapsed time in this current cycle.')}</span>
          </div>
          <div className="mt-2 border-t border-dashed border-[var(--border)] pt-2 text-[10.5px] leading-relaxed text-[var(--ink-muted)]">
            {t('※ 카드 위 "7일 평균 · 권장"은 최근 7일 실측 평균 속도이고, 막대 위 ▼는 이번 주 현재 시점의 남은 시간 기준이라 오늘 몰아 쓰면 둘이 다를 수 있습니다.',
              'Note: "7d avg vs target" reflects your past 7-day average, while ▼ tracks elapsed time in the current cycle.')}
          </div>
        </div>
      </div>
    </div>
  );
});

const alias =(index: number) => 'AGENT ' + String(index + 1).padStart(2, '0');

// Capture the result before presentation mode drops the audit log. Never forward IDs or error text.
export function latestAutomaticSwitch(status: DashboardResponse['auto_failover_status'], privacy: boolean) {
  const event = status?.recent_events?.find(e => e.reason?.startsWith('auto_failover'));
  if (!event) return;
  const { timestamp, provider, from_label, to_label } = event;
  const outcome = event.outcome === 'switched' && event.verified === false ? 'failed' : event.outcome;
  const result = { timestamp, provider, outcome,
    ...(outcome === 'skipped' && event.reason === 'auto_failover: no_backup' ? { reason: event.reason } : {}) };
  return privacy ? result : { ...result, from_label, to_label };
}

// Project display-only data before passing it to dashboard panels, including tooltips.
function demoDashboard(data: DashboardResponse, lang: Lang): DashboardResponse {
  const labels = new Map(data.accounts.map((a, i) => [a.id, alias(i)]));
  return {
    ...data,
    accounts: data.accounts.map((a, i) => ({
      ...a, label: alias(i), email: null, external_account_id: null, native_app_note: '', task_tags: [],
      last_error: null, burn_reasons: [], preferred_browser: null,
      windows: a.windows.map(w => ({ ...w, extra_note: null })),
      billing: { ...a.billing, plan_name: a.token_estimate.tier_label }, plan: a.token_estimate.tier_label,
      banked_resets: a.banked_resets.map((reset, index) => ({ ...reset, label: 'RESET ' + (index + 1) })),
      api_credit_vault: a.api_credit_vault && { ...a.api_credit_vault, key_hint: null, last_error: null },
    })),
    recommendations: data.recommendations.map(r => ({
      ...r, label: labels.get(r.account_id) ?? 'AGENT', email: null, native_app_note: '', task_tags: [],
      headline: r.provider_name + ' · ' + r.tier_label, action_tip: '', policy_note: null, reasons: [],
    })),
    timeline: data.timeline.map(e => ({
      ...e, account_label: labels.get(e.account_id ?? '') ?? '', title: e.kind.replaceAll('_', ' '), detail: '', policy_note: null,
    })),
    auto_redeem_status: data.auto_redeem_status && demoAutoRedeem(data.auto_redeem_status, lang),
    auto_failover_status: data.auto_failover_status && {
      ...data.auto_failover_status, last_reason: null, last_from_label: null, last_to_label: null, recent_events: [],
    },
    protected_capacity: data.protected_capacity?.map(p => ({ ...p, note: null })),
  };
}

export function demoCardClickAllowed(target: { closest(selector: string): Pick<Element, 'hasAttribute'> | null }) {
  const button = target.closest('button');
  return !button || button.hasAttribute('aria-expanded');
}

export function demoBlocksNotification(action: string) {
  return action === 'open_session_chat' || action.startsWith('switch_account:');
}

function DemoNotice({ lang, onClose, blockedControl }: { lang: Lang; onClose: () => void; blockedControl?: boolean }) {
  const t = tr(lang);
  useEscape(true, onClose);
  return <ModalShell framed className="max-w-sm" label={t('데모 모드', 'Demo mode')} onClose={onClose}>
    <header className={modalHeader}>
      <Presentation size={15}/><strong className="flex-1 font-mono text-xs">{t('데모 모드', 'DEMO MODE')}</strong>
      <CloseButton onClick={onClose} label={t('닫기', 'Close')}/>
    </header>
    <p className={modalBody + ' text-xs'}>{blockedControl
      ? t('데모 모드에서는 이 기능을 쓸 수 없습니다. 데모 모드를 끈 후 다시 시도해 주세요.', 'Demo mode is read-only. Turn it off to use this control.')
      : t('개인 정보가 포함된 화면입니다. 데모 모드를 끈 후 열어 주세요.', 'Turn off Demo mode to open this view. It contains private information.')}</p>
  </ModalShell>;
}

const DISMISSED_ATTEMPT = 'nocap-dismissed-auto-redeem';
const resetAlert = /리셋권|자동 사용|auto[-_ ]?redeem|banked[-_ ]?reset/i;
const TERMINAL_REDEEM_OUTCOMES = new Set(['redeemed', 'failed', 'skipped', 'missed']);

function rememberDismissedAttempt(id: string) {
  try { sessionStorage.setItem(DISMISSED_ATTEMPT, id); } catch { /* storage disabled */ }
}

function notificationTone(title: string): LiveAlert['tone'] {
  if (/실패|오류|놓침|failed|failure|missed|error|❌/i.test(title)) return 'danger';
  if (/건너뜀|재시도|경고|만료 임박|skip|retry|warning|⚠|⏭/i.test(title)) return 'warn';
  if (/완료|성공|redeemed|success|✅/i.test(title)) return 'ok';
  return 'info';
}

function bodyMentionsAccount(body: string, account?: string | null): boolean {
  if (!account) return true;
  if (body.includes(account)) return true;
  const masked = maskIdentity(account, true);
  return masked.length > 0 && body.includes(masked);
}

const LiveAlerts = memo(function LiveAlerts({ data, lang, privacy, presentationMode, onOpenHistory, onOpenSession, onSwitch }: {
  data: DashboardResponse | null; lang: Lang; privacy: boolean; presentationMode: boolean; onOpenHistory: () => void; onSwitch: () => void;
  onOpenSession: (route: SessionNotificationRoute, notificationId: string) => void;
}) {
  const t = tr(lang);
  const [liveAlert, setLiveAlert] = useState<(LiveAlert & { stickyOutcome?: boolean }) | null>(null);
  const seen = useRef(new Set<string>());
  const previousCount = useRef<number | undefined>(undefined);
  const previousAttempt = useRef<number | null>(null);
  const status = data?.auto_redeem_status;
  const unread = data?.unread_notifications_count;

  // History and the native queue share a UUID. The dashboard only supplies a timestamp.
  const lastResult = useRef<{
    id: string; at: number; outcome: string; body: string; account?: string | null; dismissed?: boolean;
  } | null>(null);
  const show = useCallback((alert: LiveAlert, at: number, outcome?: string, account?: string | null) => {
    if (seen.current.has(alert.id)) return;
    seen.current.add(alert.id);
    const isOutcome = Boolean(outcome && TERMINAL_REDEEM_OUTCOMES.has(outcome));
    if (outcome) {
      const previous = lastResult.current;
      const dashboard = alert.id.startsWith('attempt:');
      if (previous && dashboard !== previous.id.startsWith('attempt:') && previous.outcome === outcome
        && Math.abs(previous.at - at) <= 120_000
        && bodyMentionsAccount(previous.body, account) && bodyMentionsAccount(alert.body, previous.account)) {
        // Pair only one notification with one attempt. A subsequent attempt may have the same outcome.
        lastResult.current = null;
        if (dashboard && previous.dismissed) rememberDismissedAttempt(alert.id);
        else if (dashboard) setLiveAlert(current => current?.id === previous.id ? { ...alert, stickyOutcome: isOutcome } : current);
        return;
      }
      lastResult.current = { id: alert.id, at, outcome, body: alert.body, account };
    }
    setLiveAlert(current => {
      // Do not let secondary info/ok alerts (e.g. 5h auto-start) displace an unexpired auto-redeem outcome banner.
      if (current?.stickyOutcome && !isOutcome && alert.tone !== 'danger') return current;
      return { ...alert, stickyOutcome: isOutcome };
    });
  }, []);

  const shouldShow = useCallback((item: LiveNotification) => {
    if (seen.current.has(item.id)) return false;
    if (!isViewedCompletion(item)) return true;
    seen.current.add(item.id);
    return false;
  }, []);
  const showNotification = useCallback(({ id, title, body, action, session_target }: LiveNotification, at: number) => {
    const tone = notificationTone(title);
    const outcome = /자동 사용|auto[- ]?redeem/i.test(title)
      ? tone === 'ok' ? 'redeemed'
        : /놓침|missed/i.test(title) ? 'missed'
          : tone === 'danger' ? 'failed'
            : /건너뜀|skip/i.test(title) ? 'skipped' : undefined
      : undefined;
    show({ id, title, body, action, session_target, tone }, at, outcome);
  }, [show]);

  useEffect(() => {
    window.__nocapOnLiveNotifications = items => {
      // Native drains oldest first. Prefer the newest reset in a mixed batch.
      const fresh = items.filter(shouldShow).reverse();
      if (fresh.some(n => n.action === 'open_account_switching')) onSwitch();
      const item = fresh.find(n => resetAlert.test(n.title + ' ' + n.action)) ?? fresh[0];
      if (item) showNotification(item, Date.now());
      for (const n of fresh) seen.current.add(n.id);
    };
    return () => { delete window.__nocapOnLiveNotifications; };
  }, [showNotification, onSwitch, shouldShow]);

  useEffect(() => {
    if (!data) return;
    const initial = previousAttempt.current === null;
    previousAttempt.current ??= 0;
    if (!status?.last_attempt_at || !status.last_attempt_outcome) return;
    const at = Date.parse(status.last_attempt_at);
    if (!Number.isFinite(at) || at <= previousAttempt.current) return;
    previousAttempt.current = at;
    if (!TERMINAL_REDEEM_OUTCOMES.has(status.last_attempt_outcome)) return;
    const id = 'attempt:' + status.last_attempt_at;
    if (initial) {
      if (Date.now() - at > 180_000) return;
      try { if (sessionStorage.getItem(DISMISSED_ATTEMPT) === id) return; } catch { /* storage disabled */ }
    }
    const { title, body, tone } = autoRedeemAttempt(status, lang, false);
    show({ id, title, body, tone }, at, status.last_attempt_outcome, status.last_attempt_account_label);
  }, [data, status, lang, show]);

  useEffect(() => {
    if (unread == null) return;
    const previous = previousCount.current;
    previousCount.current = unread;
    if (previous == null || unread <= previous) return;
    let cancelled = false;
    void api.getNotificationHistory('all', 3).then(({ items }) => {
      if (cancelled) return;
      // A muted completion must not bring an older unread alert back on screen.
      const [latest] = items.filter(item => !item.read).slice(0, unread - previous).filter(shouldShow);
      if (!latest) return;
      const at = Date.parse(latest.created_at);
      if (Date.now() - at <= 120_000) showNotification(latest, at);
    }).catch(() => { /* Best effort when history is unavailable. */ });
    return () => { cancelled = true; };
  }, [unread, showNotification, shouldShow]);

  const dismiss = useCallback(() => {
    if (!liveAlert) return;
    if (liveAlert.id.startsWith('attempt:')) rememberDismissedAttempt(liveAlert.id);
    if (lastResult.current?.id === liveAlert.id) lastResult.current.dismissed = true;
    setLiveAlert(null);
  }, [liveAlert]);

  useEffect(() => {
    if (!liveAlert) return;
    const urgent = liveAlert.tone === 'warn' || liveAlert.tone === 'danger' || liveAlert.stickyOutcome;
    const timer = window.setTimeout(dismiss, urgent ? 25_000 : 15_000);
    return () => window.clearTimeout(timer);
  }, [liveAlert, dismiss]);

  if (presentationMode || !liveAlert) return null;
  // Mask at render time so either privacy switch also protects a banner already on screen.
  const { title, body } = notificationPreview(liveAlert, privacy, lang === 'ko');
  const safe = privacy ? notificationMasker([
    ...(data?.accounts.map(a => a.label) ?? []), status?.last_attempt_account_label, status?.next_account_label,
  ]) : (text: string) => text;
  const route = sessionNotificationRoute(liveAlert);
  const openLabel = route?.kind === 'sessions' ? t('통합 세션 보기', 'Open Sessions') : t('세션 열기', 'Open session');
  const content = <>
    <span className="flex min-h-7 items-center gap-2 pr-9">
      <HardwareLed tone={liveAlert.tone === 'info' ? 'signal' : liveAlert.tone} />
      <strong className="min-w-0 flex-1 text-[13px] wrap-anywhere">{safe(title)}</strong>
    </span>
    {body && <span className="mt-1 block max-h-[30vh] overflow-y-auto text-xs leading-relaxed wrap-anywhere whitespace-pre-line">{safe(body)}</span>}
  </>;
  return (
    <div role="status" aria-atomic="true" data-tone={liveAlert.tone}
      className="absolute top-full right-3 mt-2 w-[min(25rem,calc(100vw-1.5rem))] rounded-[9px] border border-(--border-strong) border-l-4 border-l-(--t-ink) bg-(--surface) text-(--ink) shadow-xl sm:right-5">
      {route ? <button type="button" className="block w-full cursor-pointer rounded-[8px] px-3.5 py-3 text-left hover:bg-(--surface-hover) focus-visible:outline-2"
        onClick={() => { dismiss(); onOpenSession(route, liveAlert.id); }}>
        {content}
        <span className="mt-2 flex items-center justify-end gap-1.5 border-t border-dashed border-(--border) pt-2 text-xs font-semibold">
          <Terminal size={13} aria-hidden />{openLabel}
        </span>
      </button> : <div className="px-3.5 py-3">
        {content}
        <div className="mt-2 flex justify-end border-t border-dashed border-(--border) pt-2">
          <button type="button" className="te-key inline-flex cursor-pointer items-center gap-1.5 rounded-[5px] px-2.5 py-1.5 text-xs font-semibold"
            onClick={() => { dismiss(); onOpenHistory(); }}>
            <Bell size={13} aria-hidden />{t('알림 기록', 'Alerts')}
          </button>
        </div>
      </div>}
      <button type="button" onClick={dismiss} aria-label={t('알림 닫기', 'Dismiss alert')}
        className="te-key absolute top-3 right-3.5 inline-flex size-7 cursor-pointer items-center justify-center rounded-[5px]">
        <X size={15} aria-hidden />
      </button>
    </div>
  );
});

interface ConfirmState{ title: string; body: string; confirmLabel: string; danger?: boolean; suggestion?: boolean; onConfirm: () => Promise<void> }

export function autoRenewToast(label: string, autoRenew: boolean, lang: Lang) {
  const t = tr(lang);
  return autoRenew
    ? t(`"${label}" 계정을 nocap에서 자동 갱신으로 표시했습니다.`, `Marked "${label}" as renewing in nocap.`)
    : t(`"${label}" 계정을 nocap에서 해지 예정으로 표시했습니다. 실제 해지는 서비스 웹사이트에서 해야 합니다.`,
        `Marked "${label}" as not renewing in nocap. Cancel the subscription itself on the provider's site.`);
}

export function needsAccountSetup(dashboard: Pick<DashboardResponse, 'account_store_unavailable' | 'accounts'> | null, enabledCount?: number) {
  // Setup status is fetched once. The dashboard may have recovered or discovered accounts since then.
  return enabledCount === 0 && !!dashboard && !dashboard.account_store_unavailable && !dashboard.accounts.some(a => a.enabled);
}

export function DashboardRefreshWarning({ error, lang, retry, accountsUnavailable }: { error: string | null; lang: Lang; retry: () => void; accountsUnavailable?: boolean }) {
  if (error === null && !accountsUnavailable) return null;
  const t = tr(lang);
  return (
    <div role="status" className="flex items-center justify-between gap-3 rounded-[9px] bg-[var(--warn-bg)] px-3.5 py-2 text-xs text-[var(--warn-ink)]">
      {accountsUnavailable
        ? t('저장된 계정 정보를 읽을 수 없습니다.', 'Could not read the saved accounts.')
        : t('쿼터를 갱신하지 못했습니다. 마지막으로 확인한 정보를 표시합니다.', 'Could not refresh quotas. Showing the last known data.')}
      <button type="button" className="te-key shrink-0 cursor-pointer px-2 py-1" onClick={retry}>{t('다시 시도', 'Retry')}</button>
    </div>
  );
}

export function toastMessage(message: string, lang: Lang) {
  if (/^(failed to fetch|load failed|networkerror\b.*)$/i.test(message)) {
    const t = tr(lang);
    return t('nocap 서버에 연결할 수 없습니다. 앱 실행 여부를 확인하세요.', 'Could not reach nocap server. Check that nocap is running.');
  }
  return /^(request_timeout|HTTP \d{3})$/i.test(message)
    ? formatUserFriendlyError(message, lang).title : message;
}

// A dashboard poll can be the first successful request after startup, discovery or a daemon restart.
export function analyticsRefreshDue(
  state: { analyticsReport: UsageAnalytics | null; analyticsPending: boolean; analyticsRetryAt: number },
  dashboard: Pick<DashboardResponse, 'accounts' | 'generated_at' | 'account_store_unavailable'>, now: number,
) {
  // A failed store read reports an empty list. Keep the last report until the roster is known.
  if (dashboard.account_store_unavailable || state.analyticsPending || now < state.analyticsRetryAt) return false;
  const report = state.analyticsReport;
  if (!report || state.analyticsRetryAt > 0 || dashboard.generated_at.slice(0, 10) > report.generated_at.slice(0, 10)) return true;
  const accounts = dashboard.accounts.filter(a => a.enabled);
  const generated = Date.parse(report.generated_at);
  if (accounts.some(a => a.last_synced_at && Date.parse(a.last_synced_at) > generated)) return true;
  if (!report.by_account) return false;
  const live = new Map(report.by_account.filter(row => row.tier_label !== 'Archived').map(row => [row.account_id, row.label]));
  return live.size !== accounts.length || accounts.some(a => live.get(a.id) !== a.label);
}

export function analyticsUpdate(state: { analyticsSeq: number; analyticsRange: AnalyticsRange; analyticsRollback: AnalyticsRange | null }, seq: number, report?: UsageAnalytics) {
  if (seq !== state.analyticsSeq) return null;
  if (report && (report.range ?? '30d') === state.analyticsRange) return { range: state.analyticsRange, report };
  return state.analyticsRollback && { range: state.analyticsRollback, report: null };
}

export function relayCompletion(current: RelayPreviewRequest | null, source: RelayPreviewRequest, threadId: string | null, lang: Lang, error?: string) {
  if (current === source) return threadId ? { kind: 'thread', threadId } as const : null;
  const t = tr(lang);
  return { kind: 'toast', message: threadId
    ? t('릴레이 대화가 시작되었습니다.', 'Relay chat started.')
    : error ? t(`릴레이 인계 실패 · ${error}`, `Relay handoff failed · ${error}`)
    : t('릴레이 대화를 시작하지 못했습니다.', 'Could not start the relay chat.') } as const;
}

// A dropped PATCH can still be waiting for the store to flush when the tab reloads.
const SWITCH_SAVE = 'nocap-pending-switch-settings';
type SwitchSave = { until: number; patch: Partial<AutoFailoverSettings> };
function pendingSwitchSave() {
  let pending: SwitchSave | undefined;
  try {
    const saved = JSON.parse(sessionStorage.getItem(SWITCH_SAVE) ?? 'null');
    if (saved?.until > Date.now() && saved.patch) pending = saved;
  } catch { /* storage disabled */ }
  return {
    get current() { return pending; },
    set current(value: SwitchSave | undefined) {
      pending = value;
      try {
        if (value) sessionStorage.setItem(SWITCH_SAVE, JSON.stringify(value));
        else sessionStorage.removeItem(SWITCH_SAVE);
      } catch { /* keep the in-window value */ }
    },
  };
}

/** Native navigation closes every layer above the views so the destination stays visible.
 * A plain view change preserves typed input in Add Account, Edit Account and relay review.
 * In demo mode those dialogs only show a notice, so they close too. */
export function nativeOverlayActions(setView: NonNullable<Window['__nocapOpenView']>, closePanels: () => void, closeForms: () => void, demo: boolean) {
  const closeOverlays = () => { closePanels(); closeForms(); };
  const openView: typeof setView = view => { if (demo) closeOverlays(); else closePanels(); setView(view); };
  return { openView, closeOverlays };
}

export default function App() {
  useWindowFileDropGuard();
  const [recapOpen, setRecapOpen] = useState(false);
  const [vaultOpen, setVaultOpen] = useState(false);
  const [cmdkOpen, setCmdkOpen] = useState(false);
  const [view, setView] = useStoredState<'quotas' | 'sessions' | 'api' | 'bots'>('nocap-view', s => (s === 'sessions' || s === 'api' || s === 'bots' ? s : 'quotas'), idStr);
  const [botsNav, setBotsNav] = useState<BotsNavigation | null>(null);
  const [discardedBotDraft, setDiscardedBotDraft] = useState<BotDraftSnapshot | null>(null);
  const [botsCounts, setBotsCounts] = useState<{ activeRuns: number; pendingNeedsYou: number } | null>(null);
  const [apiStudioVisited, setApiStudioVisited] = useState(view === 'api');
  useEffect(() => { if (view === 'api') setApiStudioVisited(true); }, [view]);

  const [dark, setDark] = useState(() => readPreference('nocap-theme') === 'dark');
  const [lang, setLang] = useState<Lang>(() => (readPreference('nocap-lang') === 'ko' ? 'ko' : 'en'));
  const [privacyMask, setPrivacy] = useStoredState('nocap-privacy', s => s === '1', boolStr);
  const [presentationMode, setPresentationMode] = useStoredState('nocap-presentation', s => s === '1', boolStr);
  const [demoControlBlocked, setDemoControlBlocked] = useState(false);
  const showDemoNotice = useCallback(() => setDemoControlBlocked(true), []);
  const blockDemo = presentationMode ? showDemoNotice : undefined;
  const privacy = privacyMask || presentationMode;
  const [previewOffsetMins, setPreviewOffsetMins] = useState(0);
  const [relaySource, setRelaySource] = useState<RelayPreviewRequest | null>(null);
  const relaySourceRef = useRef<RelayPreviewRequest | null>(null);
  const [relayThreads, setRelayThreads] = useState<HarnessThreadSummary[]>([]);
  const [filter, setFilter] = useStoredState<'all' | ProviderKind>('nocap-quotas-filter', s => (s === 'codex' || s === 'claude' || s === 'antigravity' ? s : 'all'), idStr);
  const [groupByProvider, setGroupByProvider] = useStoredState('nocap-quotas-group', s => s === '1', boolStr);
  const [analyticsRange, setAnalyticsRange] = useStoredState<AnalyticsRange>('nocap-analytics-range', reportRange, idStr);

  const [data, setData] = useState<DashboardResponse | null>(null);
  const [analytics, setAnalytics] = useState<UsageAnalytics | null>(null);
  const displayData = useMemo(() => presentationMode && data ? demoDashboard(data, lang) : data, [data, presentationMode, lang]);
  const poolThreshold = data?.auto_failover?.enabled && data.auto_failover.antigravity ? data.auto_failover.threshold_percent : undefined;
  const displayAnalytics = useMemo(() => presentationMode && analytics ? {
    ...analytics,
    by_account: analytics.by_account?.map((a, i) => ({ ...a, label: alias(i), email: null })),
    top_projects: analytics.top_projects.map((p, i) => ({ ...p, project: 'WORKSPACE ' + String(i + 1).padStart(2, '0') })),
  } : analytics, [analytics, presentationMode]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [refreshingAll, setRefreshingAll] = useState(false);
  const [refreshingIds, setRefreshingIds] = useState<Set<string>>(() => new Set());
  const [togglingNotif, setTogglingNotif] = useState(false);
  const [togglingAutoRenewId, setTogglingAutoRenewId] = useState<string | null>(null);
  const [activatingId, setActivatingId] = useState<string | null>(null);
  const [probingId, setProbingId] = useState<string | null>(null);
  const [installedBrowsers, setInstalledBrowsers] = useState<InstalledBrowser[]>([]);
  const [redeemingCreditKey, setRedeemingCreditKey] = useState<string | null>(null);
  const [starting5h, setStarting5h] = useState<Map<string, string[]>>(() => new Map());
  const [refreshingNews, setRefreshingNews] = useState(false);
  const [discovering, setDiscovering] = useState(false);
  const [pairingOpen, setPairingOpen] = useState(false);
  const [notifHistoryOpen, setNotifHistoryOpen] = useState(false);
  const [unreadNotifs, setUnreadNotifs] = useState(0);
  const [sessionsNavigation, setSessionsNavigation] = useState<SessionsNavigation | null>(null);
  const [remoteBadge, setRemoteBadge] = useState<'online' | 'waiting' | 'off' | null>(null);
  const [addOpen, setAddOpen] = useState(false);
  const [setupOpen, setSetupOpen] = useState<boolean | null>(null);
  const [settingsTab, setSettingsTab] = useState<SettingsTab | 'autoFailover'>('general');
  const [autoCheckUpdateSeq, setAutoCheckUpdateSeq] = useState(0);
  const [setupStatus, setSetupStatus] = useState<SetupStatus | null>(null);
  const [updateStatus, setUpdateStatus] = useState<UpdateStatus | null>(null);
  const build = displayBuild(updateStatus?.current_version);
  const [editing, setEditing] = useState<PublicAccount | null>(null);
  const [perksAccountId, setPerksAccountId] = useState<string | null>(null);
  const [claimingPerkId, setClaimingPerkId] = useState<string | null>(null);
  const [openingPerkId, setOpeningPerkId] = useState<string | null>(null);
  const [apiPinBusyId, setApiPinBusyId] = useState<string | null>(null);
  const [apiCreditRevision, setApiCreditRevision] = useState(0);
  const [pendingApiSessionLaunch, setPendingApiSessionLaunch] = useState<{ provider: ProviderKind; accountId: string; seq: number; commandId: string } | null>(null);
  const [pendingSwitchAccountId, setPendingSwitchAccountId] = useState<string | null>(null);
  const [apiKeySetupTarget, setApiKeySetupTarget] = useState<{ accountId: string; seq: number } | null>(null);
  const [switchFeedback, setSwitchFeedback] = useState('');
  const [switchSave] = useState(pendingSwitchSave);
  const [switchUnconfirmed, setSwitchUnconfirmed] = useState(!!switchSave.current);
  const [toast, setToast] = useState<string | null>(null);
  // A detailed error shown before masking may quote a prompt or other private text.
  useLayoutEffect(() => { if (privacy) setToast(null); }, [privacy]);
  const [confirmDialog, setConfirmDialog] = useState<ConfirmState | null>(null);
  const [confirmBusy, setConfirmBusy] = useState(false);

  const refs = useRef({
    analyticsSeq: 0, analyticsRange, analyticsRollback: null as AnalyticsRange | null,
    analyticsReport: null as UsageAnalytics | null, analyticsPending: false, analyticsRetryAt: 0,
    dashboardSeq: 0, dashboardAt: 0, savedSwitch: undefined as DashboardResponse['auto_failover'], lastFetch: 0, activating: false,
    refreshingAll: false, discovering: false,
    starting5h: new Map<string, Set<string>>(), toastTimer: null as number | null,
    autoStartTimer: null as number | null, nativeNav: false, apiPinLock: false, handoffSeq: 0,
  });
  const privacyRef = useRef(privacy);
  const accountsRef = useRef(data?.accounts);
  const relayThreadsRef = useRef(relayThreads);
  useLayoutEffect(() => { privacyRef.current = privacy; accountsRef.current = data?.accounts; }, [privacy, data?.accounts]);
  useLayoutEffect(() => { relayThreadsRef.current = relayThreads; }, [relayThreads]);

  const txt = TEXT[lang];
  const t = tr(lang);

  const onSessionsNavigated = useCallback((req: SessionsNavigation) => setSessionsNavigation(cur => (cur === req ? null : cur)), []);
  const selectAccount = useCallback((id: string) => { const a = accountsRef.current?.find(x => x.id === id); if (a) setEditing(a); }, []);
  const openAddAccount = useCallback(() => setAddOpen(true), []);
  const openRecap = useCallback(() => setRecapOpen(true), []);
  const openVault = useCallback(() => setVaultOpen(true), []);
  const openPairing = useCallback(() => setPairingOpen(true), []);
  const openNotifHistory = useCallback(() => setNotifHistoryOpen(true), []);
  const openSessionsView = useCallback(() => setView('sessions'), [setView]);
  const clearPreview = useCallback(() => setPreviewOffsetMins(0), []);
  const jumpToAnalytics = useCallback(() => document.getElementById('nocap-analytics-anchor')?.scrollIntoView({
    behavior: window.matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth', block: 'start',
  }), []);
  const openSettings = useCallback((tab?: SettingsTab | 'autoFailover', checkUpdate = false) => {
    setCmdkOpen(false);
    const count = accountsRef.current?.length ?? setupStatus?.accounts_count ?? 1;
    setSettingsTab(tab ?? (count === 0 && !data?.account_store_unavailable ? 'setup' : 'general'));
    if (checkUpdate) setAutoCheckUpdateSeq(n => n + 1);
    setSetupOpen(true);
  }, [setupStatus?.accounts_count, data?.account_store_unavailable]);

  const showToast = useCallback((msg: string) => {
    setToast(msg);
    if (refs.current.toastTimer !== null) window.clearTimeout(refs.current.toastTimer);
    refs.current.toastTimer = window.setTimeout(() => { setToast(null); refs.current.toastTimer = null; }, 3200);
  }, []);

  const safeErrorMessage = useCallback((e: unknown, fallback: string) =>
    !privacyRef.current && e instanceof Error && e.message ? e.message : fallback, []);

  const refreshAnalytics = useCallback(() => {
    const state = refs.current;
    const seq = ++state.analyticsSeq;
    state.analyticsPending = true;
    const finish = (next?: UsageAnalytics) => {
      if (seq !== state.analyticsSeq) return;
      state.analyticsPending = false;
      const update = analyticsUpdate(state, seq, next);
      state.analyticsRetryAt = update?.report ? 0 : Date.now() + 30_000;
      if (!update) return;
      state.analyticsRollback = null;
      if (update.report) {
        state.analyticsReport = update.report;
        setAnalytics(prev => reuseIfUnchanged(prev, update.report));
      } else {
        state.analyticsRange = update.range;
        setAnalyticsRange(update.range);
        showToast(t('선택한 기간의 리포트를 불러오지 못했습니다. 다시 시도해 주세요.', 'Could not load the selected report period. Please try again.'));
      }
    };
    void api.getAnalytics(state.analyticsRange).then(finish, () => finish());
  }, [lang, showToast]);

  const handleChangeAnalyticsRange = useCallback((next: AnalyticsRange) => {
    refs.current.analyticsRollback ??= refs.current.analyticsRange;
    refs.current.analyticsRange = next;
    setAnalyticsRange(next);
    refreshAnalytics();
  }, [refreshAnalytics]);

  const dashboardRead = useRef<{ seq: number; lang: Lang; promise: Promise<DashboardResponse | undefined> } | null>(null);
  const readDashboard = useCallback(async (seq: number): Promise<DashboardResponse | undefined> => {
    refs.current.lastFetch = Date.now();
    try {
      const res = await api.getDashboard(lang);
      if (seq !== refs.current.dashboardSeq) return;
      refs.current.dashboardAt = Date.parse(res.generated_at);
      refs.current.savedSwitch = undefined;
      const pending = switchSave.current;
      if (!pending || Date.now() >= pending.until || Object.entries(pending.patch).every(([k, v]) => res.auto_failover?.[k as keyof AutoFailoverSettings] === v)) {
        if (pending) switchSave.current = undefined;
        setSwitchUnconfirmed(false);
        setSwitchFeedback('');
      }
      setData(prev => reconcileDashboard(prev, res));
      setLoadError(null);
      if (analyticsRefreshDue(refs.current, res, Date.now())) refreshAnalytics();
      return res;
    } catch (e) {
      if (seq !== refs.current.dashboardSeq) return;
      if (e instanceof DOMException && e.name === 'AbortError') return await readDashboard(seq);
      console.error(e);
      setLoadError(e instanceof Error ? e.message : 'Failed to connect to nocap server');
    } finally {
      if (dashboardRead.current?.seq === seq) dashboardRead.current = null;
      if (seq === refs.current.dashboardSeq) setLoading(false);
    }
  }, [lang, refreshAnalytics, switchSave]);

  const loadDashboard = useCallback(() => {
    // A poll joining a suggestion or settings check shares its result and sequence.
    const read = dashboardRead.current;
    if (read?.seq === refs.current.dashboardSeq && read.lang === lang) return read.promise;
    const seq = ++refs.current.dashboardSeq;
    const promise = readDashboard(seq);
    dashboardRead.current = { seq, lang, promise };
    return promise;
  }, [lang, readDashboard]);

  const applyDashboard = useCallback((next: DashboardResponse) => {
    // Mutations and API Studio can deliver a snapshot after a newer poll or settings save.
    const { dashboardAt, savedSwitch } = refs.current;
    const at = Date.parse(next.generated_at);
    if (at < dashboardAt || (savedSwitch && reuseIfUnchanged(savedSwitch, next.auto_failover) !== savedSwitch)) {
      void loadDashboard();
      return;
    }
    ++refs.current.dashboardSeq;
    refs.current.dashboardAt = at;
    refs.current.lastFetch = Date.now();
    setData(prev => reconcileDashboard(prev, next));
    setLoading(false);
    setLoadError(null);
  }, [loadDashboard]);

  const refreshSwitch = useCallback(() => {
    invalidateDashboard();
    dashboardRead.current = null;
    return loadDashboard();
  }, [loadDashboard]);

  const openAutoFailover = useCallback(() => {
    void refreshSwitch();
    openSettings('autoFailover');
  }, [openSettings, refreshSwitch]);

  const refreshAfterAccountChange = useCallback(() => {
    setApiCreditRevision(r => r + 1);
    void loadDashboard();
    refreshAnalytics();
  }, [loadDashboard, refreshAnalytics]);

  const pollThreads = view === 'quotas' || cmdkOpen;
  useEffect(() => {
    if (!pollThreads) return;
    let alive = true;
    let lastStart = 0;
    const refresh = () => {
      // `focus` and `visibilitychange` fire together on return: one fetch covers both.
      if (document.hidden || Date.now() - lastStart < 1_000) return;
      lastStart = Date.now();
      void api.getHarnessThreads().then(threads => { if (alive) setRelayThreads(prev => reuseIfUnchanged(prev, threads)); }).catch(() => {});
    };
    refresh();
    const stopPoll = visibleInterval(refresh, 15_000);
    window.addEventListener('focus', refresh);
    document.addEventListener('visibilitychange', refresh);
    return () => {
      alive = false;
      stopPoll();
      window.removeEventListener('focus', refresh);
      document.removeEventListener('visibilitychange', refresh);
    };
  }, [pollThreads]);

  const onOpenRelay = useCallback((source: RelayPreviewRequest) => {
    relaySourceRef.current = { ...source };
    setRelaySource(relaySourceRef.current);
  }, []);
  const closeRelay = useCallback(() => {
    relaySourceRef.current = null;
    setRelaySource(null);
  }, []);
  const openAdvisorRelay = useCallback((source?: ProviderKind | RelayPreviewRequest) => {
    if (typeof source === 'object' && (source.source_thread_id || source.source_session_id)) {
      onOpenRelay(source);
      return;
    }
    const provider = typeof source === 'string' ? source : source?.source_provider;
    const candidates = relayThreadsRef.current.filter(t => !provider || t.provider === provider);
    const thread = candidates.find(t => t.status === 'error') ?? candidates.find(t => t.status === 'running') ?? candidates[0];
    if (thread) onOpenRelay({ source_thread_id: thread.thread_id, source_provider: thread.provider,
      target_provider: typeof source === 'object' ? source.target_provider : undefined });
    else setView('sessions');
  }, [onOpenRelay, setView]);
  const protectedCapacity = useMemo(() => displayData?.protected_capacity ?? [], [displayData?.protected_capacity]);
  const saveProtectedCapacity = useCallback(async (next: ProtectedCapacityPolicy[] | ProtectedCapacityPolicy) => {
    if (presentationMode) return;
    try {
      const policies = Array.isArray(next) ? next : [...protectedCapacity.filter(p => p.provider !== next.provider), next];
      const reply = await api.updateProtectedCapacity(policies);
      if (!reply.ok) throw Error(t('보호 용량을 저장하지 못했습니다.', 'Could not save protected capacity.'));
      setData(prev => prev && { ...prev, protected_capacity: reply.protected_capacity });
      void loadDashboard();
    } catch (e) {
      showToast(safeErrorMessage(e, t('보호 용량을 저장하지 못했습니다.', 'Could not save protected capacity.')));
      throw e;
    }
  }, [lang, loadDashboard, presentationMode, protectedCapacity, safeErrorMessage, showToast]);
  // Optional channel controls also work with the pre-bridge panel signatures.
  const mixerExtras: Record<string, unknown> = {
    previewOffsetMins, onClearPreview: clearPreview,
    protectedCapacity, onUpdateProtectedCapacity: saveProtectedCapacity, presentationMode,
    activeRunningCount: relayThreads.filter(t => t.status === 'running' || t.status === 'stopping').length,
    pendingApprovalsCount: relayThreads.reduce((n, t) => n + t.pending_approval_count, 0),
    onOpenRelay: openAdvisorRelay,
  };
  const timelineExtras: Record<string, unknown> = { previewOffsetMins, onPreviewOffsetChange: setPreviewOffsetMins, presentationMode };

  // Theme & lang DOM sync
  useEffect(() => {
    const root = document.documentElement;
    root.classList.add('no-theme-transition');
    root.classList.toggle('dark', dark);
    void root.offsetHeight;
    const frame = requestAnimationFrame(() => root.classList.remove('no-theme-transition'));
    writePreference('nocap-theme', dark ? 'dark' : 'light');
    return () => cancelAnimationFrame(frame);
  }, [dark]);
  useEffect(() => {
    try {
      (window as { webkit?: { messageHandlers?: { nocapSync?: { postMessage?: (v: unknown) => void } } } })
        .webkit?.messageHandlers?.nocapSync?.postMessage?.({ action: 'setPrivacy', enabled: privacyMask || presentationMode });
    } catch { /* ignore outside macOS WebKit */ }
  }, [privacyMask, presentationMode]);
  useEffect(() => {
    document.documentElement.lang = lang;
    writePreference('nocap-lang', lang);
    syncNativeLanguage(lang);
  }, [lang]);

  // Cleanup timers on unmount
  useEffect(() => () => {
    if (refs.current.toastTimer !== null) window.clearTimeout(refs.current.toastTimer);
    if (refs.current.autoStartTimer !== null) window.clearTimeout(refs.current.autoStartTimer);
  }, []);

  useEffect(() => { void loadDashboard(); }, [loadDashboard]);
  useEffect(() => {
    if (setupOpen && settingsTab === 'general') void loadDashboard();
  }, [setupOpen, settingsTab, loadDashboard]);
  useEffect(() => { refreshAnalytics(); }, []);

  const hasPendingIdle5h = useMemo(() => {
    const auto5h = data?.auto_start_5h;
    if (!data || !auto5h?.enabled) return false;
    const nowMs = Date.now();
    return data.accounts.some(acc =>
      acc.enabled && auto5h[acc.provider] && resolveSession5hMode(acc) !== 'weekly_only'
      && (acc.has_credentials || acc.provider === 'antigravity')
      && acc.windows.some(w => w.id !== 'manual-session' && is5hSessionWindow(w)
        && (!w.resets_at || Date.parse(w.resets_at) <= nowMs)
        && w.remaining_percent !== null && w.remaining_percent >= 99 && hasAccountWeeklyRoom(acc, w)),
    );
  }, [data]);

  const redeem = data?.auto_redeem_status;
  const trigger = redeem && redeem.armed_count > 0 && !redeem.next_skip_reason && redeem.next_trigger_at
    ? Date.parse(redeem.next_trigger_at) : NaN;
  // Identical dashboard responses retain their reference. Wake at each window boundary even then.
  const [redeemClock, setRedeemClock] = useState(Date.now);
  const hasImminentAutoRedeem = useMemo(() => {
    const remaining = trigger - Date.now();
    return remaining >= -120_000 && remaining <= 300_000;
  }, [trigger, redeemClock]);
  useEffect(() => {
    const remaining = trigger - Date.now();
    if (!Number.isFinite(remaining) || (!hasImminentAutoRedeem && remaining < -120_000)) return;
    const delay = hasImminentAutoRedeem ? remaining + 120_001 : remaining - 300_000;
    const id = window.setTimeout(() => setRedeemClock(Date.now()), Math.min(Math.max(0, delay), 2_147_483_647));
    return () => window.clearTimeout(id);
  }, [trigger, hasImminentAutoRedeem, redeemClock]);

  const pollMs = switchUnconfirmed ? 1_000 : hasImminentAutoRedeem || data?.auto_failover?.enabled ? 5_000 : hasPendingIdle5h ? 6_000 : 30_000;
  useEffect(() => {
    const tick = () => { if (document.visibilityState !== 'hidden') void loadDashboard(); };
    const onVis = () => { if (Date.now() - refs.current.lastFetch >= Math.min(8_000, pollMs)) tick(); };
    const stopPoll = visibleInterval(tick, pollMs);
    document.addEventListener('visibilitychange', onVis);
    return () => { stopPoll(); document.removeEventListener('visibilitychange', onVis); };
  }, [loadDashboard, pollMs]);

  // Remote badge poll (visibility-aware)
  useEffect(() => {
    if (pairingOpen) return;
    let cancelled = false;
    const check = async () => {
      if (document.hidden) return;
      try {
        const r = await api.getRemoteStatus();
        const online = r.devices.some(d => typeof d.connected === 'boolean' ? d.connected : (!!d.last_seen_at && Date.now() - Date.parse(d.last_seen_at) < 60_000));
        if (!cancelled) setRemoteBadge(!r.listening ? 'off' : online ? 'online' : 'waiting');
      } catch { if (!cancelled) setRemoteBadge(null); }
    };
    void check();
    const stopPoll = visibleInterval(check, 30_000);
    document.addEventListener('visibilitychange', check);
    return () => { cancelled = true; stopPoll(); document.removeEventListener('visibilitychange', check); };
  }, [pairingOpen]);

  // Mount-once metadata: browsers, setup status, update check
  useEffect(() => {
    api.getBrowsers().then(setInstalledBrowsers).catch(() => {});
    api.getSetupStatus().then(s => {
      setSetupStatus(s);
      if (s.accounts_count > 0) writePreference('nocap-onboarding-done', '1');
    }).catch(() => {});
    const tmr = window.setTimeout(() => { api.checkUpdates(false).then(setUpdateStatus).catch(() => {}); }, 1500);
    return () => window.clearTimeout(tmr);
  }, []);

  const needsSetup = needsAccountSetup(data, setupStatus?.accounts_count);
  useEffect(() => {
    if (needsSetup && setupOpen === null && !refs.current.nativeNav && !readPreference('nocap-onboarding-done')) {
      setSettingsTab('setup'); setSetupOpen(true);
    }
  }, [needsSetup, setupOpen]);

  // Native macOS bridge
  useEffect(() => {
    if (typeof data?.unread_notifications_count === 'number') setUnreadNotifs(data.unread_notifications_count);
  }, [data?.unread_notifications_count]);

  useEffect(() => {
    const { openView, closeOverlays } = nativeOverlayActions(setView, () => {
      setCmdkOpen(false); setDemoControlBlocked(false);
      setSetupOpen(o => (o === null ? null : false));
      setPerksAccountId(null); setConfirmDialog(null); setPendingSwitchAccountId(null);
      setNotifHistoryOpen(false); setPairingOpen(false); setVaultOpen(false); setRecapOpen(false);
    }, () => { setAddOpen(false); setEditing(null); closeRelay(); }, !!blockDemo);
    const navigate = (req: SessionsNavigation) => {
      refs.current.nativeNav = true;
      closeOverlays();
      if (req.kind === 'pairing') setPairingOpen(true);
      if (req.kind !== 'pairing') setView('sessions');
      setSessionsNavigation(req);
    };
    const billingBridge = (eventName: string) => (payload: BillingSyncResult | ApiCreditBalanceSyncPayload) => {
      if (payload?.status === 'matched') invalidateDashboard();
      window.dispatchEvent(new CustomEvent(eventName, { detail: payload }));
      if (payload?.status === 'matched') void loadDashboard();
    };
    window.__nocapOpenSettings = (tab, checkUpdate) => {
      setNotifHistoryOpen(false);
      if (tab === 'autoFailover') refreshSwitch();
      openSettings(tab ?? 'general', Boolean(checkUpdate));
    };
    window.__nocapOpenNotifications = () => {
      closeOverlays();
      setNotifHistoryOpen(true);
    };
    window.__nocapOpenView = openView;
    window.__nocapOpenCommandPalette = () => { if (!isModalOpen()) setCmdkOpen(true); };
    window.__nocapOpenBots = (tab = 'bots', id) => {
      refs.current.nativeNav = true;
      closeOverlays();
      setBotsNav({ tab: tab === 'needs_you' ? 'needs_you' : 'bots', targetId: id ?? null, seq: ++refs.current.handoffSeq });
      setView('bots');
    };
    window.__nocapNewChat = () => navigate({ kind: 'new' });
    window.__nocapOpenPairing = () => navigate({ kind: 'pairing' });
    window.__nocapOpenThread = id => { if (id) navigate({ kind: 'thread', threadId: id }); };
    window.__nocapOpenSession = (provider, sessionId, resumeId) => {
      const route = sessionNotificationRoute({ action: 'open_session_chat', session_target: { provider, session_id: sessionId, resume_id: resumeId } });
      if (route?.kind === 'session') navigate(route);
    };
    window.__nocapSwitchAccount = id => {
      if (!id) return;
      if (blockDemo) return blockDemo();
      refs.current.nativeNav = true;
      closeOverlays();
      setView('quotas');
      setPendingSwitchAccountId(id);
    };
    window.__nocapOnGoogleBillingSynced = billingBridge('nocap-google-billing-synced');
    window.__nocapOnClaudeBillingSynced = billingBridge('nocap-claude-billing-synced');
    window.__nocapOnApiCreditBalanceSynced = billingBridge('nocap-api-credit-balance-synced');
    return () => {
      delete window.__nocapOpenSettings; delete window.__nocapOpenNotifications; delete window.__nocapOpenView; delete window.__nocapOpenBots; delete window.__nocapOpenThread; delete window.__nocapOpenSession;
      delete window.__nocapSwitchAccount; delete window.__nocapNewChat; delete window.__nocapOpenPairing; delete window.__nocapOnGoogleBillingSynced;
      delete window.__nocapOnClaudeBillingSynced; delete window.__nocapOnApiCreditBalanceSynced;
      delete window.__nocapOpenCommandPalette;
    };
  }, [openSettings, loadDashboard, refreshSwitch, setView, closeRelay, blockDemo]);

  useEscape(!!confirmDialog, () => setConfirmDialog(null), () => confirmBusy);

  const perksAccount = useMemo(() => (perksAccountId ? data?.accounts.find(a => a.id === perksAccountId) ?? null : null), [perksAccountId, data?.accounts]);
  useEffect(() => { if (perksAccountId && data && !perksAccount) setPerksAccountId(null); }, [perksAccountId, data, perksAccount]);

  // Unified account switcher for Codex / Claude / Antigravity
  const handleActivateProvider = useCallback((acc: PublicAccount, suggestion = false) => {
    if (refs.current.activating) return;
    const label = maskIdentity(acc.label, privacyRef.current);
    const meta = {
      codex: {
        title: t('Codex CLI 계정 전환', 'Switch Codex CLI Account'),
        body: t(
          `Codex 계정을 "${label}" 계정으로 바꿀까요? 새 터미널 세션부터 적용됩니다. Codex 앱은 다시 열어 주세요.`,
          `Switch Codex to "${label}"? New terminal sessions will use it. Reopen the Codex app to apply the change.`,
        ),
        fail: t('Codex CLI 계정 전환 실패', 'Failed to switch Codex CLI account'),
        call: () => api.activateCodexAccount(acc.id, lang, suggestion),
        okMsg: (name: string) => t(`Codex CLI가 "${name}" 계정으로 전환되었습니다.`, `Codex CLI switched to "${name}".`),
      },
      claude: {
        title: t('Claude Code CLI 계정 전환', 'Switch Claude Code CLI Account'),
        body: t(
          `Claude Code를 "${label}" 계정으로 바꿀까요? 새 세션부터 적용됩니다. Claude 데스크톱 앱의 계정은 그대로입니다.`,
          `Switch Claude Code to "${label}"? New sessions will use it. Your Claude desktop account stays the same.`,
        ),
        fail: t('Claude CLI 계정 전환 실패', 'Failed to switch Claude CLI account'),
        call: () => api.activateClaudeAccount(acc.id, lang, suggestion),
        okMsg: (name: string) => t(`Claude CLI가 "${name}" 계정으로 전환되었습니다.`, `Claude CLI switched to "${name}".`),
      },
      antigravity: {
        title: t('Antigravity 계정 전환', 'Switch Antigravity Account'),
        body: t(
          `Antigravity를 "${label}" 계정으로 바꿀까요? 앱이나 CLI를 다시 열면 적용됩니다.`,
          `Switch Antigravity to "${label}"? Reopen the app or CLI to use it.`,
        ),
        fail: t('Antigravity 계정 전환 실패', 'Failed to switch Antigravity account'),
        call: () => api.activateAntigravityAccount(acc.id, lang, suggestion),
        okMsg: (name: string) => t(`Antigravity를 "${name}" 계정으로 전환했습니다.`, `Antigravity switched to "${name}".`),
      },
    }[acc.provider];

    setConfirmDialog({
      title: meta.title, body: meta.body, confirmLabel: t('지금 전환', 'Switch Now'), suggestion,
      onConfirm: async () => {
        if (refs.current.activating) return;
        refs.current.activating = true; setActivatingId(acc.id);
        try {
          const res = await meta.call();
          if (!res.ok) throw new Error(res.daemon_note || meta.fail);
          applyDashboard(res.dashboard);
          const message = privacyRef.current ? t('계정을 바꿨습니다.', 'Account switched.') : meta.okMsg(res.activated_label);
          showToast(res.daemon_note ? `${message} ${res.daemon_note}` : message);
        } catch (e) { showToast(safeErrorMessage(e, meta.fail)); }
        finally { refs.current.activating = false; setActivatingId(null); }
      },
    });
  }, [lang, applyDashboard, showToast, safeErrorMessage]);

  // Explicit overlay guard shared across global shortcuts (covers Vault & Recap too)
  const otherOverlayOpen = demoControlBlocked || !!relaySource || addOpen || Boolean(setupOpen) || pairingOpen || notifHistoryOpen || vaultOpen || recapOpen || Boolean(editing) || Boolean(perksAccountId) || Boolean(confirmDialog);

  // Cmd+Enter quick-switch to #1 (properly scoped deps!)
  const shortcutBlocked = view !== 'quotas' || cmdkOpen || otherOverlayOpen || Boolean(activatingId);
  const topRecId = presentationMode ? undefined : data?.recommendations.find(r => (r.eligible_remaining_pct ?? 100) > 0)?.account_id;
  useEffect(() => {
    if (shortcutBlocked || !topRecId) return;
    const onKey = (e: KeyboardEvent) => {
      if (!(e.metaKey || e.ctrlKey) || e.key !== 'Enter') return;
      const el = e.target as HTMLElement | null;
      if (el && (['INPUT', 'TEXTAREA', 'SELECT'].includes(el.tagName) || el.isContentEditable)) return;
      const topAcc = accountsRef.current?.find(a => a.id === topRecId);
      if (!topAcc || topAcc.is_active_local || !topAcc.has_credentials) return;
      e.preventDefault();
      handleActivateProvider(topAcc);
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [shortcutBlocked, topRecId, handleActivateProvider]);

  const openChats = useCallback((req: SessionsNavigation) => { setSessionsNavigation(req); setView('sessions'); }, [setView]);

  // Shortcuts that work in every view, also from inside a text field. SessionsView answers ⌘⇧O and ⌘⇧F itself while it is open.
  useEffect(() => { if (otherOverlayOpen) setCmdkOpen(false); }, [otherOverlayOpen]);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return;
      const run = ({
        k: () => setCmdkOpen(!cmdkOpen),
        ',': () => openSettings('general', false),
        ...((view !== 'sessions' || cmdkOpen) && !presentationMode && {
          'shift+o': () => { setCmdkOpen(false); openChats({ kind: 'new' }); },
          'shift+f': () => { setCmdkOpen(false); openChats({ kind: 'search', query: '' }); },
        }),
      } as Record<string, (() => void) | undefined>)[shortcutOf(e)];
      if (!run) return;
      e.preventDefault();
      if (!e.repeat && (cmdkOpen || !isModalOpen())) run();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [view, cmdkOpen, presentationMode, openSettings, openChats]);

  const handleToggleAutoRenew = useCallback(async (acc: PublicAccount) => {
    const autoRenew = !acc.billing.auto_renew;
    setTogglingAutoRenewId(acc.id);
    try {
      await api.patchAccount(acc.id, { auto_renew: autoRenew });
      setApiCreditRevision(r => r + 1);
      await loadDashboard();
      const label = maskIdentity(acc.label, privacyRef.current);
      showToast(autoRenewToast(label, autoRenew, lang));
    } catch { showToast(t('자동 갱신 설정을 변경하지 못했습니다.', 'Failed to change auto-renew.')); }
    finally { setTogglingAutoRenewId(null); }
  }, [lang, loadDashboard, showToast]);

  const handleRefreshAll = useCallback(async () => {
    if (blockDemo) return blockDemo();
    if (refs.current.refreshingAll) return;
    refs.current.refreshingAll = true;
    setRefreshingAll(true);
    try { applyDashboard(await api.refreshAll(lang)); refreshAnalytics(); showToast(t('모든 계정과 피드를 갱신했습니다.', 'All accounts & feeds refreshed.')); }
    catch (e) { showToast(e instanceof Error ? e.message : t('갱신 실패', 'Refresh failed')); }
    finally { refs.current.refreshingAll = false; setRefreshingAll(false); }
  }, [lang, applyDashboard, refreshAnalytics, showToast, blockDemo]);

  const handleDiscover = useCallback(async () => {
    if (blockDemo) return blockDemo();
    if (refs.current.discovering) return;
    refs.current.discovering = true;
    setDiscovering(true);
    try {
      const res = await api.discoverLocal(true, lang);
      setApiCreditRevision(r => r + 1);
      applyDashboard(res.dashboard); refreshAnalytics();
      showToast(t(`로컬 감지 완료 (신규 ${res.added}건 · 갱신 ${res.updated}건)`, `Local scan done (+${res.added}, updated ${res.updated})`));
    } catch { showToast(t('로컬 계정 감지 오류', 'Local discovery error')); }
    finally { refs.current.discovering = false; setDiscovering(false); }
  }, [lang, applyDashboard, refreshAnalytics, showToast, blockDemo]);

  const handleRefreshOne = useCallback(async (id: string) => {
    setRefreshingIds(p => new Set(p).add(id));
    try { applyDashboard(await api.refreshOne(id, lang)); refreshAnalytics(); }
    catch (e) { showToast(e instanceof Error ? e.message : t('계정 갱신 실패', 'Refresh failed')); }
    finally { setRefreshingIds(p => { const n = new Set(p); n.delete(id); return n; }); }
  }, [lang, applyDashboard, refreshAnalytics, showToast]);

  const handleOpenClaudeApp = useCallback(async (acc: PublicAccount) => {
    const fail = t('Claude 앱을 열지 못했습니다.', 'Could not open Claude.app.');
    try {
      const res = await api.openClaudeApp(acc.id);
      const safeLabel = privacyRef.current ? t('전용 프로필', 'Isolated profile') : res.label;
      showToast(!res.ok ? fail
        : res.already_running ? t(`"${safeLabel}" 전용 Claude 앱 창을 앞으로 가져왔습니다.`, `Focused dedicated Claude.app window for "${safeLabel}".`)
        : res.first_launch ? t(`"${safeLabel}" 전용 Claude 앱을 새로 열었습니다. 최초 1회만 이 계정으로 로그인하면 다음부터 자동 유지됩니다.`, `Opened dedicated Claude.app profile for "${safeLabel}". Sign in once and it stays logged in separately.`)
        : t(`"${safeLabel}" 전용 Claude 앱을 열었습니다.`, `Opened dedicated Claude.app for "${safeLabel}".`));
    } catch (e) { showToast(safeErrorMessage(e, fail)); }
  }, [lang, showToast, safeErrorMessage]);

  const handleOpenUsage = useCallback(async (acc: PublicAccount) => {
    try {
      const res = await api.openAccountUsage(acc.id);
      const label = maskIdentity(acc.label, privacyRef.current);
      showToast(t(`${res.browser}에서 "${label}" Usage 페이지를 열었습니다.`, `Opened "${label}" Usage page in ${res.browser}.`));
    } catch (e) { showToast(e instanceof Error ? e.message : t('브라우저 열기 실패', 'Failed to open browser')); }
  }, [lang, showToast]);

  const handleTogglePerkClaim = useCallback(async (accountId: string, perkId: string, claimed: boolean) => {
    const key = scopedKey(accountId, perkId);
    setClaimingPerkId(key);
    try {
      const res = await api.setPerkClaimed(accountId, perkId, claimed, lang);
      applyDashboard(res.dashboard);
      const acc = accountsRef.current?.find(a => a.id === accountId);
      const label = maskIdentity(acc?.label ?? '', privacyRef.current);
      const perk = acc?.perks?.items.find(p => p.id === perkId);
      if (perk?.category === 'api_credits') setApiCreditRevision(r => r + 1);
      const title = perk?.title;
      const what = title ? `"${title}"` : t('혜택', 'Perk');
      showToast(t(`${label ? `"${label}" ` : ''}${what}: ${res.claimed ? '연동 완료로 표시했습니다.' : '미연동으로 되돌렸습니다.'}`,
        `${what} marked as ${res.claimed ? 'linked' : 'not linked'}${label ? ` for "${label}"` : ''}.`));
    } catch (e) { showToast(safeErrorMessage(e, t('혜택 연동 상태를 바꾸지 못했습니다.', 'Failed to update perk status.'))); throw e; }
    finally { setClaimingPerkId(cur => (cur === key ? null : cur)); }
  }, [lang, applyDashboard, showToast, safeErrorMessage]);

  const handleOpenPerk = useCallback(async (accountId: string, perkId: string, target?: PerkActionTarget, browser?: string) => {
    const key = scopedKey(accountId, target && target !== 'claim' ? `${perkId}:${target}` : perkId);
    setOpeningPerkId(key);
    try {
      const res = await api.openPerkAction(accountId, perkId, target, browser);
      showToast(t(`${res.browser}에서 열었습니다`, `Opened in ${res.browser}`));
    } catch (e) { showToast(safeErrorMessage(e, t('혜택 페이지를 열지 못했습니다.', 'Failed to open perk page.'))); throw e; }
    finally { setOpeningPerkId(cur => (cur === key ? null : cur)); }
  }, [lang, showToast, safeErrorMessage]);

  const handleChangeAccountBrowser = useCallback(async (accountId: string, browser: string) => {
    try {
      await api.patchAccount(accountId, { preferred_browser: browser || 'default' });
      setApiCreditRevision(r => r + 1);
      await loadDashboard();
    }
    catch (e) { showToast(safeErrorMessage(e, t('브라우저 설정을 저장하지 못했습니다.', 'Failed to save browser preference.'))); throw e; }
  }, [lang, loadDashboard, showToast, safeErrorMessage]);

  const handleChangeAccountCountry = useCallback(async (accountId: string, country: string | null) => {
    const acc = accountsRef.current?.find(a => a.id === accountId);
    if (!acc) throw new Error('Account not found');
    try {
      await api.patchAccount(accountId, { billing: { country } });
      setApiCreditRevision(r => r + 1);
      await loadDashboard();
      const label = maskIdentity(acc.label, privacyRef.current);
      const where = country ? countryLabel(country, lang) : t('자동 (전역 기본값)', 'Auto (global default)');
      showToast(t(`"${label}" 결제 국가: ${where}`, `Billing country for "${label}": ${where}`));
    } catch (e) { showToast(safeErrorMessage(e, t('결제 국가를 저장하지 못했습니다.', 'Failed to save billing country.'))); throw e; }
  }, [lang, loadDashboard, showToast, safeErrorMessage]);

  const handleChangeDefaultCountry = useCallback(async (country: string | null) => {
    try {
      const res = await api.updateRegion(country, lang);
      applyDashboard(res.dashboard);
      setApiCreditRevision(r => r + 1);
      const where = countryLabel(res.resolved_default_country, lang);
      showToast(country ? t(`기본 지역을 ${where}(으)로 설정했습니다.`, `Default region set to ${where}.`)
        : t(`기본 지역을 자동 감지로 되돌렸습니다 (${where}).`, `Default region reset to auto (${where}).`));
    } catch (e) { showToast(safeErrorMessage(e, t('기본 지역을 저장하지 못했습니다.', 'Failed to save default region.'))); throw e; }
  }, [lang, applyDashboard, showToast, safeErrorMessage]);

  const handleFetchPreviewPerks = useCallback(async (accountId: string, country: string) =>
    (await api.getPerks(country, lang)).accounts.find(a => a.account_id === accountId)?.perks ?? null, [lang]);

  const handleSaveAccountApiKey = useCallback(async (accountId: string, apiKey: string) => {
    const res = await api.saveAccountApiKey(accountId, apiKey, true, lang);
    applyDashboard(res.dashboard);
    setApiCreditRevision(r => r + 1);
    const hint = !privacyRef.current && res.key_hint ? ` (${res.key_hint})` : '';
    showToast(res.verified_models.length > 0
      ? t(`macOS Keychain에 API 키를 저장하고 검증했습니다${hint}.`, `API key verified and saved to macOS Keychain${hint}.`)
      : t(`macOS Keychain에 API 키를 저장했습니다${hint}.`, `API key saved to macOS Keychain${hint}.`));
  }, [lang, applyDashboard, showToast]);

  const handleDeleteAccountApiKey = useCallback(async (accountId: string) => {
    applyDashboard((await api.deleteAccountApiKey(accountId, lang)).dashboard);
    setApiCreditRevision(r => r + 1);
    showToast(t('Keychain에서 API 키를 삭제했습니다.', 'API key removed from Keychain.'));
  }, [lang, applyDashboard, showToast]);

  const apiCreditById = useMemo(() => new Map((data?.api_credit_summaries ?? []).map(s => [s.account_id, s])), [data?.api_credit_summaries]);
  const apiCreditPins = data?.active_api_accounts;

  const urgentExpiringApiCredits = useMemo(() => {
    if (!data) return [];
    const accById = new Map(data.accounts.map(a => [a.id, a]));
    return (data.api_credit_summaries ?? [])
      .filter(s => accById.get(s.account_id)?.enabled && s.monthly_allowance_usd > 0 && s.has_key && s.resets_monthly
        && !s.exhausted && !s.over_allowance && s.remaining_usd > 0 && s.days_until_expiry != null && s.days_until_expiry >= 0 && s.days_until_expiry <= 7)
      .sort((a, b) => ((a.days_until_expiry ?? 999) - (b.days_until_expiry ?? 999)) || (b.remaining_usd - a.remaining_usd) || a.account_id.localeCompare(b.account_id))
      .slice(0, 3).map(summary => ({ summary, account: accById.get(summary.account_id)! }));
  }, [data]);

  const handleApiPinChange = useCallback(async (accountId: string, pinned: boolean): Promise<boolean> => {
    if (refs.current.apiPinLock) { showToast(t('다른 API 우선순위 변경이 진행 중입니다.', 'Another API priority update is in progress.')); return false; }
    refs.current.apiPinLock = true; setApiPinBusyId(accountId);
    try {
      const res = await api.setApiCreditPin(accountId, pinned, lang);
      if (!res.ok) throw new Error('error' in res && typeof res.error === 'string' ? res.error.trim() : '');
      applyDashboard(res.dashboard); setApiCreditRevision(r => r + 1);
      return true;
    } catch (e) {
      showToast(safeErrorMessage(e, pinned ? t('API 우선 계정 고정에 실패했습니다.', 'Failed to pin API credit account.') : t('API 우선 고정 해제에 실패했습니다.', 'Failed to unpin API credit account.')));
      return false;
    } finally { refs.current.apiPinLock = false; setApiPinBusyId(null); }
  }, [lang, applyDashboard, safeErrorMessage, showToast]);

  const handleLaunchApiSession = useCallback(async (acc: PublicAccount) => {
    if (apiCreditPins?.[acc.provider] !== acc.id && !(await handleApiPinChange(acc.id, true))) return;
    const seq = ++refs.current.handoffSeq;
    const commandId = typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function' ? crypto.randomUUID() : `api-launch-${Date.now()}-${seq}`;
    setSessionsNavigation(null);
    setPendingApiSessionLaunch({ provider: acc.provider, accountId: acc.id, seq, commandId });
    setView('sessions');
  }, [apiCreditPins, handleApiPinChange, setView]);

  const handleOpenApiKeySetup = useCallback((accountId: string) => { setApiKeySetupTarget({ accountId, seq: ++refs.current.handoffSeq }); setView('api'); }, [setView]);
  const handleApiSessionLaunchConsumed = useCallback((seq: number) => setPendingApiSessionLaunch(c => (c?.seq === seq ? null : c)), []);
  const handleApiKeySetupConsumed = useCallback((seq: number) => setApiKeySetupTarget(c => (c?.seq === seq ? null : c)), []);

  const handleProbeReset = useCallback((acc: PublicAccount) => {
    const label = maskIdentity(acc.label, privacyRef.current);
    const creditsWarn = (acc.extra_credits_balance ?? 0) > 0
      ? t(`• 아직 OpenAI 측 리셋이 미반영 상태라면 Extra Credits(${Math.round(acc.extra_credits_balance!).toLocaleString()} cr)에서 소량(수 cr)이 차감될 수 있습니다.\n`,
        `• If OpenAI has not applied the reset yet, a tiny amount of Extra Credits (${Math.round(acc.extra_credits_balance!).toLocaleString()} cr) may be deducted.\n`) : '';
    setConfirmDialog({
      title: t('짧은 요청으로 리셋 확인 (CLI 미전환)', 'Probe Codex Reset (CLI Untouched)'),
      body: t(`"${label}" 계정 토큰으로만 짧은 확인 요청(store: false)을 보낼까요?\n• 현재 활성 Codex CLI 계정과 실행 중인 작업은 전혀 건드리지 않습니다.\n${creditsWarn}• 지연(Lazy) 리셋 상태라면 즉시 0% → 100%로 반영됩니다.`,
        `Send a short request (store: false) to check the reset using only "${label}"'s OAuth token?\n• Your active Codex CLI account and running tasks will NOT be touched.\n${creditsWarn}• If a lazy global reset is pending, quota will immediately flip to 100%.`),
      confirmLabel: t('확인 핑 보내기', 'Send Probe'),
      onConfirm: async () => {
        setProbingId(acc.id);
        try {
          const res = await api.probeAccountReset(acc.id, lang);
          applyDashboard(res.dashboard);
          showToast(privacyRef.current ? res.message.replace(` ${res.label} `, ` ${maskIdentity(res.label, true)} `) : res.message);
        } catch (e) { showToast(e instanceof Error ? e.message : t('리셋 확인 실패', 'Reset probe failed')); }
        finally { setProbingId(null); }
      },
    });
  }, [lang, applyDashboard, showToast]);

  const handleUseBankedReset = useCallback((acc: PublicAccount, creditId: string) => {
    const label = maskIdentity(acc.label, privacyRef.current);
    setConfirmDialog({
      title: t('Banked Reset 사용', 'Redeem Banked Reset'),
      body: t(`"${label}" 계정의 Banked Reset 크레딧 1개를 지금 즉시 사용할까요?\n(사용 시 취소할 수 없으며 현재 한도가 초기화됩니다)`,
        `Redeem 1 Banked Reset credit on "${label}" right now?\n(This cannot be undone and will reset your current quota.)`),
      confirmLabel: t('지금 사용', 'Redeem Now'), danger: true,
      onConfirm: async () => {
        setRedeemingCreditKey(scopedKey(acc.id, creditId));
        try {
          applyDashboard((await api.useBankedReset(acc.id, creditId, lang)).dashboard);
          showToast(t('Banked Reset 크레딧이 적용되어 한도가 초기화되었습니다!', 'Banked Reset redeemed — quota reset!'));
        } catch (e) { showToast(e instanceof Error ? e.message : 'Redeem failed'); }
        finally { setRedeemingCreditKey(null); }
      },
    });
  }, [lang, applyDashboard, showToast]);

  const handleDeleteAccount = useCallback((acc: PublicAccount) => {
    const label = maskIdentity(acc.label, privacyRef.current);
    setConfirmDialog({
      title: t('계정 삭제', 'Delete Account'),
      body: t(`"${label}" 계정을 nocap에서 삭제할까요?`, `Delete account "${label}" from nocap?`),
      confirmLabel: t('삭제', 'Delete'), danger: true,
      onConfirm: async () => {
        await api.deleteAccount(acc.id);
        setApiCreditRevision(r => r + 1);
        refreshAnalytics(); await loadDashboard();
        const delLabel = maskIdentity(acc.label, privacyRef.current);
        showToast(t(`"${delLabel}" 계정을 삭제했습니다.`, `"${delLabel}" deleted`));
      },
    });
  }, [lang, loadDashboard, refreshAnalytics, showToast]);

  const handleStart5hWindow = useCallback(async (acc: PublicAccount, windowId: string) => {
    const map = refs.current.starting5h;
    const set = map.get(acc.id) ?? new Set<string>();
    if (set.has(windowId)) return;
    set.add(windowId); map.set(acc.id, set);
    const syncMap = () => setStarting5h(new Map([...map.entries()].filter(([, s]) => s.size > 0).map(([k, s]) => [k, [...s]])));
    syncMap();
    try {
      const res = await api.start5hWindow(acc.id, windowId, lang);
      applyDashboard(res.dashboard);
      const label = maskIdentity(acc.label, privacyRef.current);
      showToast(t(`⏱️ ${label} (${res.window_label}) 5시간 타이머를 시작했습니다 (${res.via}).`, `⏱️ Started 5h timer on ${label} (${res.window_label} via ${res.via}).`));
    } catch (e) { showToast(e instanceof Error ? e.message : '5h timer start failed'); }
    finally { set.delete(windowId); if (!set.size) map.delete(acc.id); syncMap(); }
  }, [lang, applyDashboard, showToast]);

  const handleRefreshNews = useCallback(async () => {
    setRefreshingNews(true);
    try { await api.refreshNews(); await loadDashboard(); showToast(t('리셋 피드를 갱신했습니다.', 'Feeds refreshed.')); }
    catch (e) { showToast(e instanceof Error ? e.message : t('피드 갱신 실패', 'Feed refresh failed')); }
    finally { setRefreshingNews(false); }
  }, [lang, loadDashboard, showToast]);

  const handleAddPromo = useCallback(async (payload: Parameters<typeof api.addPromo>[0]) => {
    try { await api.addPromo(payload); await loadDashboard(); showToast(t('프로모션 반영됨', 'Promo saved')); return true; }
    catch (e) { showToast(e instanceof Error ? e.message : t('저장 실패', 'Save failed')); return false; }
  }, [lang, loadDashboard, showToast]);

  const handleDeletePromo = useCallback(async (id: string) => {
    try { await api.deletePromo(id); await loadDashboard(); }
    catch (e) { showToast(e instanceof Error ? e.message : t('삭제 실패', 'Delete failed')); }
  }, [lang, loadDashboard, showToast]);

  const savePref = useCallback(async <R,>(
    run: () => Promise<R>,
    patch: (r: R) => Partial<DashboardResponse>,
    okMsg: (r: R) => string,
    failMsg: string,
    after?: (r: R) => void,
  ) => {
    if (blockDemo) return blockDemo();
    ++refs.current.dashboardSeq;
    try {
      const res = await run();
      setData(p => (p ? { ...p, ...patch(res) } : p));
      after?.(res);
      showToast(okMsg(res));
    } catch (e) { showToast(e instanceof Error ? e.message : failMsg); }
  }, [showToast, blockDemo]);

  const handleChangeMenuBarMode = useCallback((mode: MenuBarMode) =>
    savePref(() => api.setMenuBarMode(mode), r => ({ menu_bar_mode: r.menu_bar_mode }),
      () => t('메뉴바 표시 형식이 즉시 반영되었습니다.', 'Menu bar display format updated.'),
      t('설정 저장 실패', 'Failed to save menu bar mode'),
      () => window.webkit?.messageHandlers?.nocapSync?.postMessage({ action: 'setMenuBarMode', mode })), [lang, savePref]);

  const handleChangeSyncInterval = useCallback((mins: number) =>
    savePref(() => api.setSyncIntervalMins(mins), r => ({ sync_interval_mins: r.sync_interval_mins }),
      r => t(`자동 동기화 주기가 ${r.sync_interval_mins}분으로 설정되었습니다.`, `Background sync interval set to every ${r.sync_interval_mins}m.`),
      t('설정 저장 실패', 'Failed to save sync interval')), [lang, savePref]);

  const handleUpdateAutoFailover = useCallback(async (next: Partial<AutoFailoverSettings>) => {
    if (blockDemo) return blockDemo();
    if (!data?.auto_failover || data.account_store_unavailable || switchUnconfirmed) return;
    const announce = (message: string) => { setSwitchFeedback(message); showToast(message); };
    setSwitchFeedback('');
    try {
      if (data.auto_failover.threshold_percent == null) {
        // Legacy servers replace all flags. Rebuild from a fresh read unless the server upgraded.
        const fresh = await refreshSwitch();
        const saved = fresh?.auto_failover;
        if (!saved || fresh.account_store_unavailable) throw new Error();
        if (saved.enabled !== data.auto_failover.enabled)
          return announce(t('다른 창에서 전환 방식을 바꿨습니다. 설정을 다시 확인하세요.', 'Switching mode changed in another window. Check the settings again.'));
        if (saved.threshold_percent == null) next = { ...saved, ...next };
      }
      switchSave.current = { until: Date.now() + 60_000, patch: next };
      await api.updateAutoFailover(next);
      switchSave.current = undefined;
      const fresh = await refreshSwitch();
      if (!fresh?.auto_failover || fresh.account_store_unavailable) throw new Error();
      const s = fresh.auto_failover;
      refs.current.savedSwitch = s;
      const active = [s.codex && 'Codex', s.claude && 'Claude', s.antigravity && 'Antigravity'].filter(Boolean).join(' · ');
      if (!s.enabled || !active) return announce(t('수동 전환을 사용합니다.', 'Account switching is manual.'));
      if (s.threshold_percent == null) return announce(t('이 서버는 1%에서만 계정을 전환합니다. 비율을 바꾸려면 nocap을 업데이트하세요.', 'This server switches at 1%. Update nocap to choose another percentage.'));
      announce(t(`계정 자동 전환 · ${s.threshold_percent}% 이하 · ${active}`, `Automatic account switching at ${s.threshold_percent}% or less · ${active}`));
    } catch (e) {
      if (e instanceof HttpError && e.status === 400) {
        switchSave.current = undefined;
        return announce(t('0%, 1%, 3%, 5%, 10% 중에서 선택하세요.', 'Choose 0%, 1%, 3%, 5% or 10%.'));
      }
      setSwitchUnconfirmed(true);
      announce(t('계정 전환 설정이 저장됐는지 확인할 수 없습니다. 새로고침하세요.', 'Couldn’t confirm your account switching settings. Refresh to check.'));
      refreshSwitch();
    }
  }, [lang, data?.auto_failover, data?.account_store_unavailable, switchUnconfirmed, showToast, blockDemo, refreshSwitch, switchSave]);

  const handleUpdateNotifications = useCallback((next: NotificationSettings) =>
    savePref(() => api.updateNotifications(next), s => ({ notifications: s }),
      () => t('알림 설정을 저장했습니다.', 'Notification preferences saved.'),
      t('알림 설정 저장 실패', 'Failed to save notifications')), [lang, savePref]);

  const handleUpdateAutoStart5h = useCallback((next: AutoStart5hSettings) =>
    savePref(() => api.updateAutoStart5h(next), s => ({ auto_start_5h: s }),
      s => s.enabled ? t('5시간 세션 타이머 자동 시동 설정을 저장했습니다.', '5h timer auto-start settings saved.')
        : t('5시간 타이머 자동 시동을 껐습니다 (카드에서 수동 시동은 언제든 가능).', '5h timer auto-start paused (manual button still available).'),
      t('설정 저장 실패', 'Failed to save 5h auto-start'),
      s => {
        if (!s.enabled) return;
        if (refs.current.autoStartTimer !== null) window.clearTimeout(refs.current.autoStartTimer);
        refs.current.autoStartTimer = window.setTimeout(() => { void loadDashboard(); refs.current.autoStartTimer = null; }, 3500);
      }), [lang, loadDashboard, savePref]);

  const handleUpdateAutoRedeemBanked = useCallback((next: AutoRedeemBankedSettings) =>
    savePref(() => api.updateAutoRedeemBanked(next), s => ({ auto_redeem_banked: s }),
      s => s.enabled ? t(`만료 ${s.lead_minutes}분 전 리셋권 자동 사용 설정을 저장했습니다.`, `Auto-redeem set to ${s.lead_minutes}m before expiry.`)
        : t('만료 직전 리셋권 자동 사용을 껐습니다 (수동 사용은 언제든 가능).', 'Auto-redeem disabled (manual redeem still available).'),
      t('리셋권 자동 사용 설정 저장 실패', 'Failed to save auto-redeem settings')), [lang, savePref]);

  const accountLabels = useMemo(() => {
    const labels = (data?.accounts ?? []).map(a => a.label).filter(Boolean);
    return Array.from(new Set(labels)).sort((a, b) => b.length - a.length);
  }, [data?.accounts]);

  const handleUnreadNotifsChange = useCallback((count: number) => {
    setUnreadNotifs(count);
    setData(prev => (prev && prev.unread_notifications_count !== count ? { ...prev, unread_notifications_count: count } : prev));
  }, []);

  const handleCloseNotifHistory = useCallback(() => {
    setNotifHistoryOpen(false);
    void loadDashboard();
  }, [loadDashboard]);

  useEscape(!!pendingSwitchAccountId, () => setPendingSwitchAccountId(null));
  useEffect(() => {
    if (!pendingSwitchAccountId) return;
    if (view !== 'quotas' || cmdkOpen || otherOverlayOpen) { setPendingSwitchAccountId(null); return; }
    if (activatingId || confirmBusy) return;
    if (blockDemo) { setPendingSwitchAccountId(null); blockDemo(); return; }
    let cancelled = false;
    void refreshSwitch().then(fresh => {
      if (cancelled) return;
      setPendingSwitchAccountId(null);
      const target = fresh?.accounts.find(a => a.id === pendingSwitchAccountId);
      if (target?.is_active_local) showToast(t('이미 이 계정을 쓰고 있습니다.', 'You’re already using this account.'));
      else if (target?.enabled && target.has_credentials) handleActivateProvider(target, true);
      else showToast(fresh ? t('제안한 계정으로는 지금 바꿀 수 없습니다.', 'The suggested account is no longer available.')
        : t('계정을 확인하지 못했습니다. 다시 시도하세요.', 'Couldn’t check the account. Please try again.'));
    });
    return () => { cancelled = true; };
  }, [pendingSwitchAccountId, view, cmdkOpen, otherOverlayOpen, activatingId, confirmBusy, refreshSwitch, handleActivateProvider, showToast, lang, blockDemo]);

  const notificationLookup = useRef<AbortController | null>(null);
  useLayoutEffect(() => () => notificationLookup.current?.abort(), [view, presentationMode, sessionsNavigation]);
  // Opening history supersedes a pending lookup. Closing it may be part of the very click starting one.
  useLayoutEffect(() => { if (notifHistoryOpen) notificationLookup.current?.abort(); }, [notifHistoryOpen]);
  const openNotificationSession = useCallback((route: SessionNotificationRoute, liveId?: string) => {
    notificationLookup.current?.abort();
    notificationLookup.current = null;
    setNotifHistoryOpen(false);
    if (route.kind === 'lookup' && liveId) {
      const controller = new AbortController();
      notificationLookup.current = controller;
      void api.getNotificationHistory('session', 500, controller.signal).then(({ items }) =>
        items.find(item => item.id === liveId && item.action === 'open_session_chat')
      ).catch(() => undefined).then(item => {
        if (controller.signal.aborted) return;
        notificationLookup.current = null;
        const recovered = item && sessionNotificationRoute(item);
        if (recovered?.kind === 'session') openChats(recovered);
        else openSessionsView();
      });
    } else if (route.kind === 'sessions' || route.kind === 'lookup') openSessionsView();
    else openChats(route);
    // History rows manage their own read state. A live banner must not wait on this request.
    if (liveId && !presentationMode) {
      void api.markNotificationsRead({ id: liveId }).then(result => handleUnreadNotifsChange(result.unread_count)).catch(() => {});
    }
  }, [openSessionsView, openChats, presentationMode, handleUnreadNotifsChange]);

  const handleNotificationAction = useCallback((item: NotificationHistoryItem) => {
    if (blockDemo && demoBlocksNotification(item.action)) return blockDemo();
    const route = sessionNotificationRoute(item);
    if (route) { openNotificationSession(route); return; }
    setNotifHistoryOpen(false);
    if (item.action.startsWith('switch_account:')) {
      setSetupOpen(false);
      const rest = item.action.slice('switch_account:'.length);
      const sep = rest.indexOf(':');
      const prefix = sep >= 0 ? rest.slice(0, sep) : '';
      const accountId = (prefix === 'codex' || prefix === 'claude' || prefix === 'antigravity')
        ? rest.slice(sep + 1).trim()
        : rest.trim();
      if (view !== 'quotas') setView('quotas');
      if (accountId) setPendingSwitchAccountId(accountId);
      return;
    }
    if (item.action.startsWith('bot_needs_you:')) {
      const rest = item.action.slice('bot_needs_you:'.length).trim();
      const targetId = (rest.includes(':') ? rest.split(':').pop() : rest)?.trim() || null;
      setBotsNav({ tab: 'needs_you', targetId, seq: ++refs.current.handoffSeq });
      setView('bots');
      return;
    }
    if (item.action.startsWith('bot_run_done:')) {
      const rest = item.action.slice('bot_run_done:'.length).trim();
      const targetId = (rest.includes(':') ? rest.split(':')[0] : rest)?.trim() || null;
      setBotsNav({ tab: 'bots', targetId, seq: ++refs.current.handoffSeq });
      setView('bots');
      return;
    }
    if (item.action === 'open_bots' || item.action === 'bot_needs_you' || item.action === 'bot_run_done') {
      setBotsNav({ tab: item.action === 'bot_needs_you' ? 'needs_you' : 'bots', targetId: null, seq: ++refs.current.handoffSeq });
      setView('bots');
      return;
    }
    if (item.action === 'open_account_switching') { openAutoFailover(); return; }
    if (item.action === 'open_update') { openSettings('general', true); return; }
    if (view !== 'quotas') setView('quotas');
  }, [openSettings, openAutoFailover, openNotificationSession, setView, view, blockDemo]);

  const handleToggleNotifications = useCallback(async () => {
    if (!data || togglingNotif) return;
    setTogglingNotif(true);
    const next = { ...data.notifications, enabled: !data.notifications.enabled };
    await savePref(() => api.updateNotifications(next), s => ({ notifications: s }),
      () => next.enabled ? t('nocap 알림 켜짐 (Mac · 휴대폰 · 텔레그램)', 'Alerts on (Mac, phone, Telegram)')
        : t('nocap 알림 꺼짐 (Mac · 휴대폰 · 텔레그램)', 'Alerts muted (Mac, phone, Telegram)'),
      t('알림 변경 실패', 'Failed to toggle alerts'),
      () => { if (next.enabled) void api.testNotification().catch(() => {}); });
    setTogglingNotif(false);
  }, [data, togglingNotif, lang, savePref]);

  // Ref-backed stable AccountCardActions so React.memo(AccountCard) achieves 100% memo hits
  const latestCardHandlers = useRef<AccountCardActions | null>(null);
  useLayoutEffect(() => {
    // The mixer timer and keyboard actions can bypass the card grid's click handler.
    latestCardHandlers.current = presentationMode ? null : {
      onRefresh: handleRefreshOne, onEdit: acc => selectAccount(acc.id), onToggleAutoRenew: handleToggleAutoRenew,
      onDelete: handleDeleteAccount, onActivate: handleActivateProvider, onOpenClaudeApp: handleOpenClaudeApp,
      onProbeReset: handleProbeReset, onOpenUsage: handleOpenUsage, onUseBankedReset: handleUseBankedReset,
      onStart5hWindow: handleStart5hWindow, onOpenPerks: setPerksAccountId,
      onOpenPerkUrl: (accId, perkId) => void handleOpenPerk(accId, perkId).catch(() => undefined),
      onLaunchApiSession: acc => void handleLaunchApiSession(acc), onSetupApiKey: handleOpenApiKeySetup,
    };
  });
  const cardActions = useMemo<AccountCardActions>(() => {
    const stable = new Map<keyof AccountCardActions, (...args: unknown[]) => unknown>();
    return new Proxy({} as AccountCardActions, {
      get: (_, prop: keyof AccountCardActions) => {
        let handler = stable.get(prop);
        if (!handler) {
          handler = (...args: unknown[]) => {
            const actions = latestCardHandlers.current;
            if (actions) return (actions[prop] as (...a: unknown[]) => unknown)(...args);
            showDemoNotice();
          };
          stable.set(prop, handler);
        }
        return handler;
      },
    });
  }, [showDemoNotice]);

  const rankByAccountId = useMemo(() => new Map((data?.recommendations ?? []).map((r, i) => [r.account_id, i + 1])), [data?.recommendations]);
  const filteredAccounts = useMemo(() => {
    const list = displayData?.accounts ?? EMPTY_ACCOUNTS;
    return filter === 'all' ? list : list.filter(a => a.provider === filter);
  }, [displayData?.accounts, filter]);

  const groupedAccounts = useMemo(() => (
    [['codex', 'OpenAI Codex'], ['claude', 'Claude'], ['antigravity', 'Antigravity']] as const
  ).map(([provider, title]) => ({ provider, title, items: filteredAccounts.filter(a => a.provider === provider) })).filter(g => g.items.length > 0), [filteredAccounts]);

  const counts = useMemo(() => {
    const c = { all: 0, codex: 0, claude: 0, antigravity: 0 };
    for (const a of data?.accounts ?? EMPTY_ACCOUNTS) { c.all++; c[a.provider]++; }
    return c;
  }, [data?.accounts]);

  const apiNavBadge = useMemo(() => {
    let keyed = 0, totalUsd = 0;
    for (const a of data?.accounts ?? EMPTY_ACCOUNTS) {
      if (!a.enabled) continue;
      if (a.api_credit_vault?.has_key && !a.api_credit_vault?.exhausted) keyed++;
      totalUsd += a.perks?.monthly_api_credit_usd ?? 0;
    }
    if (keyed > 0) return { kind: 'key' as const, text: String(keyed) };
    if (totalUsd > 0) return { kind: 'usd' as const, text: `$${Math.round(totalUsd).toLocaleString('en-US')}` };
    return null;
  }, [data?.accounts]);

  // BotsView reports counts only while open; elsewhere its last report would mask the polled dashboard value.
  const liveBotsCounts = view === 'bots' ? botsCounts : null;
  const botsNeedsYou = liveBotsCounts?.pendingNeedsYou ?? data?.bots_pending_needs_you ?? 0;
  const botsRunning = liveBotsCounts?.activeRuns ?? data?.bots_active_runs ?? 0;
  const botsNavBadge = useMemo(() => (
    botsNeedsYou > 0 ? { kind: 'signal' as const, text: String(botsNeedsYou) }
      : botsRunning > 0 ? { kind: 'text' as const, text: String(botsRunning) }
        : null
  ), [botsNeedsYou, botsRunning]);
  const onBotsNavigated = useCallback((req: BotsNavigation) => setBotsNav(cur => (cur === req ? null : cur)), []);

  const activeIncidents = useMemo(
    () => (data?.service_status ?? EMPTY_STATUS).filter(s => s.indicator !== 'none' && s.indicator !== 'unknown'),
    [data?.service_status],
  );

  const notifEnabled = data?.notifications?.enabled ?? true;
  const mobileState = remoteBadge && {
    online: ['bg-emerald-500', '휴대전화 연결됨', 'phone connected'],
    waiting: ['bg-amber-500', '원격 접속 켜짐 · 최근 접속한 휴대전화 없음', 'remote access on · no phone active recently'],
    off: ['bg-[var(--border-strong)]', '원격 접속 꺼짐', 'remote access off'],
  }[remoteBadge];
  const mobileLabel = t('모바일 페어링', 'Mobile pairing') + (mobileState ? ` · ${t(mobileState[1], mobileState[2])}` : '');

  const commandItems = useMemo<CommandItem[]>(() => {
    const items: CommandItem[] = [
      { id: 'v-quotas', group: t('뷰 전환', 'Views'), label: `01 · ${t('쿼터 대시보드', 'Quotas Dashboard')}`, detail: data?.account_store_unavailable ? undefined : `${counts.all} ${t('계정', 'accounts')}`, icon: <Gauge className="h-3.5 w-3.5" />, onRun: () => setView('quotas') },
      { id: 'v-sessions', group: t('뷰 전환', 'Views'), label: `02 · ${t('통합 세션', 'Unified Sessions')}`, detail: t('Codex · Claude · Antigravity 채팅', 'Codex · Claude · Antigravity chats'), icon: <Terminal className="h-3.5 w-3.5" />, onRun: () => setView('sessions') },
      { id: 'v-api', group: t('뷰 전환', 'Views'), label: `03 · ${t('API 스튜디오', 'API Studio')}`, detail: apiNavBadge ? apiNavBadge.text : undefined, icon: <KeyRound className="h-3.5 w-3.5" />, onRun: () => setView('api') },
      { id: 'v-bots', group: t('뷰 전환', 'Views'), label: `04 · ${t('쿼터 게이트 봇', 'Quota-Gated Bots')}`, detail: botsNavBadge ? botsNavBadge.text : undefined, icon: <Bot className="h-3.5 w-3.5" />, onRun: () => setView('bots') },
    ];
    const agentsGroup = t('에이전트', 'Agents');
    if (!presentationMode) {
      items.push({
        id: 'ag-new', group: agentsGroup, label: t('새 에이전트 대화', 'New Agent Chat'),
        detail: t('02 통합 세션에서 새 대화 양식 열기', 'Opens the launch form in 02 Sessions'), shortcut: '⌘⇧O',
        icon: <Terminal className="h-3.5 w-3.5" />,
        onRun: () => openChats({ kind: 'new' }),
      }, {
        id: 'ag-search', group: agentsGroup, label: t('대화 검색', 'Search Chats'),
        detail: t('제목과 프롬프트에서 찾기', 'Find by title or prompt'), shortcut: '⌘⇧F',
        icon: <Search className="h-3.5 w-3.5" />,
        onRun: () => openChats({ kind: 'search', query: '' }),
      });
    }
    items.push({
      id: 'ag-needs-you', group: agentsGroup, label: t('승인 대기 중인 봇', 'Bots Waiting on You'),
      detail: botsNeedsYou > 0 ? t(`${botsNeedsYou}건 대기 중`, `${botsNeedsYou} waiting`) : t('대기 없음', 'None waiting'), accent: botsNeedsYou > 0,
      icon: <Bot className="h-3.5 w-3.5" />,
      onRun: () => { setBotsNav({ tab: 'needs_you', targetId: null, seq: ++refs.current.handoffSeq }); setView('bots'); },
    });
    const topAcc = topRecId ? data?.accounts.find(a => a.id === topRecId) : undefined;
    if (topAcc && !topAcc.is_active_local && topAcc.has_credentials) {
      items.push({
        id: 'act-top',
        group: t('빠른 실행', 'Quick Actions'),
        label: t(`1순위 계정으로 CLI 전환: ${maskIdentity(topAcc.label, privacy)}`, `Route CLI to #1: ${maskIdentity(topAcc.label, privacy)}`),
        detail: `${topAcc.provider_name} · ${topAcc.token_estimate.tier_label}`,
        accent: true,
        disabled: Boolean(activatingId),
        icon: <ArrowLeftRight className="h-3.5 w-3.5" />,
        onRun: () => handleActivateProvider(topAcc),
      });
    }
    const shownTopId = items.some(it => it.id === 'act-top') ? topRecId : undefined;
    const rankOf = (a: PublicAccount) => rankByAccountId.get(a.id) ?? Number.MAX_SAFE_INTEGER;
    const switchItems: CommandItem[] = presentationMode ? [] : (data?.accounts ?? EMPTY_ACCOUNTS)
      .filter(a => a.enabled && a.has_credentials && !a.is_active_local && a.id !== shownTopId)
      .sort((a, b) => rankOf(a) - rankOf(b))
      .map(a => {
        const rank = rankByAccountId.get(a.id);
        return {
          id: `switch-${a.id}`,
          group: t('계정 전환', 'Switch Account'),
          label: maskIdentity(a.label, privacy),
          detail: `${a.provider_name} · ${a.token_estimate.tier_label}${rank ? ` · #${rank}` : ''}`,
          disabled: Boolean(activatingId),
          icon: <ArrowLeftRight className="h-3.5 w-3.5" />,
          onRun: () => handleActivateProvider(a),
        };
      });
    items.push(
      { id: 'act-refresh', group: t('빠른 실행', 'Quick Actions'), label: txt.refresh, detail: refreshingAll ? t('동기화 중...', 'Syncing...') : t('모든 계정·쿼터·피드 동기화', 'Sync all accounts, quotas & feeds'), disabled: refreshingAll, icon: <RefreshCw className={`h-3.5 w-3.5 ${refreshingAll ? 'animate-spin' : ''}`} />, onRun: () => void handleRefreshAll() },
      { id: 'act-add', group: t('빠른 실행', 'Quick Actions'), label: txt.addAccount, detail: t('OAuth 또는 수동 계정 연결', 'Connect account via OAuth or manual'), icon: <Plus className="h-3.5 w-3.5" />, onRun: openAddAccount },
      { id: 'act-discover', group: t('빠른 실행', 'Quick Actions'), label: txt.discover, detail: discovering ? t('감지 중...', 'Scanning...') : t('로컬 CLI / 앱 로그인 자동 감지', 'Auto-discover local CLI & app logins'), disabled: discovering, icon: <Radar className={`h-3.5 w-3.5 ${discovering ? 'animate-spin' : ''}`} />, onRun: () => void handleDiscover() },
      ...switchItems,
      { id: 'act-vault', group: t('도구 & 리포트', 'Tools & Reports'), label: t('개인 AI 볼트 열기', 'Open Personal AI Vault'), detail: t('로컬 Zstd 대화 보관함 검색', 'Search archived conversations'), icon: <Brain className="h-3.5 w-3.5" />, onRun: () => setVaultOpen(true) },
      { id: 'act-recap', group: t('도구 & 리포트', 'Tools & Reports'), label: t('AI 결산 리포트 열기', 'Open AI Recap'), detail: t('통합 사용량 & 본전 카드', 'Unified usage & value card'), accent: true, icon: <Sparkles className="h-3.5 w-3.5" />, onRun: () => setRecapOpen(true) },
      { id: 'act-notif', group: t('도구 & 리포트', 'Tools & Reports'), label: t('알림 기록 열기', 'Notification History'), detail: unreadNotifs > 0 ? t(`읽지 않음 ${unreadNotifs}건`, `${unreadNotifs} unread`) : undefined, icon: <Bell className="h-3.5 w-3.5" />, onRun: () => setNotifHistoryOpen(true) },
      { id: 'act-pair', group: t('도구 & 리포트', 'Tools & Reports'), label: t('모바일 페어링', 'Mobile Pairing'), icon: <Smartphone className="h-3.5 w-3.5" />, onRun: () => setPairingOpen(true) },
      { id: 'act-settings', group: t('환경 설정', 'Preferences'), label: t('설정 열기', 'Open Settings'), shortcut: '⌘,', icon: <Settings className="h-3.5 w-3.5" />, onRun: () => openSettings() },
      { id: 'act-theme', group: t('환경 설정', 'Preferences'), label: dark ? t('라이트 모드(스톤)로 전환', 'Switch to Light Mode (Stone)') : t('다크 모드(건메탈)로 전환', 'Switch to Dark Mode (Gunmetal)'), icon: dark ? <Sun className="h-3.5 w-3.5" /> : <Moon className="h-3.5 w-3.5" />, onRun: () => setDark(d => !d) },
      { id: 'act-privacy', group: t('환경 설정', 'Preferences'), label: privacyMask ? t('프라이버시 마스킹 끄기', 'Disable Privacy Mask') : t('프라이버시 마스킹 켜기', 'Enable Privacy Mask'), icon: privacyMask ? <EyeOff className="h-3.5 w-3.5" /> : <Eye className="h-3.5 w-3.5" />, onRun: () => setPrivacy(p => !p) },
      { id: 'act-lang', group: t('환경 설정', 'Preferences'), label: lang === 'ko' ? 'Switch Language → English' : '언어 전환 → 한국어', onRun: () => setLang(l => (l === 'ko' ? 'en' : 'ko')) },
    );
    // Last on purpose: the deck highlights by position, so rows that come and go with polling must not sit above others.
    if (!presentationMode) {
      const needsApproval = (th: HarnessThreadSummary) => th.pending_approval_count > 0 || th.status === 'needs_approval';
      // Pick the six latest, then order by id: the API sorts by activity, which reshuffles on every agent event.
      const agentThreads = [
        ...relayThreads.filter(needsApproval),
        ...relayThreads.filter(th => !needsApproval(th) && th.status === 'running'),
      ].slice(0, 6).sort((a, b) => Number(needsApproval(b)) - Number(needsApproval(a)) || a.thread_id.localeCompare(b.thread_id));
      for (const th of agentThreads) {
        const { name } = providerMeta(th.provider);
        const waiting = needsApproval(th);
        items.push({
          id: `ag-thread-${th.thread_id}`, group: t('진행 중인 에이전트', 'Live Agents'),
          // Titles can quote prompts or paths, so privacy shows only the provider.
          label: (!privacy && th.title.trim()) || t(`${name} 대화`, `${name} chat`),
          detail: `${name} · ${waiting ? t('승인 필요', 'needs approval') : t('실행 중', 'running')}`,
          accent: waiting,
          icon: <Terminal className="h-3.5 w-3.5" />,
          onRun: () => openChats({ kind: 'thread', threadId: th.thread_id }),
        });
      }
    }
    return items;
  }, [lang, counts.all, data?.account_store_unavailable, apiNavBadge, botsNavBadge, botsNeedsYou, relayThreads, rankByAccountId, topRecId, data?.accounts, privacy, privacyMask, presentationMode, unreadNotifs, dark, refreshingAll, discovering, activatingId, txt.refresh, txt.addAccount, txt.discover, setView, openChats, handleActivateProvider, handleRefreshAll, openAddAccount, handleDiscover, openSettings, setPrivacy]);
  const chatSearchItem = useCallback((query: string): CommandItem | null => (presentationMode ? null : {
    id: 'ag-search-text', group: t('에이전트', 'Agents'), label: t(`대화에서 "${query}" 검색`, `Search chats for "${query}"`),
    icon: <Search className="h-3.5 w-3.5" />, onRun: () => openChats({ kind: 'search', query }),
  }), [lang, presentationMode, openChats]);

  // The projection already contains aliases. Avoid hashing them again in legacy cards.
  const maskDashboardLabels = privacyMask && !presentationMode;
  const toastText = toast && toastMessage(toast, lang);
  const activateAccount = presentationMode ? undefined : handleActivateProvider;
  const renderCards = (items: PublicAccount[]) => (
    <div className="grid grid-cols-1 gap-3.5 md:grid-cols-2" onClickCapture={presentationMode ? e => {
      if (!(e.target instanceof Element) || demoCardClickAllowed(e.target)) return;
      e.preventDefault(); e.stopPropagation(); setDemoControlBlocked(true);
    } : undefined}>
      {items.map(acc => (
        <AccountCard
          key={acc.id} account={acc} rank={rankByAccountId.get(acc.id)} lang={lang} privacy={maskDashboardLabels}
          refreshing={refreshingIds.has(acc.id)} togglingAutoRenew={togglingAutoRenewId === acc.id}
          activating={activatingId === acc.id} activatingAny={Boolean(activatingId)} probingReset={probingId === acc.id}
          redeemingCreditId={scopedId(redeemingCreditKey, acc.id)} starting5hIds={starting5h.get(acc.id)?.join('\0') ?? ''}
          autoStart5hEnabled={Boolean(data?.auto_start_5h?.enabled && data.auto_start_5h[acc.provider])}
          autoRedeemLeadMins={data?.auto_redeem_banked?.enabled && ((acc.provider === 'claude' && data.auto_redeem_banked.claude) || (acc.provider === 'codex' && data.auto_redeem_banked.codex)) ? data.auto_redeem_banked.lead_minutes : null}
          claimingPerkId={scopedId(claimingPerkId, acc.id)} openingPerkId={scopedId(openingPerkId, acc.id)}
          apiCredit={apiCreditById.get(acc.id) ?? null} apiPinned={apiCreditPins?.[acc.provider] === acc.id || Boolean(acc.is_active_api_credit)}
          apiBusy={apiPinBusyId === acc.id} actions={cardActions}
        />
      ))}
    </div>
  );

  const topBtn = 'te-key inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 py-1.5 text-xs font-medium text-[var(--ink-secondary)] disabled:opacity-40';
  const loadFallback = <div role="status" className="py-24 text-center font-mono-num text-xs text-[var(--ink-muted)]">{txt.loading}</div>;

  return (
    <div className={view === 'sessions' ? 'flex h-[100dvh] flex-col overflow-hidden' : 'te-chassis-bg min-h-screen pb-12'}>
      <header className="sticky top-0 z-30 shrink-0 border-b border-[var(--border)] backdrop-blur-md" style={{ backgroundColor: 'var(--topbar-bg)' }}>
        <div className="mx-auto flex min-h-13 max-w-[1320px] flex-wrap items-center justify-between gap-2 px-4 py-1.5 sm:px-6">
          {/* Left Zone: Hardware Chassis ID + Mechanical Channel Selector */}
          <div className="flex min-w-0 max-w-full flex-wrap items-center gap-2.5 sm:gap-3">
            <div className="flex min-w-0 items-center gap-2">
              <HardwareLed tone="signal" size="sm" />
              <LogoMark size={22} className="shrink-0 rounded-[5px]" />
              <span className="inline-flex flex-col items-center font-mono-num text-[13.5px] leading-tight font-bold tracking-[0.06em] uppercase"
                title={build.version ? `nocap v${build.version}` : undefined}>
                nocap
                {build.beta && <span className="text-[10px] tracking-[0.12em] text-(--ink-secondary)">{t('베타', 'Beta')}</span>}
              </span>
            </div>
            <nav className="te-well flex max-w-full items-center gap-0.5 overflow-x-auto p-0.5 text-xs" aria-label={t('주요 뷰', 'Primary views')}>
              {([
                ['quotas', '01', t('쿼터', 'Quotas'), counts.all > 0 ? { kind: 'text' as const, text: String(counts.all) } : null],
                ['sessions', '02', t('통합 세션', 'Sessions'), null],
                ['api', '03', t('API 스튜디오', 'API Studio'), apiNavBadge],
                ['bots', '04', t('봇', 'Bots'), botsNavBadge],
              ] as const).map(([id, code, label, badge]) => {
                const active = view === id;
                return (
                  <button
                    key={id}
                    type="button"
                    aria-pressed={active}
                    onClick={() => setView(id)}
                    className={`inline-flex shrink-0 cursor-pointer items-center gap-1.5 whitespace-nowrap rounded-[5px] px-2 py-1 text-xs font-semibold focus-visible:-outline-offset-2 sm:px-2.5 ${active ? 'te-key-primary' : 'text-[var(--ink-muted)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]'}`}
                  >
                    <span className="hidden font-mono-num text-[10px] opacity-65 sm:inline">{code}</span>
                    <span>{label}</span>
                    {badge && (
                      <span
                        className="inline-flex items-center gap-0.5 rounded-[3px] px-1 py-0.2 font-mono-num text-[10px]"
                        style={badge.kind === 'signal'
                          ? { backgroundColor: 'var(--signal)', color: 'var(--signal-ink)' }
                          : active
                            ? { backgroundColor: 'rgba(128,128,128,0.22)', color: 'var(--btn-primary-ink)' }
                            : { backgroundColor: 'var(--surface)', color: 'var(--ink-secondary)' }}
                      >
                        {badge.kind === 'key' && (
                          <>
                            <KeyRound className="h-2.5 w-2.5" aria-hidden />
                            <span className="sr-only">{t('활성 API 키 ', 'active API keys ')}</span>
                          </>
                        )}
                        {badge.text}
                      </span>
                    )}
                  </button>
                );
              })}
            </nav>
          </div>

          {/* Right Zone: Tools, Alerts, Utility Switch Bank, and Primary Keycap */}
          <div className="flex flex-wrap items-center gap-1.5">
            <button
              type="button"
              onClick={() => setVaultOpen(true)}
              title={t('개인 AI 볼트 — Claude · Codex · Antigravity 대화를 로컬 Zstd로 자동 영구 보관', 'Personal AI Vault — Local auto-archiving & search across Claude, Codex & Antigravity')}
              className={topBtn}
            >
              <Brain className="h-3.5 w-3.5 text-[var(--ok-ink)]" />
              <span className="hidden sm:inline text-[var(--ink)]">{t('AI 볼트', 'Vault')}</span>
            </button>
            <button
              type="button"
              onClick={() => setRecapOpen(true)}
              title={t('이 컴퓨터의 Claude · Codex · Antigravity 통합 AI 결산 보기', 'View unified local AI recap across Claude, Codex & Antigravity')}
              className="te-key-signal inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 py-1.5 text-xs font-bold"
            >
              <Sparkles className="h-3.5 w-3.5" />
              <span className="hidden sm:inline">{t('AI 결산', 'Recap')}</span>
            </button>

            {activeIncidents.length > 0 && (
              <a
                href={activeIncidents[0].url}
                target="_blank"
                rel="noreferrer"
                title={activeIncidents.map(i => `${i.name}: ${i.description}`).join('\n')}
                className="inline-flex items-center gap-1 rounded-[6px] border border-[var(--warn-border)] bg-[var(--warn-bg)] px-2.5 py-1.5 text-xs font-semibold text-[var(--warn-ink)] transition-colors hover:border-[var(--warn-ink)]"
              >
                <AlertTriangle className="h-3.5 w-3.5" />
                <span className="hidden lg:inline">{activeIncidents.map(i => i.name.split('/')[0].trim()).join(' · ')} {t('장애', 'Incident')}</span>
              </a>
            )}
            {updateStatus?.update_available && (
              <button
                type="button"
                onClick={() => openSettings('general', false)}
                title={t('새 버전이 있습니다 — 클릭해서 바로 업데이트', 'New nocap update available — click to update')}
                className="inline-flex cursor-pointer items-center gap-1 rounded-[6px] border border-[var(--ok-border)] bg-[var(--ok-bg)] px-2.5 py-1.5 font-mono-num text-xs font-semibold text-[var(--ok-ink)] transition-colors hover:border-[var(--ok-ink)]"
              >
                <ArrowUpCircle className="h-3.5 w-3.5" />
                <span>{updateStatus.update_kind === 'release' && updateStatus.latest_version ? `v${updateStatus.latest_version}` : t('업데이트', 'Update')}</span>
              </button>
            )}

            <div className="hidden h-5 w-px bg-[var(--border)] md:block" aria-hidden="true" />

            <button
              type="button"
              onClick={() => setPairingOpen(true)}
              title={mobileLabel}
              aria-label={mobileLabel}
              className="te-key relative cursor-pointer rounded-[6px] p-1.5 text-[var(--ink-secondary)]"
            >
              <Smartphone size={14} />
              {mobileState && <span aria-hidden="true" className={`absolute -right-1 -top-1 size-2.5 rounded-full border-2 border-[var(--bg)] ${mobileState[0]}`} />}
            </button>
            <button type="button" onClick={() => openSettings()} title={t('설정 (⌘,)', 'Settings (⌘,)')} className={`relative ${topBtn}`}>
              <Settings className="h-3.5 w-3.5" />
              <span className="hidden xl:inline">{t('설정', 'Settings')}</span>
              {updateStatus?.update_available ? <span className="h-1.5 w-1.5 rounded-full bg-[var(--ok-ink)]" />
                : needsSetup && <span className="h-1.5 w-1.5 rounded-full bg-[var(--warn-ink)]" />}
            </button>
            {counts.all === 0 && (
              <button type="button" onClick={handleDiscover} disabled={discovering} title={txt.discover} className={topBtn}>
                <Radar className={`h-3.5 w-3.5 ${discovering ? 'animate-spin' : ''}`} />
                <span className="hidden md:inline">{txt.discover}</span>
              </button>
            )}
            <button type="button" onClick={handleRefreshAll} disabled={refreshingAll} title={txt.refresh} className={topBtn}>
              <RefreshCw className={`h-3.5 w-3.5 ${refreshingAll ? 'animate-spin' : ''}`} />
              <span className="hidden lg:inline">{txt.refresh}</span>
            </button>

            {/* Recessed Utility Switch Bank */}
            <div className="te-well flex items-center gap-1 p-0.5">
              <button
                type="button"
                onClick={() => setNotifHistoryOpen(o => !o)}
                title={
                  unreadNotifs > 0
                    ? t(`알림 기록 (읽지 않음 ${unreadNotifs}건)`, `Notification History (${unreadNotifs} unread)`)
                    : notifEnabled
                      ? t('알림 기록 · 알림 ON', 'Notification History · Alerts ON')
                      : t('알림 기록 · 알림 OFF', 'Notification History · Alerts OFF')
                }
                aria-label={
                  unreadNotifs > 0
                    ? t(`알림 기록 열기 (읽지 않음 ${unreadNotifs}건)`, `Open notification history (${unreadNotifs} unread)`)
                    : t('알림 기록 열기', 'Open notification history')
                }
                aria-expanded={notifHistoryOpen}
                className="relative cursor-pointer rounded-[4px] p-1.5 transition-colors hover:bg-[var(--surface-hover)]"
                style={notifHistoryOpen ? { backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' } : { color: notifEnabled ? 'var(--ink)' : 'var(--ink-muted)' }}
              >
                {notifEnabled ? <Bell className="h-3.5 w-3.5" /> : <BellOff className="h-3.5 w-3.5" />}
                {unreadNotifs > 0 && (
                  <span
                    aria-hidden="true"
                    className="font-mono-num absolute -right-0.5 -top-0.5 flex min-w-[14px] items-center justify-center rounded-[3px] px-1 text-[8.5px] font-bold leading-[13px] ring-1 ring-[var(--surface)]"
                    style={{ backgroundColor: 'var(--signal)', color: 'var(--signal-ink)' }}
                  >
                    {unreadNotifs > 99 ? '99+' : unreadNotifs}
                  </span>
                )}
              </button>
              <button
                type="button"
                onClick={() => setPrivacy(p => !p)}
                aria-pressed={privacyMask}
                title={privacyMask ? txt.privacyOn : txt.privacyOff}
                className="cursor-pointer rounded-[4px] p-1.5 transition-colors hover:bg-[var(--surface-hover)]"
                style={privacyMask ? { backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' } : { color: 'var(--ink-secondary)' }}
              >
                {privacyMask ? <EyeOff className="h-3.5 w-3.5" /> : <Eye className="h-3.5 w-3.5" />}
              </button>
              <button
                type="button" aria-pressed={presentationMode}
                aria-label={t('데모 / 프레젠테이션 모드', 'Demo / Presentation Mode')}
                title={t('데모 / 프레젠테이션 모드', 'Demo / Presentation Mode')}
                onClick={() => { setToast(null); setPresentationMode(v => !v); }}
                className="inline-flex cursor-pointer items-center gap-1.5 rounded-[5px] p-1.5 font-mono text-[10px] font-semibold tracking-[0.06em] text-[var(--ink-secondary)] hover:bg-[var(--surface-hover)] aria-pressed:bg-[var(--btn-primary-bg)] aria-pressed:text-[var(--btn-primary-ink)]"
              >
                <Presentation size={14} aria-hidden/>
                {presentationMode && <span>{t('데모 모드', 'DEMO MODE')}</span>}
              </button>
              <button
                type="button"
                onClick={() => setLang(l => (l === 'ko' ? 'en' : 'ko'))}
                title="KO / EN"
                className="cursor-pointer rounded-[4px] px-1.5 py-1 font-mono-num text-[10.5px] font-bold text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]"
              >
                {lang.toUpperCase()}
              </button>
              <button
                type="button"
                onClick={() => setDark(d => !d)}
                title={dark ? t('라이트 모드', 'Light (Anodized Stone)') : t('다크 모드', 'Dark (Matte Gunmetal)')}
                className="cursor-pointer rounded-[4px] p-1.5 text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]"
              >
                {dark ? <Sun className="h-3.5 w-3.5" /> : <Moon className="h-3.5 w-3.5" />}
              </button>
              <button
                type="button"
                onClick={() => setCmdkOpen(true)}
                title={t('명령 팔레트 열기 (⌘K)', 'Open Command Palette (⌘K)')}
                aria-label={t('명령 팔레트 열기', 'Open Command Palette')}
                className="hidden cursor-pointer items-center gap-0.5 rounded-[4px] px-1.5 py-1 font-mono-num text-[10px] font-bold text-[var(--ink-muted)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] md:inline-flex"
              >
                <Command className="h-2.5 w-2.5" />K
              </button>
            </div>

            <button
              type="button"
              onClick={openAddAccount}
              aria-label={txt.addAccount}
              title={txt.addAccount}
              className="te-key-primary ml-0.5 inline-flex cursor-pointer items-center gap-1 rounded-[6px] px-3 py-1.5 text-xs font-semibold"
            >
              <Plus className="h-3.5 w-3.5" aria-hidden /><span className="hidden sm:inline">{txt.addAccount}</span>
            </button>
          </div>
        </div>
        {view !== 'quotas' && data?.account_store_unavailable && (
          <DashboardRefreshWarning accountsUnavailable error={loadError} lang={lang} retry={loadDashboard} />
        )}
        <LiveAlerts data={data} lang={lang} privacy={privacy} presentationMode={presentationMode} onOpenHistory={openNotifHistory} onOpenSession={openNotificationSession} onSwitch={refreshSwitch} />
      </header>

      {/* Always mounted: screen readers only announce changes inside an existing live region. */}
      {createPortal(<div role="status" className="pointer-events-none fixed bottom-5 right-5 z-[70]">
        {toastText && !presentationMode && (
          <div className="flex items-center gap-2 rounded-[7px] border border-[var(--border-strong)] bg-[var(--btn-primary-bg)] px-3.5 py-2 text-xs font-semibold text-[var(--btn-primary-ink)] shadow-xl">
            <HardwareLed tone="signal" size="xs" />
            <span>{privacy ? notificationMasker(accountLabels)(toastText) : toastText}</span>
          </div>
        )}
      </div>, document.body)}

      {relaySource && <LazySlot lang={lang}>
        <RelayHandoffModal source={relaySource} ko={lang === 'ko'} privacy={privacy} onClose={closeRelay}
          onResult={(threadId, error) => {
            const result = relayCompletion(relaySourceRef.current, relaySource, threadId, lang, privacyRef.current ? undefined : error);
            if (!result) return;
            if (result.kind === 'toast') return showToast(result.message);
            closeRelay();
            setView('sessions');
            setSessionsNavigation(result);
          }}/>
      </LazySlot>}
      {presentationMode && (demoControlBlocked || editing || addOpen || vaultOpen || recapOpen || pairingOpen || perksAccount) &&
        <DemoNotice lang={lang} blockedControl={demoControlBlocked} onClose={() => {
          setDemoControlBlocked(false);
          setEditing(null); setAddOpen(false); setVaultOpen(false); setRecapOpen(false); setPairingOpen(false); setPerksAccountId(null);
        }}/>}
      {!presentationMode && pairingOpen && <LazySlot lang={lang}><RemotePairingModal lang={lang} privacy={privacy} onClose={() => setPairingOpen(false)} /></LazySlot>}

      {apiStudioVisited && (
        <div className={view === 'api' ? '' : 'hidden'}>
          <LazySlot lang={lang} fallback={loadFallback}>
            <ApiStudioView
              active={view === 'api'} lang={lang} privacy={privacy} presentationMode={presentationMode} browsers={installedBrowsers}
              onDemoBlocked={blockDemo} onToast={showToast} onDashboardUpdated={applyDashboard} onOpenSessions={openSessionsView}
              apiCreditPins={apiCreditPins} apiPinBusyId={apiPinBusyId} apiCreditRevision={apiCreditRevision}
              onApiPinChange={handleApiPinChange} apiKeySetupTarget={apiKeySetupTarget} onApiKeySetupConsumed={handleApiKeySetupConsumed}
            />
          </LazySlot>
        </div>
      )}

      {view === 'sessions' ? (
        <LazySlot lang={lang} fallback={loadFallback}>
          <SessionsView
            onAccountSwitch={refreshSwitch} poolThreshold={poolThreshold}
            lang={lang} privacy={privacy} presentationMode={presentationMode} onOpenRelay={onOpenRelay}
            accounts={displayData?.accounts ?? EMPTY_ACCOUNTS}
            recommendations={displayData?.recommendations ?? EMPTY_RECS} apiCreditSummaries={data?.api_credit_summaries}
            apiCreditPins={apiCreditPins} pendingApiSessionLaunch={pendingApiSessionLaunch}
            onApiSessionLaunchConsumed={handleApiSessionLaunchConsumed}
            onActivateCodex={handleActivateProvider} onActivateClaude={handleActivateProvider}
            onActivateAntigravity={handleActivateProvider} navigation={sessionsNavigation}
            onNavigated={onSessionsNavigated} privacyRef={privacyRef}
            onOpenPairing={openPairing} onToast={showToast}
          />
        </LazySlot>
      ) : view === 'bots' ? (
        <main className="mx-auto max-w-[1320px] space-y-4 px-4 pt-5 sm:px-6">
          <LazySlot lang={lang} fallback={loadFallback}>
            <BotsView
              lang={lang}
              privacy={privacy}
              presentationMode={presentationMode}
              discardedDraft={discardedBotDraft} setDiscardedDraft={setDiscardedBotDraft}
              accounts={displayData?.accounts ?? EMPTY_ACCOUNTS}
              protectedCapacity={protectedCapacity}
              navigation={botsNav}
              onNavigated={onBotsNavigated}
              onCountsChange={setBotsCounts}
              onFixInSessions={({ cwd, prompt, provider, isolate }) => {
                setView('sessions');
                setSessionsNavigation({ kind: 'new', cwd, prompt, provider, isolate });
              }}
              onToast={showToast}
            />
          </LazySlot>
        </main>
      ) : view === 'quotas' ? (
        <main className="mx-auto max-w-[1320px] space-y-4 px-4 pt-5 sm:px-6">
          {loading ? (
            <div className="py-24 text-center text-xs text-[var(--ink-muted)]">{txt.loading}</div>
          ) : data?.account_store_unavailable ? (
            <DashboardRefreshWarning accountsUnavailable error={loadError} lang={lang} retry={loadDashboard} />
          ) : !data || !displayData ? (
            <div className="bento-card mx-auto my-16 max-w-md space-y-3 px-6 py-10 text-center">
              <p className="text-sm font-semibold">{t('nocap 로컬 서버에 연결하지 못했습니다', 'Could not connect to nocap server')}</p>
              {loadError && !privacy && <p className="font-mono-num text-xs text-[var(--ink-muted)]">{loadError}</p>}
              <button type="button" onClick={() => { setLoading(true); void loadDashboard(); }}
                className="inline-flex cursor-pointer items-center gap-1.5 rounded-lg bg-[var(--btn-primary-bg)] px-3.5 py-1.5 text-xs font-semibold text-[var(--btn-primary-ink)] transition hover:opacity-90">
                <RefreshCw className="h-3.5 w-3.5" />{t('다시 시도', 'Retry')}
              </button>
            </div>
          ) : (
            <>
              <DashboardRefreshWarning error={loadError} lang={lang} retry={loadDashboard} />
              <div className="grid grid-cols-1 gap-4 lg:grid-cols-12">
                <div className="flex flex-col gap-3 lg:col-span-8">
                  <AdvisorHero
                    {...mixerExtras}
                    autoFailover={switchUnconfirmed || data?.account_store_unavailable ? null : displayData.auto_failover} onOpenAutoFailover={openAutoFailover}
                    recommendations={displayData.recommendations} accounts={displayData.accounts} lang={lang} privacy={maskDashboardLabels}
                    activatingId={activatingId} onDiscover={presentationMode ? openAddAccount : handleDiscover} onAddAccount={openAddAccount}
                    onSelectAccount={selectAccount} onActivateCodex={activateAccount}
                    onActivateClaude={activateAccount} onOpenClaudeApp={presentationMode ? undefined : handleOpenClaudeApp}
                    onActivateAntigravity={activateAccount} onOpenUsage={presentationMode ? undefined : handleOpenUsage}
                    onJumpToValue={analytics ? jumpToAnalytics : undefined}
                  />
                  {urgentExpiringApiCredits.length > 0 && (
                    <div className="bento-card flex flex-wrap items-center justify-between gap-2 border-[var(--warn-border)] bg-[var(--warn-bg)] px-3.5 py-2.5 text-xs">
                      <div className="flex items-center gap-1.5 font-semibold text-[var(--warn-ink)]">
                        <KeyRound className="h-3.5 w-3.5 shrink-0" aria-hidden />
                        <span>{t('만료 임박 무료 API 크레딧', 'Expiring monthly API credits')}</span>
                      </div>
                      <div className="flex flex-wrap items-center gap-1.5">
                        {urgentExpiringApiCredits.map(({ summary, account }) => {
                          const busy = apiPinBusyId === account.id;
                          return (
                            <button key={account.id} type="button" disabled={presentationMode || busy || apiPinBusyId !== null}
                              onClick={() => void handleLaunchApiSession(account)}
                              className="inline-flex cursor-pointer items-center gap-1.5 rounded-lg border border-[var(--warn-border)] bg-[var(--surface)] px-2.5 py-1 text-[11px] font-semibold text-[var(--ink)] transition hover:opacity-90 disabled:opacity-50"
                              title={t(`${maskIdentity(account.label, privacy)} 계정을 API 1순위로 고정하고 통합 세션 열기`, `Pin ${maskIdentity(account.label, privacy)} as #1 API account and open Unified Sessions`)}>
                              {busy ? <Loader2 className="h-3 w-3 animate-spin" aria-hidden />
                                : <span className="rounded bg-[var(--warn-bg)] px-1 py-0.2 font-mono-num text-[10px] font-bold text-[var(--warn-ink)]">D-{summary.days_until_expiry}</span>}
                              <span>{account.provider_name}</span>
                              <span className="font-mono-num font-bold text-[var(--ok-ink)]">${Math.round(summary.remaining_usd).toLocaleString('en-US')}</span>
                              <span className="text-[10.5px] text-[var(--ink-secondary)]">{t('세션 열기 →', 'Open →')}</span>
                            </button>
                          );
                        })}
                      </div>
                    </div>
                  )}
                </div>
                <div className="lg:col-span-4">
                  <AlertsStrip summary={data.summary} analytics={displayAnalytics} lang={lang} onJumpToValue={analytics ? jumpToAnalytics : undefined} />
                </div>
              </div>

              <TimelineStrip
                {...timelineExtras} poolThreshold={poolThreshold}
                events={displayData.timeline} accounts={displayData.accounts} lang={lang} privacy={maskDashboardLabels} autoRedeem={displayData.auto_redeem_status}
                onSelectAccount={selectAccount} onToggleAutoRenew={presentationMode ? undefined : handleToggleAutoRenew}
                activatingId={activatingId} onActivateAccount={activateAccount}
              />

              <div className="grid grid-cols-1 gap-4 lg:grid-cols-12">
                <section className="space-y-3 lg:col-span-8">
                  <div className="flex flex-wrap items-center justify-between gap-2 px-0.5">
                    <div className="flex flex-wrap items-center gap-1.5">
                      {([
                        ['all', txt.all, counts.all], ['codex', 'Codex', counts.codex],
                        ['claude', 'Claude', counts.claude], ['antigravity', 'Antigravity', counts.antigravity],
                      ] as const).map(([id, label, count]) => (
                        <button
                          key={id}
                          type="button"
                          aria-pressed={filter === id}
                          onClick={() => setFilter(id)}
                          className={`inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 py-1 text-xs font-semibold ${filter === id ? 'te-key-primary' : 'te-key text-[var(--ink-secondary)]'}`}
                        >
                          {id !== 'all' && <HardwareLed tone="custom" color={id === 'codex' && filter === id ? 'var(--btn-primary-ink)' : providerAccent[id]} size="xs" />}
                          <span>{label}</span>
                          <span className="font-mono-num text-[10.5px] opacity-75">{count}</span>
                        </button>
                      ))}
                    </div>
                    <div className="flex items-center gap-2">
                      <PaceMarkerPopover lang={lang} />
                      <div className="te-well flex items-center gap-0.5 p-0.5 text-[11px]">
                        {([[false, txt.byPriority], [true, txt.byService]] as const).map(([grouped, label]) => (
                          <button
                            key={label}
                            type="button"
                            aria-pressed={groupByProvider === grouped}
                            onClick={() => setGroupByProvider(grouped)}
                            className={`cursor-pointer rounded-[5px] px-2.5 py-1 font-semibold ${groupByProvider === grouped ? 'te-key-primary' : 'text-[var(--ink-muted)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]'}`}
                          >
                            {label}
                          </button>
                        ))}
                      </div>
                    </div>
                  </div>

                  {filteredAccounts.length === 0 ? (
                    <div className="bento-card space-y-2.5 px-6 py-12 text-center text-xs text-[var(--ink-muted)]">
                      <p>{data.accounts.length === 0 ? txt.noAccounts : t('선택한 필터 조건에 맞는 계정이 없습니다.', 'No accounts match the active filters.')}</p>
                      {data.accounts.length > 0 && (
                        <button type="button" onClick={() => setFilter('all')}
                          className="cursor-pointer rounded-lg border border-[var(--border-strong)] bg-[var(--surface)] px-3 py-1 text-xs font-medium text-[var(--ink-secondary)] transition hover:opacity-80">
                          {t('필터 초기화', 'Reset filters')}
                        </button>
                      )}
                    </div>
                  ) : groupByProvider && filter === 'all' ? (
                    <div className="space-y-4">
                      {groupedAccounts.map(g => (
                        <div key={g.provider} className="space-y-2.5">
                          <h3 className="px-0.5 text-xs font-semibold text-[var(--ink-secondary)]">
                            {g.title} <span className="font-mono-num font-normal text-[var(--ink-muted)]">({g.items.length})</span>
                          </h3>
                          {renderCards(g.items)}
                        </div>
                      ))}
                    </div>
                  ) : renderCards(filteredAccounts)}

                  {displayAnalytics && (
                    <div id="nocap-analytics-anchor" className="scroll-mt-16">
                      <LazySlot lang={lang}>
                        <AnalyticsPanel analytics={displayAnalytics} range={analyticsRange} onChangeRange={handleChangeAnalyticsRange} onOpenRecap={openRecap} onOpenVault={openVault} onToast={showToast} lang={lang} privacy={privacy} />
                      </LazySlot>
                    </div>
                  )}
                </section>

                <aside className="space-y-4 lg:col-span-4">
                  <LazySlot lang={lang}>
                    <NewsPanel
                      news={data.news} accountLabels={accountLabels} promos={presentationMode ? EMPTY_PROMOS : data.promo_events} lang={lang} privacy={privacy} refreshing={refreshingNews}
                      onRefreshNews={blockDemo ?? handleRefreshNews} onAddPromo={presentationMode ? undefined : handleAddPromo} onDeletePromo={handleDeletePromo}
                    />
                  </LazySlot>
                </aside>
              </div>
            </>
          )}
        </main>
      ) : null}

      {!presentationMode && addOpen && (
        <LazySlot lang={lang}>
          <AddAccountModal open={addOpen} browsers={installedBrowsers} lang={lang} onClose={() => setAddOpen(false)}
            onSuccess={refreshAfterAccountChange} />
        </LazySlot>
      )}

      {!presentationMode && editing && (
        <LazySlot lang={lang}>
          <EditAccountModal account={editing} browsers={installedBrowsers} lang={lang} privacy={privacy}
            resolvedDefaultCountry={data?.resolved_default_country} onClose={() => setEditing(null)}
            onSaved={() => { refreshAfterAccountChange(); showToast(t('설정을 저장했습니다.', 'Saved.')); }} />
        </LazySlot>
      )}

      {!presentationMode && perksAccount && (
        <LazySlot lang={lang}>
          <PerksModal
            account={perksAccount} lang={lang} privacy={privacy} browsers={installedBrowsers}
            resolvedDefaultCountry={data?.resolved_default_country}
            claimingPerkId={scopedId(claimingPerkId, perksAccount.id)}
            openingPerkId={scopedId(openingPerkId, perksAccount.id)}
            onClose={() => setPerksAccountId(null)} onToggleClaim={handleTogglePerkClaim} onOpenPerk={handleOpenPerk}
            onChangeAccountCountry={handleChangeAccountCountry} onChangeAccountBrowser={handleChangeAccountBrowser}
            onFetchPreviewPerks={handleFetchPreviewPerks}
            onOpenApiStudio={() => { const id = perksAccount.id; setPerksAccountId(null); handleOpenApiKeySetup(id); }}
            onSaveApiKey={handleSaveAccountApiKey} onDeleteApiKey={handleDeleteAccountApiKey}
          />
        </LazySlot>
      )}

      {setupOpen !== null && (
        <LazySlot lang={lang}>
          <SetupGuideModal
            open={setupOpen} initialTab={settingsTab === 'autoFailover' ? 'general' : settingsTab} focusAutoFailover={settingsTab === 'autoFailover'}
            autoCheckUpdateSeq={autoCheckUpdateSeq} onDemoBlocked={blockDemo}
            lang={lang} dark={dark} privacy={privacy} menuBarMode={data?.menu_bar_mode ?? 'overall'}
            syncIntervalMins={data?.sync_interval_mins ?? 10} serviceStatus={data?.service_status ?? EMPTY_STATUS}
            notifications={data?.notifications ?? null} autoStart5h={data?.auto_start_5h ?? null}
            autoRedeemBanked={data?.auto_redeem_banked ?? null} autoRedeemStatus={displayData?.auto_redeem_status} autoFailover={switchUnconfirmed || data?.account_store_unavailable ? null : data?.auto_failover ?? null}
            switchFeedback={data?.account_store_unavailable ? t('계정 파일을 읽을 수 없어 설정을 바꿀 수 없습니다.', 'Settings are unavailable because the account file could not be read.') : switchFeedback || (switchUnconfirmed ? t('전환 설정을 확인하는 중입니다.', 'Checking account switching settings…') : '')}
            accounts={displayData?.accounts} lastAutoSwitch={latestAutomaticSwitch(data?.auto_failover_status, privacy)}
            updateStatus={updateStatus} onUpdateStatusChange={setUpdateStatus} onChangeLang={setLang}
            onToggleDark={setDark} onTogglePrivacy={setPrivacy} onChangeMenuBarMode={handleChangeMenuBarMode}
            onChangeSyncInterval={handleChangeSyncInterval} onUpdateNotifications={handleUpdateNotifications}
            onUpdateAutoStart5h={handleUpdateAutoStart5h} onUpdateAutoRedeemBanked={handleUpdateAutoRedeemBanked}
            onUpdateAutoFailover={handleUpdateAutoFailover} defaultCountry={data?.default_country ?? null}
            resolvedDefaultCountry={data?.resolved_default_country} onChangeDefaultCountry={handleChangeDefaultCountry}
            onClose={() => { writePreference('nocap-onboarding-done', '1'); setSetupOpen(false); }}
            onDiscover={handleDiscover} onOpenAddAccount={openAddAccount} onOpenNotificationHistory={() => setNotifHistoryOpen(true)} onStatusUpdated={setSetupStatus} onToast={showToast}
          />
        </LazySlot>
      )}

      {confirmDialog && (
        <ModalShell framed labelledBy="confirm-title" onClose={() => setConfirmDialog(null)} canClose={() => !confirmBusy} className="max-w-md p-5">
            <h3 id="confirm-title" className="shrink-0 text-sm font-bold tracking-tight">{confirmDialog.title}</h3>
            <p className="mt-2 min-h-0 overflow-y-auto whitespace-pre-line text-xs leading-relaxed text-[var(--ink-secondary)]">{confirmDialog.body}</p>
            <div className="mt-5 flex items-center justify-end gap-2">
              <button type="button" disabled={confirmBusy} onClick={() => setConfirmDialog(null)}
                className="te-key cursor-pointer rounded-[6px] px-3 py-1.5 text-xs font-medium text-[var(--ink-secondary)] disabled:opacity-45">
                {t('취소', 'Cancel')}
              </button>
              <button type="button" autoFocus={!confirmDialog.suggestion} disabled={confirmBusy}
                onKeyDown={preventRepeatedEnter}
                onClick={async () => {
                  const action = confirmDialog.onConfirm;
                  setConfirmBusy(true);
                  try { await action(); setConfirmDialog(null); }
                  catch (e) { showToast(e instanceof Error ? e.message : t('작업 실패', 'Action failed')); }
                  finally { setConfirmBusy(false); }
                }}
                className={`cursor-pointer rounded-[6px] px-3.5 py-1.5 text-xs font-bold disabled:opacity-50 ${confirmDialog.danger ? '' : 'te-key-signal'}`}
                style={confirmDialog.danger ? { backgroundColor: 'var(--danger-solid, #b91c1c)', color: 'var(--danger-solid-ink, white)' } : undefined}>
                {confirmBusy ? t('처리 중...', 'Working...') : confirmDialog.confirmLabel}
              </button>
            </div>
        </ModalShell>
      )}
      <CommandPalette open={cmdkOpen} lang={lang} items={commandItems} searchItem={chatSearchItem} onClose={() => setCmdkOpen(false)} />
      {!presentationMode && recapOpen && (
        <LazySlot lang={lang}>
          <RecapModal open={recapOpen} onClose={() => setRecapOpen(false)} onToast={showToast} lang={lang} privacy={privacy} />
        </LazySlot>
      )}
      {!presentationMode && vaultOpen && (
        <LazySlot lang={lang}>
          <VaultModal open={vaultOpen} onClose={() => setVaultOpen(false)} onToast={showToast} lang={lang} privacy={privacy} />
        </LazySlot>
      )}
      {notifHistoryOpen && (
        <LazySlot lang={lang}>
          <NotificationHistoryPanel
            open={notifHistoryOpen} lang={lang} privacy={privacy} onDemoBlocked={blockDemo} accountLabels={accountLabels} notifEnabled={notifEnabled} togglingNotif={togglingNotif}
            onClose={handleCloseNotifHistory} onToggleNotifications={handleToggleNotifications}
            onOpenSettings={() => openSettings('notifications', false)} onUnreadCountChange={handleUnreadNotifsChange}
            onAction={handleNotificationAction} onToast={showToast}
          />
        </LazySlot>
      )}
    </div>
  );
}
