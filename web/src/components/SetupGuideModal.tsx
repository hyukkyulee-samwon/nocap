import { useCallback, useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type ReactNode } from 'react';
import {
  ArrowUpCircle, Bell, CheckCircle2, Copy, ExternalLink, Eye, EyeOff, Globe, Keyboard,
  Moon, Play, Power, RefreshCw, Send, Settings, ShieldCheck, SlidersHorizontal, Sun,
  Terminal, Ticket, Trash2, UserPlus, Zap,
} from 'lucide-react';
import { api } from '../api';
import { TEXT, type Lang } from '../i18n';
import { COUNTRY_OPTIONS, countryLabel } from '../perksMeta';
import type {
  AccountSwitchAuditRecord, AutoFailoverResponse, AutoFailoverSettings, AutoRedeemBankedSettings, AutoRedeemStatusSummary,
  AutoStart5hSettings, MenuBarMode, NotificationSettings, ProviderKind, PublicAccount, ServiceStatusItem, SetupStatus, TelegramStatus, UpdateStatus,
} from '../types';
import { formatUserFriendlyError, getLocalTimeZoneShort, providerMeta } from '../utils';
import { AutoRedeemStatusPill } from './TimelineStrip';
import { LogoMark } from './Logo';
import { displayBuild } from '../buildVersion';
import { LazyMarkdownContent } from './LazyMarkdownContent';
import { CloseButton, ModalShell, inputStyle, primaryStyle, isSubmitEnter, tr, useEscape, useLatest } from './modalShared';

export type SettingsTab = 'general' | 'notifications' | 'setup';

interface Props {
  open: boolean;
  initialTab?: SettingsTab;
  autoCheckUpdateSeq?: number;
  lang: Lang;
  dark: boolean;
  privacy: boolean;
  onDemoBlocked?: () => void;
  menuBarMode: MenuBarMode;
  syncIntervalMins: number;
  serviceStatus: ServiceStatusItem[];
  notifications: NotificationSettings | null;
  autoStart5h: AutoStart5hSettings | null;
  autoRedeemBanked: AutoRedeemBankedSettings | null;
  autoRedeemStatus?: AutoRedeemStatusSummary | null;
  autoFailover: AutoFailoverResponse | null;
  accounts?: readonly (Pick<PublicAccount, 'provider' | 'enabled'> & Partial<Pick<PublicAccount, 'is_active_local' | 'has_credentials'>>)[];
  lastAutoSwitch?: AccountSwitchAuditRecord;
  focusAutoFailover?: boolean;
  switchFeedback?: string;
  updateStatus: UpdateStatus | null;
  onUpdateStatusChange: (u: UpdateStatus) => void;
  onChangeLang: (lang: Lang) => void;
  onToggleDark: (dark: boolean) => void;
  onTogglePrivacy: (privacy: boolean) => void;
  onChangeMenuBarMode: (mode: MenuBarMode) => Promise<void>;
  onChangeSyncInterval: (mins: number) => Promise<void>;
  onUpdateNotifications: (next: NotificationSettings) => Promise<void>;
  onUpdateAutoStart5h: (next: AutoStart5hSettings) => Promise<void>;
  onUpdateAutoRedeemBanked: (next: AutoRedeemBankedSettings) => Promise<void>;
  onUpdateAutoFailover: (next: Partial<AutoFailoverSettings>) => Promise<void>;
  defaultCountry?: string | null;
  resolvedDefaultCountry?: string;
  onChangeDefaultCountry?: (country: string | null) => Promise<void>;
  onClose: () => void;
  onDiscover: () => Promise<void>;
  onOpenAddAccount: () => void;
  onOpenNotificationHistory?: () => void;
  onStatusUpdated: (s: SetupStatus) => void;
  onToast: (msg: string) => void;
}

type BoolNotifKey = Exclude<keyof NotificationSettings, 'reset_countdown_minutes'>;
type UpdatePrefKey = 'auto_check' | 'auto_install_releases';
type TgToggleKey = 'notify_alerts' | 'notify_sessions' | 'allow_remote_commands';
type BtnVariant = 'primary' | 'secondary' | 'subtle' | 'danger';
type IconCmp = typeof Eye;
type ToggleSpec = { checked: boolean; disabled?: boolean; onChange: () => void };
type PillSpec = readonly [ok: boolean, okLabel: string, todoLabel: string];
type RuleTuple<K extends string> = readonly [K, string, string, string, string];

const DEFAULT_COUNTDOWN_MINUTES = [60, 30, 15, 5, 1, 0];
const SYNC_INTERVALS = [5, 10, 15, 30] as const;
const SWITCH_THRESHOLDS = [0, 1, 3, 5, 10] as const;
const REDEEM_LEAD_MINS = [3, 5, 10, 15] as const;
const RELEASES_URL = 'https://github.com/hyukkyulee-samwon/nocap/releases';
const BOTFATHER_URL = 'https://t.me/BotFather?start=newbot';

const DEFAULT_NOTIF: NotificationSettings = {
  enabled: true, banked_expiry_24h: true, perk_credit_expiry: true, renewal_d3: true,
  codex_reset_signal: true, priority_change: true, service_outage: true, session_recovery: true,
  session_done: true, reset_countdown_enabled: true, reset_countdown_minutes: DEFAULT_COUNTDOWN_MINUTES,
  unused_quota_warning: true,
};
const DEFAULT_AUTO5H: AutoStart5hSettings = { enabled: true, active_start_hour: 7, active_end_hour: 22, claude: true, antigravity: true, codex: true };
const DEFAULT_REDEEM: AutoRedeemBankedSettings = { enabled: true, lead_minutes: 3, claude: true, codex: true };
const DEFAULT_FAILOVER = { enabled: false, codex: false, claude: false, antigravity: false };

const CARD_CLS = 'rounded-[9px] border border-(--border) bg-(--surface-subtle) p-4';
const SURFACE_CLS = 'border border-(--border) bg-(--surface)';
const BTN_VARS: Record<BtnVariant, CSSProperties | undefined> = {
  primary: undefined,
  secondary: undefined,
  subtle: { '--te-key-ink': 'var(--ink-secondary)' } as CSSProperties,
  danger: { '--te-key-ink': 'var(--danger-ink)', '--te-key-border': 'var(--danger-border)' } as CSSProperties,
};

const MENU_BAR_MODES: readonly RuleTuple<MenuBarMode>[] = [
  ['overall', '통합 %', 'Overall %', '전체 활성 계정의 가중 통합 잔여량 % 표시 (예: 82%)', 'Capacity-weighted overall remaining % across active accounts'],
  ['providers', '서비스별', 'C·L·A', '서비스별 평균 잔여량 표시 (C Codex · L Claude · A Antigravity)', 'Per-service remaining % (C Codex · L Claude · A Antigravity)'],
  ['cook_first', '#1', '#1', '1순위 소진 계정의 잔여량 % 표시 (예: #1 68%)', 'Remaining % of your #1 burn-priority account (e.g. #1 68%)'],
  ['urgent_reset', '리셋 타이머', 'Timer', '가장 임박한 주간 리셋이나 리셋권 만료까지 남은 시간, 없으면 5시간 창 (예: L 1d14h)', 'Countdown to the soonest weekly reset or banked expiry, otherwise the 5-hour window (e.g. L 1d14h)'],
];
const UPDATE_PREFS: readonly RuleTuple<UpdatePrefKey>[] = [
  ['auto_check', '백그라운드 자동 확인 (6시간마다)', 'Auto-check every 6 hours', 'GitHub Releases에서 새 버전을 주기적으로 확인합니다.', 'Periodically checks GitHub Releases for new versions.'],
  ['auto_install_releases', '새 릴리즈 자동 설치', 'Auto-install GitHub releases', '정식 릴리즈가 올라오면 다운로드 후 자동으로 업데이트·재시작합니다.', 'Automatically downloads and installs tagged GitHub releases.'],
];
const AUTO5H_PROVIDERS: readonly ['claude' | 'antigravity' | 'codex', string, string, string][] = [
  ['claude', 'Claude', 'Claude', 'var(--provider-claude)'],
  ['antigravity', 'Antigravity', 'Antigravity', 'var(--provider-antigravity)'],
  ['codex', 'Codex (5h 플랜)', 'Codex (5h plans)', 'var(--provider-codex)'],
];
const REDEEM_PROVIDERS: readonly ['claude' | 'codex', string, string, string][] = [
  ['claude', 'Claude', 'Claude', 'var(--provider-claude)'],
  ['codex', 'Codex', 'Codex', 'var(--provider-codex)'],
];
const FAILOVER_PROVIDERS: readonly ['codex' | 'claude' | 'antigravity', string, string, string][] = [
  ['codex', 'Codex', 'Codex', 'var(--provider-codex)'],
  ['claude', 'Claude', 'Claude', 'var(--provider-claude)'],
  ['antigravity', 'Antigravity', 'Antigravity', 'var(--provider-antigravity)'],
];
const COUNTDOWN_STEPS: readonly [number, string, string][] = [
  [60, '1시간 전', '1h'], [30, '30분 전', '30m'], [15, '15분 전', '15m'],
  [5, '5분 전', '5m'], [1, '1분 전', '1m'], [0, '완료', 'Done'],
];
const NOTIF_RULES: readonly [BoolNotifKey, string, string, string, string, boolean?][] = [
  ['codex_reset_signal', '공식 글로벌 리셋 예고 · 2시간 전 리마인더', 'Official Global Reset announcements (+2h reminder)', 'Codex(@thsottiaux)·Antigravity(@_mohansolo)·Claude(@ClaudeDevs) 공식 리셋 예고 감지 즉시 로컬 시간과 함께 알리고, 2시간 전 한 번 더 알려드립니다.', 'Alerts immediately in your local timezone when Codex, Antigravity, or Claude announces a global reset, plus a 2h final reminder.'],
  ['priority_change', '소진 우선순위 1순위 변경 알림', '#1 Burn Priority shift alert', '글로벌 리셋 예고·임박한 만료·5h 병목 등으로 지금 최우선으로 소진할 #1 계정이 바뀌면 바로 알려드립니다.', 'Notifies you when the #1 account to burn first switches due to a reset announcement, expiry cliff, or bottleneck.'],
  ['session_done', '에이전트 작업 완료 알림 (Claude · Codex · Antigravity)', 'Agent session finished alert (Claude · Codex · Antigravity)', '실행 중이던 코딩 에이전트 세션이 응답을 마치면 배너(및 텔레그램)로 바로 알려주고 클릭 시 세션 탭으로 이동합니다.', 'Alerts you when an active coding agent session finishes working; click to jump straight to the Sessions tab.'],
  ['service_outage', 'AI 서비스 장애 · 복구 알림', 'AI service outage & recovery alerts', 'OpenAI · Claude · Google Gemini 서버에 장애가 발생하거나 정상 복구되면 즉시 알려드립니다.', 'Notifies you immediately when OpenAI, Claude, or Google Gemini degrades or recovers.'],
  ['banked_expiry_24h', '리셋권(Banked Reset) 만료 임박 · 신규 지급', 'Banked Reset expiry & new grants', '리셋권 신규 지급 시와 만료 24시간 전에 알립니다. 자동 사용 또는 만료 1시간·15분·5분·1분 전에도 알림을 보냅니다.', 'Get alerts for new grants, 24 hours before expiry, and 1 hour, 15 minutes, 5 minutes and 1 minute before auto-redeem or expiry.'],
  ['perk_credit_expiry', '월간 API 크레딧 소멸 D-3', 'Monthly API credit expiry (D-3)', 'OpenAI Pro와 Claude Max/Ultra의 월간 API 크레딧은 이월되지 않습니다. 소멸 3일 전에 알려드립니다.', 'Get a reminder 3 days before unused monthly API credits expire on OpenAI Pro and Claude Max/Ultra. Credits do not roll over.'],
  ['renewal_d3', '구독 재결제 D-3 리마인더', 'Subscription renewal D-3 reminder', '월간 구독 갱신일 3일 전에 남은 쿼터를 미리 소진하도록 알려줍니다.', 'Reminds you 3 days before billing renewal so unused capacity is not wasted.'],
  ['reset_countdown_enabled', '한도 소진(≤5%) 리셋 카운트다운', 'Depleted (≤5%) reset countdown', '세션·주간 한도가 바닥나서 기다릴 때만 선택한 간격으로 예고 및 복구 완료 알림을 보냅니다.', 'When a window hits ≤5% and you are waiting, sends countdown alerts at your chosen intervals plus completion.', true],
  ['unused_quota_warning', '여유 잔여(20~99%) 증발 방지 알림', 'Unused quota (20–99%) evaporation alert', '아직 여유가 남아 있을 때는 5h 세션 1시간 전, 주간 한도 24시간·6시간 전에만 조용히 소진 알림을 보냅니다. (미사용 100% 생략)', 'When quota still remains, gently reminds you 1h before a 5h reset and 24h / 6h before a weekly reset (skips idle 100%).'],
  ['session_recovery', '5시간 세션 한도 복구 알림', '5-hour session window recovery', '소진됐던 5시간 세션 쿼터가 다시 열리면 바로 알려드립니다.', 'Notifies you as soon as a depleted 5h rolling session recovers.'],
];
const TG_TOGGLES: readonly RuleTuple<TgToggleKey>[] = [
  ['notify_alerts', '중요 알림 모바일 미러링', 'Mirror important alerts to phone', `글로벌 리셋 예고(${getLocalTimeZoneShort()}), 1순위 변경, 5h 타이머, 계정 자동 전환과 수동 전환 제안, 서비스 장애 알림 전송`, 'Global reset alerts, #1 priority shifts, 5h timers, automatic account switches, switch suggestions and service outages.'],
  ['notify_sessions', '에이전트 작업 완료 알림', 'Agent session finished alerts', 'Claude · Codex · Antigravity 세션이 응답을 마치면 휴대폰으로 즉시 푸시', 'Push to Telegram whenever a coding agent session completes.'],
  ['allow_remote_commands', '원격 명령어 허용 (/cook · /start5h · /switch)', 'Allow remote commands', '내 페어링된 chat_id에서 보낸 명령어만 허용하며 타인 메시지는 모두 무시합니다.', 'Only accepts commands from your paired chat_id; strangers are ignored.'],
];
const INSTALL_MODE_LABELS: Record<UpdateStatus['install_mode'], string> = { app_bundle: 'macOS App', git_repo: 'Git Repo', binary: 'Binary' };

export function updateControls(status: Pick<UpdateStatus, 'updating' | 'prefs' | 'repo_dir'> | null, busy: Record<string, boolean>, waitingForRestart: boolean) {
  const installing = !!(busy.applyUpdate || status?.updating);
  const locked = !!(installing || waitingForRestart || busy.checkUpdate || busy.updatePrefs);
  const autoInstallBlocked = status?.repo_dir != null ? 'repo' : !status?.prefs.auto_check ? 'checks' : null;
  return { installing, locked, autoInstallBlocked };
}

export function updateCheckFailed(status: Pick<UpdateStatus, 'update_available' | 'last_error'>) {
  return !status.update_available && Boolean(status.last_error);
}

export function updateVersionLabel(status: Pick<UpdateStatus, 'update_kind' | 'latest_version' | 'latest_commit'>) {
  return status.update_kind === 'commit' || !status.latest_version ? status.latest_commit : `v${status.latest_version}`;
}

export function demoSettingsActionAllowed(key: string) {
  return key === 'svc' || key === 'check' || key === 'checkUpdate';
}

export async function handleSettingsTestAlert({ lang, onDemoBlocked, onToast }: Pick<Props, 'lang' | 'onDemoBlocked' | 'onToast'>, send = api.testNotification) {
  if (onDemoBlocked) return onDemoBlocked();
  const t = tr(lang === 'ko');
  try { await send(); onToast(t('테스트 알림을 보냈습니다.', 'Sent a macOS test notification.')); }
  catch { onToast(t('알림 전송 실패', 'Notification failed')); }
}

export function settingsDisabled(saved: object | null, busy = false) {
  return saved === null || busy;
}

export function switchMode(settings: AutoFailoverSettings, enabled: boolean, counts: Record<ProviderKind, number>) {
  const patch: Partial<AutoFailoverSettings> = { enabled };
  if (enabled && !settings.codex && !settings.claude && !settings.antigravity) {
    const all = !Object.values(counts).some(n => n >= 2);
    for (const [key] of FAILOVER_PROVIDERS) if (all || counts[key] >= 2) patch[key] = true;
  }
  return patch;
}

export function notificationSettings(saved: NotificationSettings | null, enabled?: boolean): NotificationSettings {
  return {
    ...DEFAULT_NOTIF, ...saved,
    enabled: saved?.enabled ?? enabled ?? true,
    session_done: saved?.session_done ?? true,
    perk_credit_expiry: saved?.perk_credit_expiry ?? true,
    reset_countdown_minutes: saved?.reset_countdown_minutes ?? DEFAULT_COUNTDOWN_MINUTES,
  };
}

export function automationPill(settings: AutoStart5hSettings | AutoRedeemBankedSettings, label: string, ko: boolean): PillSpec {
  const t = tr(ko);
  const selected = settings.claude || settings.codex || ('antigravity' in settings && settings.antigravity);
  return [settings.enabled && selected, label, settings.enabled ? t('수동 · 서비스 선택 필요', 'Manual · Select providers') : t('수동만', 'Manual only')];
}

export function telegramPairingWarning(status: Pick<TelegramStatus, 'pairing_expired'> | null, ko: boolean) {
  if (!status?.pairing_expired) return null;
  const t = tr(ko);
  return { pill: t('링크 만료', 'Link expired'), message: t('연결 링크가 만료되었습니다.', 'The link has expired.'), action: t('새 링크 만들기', 'Create a new link') };
}

const errMsg = (e: unknown, fallback: string) => (e instanceof Error ? e.message : fallback);
const formatCheckedAt = (iso: string | null, ko: boolean) => {
  if (!iso) return ko ? '아직 확인 안 함' : 'Never checked';
  try {
    return new Date(iso).toLocaleString(ko ? 'ko-KR' : 'en-US', {
      month: ko ? 'numeric' : 'short', day: 'numeric', weekday: 'short', hour: '2-digit', minute: '2-digit', hour12: false,
    });
  } catch { return iso; }
};
const indicatorDotColor = (ind: ServiceStatusItem['indicator']) =>
  ind === 'none' ? 'var(--ok-ink, #15803d)' : ind === 'major' || ind === 'critical' ? 'var(--danger-ink, #b91c1c)'
    : ind === 'minor' ? 'var(--warn-ink, #b45309)' : 'var(--ink-muted, #71717a)';

function usePoll(active: boolean, ms: number, tick: (cancelled: () => boolean) => Promise<void>, onFocus = false) {
  const tickRef = useLatest(tick);
  useEffect(() => {
    if (!active) return;
    let cancelled = false;
    let inFlight = false;
    const run = () => {
      if (cancelled || inFlight) return;
      inFlight = true;
      tickRef.current(() => cancelled).finally(() => { inFlight = false; });
    };
    const id = window.setInterval(run, ms);
    if (onFocus) window.addEventListener('focus', run);
    return () => { cancelled = true; window.clearInterval(id); if (onFocus) window.removeEventListener('focus', run); };
  }, [active, ms, onFocus, tickRef]);
}

export default function SetupGuideModal({
  open, initialTab = 'general', autoCheckUpdateSeq = 0, lang, dark, privacy, onDemoBlocked,
  menuBarMode, syncIntervalMins, serviceStatus, notifications, autoStart5h,
  autoRedeemBanked, autoRedeemStatus, autoFailover, accounts = [], lastAutoSwitch, focusAutoFailover, switchFeedback, updateStatus, onUpdateStatusChange,
  onChangeLang, onToggleDark, onTogglePrivacy, onChangeMenuBarMode, onChangeSyncInterval,
  onUpdateNotifications, onUpdateAutoStart5h, onUpdateAutoRedeemBanked, onUpdateAutoFailover,
  defaultCountry, resolvedDefaultCountry, onChangeDefaultCountry,
  onClose, onDiscover, onOpenAddAccount, onOpenNotificationHistory, onStatusUpdated, onToast,
}: Props) {
  const ko = lang === 'ko';
  const t = tr(ko);

  const [activeTab, setActiveTab] = useState<SettingsTab>(initialTab);
  const switchCard = useRef<HTMLElement>(null);
  const [status, setStatus] = useState<SetupStatus | null>(null);
  const [busy, setBusy] = useState<Record<string, boolean>>({});
  const [waitingForRestart, setWaitingForRestart] = useState(false);
  const update = updateControls(updateStatus, busy, waitingForRestart);
  const [telegram, setTelegram] = useState<TelegramStatus | null>(null);
  const tgWarning = telegramPairingWarning(telegram, ko);
  const [tgTokenInput, setTgTokenInput] = useState('');
  const [tgError, setTgError] = useState<string | null>(null);
  const [liveServiceStatus, setLiveServiceStatus] = useState<ServiceStatusItem[]>(serviceStatus);

  const preUpdateCommitRef = useRef<string | null>(null);
  const serviceStatusInFlightRef = useRef(false);
  const lastAutoCheckSeq = useRef(0);
  const restartMetaRef = useRef({ attempts: 0, sawDisconnect: false });

  const setBusyKey = useCallback((key: string, val: boolean) => {
    setBusy((prev) => (prev[key] === val ? prev : { ...prev, [key]: val }));
  }, []);

  const withBusy = useCallback(async (key: string, fn: () => Promise<void>, onErr?: string | ((e: unknown) => void)) => {
    if (onDemoBlocked && !demoSettingsActionAllowed(key)) return onDemoBlocked();
    setBusyKey(key, true);
    try { await fn(); } catch (e) {
      if (typeof onErr === 'function') onErr(e);
      else if (onErr) onToast(onErr);
    } finally { setBusyKey(key, false); }
  }, [onToast, setBusyKey, onDemoBlocked]);

  const refreshServiceStatus = useCallback(async () => {
    if (serviceStatusInFlightRef.current) return;
    serviceStatusInFlightRef.current = true;
    await withBusy('svc', async () => {
      const items = await api.getServiceStatus();
      if (items.length > 0) setLiveServiceStatus(items);
    });
    serviceStatusInFlightRef.current = false;
  }, [withBusy]);

  const checkStatus = useCallback(() => withBusy('check', async () => {
    const s = await api.getSetupStatus();
    setStatus(s);
    onStatusUpdated(s);
  }), [onStatusUpdated, withBusy]);

  const handleCheckUpdate = useCallback((silent = false) => withBusy('checkUpdate', async () => {
    const u = await api.checkUpdates(true);
    onUpdateStatusChange(u);
    if (!silent) {
      if (updateCheckFailed(u)) return onToast(t('업데이트 확인 실패', 'Update check failed'));
      const ver = updateVersionLabel(u);
      onToast(u.update_available
        ? t(`새 버전(${ver})이 있습니다!`, `Update available (${ver})!`)
        : t(`최신 버전(v${u.current_version})을 사용 중입니다.`, `You are on the latest version (v${u.current_version}).`));
    }
  }, () => { if (!silent) onToast(t('업데이트 확인 실패', 'Update check failed')); }), [t, onToast, onUpdateStatusChange, withBusy]);

  useEscape(open, onClose);
  const checkStatusRef = useLatest(checkStatus);
  const onUpdateStatusChangeRef = useLatest(onUpdateStatusChange);
  const hasUpdateStatusRef = useLatest(Boolean(updateStatus));
  const onToastRef = useLatest(onToast);
  const privacyRef = useLatest(privacy);

  useEffect(() => { if (serviceStatus.length > 0) setLiveServiceStatus(serviceStatus); }, [serviceStatus]);
  useLayoutEffect(() => {
    if (!open) return;
    setActiveTab(initialTab);
    if (!focusAutoFailover) return;
    let observer: ResizeObserver | undefined;
    const frame = requestAnimationFrame(() => {
      const card = switchCard.current;
      const scroller = card?.parentElement;
      if (!card || !scroller) return;
      card.focus({ preventScroll: true });
      card.scrollIntoView({ block: 'start' });
      let top = scroller.scrollTop;
      // Update notes and login settings can arrive after the first layout.
      if (typeof ResizeObserver === 'undefined') return;
      observer = new ResizeObserver(() => {
        if (document.activeElement !== card || scroller.scrollTop !== top) return observer?.disconnect();
        card.scrollIntoView({ block: 'start' });
        top = scroller.scrollTop;
      });
      for (let node = card.previousElementSibling; node; node = node.previousElementSibling) observer.observe(node);
    });
    return () => { cancelAnimationFrame(frame); observer?.disconnect(); };
  }, [open, initialTab, focusAutoFailover]);
  useEffect(() => {
    if (!open || update.locked || autoCheckUpdateSeq === lastAutoCheckSeq.current) return;
    lastAutoCheckSeq.current = autoCheckUpdateSeq;
    setActiveTab('general');
    handleCheckUpdate(false);
  }, [open, update.locked, autoCheckUpdateSeq, handleCheckUpdate]);

  useEffect(() => {
    if (!open) return;
    checkStatusRef.current();
    refreshServiceStatus();
    api.getTelegramStatus().then(setTelegram).catch(() => {});
    if (!hasUpdateStatusRef.current) api.checkUpdates(false).then((u) => onUpdateStatusChangeRef.current(u)).catch(() => {});
    const onFocus = () => checkStatusRef.current();
    window.addEventListener('focus', onFocus);
    return () => window.removeEventListener('focus', onFocus);
  }, [open, refreshServiceStatus, checkStatusRef, hasUpdateStatusRef, onUpdateStatusChangeRef]);

  useEffect(() => {
    if (updateStatus?.current_commit && !preUpdateCommitRef.current) preUpdateCommitRef.current = updateStatus.current_commit;
  }, [updateStatus?.current_commit]);

  useEffect(() => { if (waitingForRestart) restartMetaRef.current = { attempts: 0, sawDisconnect: false }; }, [waitingForRestart]);

  usePoll(Boolean(open && telegram?.pairing), 2000, async (cancelled) => {
    if (document.hidden) return;
    try {
      const next = await api.getTelegramStatus();
      if (cancelled()) return;
      setTelegram(next);
      if (next.connected && !next.pairing) {
        const label = privacyRef.current ? null : next.chat_label ?? next.bot_username;
        onToastRef.current(label ? t(`텔레그램 연결 완료! (${label})`, `Telegram connected (${label})!`) : t('텔레그램 연결 완료!', 'Telegram connected!'));
      }
    } catch { /* ignore */ }
  }, true);

  usePoll(Boolean(updateStatus?.updating), 1000, async (cancelled) => {
    try {
      const u = await api.getUpdateStatus();
      if (cancelled()) return;
      onUpdateStatusChangeRef.current(u);
      if (!u.updating && !u.last_error && u.progress?.toLowerCase().includes('restarting')) setWaitingForRestart(true);
    } catch { if (!cancelled()) setWaitingForRestart(true); }
  });

  usePoll(waitingForRestart, 800, async (cancelled) => {
    const meta = restartMetaRef.current;
    if (++meta.attempts > 35) {
      setWaitingForRestart(false);
      onToastRef.current(t('재시작 응답이 지연되고 있습니다. 잠시 후 새로고침해 주세요.', 'Restart is taking longer than expected. Please reload shortly.'));
      return;
    }
    try {
      const res = await fetch('/api/health', { cache: 'no-store' });
      if (cancelled()) return;
      if (!res.ok) { meta.sawDisconnect = true; return; }
      const data = (await res.json()) as { commit?: string; ui_ok?: boolean };
      if (cancelled()) return;
      const changed = preUpdateCommitRef.current != null && data.commit != null && data.commit !== preUpdateCommitRef.current;
      if ((meta.sawDisconnect || changed) && data.ui_ok !== false) window.location.reload();
    } catch { meta.sawDisconnect = true; }
  });

  const failoverState: AutoFailoverSettings = { ...DEFAULT_FAILOVER, ...autoFailover, threshold_percent: autoFailover?.threshold_percent ?? 1 };
  const picked = FAILOVER_PROVIDERS.filter(([key]) => failoverState[key]);
  const switching = failoverState.enabled && picked.length > 0;
  const mode = !autoFailover ? '' : switching ? 'automatic' : 'manual';
  const hadSwitchFocus = useRef(false);
  useLayoutEffect(() => {
    if (!open || activeTab !== 'general') hadSwitchFocus.current = false;
    if (switching || !hadSwitchFocus.current) return;
    hadSwitchFocus.current = false;
    if (document.activeElement === document.body)
      switchCard.current?.querySelector<HTMLButtonElement>('button[aria-pressed="true"]')?.focus();
  }, [switching, open, activeTab]);
  if (!open) return null;

  const presenting = Boolean(onDemoBlocked);
  const notifState = notificationSettings(notifications, status?.notifications_enabled);
  const auto5hState: AutoStart5hSettings = { ...DEFAULT_AUTO5H, ...autoStart5h };
  const autoRedeemState: AutoRedeemBankedSettings = { ...DEFAULT_REDEEM, ...autoRedeemBanked };
  const notifDisabled = settingsDisabled(notifications, busy.notif);
  const auto5hDisabled = settingsDisabled(autoStart5h, busy.auto5h);
  const redeemDisabled = settingsDisabled(autoRedeemBanked, busy.redeem);
  const failoverDisabled = settingsDisabled(autoFailover, busy.failover);
  const counts = { codex: 0, claude: 0, antigravity: 0 };
  for (const a of accounts) {
    if (a.enabled && (a.has_credentials || (a.provider === 'antigravity' && a.is_active_local))) counts[a.provider]++;
  }
  const hasSecondAccount = picked.some(([key]) => counts[key] >= 2);
  const disabledLogin = picked.filter(([key]) => accounts.some(a => a.provider === key && a.is_active_local && !a.enabled));
  const unmatched = picked.filter(([key]) => counts[key] > 0 && !accounts.some(a => a.provider === key && a.is_active_local));
  const switchTitle = t('계정 자동 전환', 'Automatic account switching');
  const thresholdLabel = t('전환 시점', 'Switch at');

  const openMacPane = (pane: 'accessibility' | 'notifications') =>
    api.openMacSettings(pane).catch(() => onToast(t('시스템 설정을 열지 못했습니다.', 'Failed to open System Settings')));

  const handleInstallCli = () => withBusy('cli', async () => {
    const res = await api.installCliAndSkills();
    setStatus(res.status);
    onStatusUpdated(res.status);
    const list = res.skills_installed.join(', ') || 'CLI';
    onToast(t(`nocap CLI 및 채팅 Skill 설치 완료 (${list})`, `Installed nocap CLI & Skills (${list})`));
  }, (e) => onToast(errMsg(e, t('설치 실패', 'Install failed'))));

  const handleToggleAutostart = () => status && withBusy('autostart', async () => {
    const res = await api.setLaunchAtLogin(!status.launch_at_login);
    setStatus(res.status);
    onStatusUpdated(res.status);
    onToast(res.launch_at_login
      ? t('macOS 로그인 시 자동 실행이 켜졌습니다.', 'Launch at Login enabled.')
      : t('macOS 로그인 시 자동 실행이 꺼졌습니다.', 'Launch at Login disabled.'));
  }, (e) => onToast(errMsg(e, t('로그인 시 자동 실행 설정 변경 실패', 'Failed to update Launch at Login'))));

  const handleApplyUpdate = () => withBusy('applyUpdate', async () => {
    preUpdateCommitRef.current = updateStatus?.current_commit ?? null;
    onUpdateStatusChange(await api.applyUpdate());
    onToast(t('업데이트를 설치 중입니다. 완료되면 앱이 자동으로 재시작됩니다.', 'Installing update — nocap will restart automatically when ready.'));
  }, (e) => onToast(errMsg(e, t('업데이트에 실패했습니다.', 'Update failed.'))));

  const handleToggleUpdatePref = (key: UpdatePrefKey) => withBusy('updatePrefs', async () => {
    if (!updateStatus) return;
    const saved = await api.setUpdatePrefs({ [key]: !updateStatus.prefs[key] });
    onUpdateStatusChange(saved);
    onToast(key === 'auto_check'
      ? saved.prefs[key] ? t('백그라운드 자동 업데이트 확인이 켜졌습니다.', 'Background update checks enabled.') : t('백그라운드 자동 업데이트 확인이 꺼졌습니다.', 'Background update checks paused.')
      : saved.prefs[key] ? t('새 릴리즈 자동 설치가 켜졌습니다.', 'Automatic release installation enabled.') : t('자동 설치가 꺼졌습니다 (새 버전 알림만 표시).', 'Auto-install disabled (notify only).'));
  }, t('설정 저장 실패', 'Failed to save preference'));

  const saveNotif = (patch: Partial<NotificationSettings>, errKo = '알림 설정 저장 실패', errEn = 'Failed to save notification setting') =>
    !notifDisabled && withBusy('notif', () => onUpdateNotifications({ ...notifState, ...patch }), t(errKo, errEn));

  const toggleCountdown = (minute: number) => {
    const mins = notifState.reset_countdown_minutes;
    if (mins.length === 1 && mins[0] === minute) return; // never submit an empty milestone list
    const updated = mins.includes(minute) ? mins.filter((m) => m !== minute) : [...mins, minute].sort((a, b) => b - a);
    return saveNotif({ reset_countdown_minutes: updated }, '카운트다운 설정 저장 실패', 'Failed to save countdown setting');
  };

  const saveAuto5h = (patch: Partial<AutoStart5hSettings>) =>
    !auto5hDisabled && withBusy('auto5h', () => onUpdateAutoStart5h({ ...auto5hState, ...patch }), t('5h 자동 시동 설정 저장 실패', 'Failed to save 5h auto-start settings'));

  const saveAutoRedeem = (patch: Partial<AutoRedeemBankedSettings>) =>
    !redeemDisabled && withBusy('redeem', () => onUpdateAutoRedeemBanked({ ...autoRedeemState, ...patch }), t('리셋권 자동 사용 설정 저장 실패', 'Failed to save auto-redeem settings'));

  const saveFailover = (patch: Partial<AutoFailoverSettings>) =>
    !failoverDisabled && withBusy('failover', () => onUpdateAutoFailover(patch));

  const handlePairTelegram = (renew = false) => {
    if (!renew && !tgTokenInput.trim()) return;
    setTgError(null);
    return withBusy('tg', async () => {
      const st = await api.pairTelegram(renew ? '' : tgTokenInput.trim());
      setTelegram(st);
      if (!renew) setTgTokenInput('');
      if (st.pairing && st.deep_link) {
        window.open(st.deep_link, '_blank', 'noopener,noreferrer');
        onToast(t('텔레그램 봇 확인 완료! 열린 텔레그램에서 [Start] 버튼만 누르면 자동 연결됩니다.', 'Bot verified! Tap [Start] in Telegram to finish automatic pairing.'));
      } else if (st.connected) onToast(t('텔레그램 봇이 연결되었습니다!', 'Telegram bot connected!'));
    }, (e) => setTgError(e instanceof Error && e.message === 'telegram_bot_token_required'
      ? t('텔레그램 봇 토큰을 입력해 주세요.', 'Enter your Telegram bot token.')
      : errMsg(e, t('텔레그램 연결에 실패했습니다.', 'Telegram pairing failed'))));
  };

  const patchTg = (patch: Partial<Record<'enabled' | TgToggleKey, boolean>>) =>
    withBusy('tg', async () => setTelegram(await api.updateTelegramSettings(patch)), (e) => onToast(errMsg(e, t('텔레그램 설정 저장 실패', 'Failed to save Telegram settings'))));

  const copyAiTelegramPrompt = async () => {
    const prompt = t(
      '내 nocap 앱(http://127.0.0.1:4747)에 텔레그램 봇을 연결해줘. 내가 @BotFather에서 받은 토큰을 알려줄 테니 POST http://127.0.0.1:4747/api/telegram/pair {"bot_token":"<TOKEN>"} 호출해서 deep_link를 열어주고 페어링 완료까지 확인해줘.',
      'Connect a Telegram bot to my local nocap app (http://127.0.0.1:4747). I will give you my @BotFather token — call POST http://127.0.0.1:4747/api/telegram/pair with {"bot_token":"<TOKEN>"}, open the returned deep_link, and confirm pairing completes.',
    );
    try {
      await navigator.clipboard.writeText(prompt);
      onToast(t('AI 에이전트용 연결 프롬프트를 복사했습니다 — 채팅창에 그대로 붙여넣으세요!', 'Copied AI setup prompt — paste into Claude/Codex/Antigravity!'));
    } catch { onToast(t('복사 실패', 'Copy failed')); }
  };

  const menuBarEntry = MENU_BAR_MODES.find((m) => m[0] === menuBarMode) ?? MENU_BAR_MODES[0];
  const updateErr = updateStatus?.last_error ? formatUserFriendlyError(updateStatus.last_error, lang) : null;
  const build = displayBuild(updateStatus?.current_version);
  const tabs: readonly [SettingsTab, string, IconCmp, ('ok' | 'warn')?][] = [
    ['general', t('일반 · 업데이트', 'General & Updates'), SlidersHorizontal, updateStatus?.update_available ? 'ok' : undefined],
    ['notifications', t('알림', 'Notifications'), Bell],
    ['setup', t('연동 · 권한', 'Accounts & CLI'), ShieldCheck, status && status.accounts_count === 0 ? 'warn' : undefined],
  ];

  return (
    <ModalShell onClose={onClose} framed label={t('설정', 'Settings')} className="max-w-2xl">
      <div className="shrink-0 border-b border-dashed border-(--border) px-6 pt-5 pb-3.5">
        <div className="flex items-start justify-between gap-3">
          <div className="flex items-center gap-3">
            <LogoMark size={32} className="shrink-0" />
            <div>
              <div className="flex flex-wrap items-center gap-2">
                <h2 className="flex items-center gap-1.5 text-base font-bold tracking-tight">
                  <Settings className="h-4 w-4 opacity-75" />{t('설정', 'Settings')}
                </h2>
                {build.version && (
                  <span className="rounded-[4px] border border-(--border) bg-(--surface-subtle) px-1.5 py-0.5 font-mono-num text-[10px] font-medium text-(--ink-secondary)">
                    {build.beta && t('베타 · ', 'Beta · ')}v{build.version}
                    {updateStatus && !build.mismatch && ` · ${updateStatus.current_commit}`}
                  </span>
                )}
              </div>
              <p className="mt-0.5 text-xs text-(--ink-secondary)">
                {t('업데이트, 알림 규칙, 계정 연동 및 macOS 환경설정을 한 곳에서 관리합니다.', 'Manage updates, notification rules, account connections, and macOS preferences.')}
              </p>
            </div>
          </div>
          <CloseButton onClick={onClose} label={t('닫기', 'Close')} />
        </div>

        <div role="tablist" className="te-well mt-4 grid grid-cols-3 gap-1 rounded-[7px] p-1">
          {tabs.map(([id, label, Icon, dot]) => {
            const active = activeTab === id;
            return (
              <button
                key={id} role="tab" type="button" aria-selected={active} onClick={() => setActiveTab(id)}
                className={active
                  ? 'te-key-primary relative flex items-center justify-center gap-1.5 rounded-[5px] px-2.5 py-1.5 text-xs font-semibold cursor-pointer'
                  : 'relative flex items-center justify-center gap-1.5 rounded-[5px] px-2.5 py-1.5 text-xs font-medium text-(--ink-secondary) transition-colors hover:text-(--ink) cursor-pointer'}
              >
                <Icon className="h-3.5 w-3.5 shrink-0" />
                <span className="truncate">{label}</span>
                {dot && <span className="h-1.5 w-1.5 shrink-0 rounded-full" style={{ backgroundColor: dot === 'ok' ? 'var(--ok-ink)' : 'var(--warn-ink)' }} />}
              </button>
            );
          })}
        </div>
      </div>

      <div className="min-h-0 flex-1 space-y-3 overflow-y-auto overscroll-contain p-6">
        {activeTab === 'general' && (
          <>
            <SectionCard
              icon={ArrowUpCircle} title={t('소프트웨어 업데이트', 'Software Updates')}
              highlight={Boolean(updateStatus?.update_available)}
              pill={updateStatus && !updateCheckFailed(updateStatus) ? [
                !updateStatus.update_available, t('최신 버전', 'Up to date'),
                updateStatus.update_kind === 'release' && updateStatus.latest_version
                  ? t(`v${updateStatus.latest_version} 업데이트 가능`, `v${updateStatus.latest_version} available`)
                  : t('새 커밋 있음', 'Update available'),
              ] : undefined}
              description={updateStatus ? (
                <>
                  {build.mismatch && t('실행 중인 서버 ', 'Running server ')}
                  <span className="font-mono-num">v{updateStatus.current_version} ({updateStatus.current_commit})</span>
                  {' · '}<span>{INSTALL_MODE_LABELS[updateStatus.install_mode]}</span>
                  {' · '}<span>{t('마지막 확인: ', 'Last checked: ')}{formatCheckedAt(updateStatus.checked_at, ko)}</span>
                </>
              ) : t('버전 정보를 불러오는 중...', 'Loading version info...')}
            >
              {updateStatus?.update_available && updateStatus.release_notes && (
                <div className={`mt-3 max-h-44 overflow-y-auto rounded-lg px-3.5 py-2.5 ${SURFACE_CLS}`}>
                  <LazyMarkdownContent text={updateStatus.release_notes} compact />
                </div>
              )}
              {!privacy && updateStatus?.progress && <p className="mt-2.5 font-mono-num text-[11px] font-medium text-(--ok-ink)">{updateStatus.progress}</p>}
              {updateErr && <p className="mt-2 text-[11px] text-(--danger-ink)" title={privacy ? undefined : updateStatus?.last_error ?? undefined}>
                {updateErr.hint ? `${updateErr.title} — ${updateErr.hint}` : privacy ? t('업데이트 실패', 'Update failed') : updateErr.title}
              </p>}
              <div className="mt-3 flex flex-wrap items-center gap-2">
                {updateStatus?.update_available && updateStatus.can_self_update && (
                  <ActionBtn variant="primary" disabled={update.locked} onClick={handleApplyUpdate}>
                    <ArrowUpCircle className="h-3.5 w-3.5" />
                    {waitingForRestart ? t('nocap 재시작 중...', 'Restarting nocap...') : update.installing ? t('업데이트 설치 중...', 'Installing Update...') : t('지금 업데이트 & 재시작', 'Update & Restart')}
                  </ActionBtn>
                )}
                <ActionBtn variant="secondary" disabled={update.locked} onClick={() => handleCheckUpdate(false)}>
                  <RefreshCw className={`h-3.5 w-3.5 ${busy.checkUpdate ? 'animate-spin' : ''}`} />
                  {busy.checkUpdate ? t('확인 중...', 'Checking...') : t('지금 업데이트 확인', 'Check for Updates')}
                </ActionBtn>
                <ActionBtn href={updateStatus?.release_url || RELEASES_URL} variant="subtle" compact>
                  <ExternalLink className="h-3 w-3" />GitHub Releases
                </ActionBtn>
              </div>
              {updateStatus && (
                <div className="mt-3.5 space-y-2.5 border-t border-(--border) pt-3">
                  {UPDATE_PREFS.map(([key, kT, eT, kD, eD]) => {
                    const blocked = key === 'auto_install_releases' && update.autoInstallBlocked;
                    const description = blocked === 'repo' ? t('로컬 Git 저장소를 사용하는 경우 직접 업데이트해야 합니다.', 'Updates are manual when using a local Git repository.')
                      : blocked === 'checks' ? t('자동 설치를 사용하려면 백그라운드 자동 확인을 켜세요.', 'Turn on background checks to use automatic installation.') : t(kD, eD);
                    return <ToggleRow key={key} title={t(kT, eT)} description={description} checked={updateStatus.prefs[key]} disabled={update.locked || (!!blocked && !updateStatus.prefs[key])} onChange={() => handleToggleUpdatePref(key)} />;
                  })}
                </div>
              )}
            </SectionCard>

            <div className={`space-y-3 ${CARD_CLS}`}>
              {status?.is_macos && (
                <div className="flex items-center justify-between gap-3">
                  <div className="flex items-center gap-3">
                    <IconBox icon={Power} />
                    <div>
                      <div className="text-xs font-bold">{t('macOS 로그인 시 자동 실행', 'Launch at Login')}</div>
                      <p className="mt-0.5 text-[11px] text-(--ink-secondary)">{t('Mac 재부팅 후에도 nocap이 메뉴바에서 자동으로 시작됩니다.', 'Starts nocap automatically in your macOS menu bar on login.')}</p>
                    </div>
                  </div>
                  <ToggleSwitch checked={Boolean(status.launch_at_login)} disabled={busy.autostart} onChange={handleToggleAutostart} ariaLabel={t('macOS 로그인 시 자동 실행', 'Launch at Login')} />
                </div>
              )}
              {status?.is_macos !== false && (
                <div className={`flex flex-wrap items-center justify-between gap-2 ${status?.is_macos ? 'border-t border-(--border) pt-3' : ''}`}>
                  <div>
                    <div className="text-xs font-medium">{t('메뉴바 표시 형식', 'Menu Bar Display')}</div>
                    <p className="mt-0.5 text-[11px] text-(--ink-secondary)">{t(menuBarEntry[3], menuBarEntry[4])}</p>
                  </div>
                  <OptionGroup value={menuBarMode} wrap disabled={busy.menuBar} options={MENU_BAR_MODES.map(([id, k, e]) => ({ id, label: t(k, e) }))} onChange={(mode) => withBusy('menuBar', () => onChangeMenuBarMode(mode))} />
                </div>
              )}
              <div className={`flex flex-wrap items-center justify-between gap-2 ${status?.is_macos !== false ? 'border-t border-(--border) pt-3' : ''}`}>
                <div className="min-w-0">
                  <div className="text-xs font-semibold">{t('자동 동기화 주기', 'Background Sync Interval')}</div>
                  <div className="text-[11px] text-(--ink-muted)">{t('API 부하를 줄이면서 전 기기 쿼터·ROI 델타를 자동 동기화 (기본 10분 · 수동 새로고침은 언제든 즉시)', 'Balances API rate-limit safety and cross-device quota/ROI sync (default 10m; manual Refresh is always instant)')}</div>
                </div>
                <OptionGroup value={syncIntervalMins} mono disabled={busy.interval} options={SYNC_INTERVALS.map((m) => ({ id: m, label: ko ? `${m}분` : `${m}m` }))} onChange={(mins) => withBusy('interval', () => onChangeSyncInterval(mins))} />
              </div>
            </div>

            <section ref={switchCard} tabIndex={-1} aria-label={switchTitle}
              onFocusCapture={() => { hadSwitchFocus.current = switching; }}
              onBlurCapture={e => { if (e.relatedTarget) hadSwitchFocus.current = false; }}
              className="account-switching scroll-mt-3 rounded-[9px] focus:outline-2 focus:outline-offset-2 focus:outline-(--signal)">
              <SectionCard icon={Zap} title={switchTitle} highlight={switching} alignCenter
                headerControl={
                  <OptionGroup ariaLabel={switchTitle} wrap disabled={!autoFailover} busy={busy.failover}
                    value={mode}
                    options={[{ id: 'manual', label: t('수동 (기본값)', 'Manual (default)') }, { id: 'automatic', label: t('자동', 'Automatic') }]}
                    onChange={next => next !== mode && saveFailover(switchMode(failoverState, next === 'automatic', counts))} />
                }
              >
                <div className="mt-3 space-y-2 text-[11px] leading-relaxed text-(--ink-secondary)">
                  <div role="status" className={autoFailover ? 'sr-only' : 'text-(--warn-ink)'}>{switchFeedback}</div>
                  {!autoFailover ? null : switching ? (
                    <>
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div>
                          <div className="text-xs font-semibold text-(--ink)">{thresholdLabel}</div>
                          {t('남은 사용량 기준 · 5시간과 주간 한도 중 먼저 닿는 쪽', 'Usage left · whichever of the 5-hour and weekly limits gets there first')}
                        </div>
                        <OptionGroup ariaLabel={thresholdLabel} mono wrap value={failoverState.threshold_percent}
                          disabled={autoFailover.threshold_percent == null} busy={busy.failover}
                          options={SWITCH_THRESHOLDS.map(id => ({ id, label: `${id}%` }))}
                          onChange={threshold_percent => threshold_percent !== failoverState.threshold_percent && saveFailover({ threshold_percent })} />
                      </div>
                      <p>{autoFailover.threshold_percent == null
                        ? t('이 버전은 1%에서 전환합니다. 비율을 바꾸려면 nocap을 업데이트하세요.', 'This server switches at 1%. Update nocap to choose another percentage.')
                        : failoverState.threshold_percent === 0
                          ? t('남은 사용량이 0%이거나 CLI가 한도에 도달했다고 알리면 전환을 시도합니다. 마지막 요청은 실패할 수 있습니다.', 'nocap tries to switch at 0%, or when the CLI says a limit is reached. The last request may fail.')
                          : t(`${failoverState.threshold_percent}% 이하에서 여유가 있는 계정으로 미리 전환을 시도합니다.`,
                            `At ${failoverState.threshold_percent}% or less, nocap tries to switch if a spare has enough left.`)}</p>
                      <ProviderPills label={t('서비스 · 활성화한 계정', 'Services · enabled accounts')} busy={busy.failover}
                        items={FAILOVER_PROVIDERS.map(([key, k, e, dot]) => ({
                          key, dot, active: failoverState[key],
                          title: key === 'antigravity' ? t('Gemini와 Claude 중 한쪽이라도 남은 사용량이 전환 기준보다 많으면 계정을 유지합니다.', 'Keep this account while either Gemini or Claude is above the threshold.') : undefined,
                          label: t(k, e) + t(` (계정 ${counts[key]}개)`, ` (${counts[key]} ${counts[key] === 1 ? 'account' : 'accounts'})`),
                        }))}
                        onToggle={(key, next) => saveFailover(!next && picked.length === 1 ? { [key]: false, enabled: false } : { [key]: next })} />
                      {!hasSecondAccount && <p className="text-(--warn-ink)">{t('같은 서비스에 로그인한 계정이 2개 이상 활성화되어야 합니다.', 'Switching needs two enabled accounts signed in to the same service.')}</p>}
                      {!!disabledLogin.length && <p className="text-(--warn-ink)">{disabledLogin.map(([, k, e]) => t(k, e)).join(' · ')} · {t('현재 로그인한 계정을 활성화하세요.', 'Enable the current login to switch accounts.')}</p>}
                      {!!unmatched.length && <p className="text-(--warn-ink)">{unmatched.map(([, k, e]) => t(k, e)).join(' · ')} · {t('현재 로그인한 계정을 확인할 수 없습니다. 계정 목록을 새로고침하세요.', 'Could not match the current login. Refresh your accounts.')}</p>}
                      <p>{t('진행 중인 답변은 끝까지 마치고, 다음 메시지부터 새 계정을 씁니다. 열려 있는 터미널과 Codex·Antigravity 앱은 다시 시작하세요. nocap이 켜져 있어야 동작합니다.',
                        'The current reply finishes on the old account. Your next message uses the new one. Restart open terminals and the Codex or Antigravity app. Keep nocap running.')}</p>
                    </>
                  ) : (
                    <>
                      <p>{t('알림이 켜져 있고 여유가 있는 다른 계정이 있으면 한도가 거의 다 됐을 때 전환을 제안합니다.', 'With notifications on, nocap suggests a switch when quota is low and another account has enough left.')}</p>
                      <p>{t('계정 카드, 알림 또는 텔레그램 /switch로 언제든 직접 전환할 수 있습니다.', 'Switch anytime from an account card, a notification or Telegram /switch.')}</p>
                    </>
                  )}
                  {lastAutoSwitch && <SwitchResult event={lastAutoSwitch} ko={ko} privacy={privacy} />}
                </div>
              </SectionCard>
            </section>

            <SectionCard
              icon={Play} iconClassName="h-3.5 w-3.5 fill-current"
              title={t('5시간 세션 타이머 자동 시동', 'Auto-Start 5h Session Timer')}
              pill={automationPill(auto5hState, t('자동 켜짐', 'Auto ON'), ko)}
              description={t('맥이 켜져 있는 동안 5h 창이 100%로 멈춰 있으면 짧은 요청(세션 기록 미저장)을 자동으로 보내 리셋 시계를 바로 시작합니다. (주간 한도 0%일 때는 건너뜀 · 수동 ▶ 5h 시동 상시 가능)', 'Whenever your Mac is awake and a 5h rolling window sits idle at 100%, nocap sends a short request without saving session history to start the reset clock immediately (skips when weekly quota is 0%).')}
              subtext={t('5시간 세션 한도가 있는 계정에만 적용됩니다 (Claude Ultra $200 등 주간 전용 플랜은 자동 제외)', 'Applies only to accounts with a 5-hour limit (weekly-only plans like Claude Ultra $200 are excluded)')}
              toggle={{ checked: auto5hState.enabled, disabled: auto5hDisabled, onChange: () => saveAuto5h({ enabled: !auto5hState.enabled }) }}
            >
              {auto5hState.enabled && (
                <div className="mt-3.5 space-y-2.5 border-t border-(--border) pt-3">
                  <ProviderPills label={t('대상 서비스', 'Providers')} disabled={auto5hDisabled} items={AUTO5H_PROVIDERS.map(([key, k, e, dot]) => ({ key, label: t(k, e), dot, active: auto5hState[key] }))} onToggle={(key, next) => saveAuto5h({ [key]: next })} />
                </div>
              )}
            </SectionCard>

            <SectionCard
              icon={Ticket} iconClassName="h-3.5 w-3.5"
              title={t('만료 직전 리셋권 자동 사용', 'Auto-Redeem Expiring Banked Resets')}
              pill={automationPill(autoRedeemState, t(`${autoRedeemState.lead_minutes}분 전 자동`, `Auto -${autoRedeemState.lead_minutes}m`), ko)}
              description={t(
                `미사용 API 리셋권 만료 ${autoRedeemState.lead_minutes}분 전에 사용량을 다시 확인합니다. 대상 창 중 하나라도 1% 이상 사용했으면 자동으로 사용하고, 모두 0%면 건너뜁니다. 자동 사용 1시간·15분·5분·1분 전과 완료·건너뜀·실패 시 macOS, 모바일, 앱 내 배너, 텔레그램으로 알립니다.`,
                `We refresh usage ${autoRedeemState.lead_minutes}m before an unused Claude/Codex API banked reset expires. It redeems automatically if any covered window has ≥1% usage and skips if all are at 0%. Get alerts on macOS, mobile, in-app banners and Telegram 1 hour, 15 minutes, 5 minutes and 1 minute before auto-redeem, and when it succeeds, skips or fails.`,
              )}
              subtext={t('발동 60분 전부터 Mac 유휴 절전을 자동 방지합니다 (단, 노트북 덮개 닫힘·전원 종료 등 완전 잠자기 상태에서는 실행 불가)', 'Automatically prevents Mac idle sleep 60m before scheduled auto-redeem (cannot run on a closed-lid sleeping or powered-off Mac)')}
              toggle={{ checked: autoRedeemState.enabled, disabled: redeemDisabled, onChange: () => saveAutoRedeem({ enabled: !autoRedeemState.enabled }) }}
            >
              {autoRedeemState.enabled && (
                <div className="mt-3.5 space-y-2.5 border-t border-(--border) pt-3">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <span className="text-xs font-semibold">{t('자동 발동 시점', 'Trigger Before Expiry')}</span>
                    <OptionGroup value={autoRedeemState.lead_minutes} mono disabled={redeemDisabled} options={REDEEM_LEAD_MINS.map((m) => ({ id: m, label: ko ? `${m}분 전` : `-${m}m` }))} onChange={(m) => saveAutoRedeem({ lead_minutes: m })} />
                  </div>
                  <ProviderPills label={t('대상 서비스', 'Providers')} disabled={redeemDisabled} items={REDEEM_PROVIDERS.map(([key, k, e, dot]) => ({ key, label: t(k, e), dot, active: autoRedeemState[key] }))} onToggle={(key, next) => saveAutoRedeem({ [key]: next })} />
                  <AutoRedeemStatusPill status={autoRedeemStatus} lang={lang} privacy={privacy} />
                </div>
              )}
            </SectionCard>

            <div className="flex flex-wrap items-center justify-between gap-2 rounded-[9px] border border-(--border) bg-(--surface-subtle) px-4 py-3">
              <span className="text-xs font-bold">{t('AI 서비스 실시간 상태', 'Live AI Service Status')}</span>
              <div className="flex flex-wrap items-center gap-2">
                {liveServiceStatus.length === 0 ? (
                  busy.svc
                    ? <span className="text-[11px] text-(--ink-muted)">{t('상태 확인 중...', 'Checking status...')}</span>
                    : <button type="button" onClick={refreshServiceStatus} className="te-key rounded-[5px] px-2 py-0.5 text-[11px] font-medium cursor-pointer">{t('다시 확인', 'Retry')}</button>
                ) : (
                  <>
                    {liveServiceStatus.map((item) => (
                      <a key={item.name} href={item.url} target="_blank" rel="noreferrer" title={item.description} className={`inline-flex items-center gap-1.5 rounded-[5px] px-2 py-0.5 text-[11px] font-medium text-(--ink-secondary) transition-colors hover:border-(--border-strong) hover:text-(--ink) ${SURFACE_CLS}`}>
                        <span className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: indicatorDotColor(item.indicator) }} />
                        <span>{item.name}</span>
                      </a>
                    ))}
                    <button type="button" onClick={refreshServiceStatus} disabled={busy.svc} title={t('실시간 상태 새로고침', 'Refresh live status')} className="te-key inline-flex h-5 w-5 items-center justify-center rounded-[5px] cursor-pointer disabled:opacity-50">
                      <RefreshCw className={`h-2.5 w-2.5 ${busy.svc ? 'animate-spin' : ''}`} />
                    </button>
                  </>
                )}
              </div>
            </div>

            <div className={`space-y-3 ${CARD_CLS}`}>
              <div className="text-xs font-bold">{t('화면 · 언어 · 프라이버시', 'Appearance & Privacy')}</div>
              <div className="flex items-center justify-between gap-3">
                <div className="flex items-center gap-2 text-xs"><Globe className="h-3.5 w-3.5 text-(--ink-muted)" /><span>{t('표시 언어', 'Language')}</span></div>
                <OptionGroup value={lang} wide options={[{ id: 'ko' as const, label: '한국어' }, { id: 'en' as const, label: 'English' }]} onChange={onChangeLang} />
              </div>
              <div className="flex items-center justify-between gap-3">
                <div className="flex items-center gap-2 text-xs">
                  {dark ? <Moon className="h-3.5 w-3.5 text-(--ink-muted)" /> : <Sun className="h-3.5 w-3.5 text-(--ink-muted)" />}
                  <span>{t('테마', 'Theme')}</span>
                </div>
                <OptionGroup
                  value={dark ? 'dark' : 'light'} wide
                  options={[
                    { id: 'light' as const, label: <span className="inline-flex items-center gap-1"><Sun className="h-3 w-3" />{t('라이트', 'Light')}</span> },
                    { id: 'dark' as const, label: <span className="inline-flex items-center gap-1"><Moon className="h-3 w-3" />{t('다크', 'Dark')}</span> },
                  ]}
                  onChange={(v) => onToggleDark(v === 'dark')}
                />
              </div>
              <div className="border-t border-(--border) pt-3">
                <ToggleRow
                  icon={privacy ? EyeOff : Eye}
                  title={t('프라이버시 모드 (이메일·경로 숨김)', 'Privacy Mode (Mask emails & paths)')}
                  description={presenting ? t('프레젠테이션 모드에서는 프라이버시 모드가 항상 켜져 있습니다.', 'Privacy mode stays on during presentations.')
                    : t('화면 공유나 스크린샷 시 이메일, 계정명, 프로젝트 경로를 마스킹합니다.', 'Hides emails, account identifiers, and project paths for screen sharing.')}
                  checked={privacy} disabled={presenting} onChange={() => onTogglePrivacy(!privacy)}
                />
              </div>
              <div className="flex flex-wrap items-center justify-between gap-3 border-t border-(--border) pt-3">
                <div className="min-w-0 flex-1 basis-48">
                  <label htmlFor="settings-default-country" className="text-xs font-medium">{t('구독 혜택 기본 국가', 'Default Country / Region')}</label>
                  <p id="settings-default-country-hint" className="mt-0.5 text-[11px] leading-snug text-(--ink-secondary)">{t('계정별 국가는 계정 편집 또는 혜택에서 변경할 수 있습니다.', 'Override this for individual accounts in Edit Account or Perks.')}</p>
                </div>
                <select
                  id="settings-default-country" aria-describedby="settings-default-country-hint"
                  className="max-w-full rounded-lg border border-(--border) bg-(--surface) px-2 py-1 text-xs text-(--ink) disabled:opacity-50"
                  value={defaultCountry ?? ''} disabled={busy.region || !onChangeDefaultCountry}
                  onChange={(e) => onChangeDefaultCountry && withBusy('region', () => onChangeDefaultCountry(e.currentTarget.value || null), t('기본 국가를 저장하지 못했습니다.', 'Failed to save the default country.'))}
                >
                  <option value="">{TEXT[lang].regionAuto}{resolvedDefaultCountry && ` · ${countryLabel(resolvedDefaultCountry, lang)}`}</option>
                  {COUNTRY_OPTIONS.map(({ code }) => <option key={code} value={code}>{countryLabel(code, lang)}</option>)}
                </select>
              </div>
            </div>
          </>
        )}

        {activeTab === 'notifications' && (
          <>
            <SectionCard
              icon={Bell} alignCenter title={t('nocap 알림 사용', 'Enable nocap notifications')}
              pill={[notifState.enabled, t('켜짐', 'Enabled'), t('꺼짐', 'Muted')]}
              description={t('공식 글로벌 리셋 예고, 소진 1순위 변경, 서비스 장애, 리셋권 만료·지급을 즉시 알려드립니다. 끄면 휴대폰과 텔레그램의 쿼터·작업 완료 알림도 멈춥니다. 승인 요청과 봇 알림은 계속 옵니다.', 'Receive alerts for global resets, #1 priority changes, outages, and expiring resets. Off also stops quota and completion alerts on the phone and in Telegram. Approval requests and bot alerts keep coming.')}
              toggle={{ checked: notifState.enabled, disabled: notifDisabled, onChange: () => saveNotif({ enabled: !notifState.enabled }) }}
            />

            <div className={`space-y-3 ${CARD_CLS}`}>
              <div className="text-xs font-bold">{t('중요 변경 · 리셋 알림 항목', 'Important Changes & Alert Rules')}</div>
              {!notifState.enabled && <p className="text-[11px] text-(--ink-muted)">{t('알림을 다시 켜면 아래 규칙에 따라 Mac과 휴대폰, 텔레그램으로 다시 알림을 보냅니다.', 'Turn notifications back on to resume these alerts on your Mac, phone and Telegram.')}</p>}
              {NOTIF_RULES.map(([key, kT, eT, kD, eD, countdown], idx) => (
                <div key={key} className={idx > 0 ? 'border-t border-(--border) pt-3' : undefined}>
                  <ToggleRow title={t(kT, eT)} description={t(kD, eD)} checked={Boolean(notifState[key])} disabled={notifDisabled} onChange={() => saveNotif({ [key]: !notifState[key] })} />
                  {countdown && notifState.reset_countdown_enabled && (
                    <div className="mt-2.5 flex flex-wrap items-center gap-1.5">
                      {COUNTDOWN_STEPS.map(([min, kL, eL]) => {
                        const on = notifState.reset_countdown_minutes.includes(min), last = on && notifState.reset_countdown_minutes.length === 1;
                        return (
                        <button
                          key={min} type="button" disabled={notifDisabled || last} onClick={() => toggleCountdown(min)}
                          title={last ? t('최소 1개 시점은 유지해야 합니다', 'Keep at least one milestone') : undefined}
                          className={`rounded-md px-2 py-1 text-[11px] font-semibold transition cursor-pointer disabled:cursor-not-allowed ${notifDisabled ? 'disabled:opacity-50' : ''} ${on ? '' : `${SURFACE_CLS} text-(--ink-secondary)`}`}
                          style={on ? primaryStyle : undefined}
                        >
                          {t(kL, eL)}
                        </button>
                        );
                      })}
                    </div>
                  )}
                </div>
              ))}
            </div>

            <SectionCard
              icon={Send} iconClassName="h-3.5 w-3.5"
              title={t('텔레그램 모바일 알림 · 원격 제어', 'Telegram Mobile Alerts & Remote Bot')}
              pill={[Boolean(telegram?.connected), privacy ? t('연결됨', 'Connected') : telegram?.bot_username ? `@${telegram.bot_username}` : t('연결됨', 'Connected'), tgWarning?.pill ?? (telegram?.pairing ? t('Start 대기 중...', 'Waiting for Start...') : t('미연결', 'Not connected'))]}
              description={t('외출 중에도 아이폰으로 글로벌 리셋 예고·작업 완료 알림을 받고, 텔레그램에서 /cook · /start5h · /switch 로 원격 제어합니다. (100% 아웃바운드 폴링 · 포트 개방 불필요)', 'Receive push alerts on your phone and run /cook, /start5h, /switch, /sessions remotely via your own private Telegram bot (zero open ports).')}
              toggle={telegram?.connected ? { checked: telegram.enabled, disabled: busy.tg, onChange: () => patchTg({ enabled: !telegram.enabled }) } : undefined}
              toggleAriaLabel={t('텔레그램 사용', 'Enable Telegram')}
            >
              {telegram?.connected ? (
                <div className="mt-3.5 space-y-3 border-t border-(--border) pt-3">
                  <div className="flex flex-wrap items-center justify-between gap-2 text-[11px]">
                    <span className="text-(--ink-secondary)">
                      {t('연결된 채팅: ', 'Paired chat: ')}
                      <strong className="text-(--ink)">{privacy ? t('연결된 채팅', 'Paired Chat') : (telegram.chat_label ?? t('연결됨', 'Paired'))} ({telegram.chat_id_masked})</strong>
                    </span>
                    {telegram.deep_link && (
                      <a href={telegram.deep_link} target="_blank" rel="noreferrer" className="inline-flex items-center gap-1 font-semibold text-(--ink) hover:underline">
                        {t('텔레그램 봇 열기', 'Open Bot')}<ExternalLink className="h-3 w-3" />
                      </a>
                    )}
                  </div>
                  {TG_TOGGLES.map(([key, kT, eT, kD, eD]) => (
                    <ToggleRow key={key} title={t(kT, eT)} description={t(kD, eD)} checked={telegram[key]} disabled={busy.tg || !telegram.enabled} onChange={() => patchTg({ [key]: !telegram[key] })} />
                  ))}
                  {telegram.last_error && <p className="text-[11px] text-(--danger-ink)">{telegram.last_error}</p>}
                  <div className="flex flex-wrap items-center gap-2 pt-1">
                    <ActionBtn variant="secondary" disabled={busy.tg} onClick={() => withBusy('tg', async () => { await api.testTelegram(); onToast(t('텔레그램으로 테스트 메시지를 보냈습니다!', 'Sent test message to Telegram!')); }, (e) => onToast(errMsg(e, t('텔레그램 테스트 실패', 'Telegram test failed'))))}>
                      <Send className="h-3 w-3" />{t('테스트 메시지 보내기', 'Send Test Message')}
                    </ActionBtn>
                    <ActionBtn variant="danger" compact disabled={busy.tg} onClick={() => withBusy('tg', async () => { setTelegram(await api.disconnectTelegram()); onToast(t('텔레그램 연결을 해제했습니다.', 'Disconnected Telegram bot.')); }, (e) => onToast(errMsg(e, t('연결 해제 실패', 'Disconnect failed'))))}>
                      <Trash2 className="h-3 w-3" />{t('연결 해제', 'Disconnect')}
                    </ActionBtn>
                  </div>
                </div>
              ) : (
                <div className="mt-3.5 space-y-3 border-t border-(--border) pt-3">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="text-[11px] text-(--ink-secondary)">
                      <strong className="text-(--ink)">{t('1단계.', 'Step 1.')}</strong>{' '}
                      {t('@BotFather에서 /newbot → 이름 입력 → 토큰 복사', 'In @BotFather, send /newbot → pick a name → copy token')}
                    </div>
                    <ActionBtn href={BOTFATHER_URL} variant="secondary" className="px-2.5 py-1 text-[11px] font-semibold">
                      <ExternalLink className="h-3 w-3" />{t('@BotFather 열기 (1클릭)', 'Open @BotFather')}
                    </ActionBtn>
                  </div>
                  <div className="space-y-1.5">
                    <div className="text-[11px] text-(--ink-secondary)">
                      <strong className="text-(--ink)">{t('2단계.', 'Step 2.')}</strong>{' '}
                      {t('토큰만 붙여넣고 버튼 클릭 (chat_id는 Start 누르면 자동 감지!)', 'Paste your bot token below — chat_id is auto-detected when you tap Start!')}
                    </div>
                    <div className="flex flex-wrap items-center gap-2">
                      <input
                        type="password" value={tgTokenInput} readOnly={busy.tg}
                        onChange={(e) => { setTgTokenInput(e.target.value); if (tgError) setTgError(null); }}
                        onKeyDown={(e) => { if (isSubmitEnter(e) && !busy.tg) handlePairTelegram(); }}
                        placeholder="123456789:ABCdefGHIjklMNOpqr..."
                        className="min-w-0 flex-1 rounded-lg border px-2.5 py-1.5 font-mono-num text-xs" style={inputStyle}
                      />
                      <ActionBtn variant="primary" disabled={busy.tg || !tgTokenInput.trim()} onClick={() => handlePairTelegram()} className="shrink-0">
                        <Send className="h-3 w-3" />{busy.tg ? t('확인 중...', 'Verifying...') : t('연결 & 자동 페어링', 'Connect & Pair')}
                      </ActionBtn>
                    </div>
                  </div>
                  {tgWarning ? (
                    <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-(--warn-border) bg-(--warn-bg) px-3 py-2.5">
                      <span className="text-[11px] text-(--warn-ink)">{tgWarning.message}</span>
                      <ActionBtn variant="secondary" compact disabled={busy.tg} onClick={() => handlePairTelegram(true)}>
                        <RefreshCw className="h-3 w-3" />{tgWarning.action}
                      </ActionBtn>
                    </div>
                  ) : telegram?.pairing && telegram.deep_link && (
                    <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-(--border-strong) bg-(--ok-bg) px-3 py-2.5">
                      <div className="text-[11px] text-(--ok-ink)">
                        <strong>@{privacy ? '••••••' : telegram.bot_username}</strong>{' '}
                        {t('확인 완료! 아래 버튼을 눌러 텔레그램에서 [Start]만 탭하면 자동 완료됩니다.', 'verified! Tap [Start] in Telegram to finish automatically.')}
                      </div>
                      <ActionBtn href={telegram.deep_link} variant="primary" className="shrink-0 px-2.5 py-1 text-[11px] font-bold">
                        <ExternalLink className="h-3 w-3" />{t('텔레그램에서 [Start] 누르기', 'Tap [Start] in Telegram')}
                      </ActionBtn>
                    </div>
                  )}
                  {(tgError || telegram?.last_error) && <p className="text-[11px] text-(--danger-ink)">{tgError || telegram?.last_error}</p>}
                  <div className="flex items-center justify-between gap-2 pt-0.5">
                    <span className="text-[10.5px] text-(--ink-muted)">{t('직접 하기 귀찮다면 AI(Claude·Codex·Antigravity)에게 연결을 맡길 수도 있습니다.', 'Or let any AI agent configure it via /api/telegram/pair.')}</span>
                    <button type="button" onClick={copyAiTelegramPrompt} className={`inline-flex shrink-0 items-center gap-1 rounded-md px-2 py-1 text-[10.5px] font-medium text-(--ink-secondary) transition hover:opacity-80 cursor-pointer ${SURFACE_CLS}`}>
                      <Copy className="h-2.5 w-2.5" />{t('AI 연결 프롬프트 복사', 'Copy AI Setup Prompt')}
                    </button>
                  </div>
                </div>
              )}
            </SectionCard>

            <div className="flex flex-wrap items-center gap-2">
              {onOpenNotificationHistory && (
                <ActionBtn
                  variant="secondary"
                  onClick={() => {
                    onClose();
                    onOpenNotificationHistory();
                  }}
                >
                  <Bell className="h-3.5 w-3.5" />{t('알림 기록 보기', 'View Notification History')}
                </ActionBtn>
              )}
              <ActionBtn variant="secondary" onClick={() => handleSettingsTestAlert({ lang, onDemoBlocked, onToast })}>
                <Bell className="h-3.5 w-3.5" />{t('테스트 알림 보내기', 'Send Test Alert')}
              </ActionBtn>
              {status?.is_macos && (
                <ActionBtn variant="subtle" onClick={() => openMacPane('notifications')}>
                  <ExternalLink className="h-3 w-3" />{t('macOS 알림 설정 열기', 'Open macOS Notification Settings')}
                </ActionBtn>
              )}
            </div>
          </>
        )}

        {activeTab === 'setup' && (
          <>
            <SectionCard
              icon={UserPlus} indentBody title={t('AI 계정 연결 & 키체인 허용', 'AI Accounts & Keychain')}
              pill={[(status?.accounts_count ?? 0) > 0, t(`${status?.accounts_count ?? 0}개 연결됨`, `${status?.accounts_count ?? 0} connected`), t('계정 없음', 'Not connected')]}
              description={t('로컬 감지 시 macOS 키체인 팝업이 뜨면 "항상 허용"을 한 번만 눌러주세요. 추가 멀티 계정은 Firefox/Chrome OAuth로 연결합니다.', 'Click "Always Allow" once if macOS asks for Keychain access during local scan. Add extra accounts via isolated browser OAuth.')}
            >
              <div className="mt-3 flex flex-wrap items-center gap-2">
                <ActionBtn variant="secondary" disabled={busy.discover} onClick={() => withBusy('discover', async () => { await onDiscover(); await checkStatus(); })}>
                  {busy.discover ? t('감지 중...', 'Scanning...') : t('로컬 계정 자동 감지', 'Discover Local Logins')}
                </ActionBtn>
                <ActionBtn variant="subtle" compact onClick={() => { onClose(); onOpenAddAccount(); }}>{t('OAuth 멀티계정 추가', 'Add OAuth Account')}</ActionBtn>
              </div>
            </SectionCard>

            <SectionCard
              icon={Terminal} indentBody title={t('채팅 안 바로 실행 (nocap CLI + Skill)', 'In-Chat CLI & Agent Skill')}
              pill={[Boolean(status?.cli_installed && (status?.skills_installed.length ?? 0) > 0), !privacy && status?.skills_installed.length ? status.skills_installed.join(' · ') : t('설치됨', 'Installed'), t('미설치', 'Not installed')]}
              description={t('Claude Code · Codex · Antigravity 채팅창에서 "뭐부터 쓸까?"만 쳐도 즉시 잔여량과 만료 임박 리셋권을 알려줍니다.', 'Ask "what should I cook?" inside Claude Code, Codex, or Antigravity chat with zero MCP token overhead.')}
            >
              <div className="mt-3 flex flex-wrap items-center gap-2">
                <ActionBtn variant="secondary" disabled={busy.cli} onClick={handleInstallCli}>
                  {busy.cli ? t('설치 중...', 'Installing...') : status?.cli_installed ? t('CLI + Skill 다시 동기화', 'Re-sync CLI & Skills') : t('원클릭 CLI + Skill 설치', '1-Click Install CLI & Skills')}
                </ActionBtn>
                {!privacy && status?.cli_path && <span className="font-mono-num text-[10px] text-(--ink-muted)">{status.cli_path}</span>}
              </div>
            </SectionCard>

            <SectionCard
              icon={Keyboard} indentBody title={t('세션 전송 방식 & 손쉬운 사용 권한 (선택)', 'Thread Handoff & Accessibility (Optional)')}
              pill={[Boolean(status?.accessibility_granted), t('허용됨', 'Granted'), t('선택 사항', 'Optional')]}
              description={t('Codex·Claude는 네이티브 CLI와 공식 딥링크로 권한 없이도 정확한 스레드에 바로 이동·전송됩니다. Antigravity는 외부 대화 딥링크 미지원으로 다른 대화 오염을 막기 위해 안전 복사(클립보드 복사 후 직접 ⌘V)로 동작합니다.', 'Codex & Claude resume and jump to exact threads directly via native CLI & official deep links (no Accessibility needed). Antigravity uses Safe Copy mode (clipboard + app focus) so it never pastes into the wrong chat.')}
            >
              <div className="mt-3 flex flex-wrap items-center gap-2">
                {status?.is_macos && (
                  <ActionBtn variant="secondary" onClick={() => openMacPane('accessibility')} className="font-medium">
                    <ExternalLink className="h-3 w-3" />{t('손쉬운 사용 열기', 'Open Accessibility')}
                  </ActionBtn>
                )}
                <ActionBtn variant="subtle" compact onClick={checkStatus}>
                  <RefreshCw className={`h-3 w-3 ${busy.check ? 'animate-spin' : ''}`} />{t('다시 확인', 'Re-check')}
                </ActionBtn>
              </div>
            </SectionCard>

            <div className="flex items-center gap-2 rounded-[7px] bg-(--surface-subtle) px-3.5 py-2.5 text-[11px] text-(--ink-muted)">
              <ShieldCheck className="h-4 w-4 shrink-0" />
              <span>{t('100% 로컬 전용 — 자격 증명과 대화 기록은 외부 서버로 전송되지 않습니다.', '100% local-first — credentials and session logs never leave your Mac.')}</span>
            </div>
          </>
        )}
      </div>

      <div className="flex items-center justify-between border-t border-dashed border-(--border) px-6 py-3.5">
        <div className="flex items-center gap-3">
          <button type="button" onClick={checkStatus} className="inline-flex items-center gap-1.5 text-xs font-medium text-(--ink-secondary) transition-colors hover:text-(--ink) cursor-pointer">
            <RefreshCw className={`h-3.5 w-3.5 ${busy.check ? 'animate-spin' : ''}`} />{t('상태 새로고침', 'Refresh Status')}
          </button>
          <span className="hidden rounded-[4px] border border-(--border) px-1.5 py-0.5 font-mono-num text-[10px] text-(--ink-muted) sm:inline">⌘,</span>
        </div>
        <ActionBtn variant="primary" onClick={onClose} className="px-4">{t('완료', 'Done')}</ActionBtn>
      </div>
    </ModalShell>
  );
}

function SwitchResult({ event, ko, privacy }: { event: AccountSwitchAuditRecord; ko: boolean; privacy: boolean }) {
  const t = tr(ko);
  const result = event.outcome === 'skipped' && event.reason !== 'auto_failover: no_backup' ? t('전환을 건너뛰었습니다.', 'Switch skipped.')
    : event.outcome === 'skipped' ? t('사용량이 충분히 남은 다른 계정이 없습니다.', 'No spare account with enough quota left.')
    : event.outcome === 'failed' ? t('계정 전환 실패', 'Switch failed')
    : !privacy && event.from_label && event.to_label ? `${event.from_label} → ${event.to_label}` : t('계정 전환 완료', 'Switched accounts');
  return (
    <p role="status" className="border-t border-(--border) pt-2 [overflow-wrap:anywhere]">
      {t('최근 자동 전환', 'Last automatic switch')} · <time dateTime={event.timestamp}>{formatCheckedAt(event.timestamp, ko)}</time>
      {' · '}{providerMeta(event.provider).name}{' · '}<strong className={event.outcome === 'failed' ? 'text-(--danger-ink)' : 'text-(--ink)'}>{result}</strong>
    </p>
  );
}

function IconBox({ icon: Icon, className = 'h-4 w-4', offset }: { icon: IconCmp; className?: string; offset?: boolean }) {
  return <div className={`${offset ? 'mt-0.5 ' : ''}flex h-8 w-8 shrink-0 items-center justify-center rounded-[6px] ${SURFACE_CLS}`}><Icon className={className} /></div>;
}

function SectionCard({
  icon, iconClassName, title, pill, description, subtext, toggle, toggleAriaLabel, headerControl, highlight, alignCenter, indentBody, children,
}: {
  icon: IconCmp; iconClassName?: string; title: string; pill?: PillSpec; description?: ReactNode;
  subtext?: string; toggle?: ToggleSpec; toggleAriaLabel?: string; headerControl?: ReactNode; highlight?: boolean;
  alignCenter?: boolean; indentBody?: boolean; children?: ReactNode;
}) {
  const isActive = Boolean(highlight || toggle?.checked);
  return (
    <div
      data-active={isActive ? 'true' : undefined}
      className="rounded-[9px] border p-4 transition-colors"
      style={isActive
        ? { borderColor: 'color-mix(in srgb, var(--ok-ink) 55%, var(--border))', backgroundColor: 'color-mix(in srgb, var(--ok-ink) 5.5%, var(--surface-subtle))' }
        : { borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
    >
      <div className={`flex ${headerControl ? 'flex-wrap' : ''} ${alignCenter ? 'items-center' : 'items-start'} justify-between gap-3`}>
        <div className={`flex ${alignCenter ? 'items-center' : 'items-start'} gap-3 ${indentBody ? 'flex-1' : ''}`}>
          <IconBox icon={icon} className={iconClassName} offset={!alignCenter} />
          <div className={indentBody ? 'flex-1' : undefined}>
            <div className="flex flex-wrap items-center gap-2">
              <span className="text-xs font-bold">{title}</span>
              {pill && <StatusPill ok={pill[0]} okLabel={pill[1]} todoLabel={pill[2]} />}
            </div>
            {description && <p className="mt-1 text-[11px] leading-relaxed text-(--ink-secondary)">{description}</p>}
            {subtext && <p className="mt-1 text-[11px] leading-relaxed text-(--ink-muted)">{subtext}</p>}
            {indentBody && children}
          </div>
        </div>
        {headerControl}
        {toggle && <ToggleSwitch {...toggle} ariaLabel={toggleAriaLabel ?? title} />}
      </div>
      {!indentBody && children}
    </div>
  );
}

function ActionBtn({ variant, compact, disabled, onClick, href, className = '', children }: {
  variant: BtnVariant; compact?: boolean; disabled?: boolean; onClick?: () => void; href?: string; className?: string; children: ReactNode;
}) {
  const pad = compact ? 'px-2.5 py-1.5 gap-1 font-medium' : variant === 'primary' || variant === 'secondary' ? 'px-3 py-1.5 gap-1.5 font-semibold' : 'px-3 py-1.5 gap-1 font-medium';
  const keyCls = variant === 'primary' ? 'te-key-primary' : 'te-key';
  const cls = `${keyCls} inline-flex items-center rounded-[6px] text-xs ${pad} ${className}`;
  if (href) return <a href={href} target="_blank" rel="noreferrer" className={cls} style={BTN_VARS[variant]}>{children}</a>;
  return <button type="button" disabled={disabled} onClick={onClick} className={`${cls} cursor-pointer disabled:opacity-50`} style={BTN_VARS[variant]}>{children}</button>;
}

function OptionGroup<T extends string | number>({ value, options, onChange, disabled, busy, mono, wrap, wide, ariaLabel }: {
  value: T; options: readonly { id: T; label: ReactNode }[]; onChange: (v: T) => void;
  disabled?: boolean; busy?: boolean; mono?: boolean; wrap?: boolean; wide?: boolean; ariaLabel?: string;
}) {
  return (
    <div role={ariaLabel ? 'group' : undefined} aria-label={ariaLabel} className={`te-well ${wrap ? 'flex flex-wrap' : 'inline-flex shrink-0'} items-center gap-0.5 rounded-[7px] p-0.5 text-[11px]`}>
      {options.map((opt) => (
        <button
          key={String(opt.id)} type="button" aria-pressed={value === opt.id} disabled={disabled} aria-disabled={busy || undefined} onClick={() => !busy && onChange(opt.id)}
          className={value === opt.id
            ? `te-key-primary rounded-[5px] ${wide ? 'px-2.5' : 'px-2'} py-1 ${mono ? 'font-mono-num ' : ''}font-semibold cursor-pointer disabled:opacity-50`
            : `rounded-[5px] ${wide ? 'px-2.5' : 'px-2'} py-1 ${mono ? 'font-mono-num ' : ''}font-medium text-(--ink-secondary) transition-colors hover:text-(--ink) cursor-pointer disabled:opacity-50`}
        >
          {opt.label}
        </button>
      ))}
    </div>
  );
}

function ProviderPills<K extends string>({ label, items, disabled, busy, onToggle }: {
  label: string; items: readonly { key: K; label: string; dot: string; active: boolean; title?: string }[];
  disabled?: boolean; busy?: boolean; onToggle: (key: K, next: boolean) => void;
}) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-2">
      <span className="text-xs font-semibold">{label}</span>
      <div role="group" aria-label={label} className="flex flex-wrap items-center gap-1.5">
        {items.map((p) => (
          <button
            key={p.key} type="button" title={p.title} aria-pressed={p.active} disabled={disabled} aria-disabled={busy || undefined} onClick={() => !busy && onToggle(p.key, !p.active)}
            className={p.active
              ? 'te-key-primary inline-flex items-center gap-1.5 rounded-[5px] px-2.5 py-1 text-[11px] font-semibold cursor-pointer disabled:opacity-50'
              : 'te-key inline-flex items-center gap-1.5 rounded-[5px] px-2.5 py-1 text-[11px] font-medium cursor-pointer disabled:opacity-50'}
            style={p.active ? undefined : ({ '--te-key-ink': 'var(--ink-muted)' } as CSSProperties)}
          >
            <span className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: p.active && p.key === 'codex' ? 'currentColor' : p.dot }} />
            {p.label}
          </button>
        ))}
      </div>
    </div>
  );
}

function ToggleSwitch({ checked, disabled, onChange, ariaLabel }: ToggleSpec & { ariaLabel: string }) {
  return (
    <button
      type="button" role="switch" aria-checked={checked} aria-label={ariaLabel} disabled={disabled} onClick={onChange}
      className="relative inline-flex h-5 w-9 shrink-0 items-center rounded-full transition-colors cursor-pointer disabled:opacity-45"
      style={{ backgroundColor: checked ? 'var(--ok-ink)' : 'var(--border-strong)' }}
    >
      <span className={`inline-block h-3.5 w-3.5 transform rounded-full bg-white shadow-xs transition-transform ${checked ? 'translate-x-4.5' : 'translate-x-1'}`} />
    </button>
  );
}

function ToggleRow({ icon: Icon, title, description, checked, disabled, onChange }: ToggleSpec & { icon?: IconCmp; title: string; description: string }) {
  return (
    <div className="flex items-center justify-between gap-4">
      <div className="min-w-0">
        <div className="flex items-center gap-1.5 text-xs font-medium">
          {Icon && <Icon className="h-3.5 w-3.5 shrink-0 text-(--ink-muted)" />}
          <span>{title}</span>
        </div>
        <p className="mt-0.5 text-[11px] leading-snug text-(--ink-secondary)">{description}</p>
      </div>
      <ToggleSwitch checked={checked} disabled={disabled} onChange={onChange} ariaLabel={title} />
    </div>
  );
}

function StatusPill({ ok, okLabel, todoLabel }: { ok: boolean; okLabel: string; todoLabel: string }) {
  return (
    <span className={`inline-flex items-center gap-1 rounded-[4px] border px-1.5 py-0.5 font-mono text-[10px] font-semibold ${ok ? 'border-(--ok-border) bg-(--ok-bg) text-(--ok-ink)' : 'border-(--warn-border) bg-(--warn-bg) text-(--warn-ink)'}`}>
      {ok && <CheckCircle2 className="h-2.5 w-2.5" />}
      {ok ? okLabel : todoLabel}
    </span>
  );
}
