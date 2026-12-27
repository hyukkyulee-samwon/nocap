import { memo, useCallback, useEffect, useMemo, useRef, useState, type CSSProperties, type Dispatch, type ReactNode, type SetStateAction } from 'react';
import {
  Check, Columns2, Copy, Download, ExternalLink, Globe, Image as ImageIcon, KeyRound,
  Loader2, MessageSquare, Radar, RefreshCw, RotateCcw, Send, ShieldCheck, Sparkles,
  Square, Terminal, Trash2, TriangleAlert, Zap,
} from 'lucide-react';
import { api } from '../api';
import type { Lang } from '../i18n';
import type {
  ApiCreditBalanceSyncPayload, ApiCreditPoolAccount, ApiCreditsStatusResponse, DashboardResponse,
  InstalledBrowser, ProviderKind, RecentApiCall, StudioMessage, StudioResultItem, StudioRunRequest,
} from '../types';
import { formatRelativeTime, maskIdentity, providerMeta } from '../utils';
import { LazyMarkdownContent } from './LazyMarkdownContent';
import { isModalOpen, preventRepeatedEnter, primaryStyle, isSubmitEnter, tr, useLatest } from './modalShared';
import { HardwareLed, HorizontalVuBar, SegmentedControl, ToneChip } from './InstrumentPrimitives';
import { isComposerSendKey, SendKeyToggle, sendKeyLabel, useComposerGuard, useComposerSendKey } from './studio/composerInput';

type StudioMode = 'chat' | 'compare' | 'image';
type ProxySnippetTab = 'apps' | 'cli' | 'sdk' | 'curl' | 'gemini';
type ImageSize = '1024x1024' | '1536x1024' | '1024x1536';
type ImageQuality = 'low' | 'medium' | 'high';
type CardBusy = 'save' | 'test' | 'delete' | 'reset' | 'open' | 'adminSave' | 'adminDel';

interface ChatTurn { id: string; userPrompt: string; mode: StudioMode; results: StudioResultItem[] }
interface ActiveRunState { prompt: string; mode: StudioMode; cols: number }
interface CardActions {
  blockDemo: () => boolean;
  applyResult: (status: ApiCreditsStatusResponse, dashboard: DashboardResponse) => void;
  refreshQuiet: () => void;
  onPinChange: (accountId: string, pinned: boolean) => Promise<void>;
  onSyncWebBalance: (acc: ApiCreditPoolAccount) => void;
  onSyncAdminCosts: (acc: ApiCreditPoolAccount) => Promise<void>;
  onToast: (msg: string) => void;
  onCopyError: () => void;
  safeErr: (e: unknown, fallbackKo: string, fallbackEn: string) => string;
  registerCardRef: (accountId: string, node: HTMLDivElement | null) => void;
  registerKeyInputRef: (accountId: string, node: HTMLInputElement | null) => void;
}

const PROVIDERS: readonly ProviderKind[] = ['codex', 'claude', 'antigravity'];
const DEFAULT_MODELS: Record<ProviderKind, readonly string[]> = {
  codex: ['gpt-5.4', 'gpt-5.2', 'gpt-5', 'gpt-4.1', 'o4-mini'],
  claude: ['claude-sonnet-4-6', 'claude-opus-4-6', 'claude-sonnet-4-5', 'claude-haiku-4-5'],
  antigravity: ['gemini-2.5-pro', 'gemini-2.5-flash', 'gemini-3-pro-preview'],
};
const KEY_PREFIX: Record<ProviderKind, string> = { codex: 'sk-proj-...', claude: 'sk-ant-...', antigravity: 'AIza...' };
const IMAGE_SIZES: readonly [ImageSize, string][] = [['1024x1024', '1024×1024'], ['1536x1024', '1536×1024 (3:2)'], ['1024x1536', '1024×1536 (2:3)']];
const IMAGE_QUALITIES: readonly [ImageQuality, string, string][] = [
  ['low', '저비용', 'Low'], ['medium', '표준', 'Medium'], ['high', '고화질', 'High'],
];
export function imagePrice(quality: ImageQuality, size: ImageSize) {
  const unit = { low: 0.011, medium: 0.042, high: 0.167 }[quality];
  return (unit * (size === '1024x1024' ? 1 : 1.5)).toFixed(2);
}
export function claudeOnlyChat(route: string, model: string, provider: ProviderKind | null, ready: Record<ProviderKind, number>) {
  if (route !== 'auto') return provider === 'claude';
  return /^claude/i.test(model.trim()) || (ready.claude > 0 && !ready.codex && !ready.antigravity);
}
const EMPTY_ACCOUNTS: ApiCreditPoolAccount[] = [];
const EMPTY_CALLS: RecentApiCall[] = [];

const OK_KEY = { '--te-key-bg': 'var(--ok-bg)', '--te-key-border': 'var(--ok-border)', '--te-key-ink': 'var(--ok-ink)' } as CSSProperties;
const WARN_KEY = { '--te-key-bg': 'var(--warn-bg)', '--te-key-border': 'var(--warn-border)', '--te-key-ink': 'var(--warn-ink)' } as CSSProperties;
const MUTED_KEY = { '--te-key-ink': 'var(--ink-muted)' } as CSSProperties;
const SIGNAL_BADGE: CSSProperties = { backgroundColor: 'var(--signal)', color: 'var(--signal-ink)' };
const SUBTLE_BOX: CSSProperties = { backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' };
const SUBTLE_CTRL: CSSProperties = { backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border-strong)', color: 'var(--ink)' };
const BORDER_SEC: CSSProperties = { borderColor: 'var(--border-strong)', color: 'var(--ink-secondary)' };
const MUTED: CSSProperties = { color: 'var(--ink-muted)' };
const SECONDARY: CSSProperties = { color: 'var(--ink-secondary)' };
const INK: CSSProperties = { color: 'var(--ink)' };
const B_COLOR: CSSProperties = { borderColor: 'var(--border)' };

const C_XS_BTN = 'te-key inline-flex cursor-pointer items-center gap-1 rounded-[5px] px-1.5 py-0.5 text-[11px] font-medium disabled:opacity-50';
const C_HDR_BTN = 'te-key inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 py-1.5 text-xs font-medium disabled:opacity-50';
const C_SEL = 'min-w-0 max-w-full rounded-[6px] border px-2.5 py-1.5 text-xs outline-none focus-visible:border-[var(--ink-muted)]';

const STATUS_STALE_MS = 15_000;
let cachedStatus: ApiCreditsStatusResponse | null = null;
let cachedStatusAt = 0;
let cachedBrowsers: InstalledBrowser[] | null = null;

const fmtUsd = (v: number, precise = false): string => {
  const n = Object.is(v, -0) || Math.abs(v) < 1e-9 ? 0 : v;
  if (precise) return n > 0 && n < 0.001 ? `$${n.toFixed(5)}` : n > 0 && n < 1 ? `$${n.toFixed(4)}` : `$${n.toFixed(2)}`;
  return `$${n.toLocaleString('en-US', { maximumFractionDigits: n < 10 ? 2 : 0 })}`;
};
const fmtTokens = (n: number): string => (n >= 1_000_000 ? `${(n / 1_000_000).toFixed(1)}M` : n >= 1_000 ? `${(n / 1_000).toFixed(1)}K` : String(n));
const isLiveBalance = (src?: string) => src === 'web_console' || src === 'admin_api';
const gridColsFor = (n: number) => (n > 1 ? (n === 2 ? 'grid-cols-1 md:grid-cols-2' : 'grid-cols-1 lg:grid-cols-3') : 'grid-cols-1');
const toggleSet = <T,>(setter: Dispatch<SetStateAction<Set<T>>>, id: NoInfer<T>, on: boolean) =>
  setter((prev) => { if (prev.has(id) === on) return prev; const n = new Set(prev); if (on) n.add(id); else n.delete(id); return n; });

export function studioNotice(notice: StudioResultItem['notice'], text: string, ko: boolean): string {
  const t = tr(ko);
  switch (notice) {
    case 'max_tokens': return text.trim() ? t('길이 제한에 걸려 답변이 중간에 끊겼습니다.', 'The answer was cut off at the length limit.')
      : t('길이 제한을 생각하는 데 모두 써서 답변이 없습니다.', 'Thinking used up the length limit, so there is no answer.');
    case 'refusal': return t('모델이 답변을 거절했습니다.', 'The model declined to answer.');
    case 'blocked': return t('서비스의 안전 필터가 답변을 막았습니다.', "The provider's safety filter blocked the answer.");
    case 'incomplete': return t('답변이 끝까지 오지 않았습니다.', 'The answer ended early.');
    default: return '';
  }
}

export function buildRunRequest(
  cfg: {
    mode: StudioMode; selectedRoute: string; selectedModel: string; webSearch: boolean;
    showSystem: boolean; systemPrompt: string; imageSize: ImageSize; imageQuality: ImageQuality;
    activeCompareProviders: ProviderKind[]; readyAccounts: ApiCreditPoolAccount[];
  },
  trimmed: string,
  turns: ChatTurn[],
): StudioRunRequest {
  const prior: StudioMessage[] = cfg.mode === 'chat'
    ? turns.filter((x) => x.mode === 'chat' && x.results[0] && !x.results[0].error && x.results[0].text.trim().length > 0)
        .slice(-20)
        .flatMap((x) => [{ role: 'user' as const, content: x.userPrompt }, { role: 'assistant' as const, content: x.results[0].text }])
    : [];
  let provider: ProviderKind | undefined;
  let account_id: string | undefined;
  if (cfg.mode === 'chat') {
    if (cfg.selectedRoute.startsWith('provider:')) {
      const p = cfg.selectedRoute.slice('provider:'.length);
      if (p === 'codex' || p === 'claude' || p === 'antigravity') provider = p;
    } else if (cfg.selectedRoute !== 'auto') account_id = cfg.selectedRoute;
  } else if (cfg.mode === 'image') {
    provider = 'codex';
    if (cfg.selectedRoute !== 'auto' && !cfg.selectedRoute.startsWith('provider:')) {
      const picked = cfg.readyAccounts.find((a) => a.account_id === cfg.selectedRoute);
      if (picked?.provider === 'codex') account_id = picked.account_id;
    }
  }
  return {
    mode: cfg.mode, provider, account_id,
    model: cfg.mode === 'chat' ? cfg.selectedModel || undefined : undefined,
    system: cfg.showSystem && cfg.systemPrompt.trim() ? cfg.systemPrompt.trim() : undefined,
    messages: [...prior, { role: 'user', content: trimmed }],
    web_search: cfg.mode !== 'image' ? cfg.webSearch : undefined,
    image_size: cfg.mode === 'image' ? cfg.imageSize : undefined,
    image_quality: cfg.mode === 'image' ? cfg.imageQuality : undefined,
    targets: cfg.mode === 'compare' ? cfg.activeCompareProviders.map((p) => ({ provider: p })) : undefined,
  };
}

function SmBtn({
  onClick, disabled, busy, style, title, ariaLabel, ariaPressed, className = C_XS_BTN, children,
}: {
  onClick: () => void; disabled?: boolean; busy?: boolean; style?: CSSProperties;
  title?: string; ariaLabel?: string; ariaPressed?: boolean; className?: string; children: ReactNode;
}) {
  return (
    <button type="button" onClick={onClick} onKeyDown={preventRepeatedEnter} disabled={disabled || busy} title={title} aria-label={ariaLabel} aria-pressed={ariaPressed} className={className} style={style}>
      {busy && <Loader2 className="h-2.5 w-2.5 animate-spin" aria-hidden />}{children}
    </button>
  );
}

const CopyBtn = memo(function CopyBtn({
  text, ko, label, title, onError, iconOnly = false, className,
  idleColor = 'var(--ink-secondary)', iconCls = 'h-3 w-3',
}: {
  text: string; ko: boolean; label?: string; title?: string; onError: () => void;
  iconOnly?: boolean; className: string; idleColor?: string; iconCls?: string;
}) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);
  useEffect(() => () => { if (timerRef.current !== null) window.clearTimeout(timerRef.current); }, []);
  const onCopy = async () => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
      timerRef.current = window.setTimeout(() => setCopied(false), 1800);
    } catch { onError(); }
  };
  const keyTone = copied ? OK_KEY : ({ '--te-key-ink': idleColor } as CSSProperties);
  return (
    <button type="button" onClick={() => void onCopy()} title={title} className={className} style={keyTone}>
      {copied ? <Check className={iconCls} aria-hidden /> : <Copy className={iconCls} aria-hidden />}
      {!iconOnly && (copied ? (ko ? '복사됨' : 'Copied') : (label ?? (ko ? '복사' : 'Copy')))}
    </button>
  );
});

export function studioDeleteStep(blocked: boolean, armed: 'key' | 'admin' | null, which: 'key' | 'admin') {
  return blocked ? 'block' : armed === which ? 'delete' : 'confirm';
}

const AccountCard = memo(function AccountCard({
  acc, lang, privacy, presentationMode, isPinned, pinBusy, syncingBalance, canNativeWebBalanceSync, installedBrowsers, actions,
}: {
  acc: ApiCreditPoolAccount; lang: Lang; privacy: boolean; presentationMode: boolean; isPinned: boolean; pinBusy: boolean;
  syncingBalance: boolean; canNativeWebBalanceSync: boolean; installedBrowsers: InstalledBrowser[]; actions: CardActions;
}) {
  const ko = lang === 'ko';
  const t = tr(ko);
  const [editing, setEditing] = useState(false);
  const [keyDraft, setKeyDraft] = useState('');
  const [verifyBeforeSave, setVerifyBeforeSave] = useState(true);
  const [keyError, setKeyError] = useState<string | null>(null);
  const privacyRef = useLatest(privacy);
  // Opening the key page and linking an Admin key can overlap key verification.
  const [busy, setBusy] = useState(() => new Set<CardBusy>());
  const [confirming, setConfirming] = useState<'key' | 'admin' | null>(null);
  const [browserOverride, setBrowserOverride] = useState<string | undefined>(undefined);
  const [savingBrowser, setSavingBrowser] = useState(false);
  const [adminOpen, setAdminOpen] = useState(false);
  const [adminDraft, setAdminDraft] = useState('');
  const [adminError, setAdminError] = useState<string | null>(null);

  const browserSeqRef = useRef(0);
  const confirmTimerRef = useRef<number | null>(null);
  useEffect(() => () => { if (confirmTimerRef.current !== null) window.clearTimeout(confirmTimerRef.current); }, []);
  useEffect(() => { if (acc.has_key && !editing) setKeyDraft(''); }, [acc.has_key, editing]);
  useEffect(() => { if (acc.has_admin_key) { setAdminDraft(''); setAdminOpen(false); setAdminError(null); } }, [acc.has_admin_key]);

  const cardRefCb = useCallback((n: HTMLDivElement | null) => actions.registerCardRef(acc.account_id, n), [acc.account_id, actions]);
  const inputRefCb = useCallback((n: HTMLInputElement | null) => actions.registerKeyInputRef(acc.account_id, n), [acc.account_id, actions]);

  const exec = async <T extends { status: ApiCreditsStatusResponse; dashboard: DashboardResponse }>(
    op: CardBusy, fn: () => Promise<T>, okMsg: (res: T) => string, errPair: [string, string],
    opts?: { onErr?: (msg: string) => void; refreshOnErr?: boolean; after?: () => void },
  ) => {
    if (actions.blockDemo() || busy.has(op)) return;
    toggleSet(setBusy, op, true);
    try {
      const res = await fn();
      actions.applyResult(res.status, res.dashboard);
      opts?.after?.();
      actions.onToast(okMsg(res));
    } catch (e) {
      const msg = actions.safeErr(e, errPair[0], errPair[1]);
      if (opts?.onErr) opts.onErr(msg); else actions.onToast(msg);
      if (opts?.refreshOnErr) actions.refreshQuiet();
    } finally { toggleSet(setBusy, op, false); }
  };

  const handleSaveKey = (verify: boolean) => {
    if (actions.blockDemo()) return;
    const trimmed = keyDraft.trim();
    if (!trimmed) { setKeyError(t('API 키를 붙여넣어 주세요.', 'Please paste an API key.')); return; }
    setKeyError(null);
    void exec('save', () => api.saveAccountApiKey(acc.account_id, trimmed, verify, lang), (res) => {
      const hint = !privacyRef.current && res.key_hint ? ` (${res.key_hint})` : '';
      return verify
        ? t(`macOS Keychain에 저장했습니다${hint} · 모델 ${res.verified_models.length}개 확인`, `Saved to macOS Keychain${hint} · ${res.verified_models.length} models verified`)
        : t(`macOS Keychain에 저장했습니다${hint} (검증 생략)`, `Saved to macOS Keychain${hint} (unverified)`);
    }, ['API 키 저장/검증에 실패했습니다.', 'Failed to save/verify API key.'], { onErr: setKeyError, after: () => { setKeyDraft(''); setEditing(false); } });
  };

  /** 2-click guard: first click arms (3.5s), second click confirms. */
  const confirmed = (which: 'key' | 'admin') => {
    const step = studioDeleteStep(actions.blockDemo(), confirming, which);
    if (step === 'block') return false;
    if (confirmTimerRef.current !== null) window.clearTimeout(confirmTimerRef.current);
    if (step === 'delete') { setConfirming(null); return true; }
    setConfirming(which);
    confirmTimerRef.current = window.setTimeout(() => setConfirming(null), 3500);
    return false;
  };

  const handleDeleteKey = () => {
    if (!confirmed('key')) return;
    void exec('delete', () => api.deleteAccountApiKey(acc.account_id, lang),
      () => t('macOS Keychain에서 API 키를 삭제했습니다.', 'Removed API key from macOS Keychain.'),
      ['키 삭제 실패', 'Delete failed'], { refreshOnErr: true });
  };

  const handleDeleteAdminKey = () => {
    if (!confirmed('admin')) return;
    void exec('adminDel', () => api.deleteAccountAdminApiKey(acc.account_id, lang), () => t('Admin 키를 Keychain에서 삭제했습니다.', 'Removed Admin key from Keychain.'), ['Admin 키 삭제 실패', 'Failed to remove Admin key']);
  };

  const handleSaveAdminKey = () => {
    if (actions.blockDemo()) return;
    const raw = adminDraft.trim();
    if (!raw) return;
    setAdminError(null);
    void exec('adminSave', () => api.saveAccountAdminApiKey(acc.account_id, raw, lang),
      (res) => t(
        `Admin 키를 Keychain에 저장하고 실사용액(${fmtUsd(res.live_spent_usd, true)})을 동기화했습니다. 앞으로 쿼터와 함께 자동 갱신됩니다.`,
        `Saved Admin key to Keychain & synced spend (${fmtUsd(res.live_spent_usd, true)}). Auto-refreshes with quotas.`,
      ),
      ['Admin 키 검증/저장 실패', 'Failed to verify or save Admin key'],
      { onErr: setAdminError, after: () => { setAdminDraft(''); setAdminOpen(false); } });
  };

  const handleSelectBrowser = async (nextBrowser: string) => {
    if (actions.blockDemo()) return;
    const prev = browserOverride;
    const seq = ++browserSeqRef.current;
    setBrowserOverride(nextBrowser);
    setSavingBrowser(true);
    try {
      await api.patchAccount(acc.account_id, { preferred_browser: nextBrowser || 'default' });
    } catch (e) {
      if (browserSeqRef.current === seq) { setBrowserOverride(prev); setSavingBrowser(false); }
      actions.onToast(actions.safeErr(e, '브라우저 설정 저장에 실패했습니다.', 'Failed to save browser preference.'));
      return;
    }
    try {
      const [nextStatus, dash] = await Promise.all([api.getApiCreditsStatus(), api.getDashboard(lang)]);
      if (browserSeqRef.current === seq) { actions.applyResult(nextStatus, dash); setBrowserOverride(undefined); }
    } catch { /* PATCH persisted */ } finally { if (browserSeqRef.current === seq) setSavingBrowser(false); }
  };

  const handleOpenKeyPage = async () => {
    if (actions.blockDemo() || busy.has('open')) return;
    toggleSet(setBusy, 'open', true);
    try {
      const res = await api.openAccountApiKeysPage(acc.account_id, browserOverride);
      actions.onToast(t(`${res.browser}에서 발급 페이지를 열었습니다 — 생성한 키를 해당 카드에 붙여넣어 주세요.`, `Opened in ${res.browser} — copy the new key and paste it into this card.`));
    } catch (e) { actions.onToast(actions.safeErr(e, '브라우저를 열지 못했습니다.', 'Failed to open browser.')); }
    finally { toggleSet(setBusy, 'open', false); }
  };

  const cancelEdit = () => { setEditing(false); setKeyDraft(''); setKeyError(null); };
  const meta = providerMeta(acc.provider);
  const pct = acc.monthly_allowance_usd > 0 ? Math.min(100, (acc.spent_usd / acc.monthly_allowance_usd) * 100) : 0;
  const expiryDays = acc.days_until_expiry;
  const expired = (expiryDays ?? 0) < 0;
  const chosenBrowser = browserOverride ?? acc.preferred_browser ?? 'default';
  const spentLabel = acc.balance_source === 'web_console' ? t('실제 소진', 'Actual spent') : acc.balance_source === 'admin_api' ? t('API 실사용', 'API spend') : t('추정 소진', 'Est. spent');

  const pinButton = (isPinned || acc.monthly_allowance_usd > 0) && (
    <SmBtn ariaPressed={isPinned} busy={pinBusy} disabled={!isPinned && (acc.exhausted || acc.over_allowance)}
      onClick={() => void actions.onPinChange(acc.account_id, !isPinned)} style={isPinned ? OK_KEY : undefined}>
      {isPinned ? t('고정 해제', 'Unpin') : t('우선 고정', 'Pin priority')}
    </SmBtn>
  );

  const browserRow = (
    <div className="flex items-center gap-1.5">
      <select aria-label={t('발급 페이지를 열 브라우저 선택', 'Select browser to open key page')} value={chosenBrowser} disabled={savingBrowser}
        onChange={(e) => void handleSelectBrowser(e.target.value)}
        className="min-w-0 flex-1 cursor-pointer rounded-[6px] border px-2 py-1 text-[11px] font-medium outline-none disabled:opacity-60" style={SUBTLE_CTRL}>
        <option value="default">{t('시스템 기본 브라우저', 'System default')}</option>
        {installedBrowsers.map((b) => <option key={b.id} value={b.id}>{b.name}</option>)}
        {chosenBrowser !== 'default' && !installedBrowsers.some((b) => b.id === chosenBrowser) && <option value={chosenBrowser}>{chosenBrowser}</option>}
      </select>
      <button type="button" onClick={() => void handleOpenKeyPage()} disabled={busy.has('open') || savingBrowser}
        className="te-key inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-[6px] px-2 py-1 text-[11px] font-semibold disabled:opacity-50"
        title={t('선택한 브라우저에서 이 서비스의 API 키 발급 페이지 열기', 'Open API keys page in the selected browser')}>
        {busy.has('open') ? <Loader2 className="h-3 w-3 animate-spin" aria-hidden /> : <ExternalLink className="h-3 w-3" aria-hidden />}
        {t('발급 열기', 'Open')}
      </button>
      <CopyBtn text={acc.keys_url} ko={ko} label="URL" onError={actions.onCopyError} idleColor="var(--ink-muted)"
        className="te-key inline-flex shrink-0 cursor-pointer items-center gap-0.5 rounded-[6px] px-1.5 py-1 text-[11px] font-medium"
        title={t('발급 페이지 URL 복사 (특정 브라우저 프로필에 직접 열 때)', 'Copy API keys URL (for pasting into a specific browser profile)')} />
    </div>
  );

  const isActiveCard = Boolean((isPinned || acc.is_active_api_credit) && acc.has_key && !acc.exhausted);
  return (
    <div ref={cardRefCb} data-active={isActiveCard ? 'true' : undefined} className="te-module flex flex-col justify-between overflow-hidden rounded-[9px] border"
      style={isActiveCard ? undefined : { backgroundColor: 'var(--surface)', borderColor: acc.exhausted ? 'var(--warn-border)' : 'var(--border)' }}>
      <div>
        {/* Channel Faceplate Strip */}
        <div className="te-faceplate flex items-start justify-between gap-2 border-b border-dashed px-3.5 py-2.5" style={{ borderColor: 'var(--border)', backgroundColor: isActiveCard ? undefined : 'color-mix(in srgb, var(--surface-subtle) 55%, var(--surface))' }}>
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-1.5">
              {acc.cook_rank && (
                <span className="rounded-[4px] px-1.5 py-0.5 font-mono-num text-[11px] font-bold leading-none" style={acc.cook_rank === 1 ? SIGNAL_BADGE : primaryStyle}>
                  #{acc.cook_rank}
                </span>
              )}
              <HardwareLed tone="custom" color={meta.dotColor} size="sm" />
              <span className="text-xs font-semibold tracking-tight">{acc.provider_name}</span>
              <span className="font-mono text-[11px]" style={MUTED}>{acc.tier_label}</span>
              {acc.claimed && <ToneChip tone="ok"><Check className="h-2.5 w-2.5" />{t('연동됨', 'Linked')}</ToneChip>}
              {isPinned && <ToneChip tone="ok">{t('API 우선', 'API priority')}</ToneChip>}
            </div>
            <div className="mt-1 truncate text-[11px]" style={SECONDARY}>{maskIdentity(acc.label, privacy)}</div>
          </div>
          <div className="shrink-0 text-right">
            <div className="te-readout text-xl">{fmtUsd(acc.monthly_allowance_usd)}<span className="text-[11px] font-normal" style={MUTED}>/{t('월', 'mo')}</span></div>
            {expiryDays != null && (acc.resets_monthly || expired) ? (
              <ToneChip tone={expiryDays <= 7 ? 'warn' : 'muted'} className="mt-1">
                {expired ? t('구독 만료', 'Expired') : `D-${expiryDays} ${t('소멸', 'exp')}`}
              </ToneChip>
            ) : <span className="mt-0.5 block font-mono text-[11px]" style={acc.resets_monthly ? MUTED : { color: 'var(--ok-ink)' }}>{acc.resets_monthly ? t('매달 소멸', 'Resets monthly') : t('12개월 누적', '12mo rollover')}</span>}
          </div>
        </div>

        {/* Spend Gauge & Balance Sync */}
        <div className="space-y-2 px-3.5 py-3">
          <div className="flex flex-wrap items-center justify-between gap-1 text-[11px]">
            <span className="inline-flex items-center gap-1" style={MUTED}>
              {spentLabel}: <span className="font-mono-num font-semibold" style={INK}>{fmtUsd(acc.spent_usd, true)}</span>
              {isLiveBalance(acc.balance_source) && (
                <ToneChip tone="ok"
                  title={acc.live_synced_at ? `${t('마지막 동기화', 'Last synced')}: ${formatRelativeTime(acc.live_synced_at, lang)}` : undefined}>
                  {acc.balance_source === 'web_console' ? t('웹 잔액', 'Live web') : 'Admin API'}{acc.live_synced_at ? ` · ${formatRelativeTime(acc.live_synced_at, lang)}` : ''}
                </ToneChip>
              )}
            </span>
            <span className="font-mono-num font-semibold" style={SECONDARY}>{fmtUsd(acc.remaining_usd, acc.remaining_usd % 1 !== 0)} {t('남음', 'left')}</span>
          </div>
          <HorizontalVuBar
            pct={pct}
            provider={acc.provider}
            color={acc.exhausted ? 'var(--warn-ink)' : undefined}
            height="sm"
          />

          <div className="flex flex-wrap items-center gap-1 pt-0.5 text-[11px]">
            <SmBtn disabled={syncingBalance} onClick={() => actions.onSyncWebBalance(acc)}
              title={canNativeWebBalanceSync
                ? t('콘솔에 1회 로그인하면 실제 남은 크레딧 잔액을 바로 읽어오고 이후 30분마다 백그라운드 자동 갱신합니다', 'Sign in once to read actual credit balance; auto-refreshes silently every 30m afterwards')
                : t('결제 콘솔에서 실제 잔액 확인', 'Open billing console to check actual balance')}>
              <RefreshCw className={`h-2.5 w-2.5 ${syncingBalance ? 'animate-spin' : ''}`} aria-hidden />
              {canNativeWebBalanceSync ? t('실제 잔액 동기화', 'Sync live balance') : t('콘솔 잔액 보기', 'View balance')}
            </SmBtn>
            {acc.has_admin_key ? (
              <>
                <SmBtn disabled={syncingBalance} onClick={() => void actions.onSyncAdminCosts(acc)} style={OK_KEY} className={`${C_XS_BTN} font-mono`}
                  title={t('공식 Costs API로 이번 주기 실사용액 즉시 동기화 (평소엔 10분마다 자동 갱신)', 'Sync cycle spend via official Costs API (auto-refreshes every 10m)')}>
                  <RefreshCw className={`h-2.5 w-2.5 ${syncingBalance ? 'animate-spin' : ''}`} aria-hidden />
                  {privacy ? 'Admin ✓' : (acc.admin_key_hint ?? 'Admin API')}
                </SmBtn>
                <SmBtn disabled={busy.has('adminDel')} title={t('Admin 키 삭제', 'Remove Admin key')} ariaLabel={t('Admin 키 삭제', 'Remove Admin key')}
                  style={confirming === 'admin' ? WARN_KEY : MUTED_KEY} className={C_XS_BTN}
                  onClick={handleDeleteAdminKey}>
                  {busy.has('adminDel') ? <Loader2 className="h-2.5 w-2.5 animate-spin" /> : <Trash2 className="h-2.5 w-2.5" />}
                  {confirming === 'admin' && t('삭제 확인', 'Confirm')}
                </SmBtn>
              </>
            ) : (acc.provider === 'codex' || acc.provider === 'claude') && (
              <SmBtn onClick={() => setAdminOpen((v) => !v)} style={MUTED_KEY}
                title={t('조직 Admin 키를 등록하면 웹 로그인 없이 공식 Costs API로 10분마다 자동 갱신합니다', 'Add an org Admin key to auto-refresh actual API spend every 10m without browser cookies')}>
                <ShieldCheck className="h-2.5 w-2.5" aria-hidden />{t('Admin 키 자동', 'Admin key')}
              </SmBtn>
            )}
          </div>

          {adminOpen && !acc.has_admin_key && (
            <div className="te-well mt-1.5 space-y-1.5 rounded-[7px] p-2.5">
              <div className="flex items-center justify-between gap-2 text-[11px]">
                <span style={SECONDARY}>{t('공식 Costs API 자동 동기화 (Keychain 보관 · 일반 키와 별도)', 'Official Costs API auto-sync (Keychain · separate from inference key)')}</span>
                {acc.admin_keys_url && (
                  <a href={presentationMode ? undefined : acc.admin_keys_url} target="_blank" rel="noreferrer"
                    onClick={presentationMode ? actions.blockDemo : undefined} className="inline-flex shrink-0 items-center gap-0.5 font-semibold underline hover:opacity-80" style={INK}>
                    {t('발급', 'Create')}<ExternalLink className="h-2.5 w-2.5" />
                  </a>
                )}
              </div>
              <div className="flex items-center gap-1.5">
                <input type="password" autoComplete="off" spellCheck={false} {...studioInput(adminDraft, presentationMode, busy.has('adminSave'))} onChange={(e) => setAdminDraft(e.target.value)}
                  onKeyDown={(e) => { if (isSubmitEnter(e)) handleSaveAdminKey(); if (e.key === 'Escape') setAdminOpen(false); }}
                  placeholder={acc.provider === 'codex' ? 'sk-admin-...' : 'sk-ant-admin...'}
                  className="min-w-0 flex-1 rounded-[5px] border px-2 py-1 font-mono text-[11px] outline-none"
                  style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border-strong)', color: 'var(--ink)' }} />
                <SmBtn busy={busy.has('adminSave')} disabled={!adminDraft.trim()} onClick={handleSaveAdminKey}
                  className="te-key-primary inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-[5px] px-2.5 py-1 text-[11px] font-semibold disabled:opacity-45">
                  {t('연동', 'Link')}
                </SmBtn>
              </div>
              {adminError && <ToneChip tone="warn" className="w-full py-1 font-sans wrap-anywhere">{privacy ? t('Admin 키 검증/저장 실패', 'Failed to verify or save Admin key') : adminError}</ToneChip>}
            </div>
          )}

          {acc.live_sync_error && (
            <ToneChip tone="warn" className="w-full py-1 font-sans wrap-anywhere">
              {t('자동 잔액 동기화 오류: ', 'Balance sync error: ')}
              {privacy ? t('프라이버시 모드 해제 시 확인', 'disable privacy mode for details') : acc.live_sync_error}
            </ToneChip>
          )}

          {acc.last_error && (
            <ToneChip tone="warn" className="w-full py-1 font-sans wrap-anywhere">
              <TriangleAlert className="mt-0.5 h-3 w-3 shrink-0" />
              <span className="line-clamp-2">{privacy ? t('최근 호출 오류 (프라이버시 모드 해제 시 상세 확인)', 'Recent call error (disable privacy mode for details)') : acc.last_error}</span>
            </ToneChip>
          )}
        </div>
      </div>

      {/* Footer Keychain Slot */}
      <div className="border-t border-dashed px-3.5 py-2.5" style={{ borderColor: 'var(--border)', backgroundColor: 'color-mix(in srgb, var(--surface-subtle) 45%, var(--surface))' }}>
        {acc.has_key && !editing ? (
          <div className="flex flex-wrap items-center gap-1.5">
            <ToneChip tone={acc.exhausted || acc.over_allowance || pct >= 80 ? 'warn' : 'ok'}>
              <KeyRound className="h-2.5 w-2.5" />
              {acc.over_allowance ? t('한도 도달 (자동 제외)', 'At allowance') : acc.exhausted ? t('한도 소진', 'Exhausted') : privacy ? 'Keychain ✓' : (acc.key_hint ?? 'Keychain')}
            </ToneChip>
            <div className="ml-auto flex flex-wrap items-center justify-end gap-1">
              {pinButton}
              {acc.exhausted && !acc.over_allowance && !expired && (
                <SmBtn busy={busy.has('reset')}
                  onClick={() => void exec('reset', () => api.resetAccountApiKeyExhausted(acc.account_id, lang), () => t('소진 상태를 해제했습니다.', 'Cleared exhausted flag.'), ['초기화 실패', 'Reset failed'], { refreshOnErr: true })}>
                  {t('재활성화', 'Reset')}
                </SmBtn>
              )}
              <SmBtn busy={busy.has('test')}
                onClick={() => void exec('test', () => api.testAccountApiKey(acc.account_id, lang), (res) => t(`연결 정상 · 사용 가능 모델 ${res.verified_models.length}개`, `Key verified · ${res.verified_models.length} models available`), ['키 검증에 실패했습니다.', 'Key verification failed.'], { refreshOnErr: true })}>
                {t('테스트', 'Test')}
              </SmBtn>
              <SmBtn onClick={() => { setEditing(true); setKeyDraft(''); setKeyError(null); setConfirming(null); }}>{t('교체', 'Replace')}</SmBtn>
              <SmBtn disabled={busy.has('delete')} ariaLabel={t('키 삭제', 'Delete key')} onClick={handleDeleteKey} style={confirming === 'key' ? WARN_KEY : MUTED_KEY}>
                {busy.has('delete') ? <Loader2 className="h-2.5 w-2.5 animate-spin" /> : <Trash2 className="h-2.5 w-2.5" />}
                {confirming === 'key' && t('삭제 확인', 'Confirm')}
              </SmBtn>
            </div>
          </div>
        ) : (
          <div className={editing ? 'space-y-2' : 'space-y-1.5'}>
            {browserRow}
            <div className={editing ? 'space-y-2' : 'flex items-center gap-1.5'}>
              <input ref={inputRefCb} type="password" autoFocus={editing} autoComplete="off" spellCheck={false}
                aria-label={editing ? t('API 키 입력', 'API key input') : t('API 키 붙여넣기', 'Paste API key')}
                {...studioInput(keyDraft, presentationMode, busy.has('save'))} onChange={(e) => { setKeyDraft(e.target.value); if (keyError) setKeyError(null); }}
                onKeyDown={(e) => {
                  if (isSubmitEnter(e) && !busy.has('save') && (editing || keyDraft.trim())) { e.preventDefault(); handleSaveKey(editing ? verifyBeforeSave : true); }
                  if (editing && !busy.has('save') && e.key === 'Escape') cancelEdit();
                }}
                placeholder={editing ? KEY_PREFIX[acc.provider] : t(`${KEY_PREFIX[acc.provider]} 키 붙여넣기`, `Paste ${KEY_PREFIX[acc.provider]} key`)}
                className={`${editing ? 'w-full px-2.5 py-1.5' : 'min-w-0 flex-1 px-2 py-1'} rounded-[6px] border font-mono text-[11px] outline-none`} style={SUBTLE_CTRL} />
              {editing ? (
                <div className="flex items-center justify-between gap-2 text-[11px]">
                  <label className="inline-flex cursor-pointer items-center gap-1" style={SECONDARY}>
                    <input type="checkbox" disabled={busy.has('save')} checked={verifyBeforeSave} onChange={(e) => setVerifyBeforeSave(e.target.checked)} className="accent-[var(--ink)]" />
                    {t('저장 전 연결 검증', 'Verify before saving')}
                  </label>
                  <div className="flex items-center gap-1">
                    <button type="button" disabled={busy.has('save')} onClick={cancelEdit} className="te-key cursor-pointer rounded-[5px] px-2 py-1 text-[11px] font-medium" style={MUTED_KEY}>{t('취소', 'Cancel')}</button>
                    <button type="button" onClick={() => handleSaveKey(verifyBeforeSave)} disabled={busy.has('save')}
                      className="te-key-primary inline-flex cursor-pointer items-center gap-1 rounded-[5px] px-2.5 py-1 text-[11px] font-semibold disabled:opacity-50">
                      {busy.has('save') && <Loader2 className="h-3 w-3 animate-spin" />}{t('Keychain 저장', 'Save')}
                    </button>
                  </div>
                </div>
              ) : (
                <button type="button" onClick={() => handleSaveKey(true)} disabled={busy.has('save') || !keyDraft.trim()}
                  className="te-key-primary inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-[6px] px-2.5 py-1 text-[11px] font-semibold disabled:cursor-default disabled:opacity-45">
                  {busy.has('save') ? <Loader2 className="h-3 w-3 animate-spin" aria-hidden /> : <KeyRound className="h-3 w-3" aria-hidden />}{t('저장', 'Save')}
                </button>
              )}
            </div>
            {keyError && <ToneChip tone="warn" className="w-full py-1 font-sans wrap-anywhere">{privacy ? t('API 키 저장/검증에 실패했습니다.', 'Failed to save/verify API key.') : keyError}</ToneChip>}
          </div>
        )}
        {isPinned && (!acc.has_key || editing) && <div className="mt-1.5 flex justify-end">{pinButton}</div>}
      </div>
    </div>
  );
});

const TurnRow = memo(function TurnRow({
  turn, ko, privacy, onDownloadImage, onCopyError,
}: {
  turn: ChatTurn; ko: boolean; privacy: boolean;
  onDownloadImage: (src: string, turnId: string, idx: number) => void; onCopyError: () => void;
}) {
  const t = tr(ko);
  return (
    <div className="space-y-2.5">
      <div className="flex justify-end">
        <div className="max-w-[85%] wrap-anywhere rounded-[8px] px-3.5 py-2 text-xs leading-relaxed" style={primaryStyle}>{turn.userPrompt}</div>
      </div>
      <div className={`grid gap-3 ${gridColsFor(turn.results.length)}`}>
        {turn.results.map((r, ri) => (
          <div key={`${r.account_id}-${ri}`} className="min-w-0 wrap-anywhere rounded-[9px] border p-3.5" style={{ backgroundColor: 'var(--surface-subtle)', borderColor: r.error ? 'var(--warn-border)' : 'var(--border)' }}>
            <div className="mb-2.5 flex flex-wrap items-center justify-between gap-2 border-b border-dashed pb-2 text-[11px]" style={B_COLOR}>
              <div className="flex flex-wrap items-center gap-1.5">
                <HardwareLed tone="custom" color={providerMeta(r.provider).dotColor} size="sm" />
                <span className="font-semibold">{maskIdentity(r.account_label, privacy)}</span>
                {r.model && <code className="rounded-[4px] border px-1.5 py-0.5 font-mono text-[11px]" style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)', color: 'var(--ink-secondary)' }}>{r.model}</code>}
                {r.failovers > 0 && <ToneChip tone="warn"><Zap className="h-2.5 w-2.5" />{t(`자동 전환 ${r.failovers}회`, `${r.failovers} failover`)}</ToneChip>}
              </div>
              <div className="flex items-center gap-2 font-mono-num text-[11px]" style={MUTED}>
                {!r.error && <><span>{fmtTokens(r.input_tokens + r.output_tokens)} tok</span><span className="font-semibold" style={{ color: 'var(--ok-ink)' }}>{fmtUsd(r.est_cost_usd, true)}</span><span>{(r.latency_ms / 1000).toFixed(1)}s</span></>}
                {r.text && <CopyBtn text={r.text} ko={ko} iconOnly onError={onCopyError} className="te-key inline-flex cursor-pointer items-center gap-0.5 rounded-[5px] px-1.5 py-1" />}
              </div>
            </div>
            {r.error ? (
              <p className="text-xs" style={{ color: 'var(--warn-ink)' }}>
                {privacy ? t('요청이 실패했습니다 (프라이버시 모드 해제 시 상세 확인)', 'Request failed (disable privacy mode for details)') : r.error}
              </p>
            ) : (
              <>
                {r.images.length > 0 && (
                  <div className="mb-2.5 space-y-2">
                    {r.images.map((src, ii) => (
                      <div key={ii} className="space-y-1.5">
                        <img src={src} alt={r.text || t('생성한 이미지', 'Generated image')} className="max-h-[420px] rounded-[8px] border object-contain" style={B_COLOR} />
                        <button type="button" onClick={() => onDownloadImage(src, turn.id, ii)}
                          className="te-key inline-flex cursor-pointer items-center gap-1 rounded-[6px] px-2.5 py-1 text-[11px] font-semibold">
                          <Download className="h-3 w-3" />{t('이미지 다운로드', 'Download image')}
                        </button>
                      </div>
                    ))}
                  </div>
                )}
                {r.text && <div className="text-xs leading-relaxed"><LazyMarkdownContent text={r.text} ko={ko} compact /></div>}
                {r.notice && <p className="mt-2 text-xs" style={{ color: 'var(--warn-ink)' }}>{studioNotice(r.notice, r.text, ko)}</p>}
                {r.citations.length > 0 && (
                  <div className="mt-2.5 flex flex-wrap gap-1.5 border-t border-dashed pt-2" style={B_COLOR}>
                    {r.citations.filter((c) => /^https?:\/\//i.test(c.url)).map((c, ci) => (
                      <a key={ci} href={c.url} target="_blank" rel="noreferrer"
                        className="inline-flex max-w-[16rem] items-center gap-1 truncate rounded-[4px] border px-2 py-0.5 text-[11px] hover:underline" style={BORDER_SEC}>
                        <Globe className="h-2.5 w-2.5 shrink-0" /><span className="truncate">{c.title}</span>
                      </a>
                    ))}
                  </div>
                )}
              </>
            )}
          </div>
        ))}
      </div>
    </div>
  );
});

const ActiveTurn = memo(function ActiveTurn({ run, ko }: { run: ActiveRunState; ko: boolean }) {
  const t = tr(ko);
  const [elapsedDeci, setElapsedDeci] = useState(0);
  useEffect(() => {
    const started = performance.now();
    const timer = window.setInterval(() => setElapsedDeci(Math.floor((performance.now() - started) / 100)), 100);
    return () => window.clearInterval(timer);
  }, [run]);

  return (
    <div className="space-y-2.5">
      <div className="flex justify-end"><div className="max-w-[85%] wrap-anywhere rounded-[8px] px-3.5 py-2 text-xs leading-relaxed opacity-90" style={primaryStyle}>{run.prompt}</div></div>
      <div className={`grid gap-3 ${gridColsFor(run.cols)}`}>
        {Array.from({ length: run.cols }, (_, i) => (
          <div key={i} className="te-well flex items-center justify-between rounded-[9px] p-3.5 text-xs">
            <span className="inline-flex items-center gap-2" style={SECONDARY}>
              <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden />
              {run.mode === 'image' ? t('이미지 생성 중…', 'Generating image…') : t('응답 생성 중…', 'Generating response…')}
            </span>
            <span className="font-mono-num text-[11px]" style={MUTED}>{(elapsedDeci / 10).toFixed(1)}s</span>
          </div>
        ))}
      </div>
    </div>
  );
});

export const shouldRestorePromptFocus = (modalOpen: boolean, active: EventTarget | null, body: EventTarget) => !modalOpen && (!active || active === body);
export const studioInput = (value: string, masked: boolean, running = false) => ({ value: masked ? '' : value, readOnly: masked || running });

const PromptComposer = memo(function PromptComposer({
  ko, mode, running, masked, readyCount, hasCodexReady, compareCount, onSubmit, onAbort,
}: {
  ko: boolean; mode: StudioMode; running: boolean; masked: boolean; readyCount: number; hasCodexReady: boolean; compareCount: number;
  onSubmit: (text: string) => Promise<boolean>; onAbort: () => void;
}) {
  const t = tr(ko);
  const [draft, setPrompt] = useState('');
  const prompt = studioInput(draft, masked, running);
  const guard = useComposerGuard();
  const [sendKey] = useComposerSendKey();
  const keyName = sendKeyLabel(sendKey);
  const newlineKey = sendKey === 'enter' ? 'Shift+Enter' : 'Enter';
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const wasRunningRef = useRef(false);
  useEffect(() => {
    const finished = wasRunningRef.current && !running;
    wasRunningRef.current = running;
    if (!finished || masked) return;
    const timer = window.setTimeout(() => {
      if (shouldRestorePromptFocus(isModalOpen(), document.activeElement, document.body)) textareaRef.current?.focus();
    }, 0);
    return () => window.clearTimeout(timer);
  }, [running, masked]);

  const submit = async () => {
    const text = prompt.value.trim();
    if (!text || prompt.readOnly) return;
    if (await onSubmit(text)) setPrompt('');
  };

  const disabled = readyCount === 0 || (mode === 'image' && !hasCodexReady);
  const placeholder = readyCount === 0
    ? t('위에서 Keychain API 키를 등록하면 바로 입력할 수 있습니다...', 'Register a Keychain API key above to start...')
    : mode === 'image'
      ? !hasCodexReady
        ? t('이미지 생성을 위해 OpenAI API 키를 먼저 등록해 주세요...', 'Register an OpenAI API key to generate images...')
        : t('생성할 이미지를 설명하세요 (OpenAI gpt-image-1 · 무료 크레딧 자동 차감)...', 'Describe an image to generate with OpenAI gpt-image-1...')
      : mode === 'compare'
        ? t(`OpenAI · Claude · Gemini에 동시에 보낼 프롬프트를 입력하세요 (${keyName} 전송)...`, `Prompt to run side-by-side across OpenAI, Claude, and Gemini (${keyName} to send)...`)
        : t(`프롬프트를 입력하세요 (${keyName} 전송 · ${newlineKey} 줄바꿈)...`, `Enter prompt (${keyName} to send, ${newlineKey} for newline)...`);

  return (
    <form {...guard.formEvents} onSubmit={(e) => guard.submit(e, () => void submit())} className="te-well flex items-end gap-2 rounded-[9px] p-2.5 transition-colors focus-within:border-[var(--border-strong)]">
      <textarea ref={textareaRef} rows={2} {...prompt} onChange={(e) => setPrompt(e.target.value)}
        onKeyDown={(e) => { if (!guard.blocked() && isComposerSendKey(e, sendKey)) { e.preventDefault(); void submit(); } }}
        disabled={disabled} placeholder={placeholder}
        className="min-h-[44px] min-w-0 flex-1 resize-none bg-transparent px-1.5 py-1 text-xs leading-relaxed outline-none disabled:opacity-50" style={INK} />
      <SendKeyToggle ko={ko} compact className="mb-1" />
      {/* A distinct key lets focus return to the body when Stop disappears. */}
      {running ? (
        <button key="stop" type="button" onClick={onAbort} className="te-key inline-flex h-9 shrink-0 cursor-pointer items-center gap-1.5 rounded-[7px] px-3.5 text-xs font-semibold" style={WARN_KEY}>
          <Square className="h-3 w-3 fill-current" />{t('중단', 'Stop')}
        </button>
      ) : (
        <button type="submit" disabled={!prompt.value.trim() || disabled || (mode === 'compare' && compareCount === 0)}
          className="te-key-signal inline-flex h-9 shrink-0 cursor-pointer items-center gap-1.5 rounded-[7px] px-3.5 text-xs font-semibold disabled:cursor-default disabled:opacity-45">
          <Send className="h-3.5 w-3.5" />{t('실행', 'Run')}
        </button>
      )}
    </form>
  );
});

const ProxySnippetsCard = memo(function ProxySnippetsCard({
  ko, privacy, openaiProxyUrl, anthropicProxyUrl, proxyToken, onCopyError,
}: {
  ko: boolean; privacy: boolean; openaiProxyUrl: string; anthropicProxyUrl: string;
  proxyToken: string | undefined; onCopyError: () => void;
}) {
  const t = tr(ko);
  const [tab, setTab] = useState<ProxySnippetTab>('apps');
  const tabOptions = useMemo(() => [
    { id: 'apps' as const, label: t('외부 앱', 'Apps') }, { id: 'cli' as const, label: 'CLI' },
    { id: 'sdk' as const, label: 'SDK' }, { id: 'curl' as const, label: 'curl' }, { id: 'gemini' as const, label: 'Gemini' },
  ], [t]);

  const cur = useMemo(() => {
    const TOK = '\0';
    const shownTok = privacy ? 'nocap_local_••••••••' : (proxyToken ?? '<run: nocap api env>');
    const actualTok = proxyToken || shownTok;
    const geminiBase = openaiProxyUrl.replace(/\/v1\/?$/, '');
    const raw: { title: string; tpl: string } =
      tab === 'apps' ? {
        title: t('Cline/Roo · OpenClaw · n8n (로컬 OpenAI 호환 · Cursor는 원격 터널 필요)', 'Cline/Roo · OpenClaw · n8n (local OpenAI-compatible · Cursor requires tunnel)'),
        tpl: ko
          ? `Base URL: ${openaiProxyUrl}\nAPI Key:  ${TOK}\n\n# 모델 이름에 따라 자동 라우팅 + 한도 소진 시 다음 무료 크레딧 계정으로 무중단 페일오버:\n#   gpt-5.4 / o4-mini     → OpenAI 무료 크레딧 (만료 임박 순)\n#   gemini-2.5-pro        → Google Cloud 무료 크레딧\n#   claude-sonnet-4-6     → Claude 무료 크레딧 (스트리밍 포함)`
          : `Base URL: ${openaiProxyUrl}\nAPI Key:  ${TOK}\n\n# Auto-routes by model name + fails over to next soonest-expiring free credit account:\n#   gpt-5.4 / o4-mini     -> OpenAI free credits (soonest expiry first)\n#   gemini-2.5-pro        -> Google Cloud free credits\n#   claude-sonnet-4-6     -> Claude free credits (streaming supported)`,
      } : tab === 'cli' ? {
        title: t('터미널 1줄 연결 (실제 API 키를 셸 기록에 남기지 않음)', 'One-line shell setup (keeps real keys out of shell history)'),
        tpl: ko
          ? `eval "$(nocap api env)"\nnocap api status\n\n# 이후 실행하는 OpenAI / Anthropic / Gemini SDK·스크립트가 로컬 토큰으로 nocap 프록시를 경유합니다.\n# ※ ANTHROPIC_BASE_URL 설정 시 같은 셸의 claude CLI도 프록시를 경유합니다.`
          : `eval "$(nocap api env)"\nnocap api status\n\n# OpenAI, Anthropic & Gemini SDKs/scripts in this shell now authenticate to nocap's local proxy.\n# Note: ANTHROPIC_BASE_URL also routes standalone claude CLI calls in the same shell.`,
      } : tab === 'gemini' ? {
        title: t('Gemini 네이티브 (/v1beta · google-genai SDK)', 'Gemini native (/v1beta · google-genai SDK)'),
        tpl: `export GEMINI_BASE_URL="${geminiBase}"\nexport GEMINI_API_KEY="${TOK}"\n\ncurl "${geminiBase}/v1beta/models/gemini-2.5-pro:generateContent" \\\n  -H "x-goog-api-key: ${TOK}" \\\n  -H "Content-Type: application/json" \\\n  -d '{"contents":[{"parts":[{"text":"hello"}]}]}'\n\n# Python (google-genai)\nfrom google import genai\nclient = genai.Client(api_key="${TOK}", http_options={"base_url": "${geminiBase}"})`,
      } : tab === 'sdk' ? {
        title: 'Python / TypeScript SDK',
        tpl: `# Python (openai)\nfrom openai import OpenAI\n\nclient = OpenAI(base_url="${openaiProxyUrl}", api_key="${TOK}")\nres = client.responses.create(model="gpt-5.4", input="${t('오늘 작업 우선순위 정리해줘', 'Prioritize my tasks today')}")\nprint(res.output_text)\n\n# Node / TypeScript (openai)\nimport OpenAI from "openai";\nconst client = new OpenAI({ baseURL: "${openaiProxyUrl}", apiKey: "${TOK}" });`,
      } : {
        title: 'curl (OpenAI Responses / Anthropic Messages)',
        tpl: `# ${t('OpenAI Responses API (만료 임박 Pro 크레딧 우선)', 'OpenAI Responses API (soonest-expiring Pro credits first)')}\ncurl ${openaiProxyUrl}/responses \\\n  -H "Authorization: Bearer ${TOK}" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"gpt-5.4","input":"hello"}'\n\n# ${t('Claude Messages API (만료 임박 Max/Ultra 크레딧 우선)', 'Claude Messages API (soonest-expiring Max/Ultra credits first)')}\ncurl ${anthropicProxyUrl}/v1/messages \\\n  -H "x-api-key: ${TOK}" \\\n  -H "anthropic-version: 2023-06-01" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"claude-sonnet-4-6","max_tokens":1024,"messages":[{"role":"user","content":"hello"}]}'`,
      };
    return { title: raw.title, code: raw.tpl.split(TOK).join(shownTok), copyCode: raw.tpl.split(TOK).join(actualTok) };
  }, [tab, ko, privacy, openaiProxyUrl, anthropicProxyUrl, proxyToken, t]);

  return (
    <div className="bento-card p-4 sm:p-5 lg:col-span-3">
      <div className="flex flex-wrap items-start justify-between gap-2.5 border-b border-dashed pb-3" style={B_COLOR}>
        <div>
          <span className="te-label">{t('로컬 프록시 · 엔드포인트', 'LOCAL PROXY · ENDPOINTS')}</span>
          <h2 className="mt-1 flex items-center gap-1.5 text-xs font-semibold"><Terminal className="h-3.5 w-3.5" />{t('로컬 통합 프록시 · 외부 앱/에이전트 연결', 'Local Auto-Rotating Proxy · External Tools')}</h2>
          <p className="mt-0.5 text-[11px]" style={MUTED}>{t('127.0.0.1 로컬 전용 · 실제 API 키 대신 nocap이 만료 임박 순으로 자동 로테이션 및 429 페일오버합니다.', 'Localhost-only · nocap injects Keychain keys in expiry-first order with automatic 429 failover.')}</p>
        </div>
        <SegmentedControl<ProxySnippetTab> ariaLabel={t('연결 예시', 'Connection examples')} value={tab} options={tabOptions} onChange={setTab} />
      </div>
      <div className="te-well mt-3 overflow-hidden rounded-[8px]">
        <div className="flex items-center justify-between gap-2 border-b border-dashed px-3 py-1.5 text-[11px]" style={{ borderColor: 'var(--border)', color: 'var(--ink-muted)' }}>
          <span className="truncate font-mono">{cur.title}</span>
          <CopyBtn key={tab} text={cur.copyCode} ko={ko} onError={onCopyError} className="te-key inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-[5px] px-2 py-0.5 text-[11px] font-semibold" />
        </div>
        <pre className="overflow-x-auto p-3 font-mono text-[11px] leading-relaxed" style={INK}><code>{cur.code}</code></pre>
      </div>
    </div>
  );
});

export function callSourceLabel(source: string, ko: boolean): string {
  const t = tr(ko);
  switch (source) {
    case 'claude_harness': case 'session_openai_api': case 'session_gemini_api': return t('세션', 'Session');
    case 'bot_run': return t('봇', 'Bot');
    case 'proxy': return t('프록시', 'Proxy');
    case 'studio': return t('스튜디오', 'Studio');
    default: return 'API';
  }
}

const RecentCallsCard = memo(function RecentCallsCard({ calls, ko, privacy }: { calls: RecentApiCall[]; ko: boolean; privacy: boolean }) {
  const t = tr(ko);
  return (
    <div className="bento-card p-4 sm:p-5 lg:col-span-2">
      <div className="border-b border-dashed pb-3" style={B_COLOR}>
        <span className="te-label">{t('사용 통계 · 호출 기록', 'TELEMETRY · CALL LOG')}</span>
        <h2 className="mt-1 text-xs font-semibold">{t('최근 API 크레딧 호출 로그', 'Recent API Credit Calls')}</h2>
        <p className="mt-0.5 text-[11px]" style={MUTED}>{t('스튜디오 · 로컬 프록시 · 세션 API 모드 · 봇 호출 집계 (프롬프트 미저장)', 'Tracked across Studio, Local Proxy, API-mode sessions and bots (no prompts saved)')}</p>
      </div>
      <div className="mt-3 max-h-56 space-y-1.5 overflow-y-auto pr-0.5">
        {calls.length === 0 ? (
          <p className="te-well rounded-[8px] border-dashed px-3 py-8 text-center font-mono text-[11px]" style={MUTED}>{t('아직 기록된 API 호출이 없습니다.', 'No API credit calls recorded yet.')}</p>
        ) : calls.map((call) => (
          <div key={call.id} className="flex items-center justify-between gap-2 rounded-[7px] border px-2.5 py-1.5 text-[11px]" style={SUBTLE_BOX}>
            <div className="min-w-0">
              <div className="flex items-center gap-1.5">
                <HardwareLed tone="custom" color={providerMeta(call.provider).dotColor} size="xs" />
                <span className="truncate font-mono text-[11px] font-semibold">{call.model || maskIdentity(call.account_label, privacy)}</span>
                <span className="rounded-[4px] border px-1 py-px font-mono text-[11px]" style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)', color: 'var(--ink-muted)' }}>
                  {callSourceLabel(call.source, ko)}
                </span>
                {call.failovers > 0 && <ToneChip tone="warn"><Zap className="h-2.5 w-2.5" />{call.failovers}</ToneChip>}
              </div>
              <div className="mt-0.5 truncate font-mono-num text-[11px]" style={MUTED}>{maskIdentity(call.account_label, privacy)} · {fmtTokens(call.input_tokens + call.output_tokens)} tok</div>
            </div>
            <div className="shrink-0 text-right font-mono-num">
              <div className="text-[11px] font-semibold" style={{ color: call.status >= 400 ? 'var(--warn-ink)' : 'var(--ok-ink)' }}>
                {call.status >= 400 ? `HTTP ${call.status}` : fmtUsd(call.est_cost_usd, true)}
              </div>
              <div className="text-[11px]" style={MUTED}>{call.latency_ms > 0 ? `${(call.latency_ms / 1000).toFixed(1)}s` : call.status >= 400 ? 'ERR' : 'OK'}</div>
            </div>
          </div>
        ))}
      </div>
    </div>
  );
});

export function balanceLoadNotice(error: string | null, hasStatus: boolean, ko: boolean) {
  if (!error) return null;
  const t = tr(ko);
  return hasStatus
    ? { retry: false, message: t('잔액을 갱신하지 못해 마지막으로 확인한 잔액을 표시합니다.', 'Could not update balances. Showing the last known balances.') }
    : { retry: true, message: error };
}

export interface ApiStudioViewProps {
  active?: boolean;
  lang: Lang;
  privacy: boolean;
  presentationMode?: boolean;
  onDemoBlocked?: () => void;
  browsers?: InstalledBrowser[];
  onToast: (message: string) => void;
  onDashboardUpdated: (dashboard: DashboardResponse) => void;
  onOpenSessions?: () => void;
  apiCreditPins?: Partial<Record<ProviderKind, string>>;
  apiPinBusyId?: string | null;
  apiCreditRevision?: number;
  onApiPinChange?: (accountId: string, pinned: boolean) => Promise<boolean>;
  apiKeySetupTarget?: { accountId: string; seq: number } | null;
  onApiKeySetupConsumed?: (seq: number) => void;
}

type StudioDemo = Pick<ApiStudioViewProps, 'presentationMode' | 'onDemoBlocked'>;

export function studioActionBlocked({ presentationMode, onDemoBlocked }: StudioDemo) {
  if (!presentationMode) return false;
  onDemoBlocked?.();
  return true;
}

export function abortStudioRun(demo: StudioDemo, controller: AbortController | null) {
  if (!studioActionBlocked(demo)) controller?.abort();
}

export function syncWebBalance(demo: StudioDemo, acc: ApiCreditPoolAccount, onStart: (id: string) => void,
  host: Pick<Window, '__nocapNativeApiCreditBalance' | 'webkit' | 'open'> = window) {
  if (studioActionBlocked(demo)) return;
  const handler = host.__nocapNativeApiCreditBalance && host.webkit?.messageHandlers?.nocapApiCreditBalance;
  if (handler) {
    onStart(acc.account_id);
    handler.postMessage({ accountId: acc.account_id, provider: acc.provider, email: acc.email ?? null, interactive: true });
  } else if (acc.balance_url) host.open(acc.balance_url, '_blank', 'noopener,noreferrer');
}

export default function ApiStudioView({
  active = true, lang, privacy, presentationMode = false, onDemoBlocked, browsers, onToast, onDashboardUpdated, onOpenSessions,
  apiCreditPins, apiPinBusyId, apiCreditRevision, onApiPinChange, apiKeySetupTarget, onApiKeySetupConsumed,
}: ApiStudioViewProps) {
  const ko = lang === 'ko';
  const t = useMemo(() => tr(ko), [ko]);

  const [status, setStatus] = useState<ApiCreditsStatusResponse | null>(() => cachedStatus);
  const [loading, setLoading] = useState(() => !cachedStatus);
  const [loadError, setLoadError] = useState<string | null>(null);
  const balanceNotice = balanceLoadNotice(privacy && loadError ? t('API 크레딧 상태를 불러오지 못했습니다.', 'Failed to load API credit status.') : loadError, !!status, ko);
  const [refreshing, setRefreshing] = useState(false);
  const [loadedStatusSeq, setLoadedStatusSeq] = useState(0);
  const [fetchedBrowsers, setFetchedBrowsers] = useState<InstalledBrowser[]>(() => cachedBrowsers ?? []);
  const [discoveringKeys, setDiscoveringKeys] = useState(false);
  const [syncingBalanceIds, setSyncingBalanceIds] = useState<Set<string>>(() => new Set());
  const [syncingAllBalances, setSyncingAllBalances] = useState(false);
  const [localPinBusyIds, setLocalPinBusyIds] = useState<Set<string>>(() => new Set());

  const [mode, setMode] = useState<StudioMode>('chat');
  const [selectedRoute, setSelectedRoute] = useState('auto');
  const [selectedModel, setSelectedModel] = useState('');
  const [webSearch, setWebSearch] = useState(false);
  const [showSystem, setShowSystem] = useState(false);
  const [systemPrompt, setSystemPrompt] = useState('');
  const maskConversation = privacy || presentationMode;
  const system = studioInput(systemPrompt, maskConversation);
  const [compareProviders, setCompareProviders] = useState<ProviderKind[]>([...PROVIDERS]);
  const [imageSize, setImageSize] = useState<ImageSize>('1024x1024');
  const [imageQuality, setImageQuality] = useState<ImageQuality>('medium');
  const [activeRun, setActiveRun] = useState<ActiveRunState | null>(null);
  const [turns, setTurns] = useState<ChatTurn[]>([]);

  const latest = useLatest({ onToast, onDashboardUpdated, privacy, ko, lang, onApiPinChange, turns, presentationMode, onDemoBlocked });
  const blockDemo = useCallback(() => studioActionBlocked(latest.current), [latest]);
  const accountCardRefs = useRef(new Map<string, HTMLDivElement>());
  const keyInputRefs = useRef(new Map<string, HTMLInputElement>());
  const consumedKeySetupSeq = useRef<number | null>(null);
  const statusSeqRef = useRef(0);
  const activationStatusSeqRef = useRef(0);
  const lastRevisionRef = useRef(apiCreditRevision);
  const runningRef = useRef(false);
  const abortRef = useRef<AbortController | null>(null);
  const transcriptEndRef = useRef<HTMLDivElement | null>(null);

  const safeErr = useCallback((e: unknown, fallbackKo: string, fallbackEn: string) =>
    (!latest.current.privacy && e instanceof Error && e.message ? e.message : latest.current.ko ? fallbackKo : fallbackEn), [latest]);

  const applyStatus = useCallback((next: ApiCreditsStatusResponse) => {
    cachedStatus = next; cachedStatusAt = Date.now();
    const seq = ++statusSeqRef.current;
    setStatus(next); setLoadedStatusSeq(seq); setLoadError(null); setLoading(false); setRefreshing(false);
  }, []);

  const applyResult = useCallback((s: ApiCreditsStatusResponse, d: DashboardResponse) => {
    applyStatus(s); latest.current.onDashboardUpdated(d);
  }, [applyStatus, latest]);

  const loadStatus = useCallback(async (quiet = false, force = false, background = false) => {
    if (!force && cachedStatus && Date.now() - cachedStatusAt < STATUS_STALE_MS) { setLoading(false); return; }
    const seq = ++statusSeqRef.current;
    if (!quiet) setLoading(true); else setRefreshing(true);
    try {
      const next = await api.getApiCreditsStatus();
      if (seq === statusSeqRef.current) { cachedStatus = next; cachedStatusAt = Date.now(); setStatus(next); setLoadedStatusSeq(seq); setLoadError(null); }
    } catch (e) {
      if (seq !== statusSeqRef.current) return;
      const msg = safeErr(e, 'API 크레딧 상태를 불러오지 못했습니다.', 'Failed to load API credit status.');
      setLoadError(msg);
      // A server that stays down would otherwise raise a toast on every poll.
      if (!background) latest.current.onToast(msg);
    } finally { if (seq === statusSeqRef.current) { setLoading(false); setRefreshing(false); } }
  }, [safeErr, latest]);

  useEffect(() => () => { abortRef.current?.abort(); }, []);

  useEffect(() => {
    if (!active) return;
    const revChanged = lastRevisionRef.current !== apiCreditRevision;
    lastRevisionRef.current = apiCreditRevision;
    const needsSetup = Boolean(apiKeySetupTarget && consumedKeySetupSeq.current !== apiKeySetupTarget.seq && !accountCardRefs.current.has(apiKeySetupTarget.accountId));
    const force = revChanged || needsSetup || !cachedStatus;
    if (force) activationStatusSeqRef.current = statusSeqRef.current + 1;
    void loadStatus(Boolean(cachedStatus), force, Boolean(cachedStatus));
    const poll = window.setInterval(() => { if (!document.hidden) void loadStatus(true, true, true); }, 30_000);
    const onVis = () => { if (!document.hidden) void loadStatus(true, false, true); };
    document.addEventListener('visibilitychange', onVis);
    return () => { window.clearInterval(poll); document.removeEventListener('visibilitychange', onVis); };
  }, [active, apiCreditRevision, apiKeySetupTarget, loadStatus]);

  useEffect(() => {
    const onSynced = (ev: Event) => {
      const d = (ev as CustomEvent<ApiCreditBalanceSyncPayload>).detail;
      if (d?.account_id) toggleSet(setSyncingBalanceIds, d.account_id, false);
      if (d?.status === 'matched') {
        void loadStatus(true, true);
        const rem = typeof d.remaining_usd === 'number' ? fmtUsd(d.remaining_usd, true) : '';
        latest.current.onToast(latest.current.ko
          ? `실제 API 크레딧 잔액을 동기화했습니다${rem ? ` (${rem} 남음)` : ''}. 이후 30분마다 자동 갱신됩니다.`
          : `Synced live API credit balance${rem ? ` (${rem} left)` : ''}. Auto-refreshes every 30m.`);
      } else if (d?.status === 'email_mismatch') {
        latest.current.onToast(latest.current.ko ? '다른 계정으로 로그인되어 잔액 동기화를 건너뛰었습니다.' : 'Logged into a different account — skipped balance sync.');
      }
    };
    window.addEventListener('nocap-api-credit-balance-synced', onSynced);
    return () => window.removeEventListener('nocap-api-credit-balance-synced', onSynced);
  }, [loadStatus, latest]);

  useEffect(() => {
    if (!active || !status || !apiKeySetupTarget) return;
    const { accountId, seq } = apiKeySetupTarget;
    if (consumedKeySetupSeq.current === seq) return;
    const card = accountCardRefs.current.get(accountId);
    if (!card && loadedStatusSeq < activationStatusSeqRef.current) return;
    consumedKeySetupSeq.current = seq;
    if (card) { card.scrollIntoView({ behavior: 'smooth', block: 'center' }); keyInputRefs.current.get(accountId)?.focus({ preventScroll: true }); }
    onApiKeySetupConsumed?.(seq);
  }, [active, status, loadedStatusSeq, apiKeySetupTarget, onApiKeySetupConsumed]);

  useEffect(() => {
    if ((browsers && browsers.length > 0) || cachedBrowsers) return;
    api.getBrowsers().then((list) => { cachedBrowsers = list; setFetchedBrowsers(list); }).catch(() => {});
  }, [browsers]);

  useEffect(() => { if (turns.length > 0 || activeRun) transcriptEndRef.current?.scrollIntoView({ behavior: 'smooth', block: 'end' }); }, [turns.length, activeRun]);

  const installedBrowsers = useMemo(() => (browsers && browsers.length > 0 ? browsers : fetchedBrowsers).filter((b) => b.installed), [browsers, fetchedBrowsers]);
  const accounts = useMemo(() => status?.accounts ?? EMPTY_ACCOUNTS, [status]);
  const recentCalls = useMemo(() => status?.recent_calls ?? EMPTY_CALLS, [status]);
  const readyAccounts = useMemo(() => accounts.filter((a) => a.has_key && !a.exhausted && !a.over_allowance && a.monthly_allowance_usd > 0), [accounts]);
  const readyByProvider = useMemo(() => {
    const counts: Record<ProviderKind, number> = { codex: 0, claude: 0, antigravity: 0 };
    for (const a of readyAccounts) counts[a.provider] += 1;
    return counts;
  }, [readyAccounts]);
  const hasCodexReady = readyByProvider.codex > 0;
  const activeCompareProviders = useMemo(() => compareProviders.filter((p) => readyByProvider[p] > 0), [compareProviders, readyByProvider]);
  const kpiStats = useMemo(() => {
    let liveCount = 0; let callCount = 0; let hasAdminKey = false;
    for (const a of accounts) { if (isLiveBalance(a.balance_source)) liveCount += 1; if (a.has_admin_key) hasAdminKey = true; callCount += a.request_count; }
    return { liveCount, callCount, hasAdminKey };
  }, [accounts]);

  useEffect(() => {
    if (selectedRoute === 'auto') return;
    const valid = selectedRoute.startsWith('provider:')
      ? readyAccounts.some((a) => `provider:${a.provider}` === selectedRoute)
      : readyAccounts.some((a) => a.account_id === selectedRoute);
    if (!valid) {
      setSelectedRoute('auto');
      latest.current.onToast(latest.current.ko ? '선택했던 계정을 사용할 수 없어 자동 라우팅으로 전환했습니다.' : 'Selected route unavailable — switched back to Auto.');
    }
  }, [readyAccounts, selectedRoute, latest]);

  const activeChatProvider: ProviderKind | null = useMemo(() => {
    if (selectedRoute === 'auto') return readyAccounts[0]?.provider ?? null;
    if (selectedRoute.startsWith('provider:')) {
      const p = selectedRoute.slice('provider:'.length);
      return p === 'codex' || p === 'claude' || p === 'antigravity' ? p : null;
    }
    return readyAccounts.find((a) => a.account_id === selectedRoute)?.provider ?? null;
  }, [selectedRoute, readyAccounts]);

  const searchDisabled = mode === 'compare' ? activeCompareProviders.length === 1 && activeCompareProviders[0] === 'claude'
    : claudeOnlyChat(selectedRoute, selectedModel, activeChatProvider, readyByProvider);
  const searchTitle = t('OpenAI·Gemini에만 적용됩니다', 'Applies to OpenAI and Gemini only');
  const searchOn = webSearch && !searchDisabled;
  const modelChoices = useMemo(() => {
    if (!activeChatProvider) return [];
    const seen = new Set<string>(); const out: string[] = [];
    for (const a of readyAccounts) if (a.provider === activeChatProvider) for (const m of a.verified_models) if (!seen.has(m)) { seen.add(m); out.push(m); }
    for (const d of DEFAULT_MODELS[activeChatProvider]) if (!seen.has(d)) { seen.add(d); out.push(d); }
    return out.slice(0, 20);
  }, [activeChatProvider, readyAccounts]);

  useEffect(() => { if (selectedModel && !modelChoices.includes(selectedModel)) setSelectedModel(''); }, [modelChoices, selectedModel]);

  const canNativeWebBalanceSync = typeof window !== 'undefined' && Boolean(window.__nocapNativeApiCreditBalance && window.webkit?.messageHandlers?.nocapApiCreditBalance);
  const handleCopyError = useCallback(() => { latest.current.onToast(latest.current.ko ? '클립보드 복사에 실패했습니다.' : 'Clipboard copy failed.'); }, [latest]);

  const cardActions = useMemo<CardActions>(() => ({
    blockDemo,
    applyResult,
    refreshQuiet: () => { void loadStatus(true, true); },
    onPinChange: async (accountId, pinned) => {
      if (blockDemo()) return;
      if (latest.current.onApiPinChange) { await latest.current.onApiPinChange(accountId, pinned); return; }
      toggleSet(setLocalPinBusyIds, accountId, true);
      try {
        const res = await api.setApiCreditPin(accountId, pinned, latest.current.lang);
        if (!res.ok) throw new Error();
        latest.current.onDashboardUpdated(res.dashboard);
        await loadStatus(true, true);
      } catch (e) { latest.current.onToast(safeErr(e, 'API 우선순위를 변경하지 못했습니다.', 'Failed to change API priority.')); }
      finally { toggleSet(setLocalPinBusyIds, accountId, false); }
    },
    onSyncWebBalance: (acc) => syncWebBalance(latest.current, acc, id => toggleSet(setSyncingBalanceIds, id, true)),
    onSyncAdminCosts: async (acc) => {
      if (blockDemo()) return;
      toggleSet(setSyncingBalanceIds, acc.account_id, true);
      try {
        const res = await api.syncAccountApiCredits(acc.account_id, latest.current.lang);
        applyResult(res.status, res.dashboard);
        latest.current.onToast(latest.current.ko
          ? `공식 Costs API 동기화 완료 (이번 주기 실사용 ${fmtUsd(res.live_spent_usd, true)}).`
          : `Synced official Costs API (${fmtUsd(res.live_spent_usd, true)} spent this cycle).`);
      } catch (e) { latest.current.onToast(safeErr(e, 'Admin API 동기화 실패', 'Admin API sync failed')); void loadStatus(true, true); }
      finally { toggleSet(setSyncingBalanceIds, acc.account_id, false); }
    },
    onToast: (msg) => latest.current.onToast(msg),
    onCopyError: handleCopyError,
    safeErr,
    registerCardRef: (id, n) => { if (n) accountCardRefs.current.set(id, n); else accountCardRefs.current.delete(id); },
    registerKeyInputRef: (id, n) => { if (n) keyInputRefs.current.set(id, n); else keyInputRefs.current.delete(id); },
  }), [applyResult, loadStatus, latest, safeErr, blockDemo, handleCopyError]);

  const handleDiscoverLocalKeys = async () => {
    if (blockDemo() || discoveringKeys) return;
    setDiscoveringKeys(true);
    try {
      const res = await api.discoverLocalApiKeys(lang);
      applyResult(res.status, res.dashboard);
      onToast(
        res.imported > 0 ? t(`로컬 환경에서 API 키 ${res.imported}개를 감지해 Keychain에 등록했습니다.`, `Imported ${res.imported} local API key(s) into Keychain.`)
          : res.skipped_ambiguous > 0 ? t('로컬 API 키를 찾았지만 같은 서비스 계정이 여러 개이거나 후보가 중복되어 자동 매칭을 건너뛰었습니다. 아래 해당 계정 카드에 직접 붙여넣어 주세요.', 'Found local key(s), but multiple accounts or candidates exist — paste directly on the matching card below.')
          : res.scanned_candidates > 0 ? t(`로컬에서 후보 키 ${res.scanned_candidates}개를 확인했지만 이미 등록되었거나 검증에 실패했습니다.`, `Checked ${res.scanned_candidates} local candidate key(s), but they are already linked or failed verification.`)
          : t('로컬 환경에 저장된 API 키가 없습니다 — 아래 카드에서 브라우저를 골라 발급 후 붙여넣어 주세요.', 'No local API keys found — pick the account’s browser below, open, and paste.'),
      );
    } catch (e) { onToast(safeErr(e, '로컬 API 키 자동 감지에 실패했습니다.', 'Local API key discovery failed.')); }
    finally { setDiscoveringKeys(false); }
  };

  const handleRefreshAllCredits = async () => {
    if (kpiStats.hasAdminKey && blockDemo()) return;
    if (refreshing || syncingAllBalances) return;
    if (!kpiStats.hasAdminKey) { void loadStatus(true, true); return; }
    setSyncingAllBalances(true); setRefreshing(true);
    try {
      const res = await api.syncAllApiCredits(lang);
      applyResult(res.status, res.dashboard);
      onToast(t(`Admin API 실사용액 ${res.synced}개 동기화 완료${res.errors > 0 ? ` (실패 ${res.errors}개)` : ''}.`, `Synced ${res.synced} Admin API account(s)${res.errors > 0 ? ` (${res.errors} failed)` : ''}.`));
    } catch (e) { onToast(safeErr(e, '잔액 새로고침 실패', 'Balance refresh failed')); void loadStatus(true, true); }
    finally { setSyncingAllBalances(false); setRefreshing(false); }
  };

  const handleDownloadImage = useCallback(async (src: string, turnId: string, idx: number) => {
    try {
      const blob = await (await fetch(src)).blob();
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = `nocap-${turnId.slice(0, 8)}-${idx + 1}.${blob.type.includes('jpeg') ? 'jpg' : blob.type.includes('webp') ? 'webp' : 'png'}`;
      document.body.appendChild(a); a.click(); a.remove();
      window.setTimeout(() => URL.revokeObjectURL(url), 5000);
    } catch { latest.current.onToast(latest.current.ko ? '이미지 다운로드에 실패했습니다.' : 'Image download failed.'); }
  }, [latest]);

  const runCfg = useLatest({ mode, selectedRoute, selectedModel, webSearch, showSystem, systemPrompt, imageSize, imageQuality, hasCodexReady, activeCompareProviders, readyAccounts });
  const handleRun = useCallback(async (text: string): Promise<boolean> => {
    if (blockDemo()) return false;
    const trimmed = text.trim(); const cfg = runCfg.current;
    if (!trimmed || runningRef.current) return false;
    if (cfg.mode === 'image' && !cfg.hasCodexReady) { latest.current.onToast(latest.current.ko ? '이미지 생성은 OpenAI API 키가 필요합니다.' : 'Image generation requires an OpenAI API key.'); return false; }
    if (cfg.mode === 'compare' && cfg.activeCompareProviders.length === 0) { latest.current.onToast(latest.current.ko ? '비교할 서비스를 1개 이상 선택해 주세요.' : 'Select at least one ready provider to compare.'); return false; }
    runningRef.current = true;
    setActiveRun({ prompt: trimmed, mode: cfg.mode, cols: cfg.mode === 'compare' ? cfg.activeCompareProviders.length : 1 });
    const controller = new AbortController();
    abortRef.current = controller;
    try {
      const res = await api.runApiStudio(buildRunRequest(cfg, trimmed, latest.current.turns), controller.signal, latest.current.lang);
      applyStatus(res.status);
      setTurns((prev) => [...prev, { id: crypto.randomUUID?.() ?? String(Date.now()), userPrompt: trimmed, mode: cfg.mode, results: res.results }]);
      return true;
    } catch (e) {
      latest.current.onToast(controller.signal.aborted ? (latest.current.ko ? '실행을 중단했습니다.' : 'Request cancelled.') : safeErr(e, 'API 실행에 실패했습니다.', 'API request failed.'));
      return false;
    } finally { abortRef.current = null; runningRef.current = false; setActiveRun(null); }
  }, [runCfg, latest, applyStatus, safeErr, blockDemo]);

  const handleAbort = useCallback(() => abortStudioRun(latest.current, abortRef.current), [latest]);
  const openaiProxyUrl = status?.proxy_openai_base_url ?? 'http://127.0.0.1:4747/v1';
  const anthropicProxyUrl = status?.proxy_anthropic_base_url ?? 'http://127.0.0.1:4747/v1/anthropic';
  const quickPrompts = useMemo(() => (mode === 'image'
    ? [t('다크 모드 macOS 메뉴바 앱을 위한 미니멀한 아이소메트릭 에너지 크리스탈 아이콘', 'Minimal isometric energy crystal icon for a dark-mode macOS app'), t('서울 야경을 배경으로 한 깔끔한 미래형 개발자 데스크 셋업 일러스트', 'Clean futuristic developer desk setup overlooking Seoul night skyline')]
    : [t('지금 바로 실무에서 쓰기 좋은 AI 에이전트 자동화 아이디어 3가지를 ROI 순으로 정리해줘', 'Rank 3 high-ROI AI agent automations I can ship this week'), t('OpenAI Responses API, Claude Agent SDK, Gemini API의 강점과 최적 조합 아키텍처를 비교해줘', 'Compare strengths of OpenAI Responses API, Claude Agent SDK, and Gemini API')]), [mode, t]);
  const modeTabs = useMemo(() => [
    { id: 'chat' as const, code: '01', icon: MessageSquare, label: t('채팅 · Responses', 'Chat · Responses'), disabled: false },
    { id: 'compare' as const, code: '02', icon: Columns2, label: t('멀티 비교 (병렬)', 'Multi-Compare'), disabled: false },
    { id: 'image' as const, code: '03', icon: ImageIcon, label: t('이미지 생성 (OpenAI)', 'Image Gen'), disabled: readyAccounts.length > 0 && !hasCodexReady },
  ], [t, readyAccounts.length, hasCodexReady]);
  const running = activeRun !== null;

  return (
    <main className="mx-auto max-w-[1320px] space-y-5 px-4 pb-16 pt-5 sm:px-6">
      <section className="bento-card p-4 sm:p-5">
        <div className="flex flex-wrap items-start justify-between gap-3 border-b border-dashed pb-4" style={B_COLOR}>
          <div>
            <div className="flex flex-wrap items-center gap-2">
              <HardwareLed tone="signal" size="sm" />
              <span className="te-label">{t('03 · API 크레딧 라우터', '03 · API CREDIT ROUTER')}</span>
              <ToneChip tone="ok"><ShieldCheck className="h-3 w-3" aria-hidden />{t('macOS 키체인', 'macOS Keychain')}</ToneChip>
            </div>
            <h1 className="mt-1.5 flex items-center gap-2 text-[15px] font-semibold tracking-tight">
              <Sparkles className="h-4 w-4 shrink-0" style={INK} aria-hidden />
              <span>{t('API 크레딧 스튜디오 · 로컬 자동 로테이션', 'API Credit Studio · Local Auto-Router')}</span>
            </h1>
            <p className="mt-1 text-xs leading-relaxed" style={SECONDARY}>{t('만료 임박한 무료 API 크레딧부터 우선 소진하고 한도 도달 시 자동 제외·전환합니다. 사용액은 추정치이며 결제 카드가 등록된 조직은 초과분 과금에 주의하세요.', 'Burns soonest-expiring monthly API credits first and pauses accounts at allowance/exhaustion. Spend is estimated — check provider billing if a card is on file.')}</p>
          </div>
          <div className="flex flex-wrap items-center gap-1.5">
            <button type="button" onClick={() => void handleDiscoverLocalKeys()} disabled={discoveringKeys} className={C_HDR_BTN}
              title={t('환경변수 및 셸 설정(~/.zshrc 등)의 API 키를 자동 감지해 macOS Keychain에 등록합니다', 'Scan env vars & shell profiles (~/.zshrc, etc.) and auto-import valid API keys into Keychain')}>
              {discoveringKeys ? <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden /> : <Radar className="h-3.5 w-3.5" aria-hidden />}{t('로컬 키 자동 감지', 'Auto-detect local keys')}
            </button>
            {onOpenSessions && (
              <button type="button" onClick={onOpenSessions} className={C_HDR_BTN}>
                <Terminal className="h-3.5 w-3.5" aria-hidden />{t('Claude 통합 세션 API 모드 →', 'Claude Sessions API mode →')}
              </button>
            )}
            <button type="button" onClick={() => void handleRefreshAllCredits()} disabled={refreshing || syncingAllBalances} className={C_HDR_BTN}>
              <RefreshCw className={`h-3.5 w-3.5 ${refreshing || syncingAllBalances ? 'animate-spin' : ''}`} aria-hidden />{t('잔액 새로고침', 'Refresh')}
            </button>
          </div>
        </div>

        {balanceNotice && !balanceNotice.retry && (
          <p role="status" className="mt-3 text-xs text-[var(--warn-ink)]">{balanceNotice.message}</p>
        )}
        {/* 4-Column Recessed Telemetry Strip */}
        <div className="mt-4 grid grid-cols-2 gap-2.5 sm:grid-cols-4">
          {[
            { code: 'POOL', label: t('월간 크레딧 풀', 'Monthly credit pool'), value: status ? `${fmtUsd(status.total_monthly_allowance_usd)}/${t('월', 'mo')}` : '—', sub: t(`총 ${accounts.length}개 대상 계정`, `${accounts.length} eligible accounts`) },
            { code: 'READY', label: t('바로 사용 가능 (Keychain)', 'Ready to spend'), value: status ? fmtUsd(status.total_remaining_ready_usd) : '—', color: (status?.ready_key_count ?? 0) > 0 ? 'var(--ok-ink)' : 'var(--ink)', sub: t(`활성 키 ${status?.ready_key_count ?? 0}개`, `${status?.ready_key_count ?? 0} active key(s)`) },
            { code: 'BURNED', label: kpiStats.liveCount > 0 ? t('이번 주기 소진 (실제+추정)', 'Burned this cycle (live+est.)') : t('이번 주기 추정 소진', 'Est. burned this cycle'), value: status ? fmtUsd(status.total_spent_usd, true) : '—', sub: kpiStats.liveCount > 0 ? t(`실제 동기화 ${kpiStats.liveCount}개 · 로컬 ${kpiStats.callCount}건`, `${kpiStats.liveCount} live synced · ${kpiStats.callCount} local calls`) : t(`호출 ${kpiStats.callCount}건 집계`, `${kpiStats.callCount} tracked calls`) },
          ].map((kpi) => (
            <div key={kpi.code} className="te-well rounded-[8px] px-3.5 py-2.5">
              <div className="flex items-center justify-between gap-1.5">
                <span className="truncate text-[11px] font-medium" style={MUTED}>{kpi.label}</span>
                <span className="te-label shrink-0">{kpi.code}</span>
              </div>
              <div className="te-readout mt-1 text-xl wrap-anywhere" style={kpi.color ? { color: kpi.color } : undefined}>{kpi.value}</div>
              <div className="mt-0.5 font-mono-num text-[11px]" style={MUTED}>{kpi.sub}</div>
            </div>
          ))}
          <div className="te-well rounded-[8px] px-3.5 py-2.5">
            <div className="flex items-center justify-between gap-1.5">
              <span className="truncate text-[11px] font-medium" style={MUTED}>{t('로컬 통합 프록시', 'Local proxy URL')}</span>
              <span className="te-label shrink-0">127.0.0.1</span>
            </div>
            <div className="mt-1.5 flex items-center justify-between gap-1.5">
              <code className="truncate font-mono text-[11.5px] font-semibold">{openaiProxyUrl.replace(/^https?:\/\//, '')}</code>
              <CopyBtn text={openaiProxyUrl} ko={ko} onError={handleCopyError} iconCls="h-2.5 w-2.5" className="te-key inline-flex shrink-0 cursor-pointer items-center gap-0.5 rounded-[5px] px-1.5 py-0.5 text-[11px] font-semibold" />
            </div>
            <div className="mt-1 text-[11px]" style={MUTED}>{t('토큰 인증 · 자동 페일오버', 'Token-authenticated · failover')}</div>
          </div>
        </div>

        <div className="mt-5">
          <div className="mb-2.5 flex items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <span className="te-label">{t('금고', 'VAULT')}</span>
              <h2 className="text-xs font-semibold" style={SECONDARY}>{t('계정별 API 키 금고 · 소진 우선순위 (만료 임박 순)', 'Account API Key Vault · Burn Priority (Soonest Expiry First)')}</h2>
            </div>
            {loading && <Loader2 role="status" aria-label={t('불러오는 중', 'Loading')} className="h-3.5 w-3.5 animate-spin" style={MUTED} />}
          </div>
          {balanceNotice?.retry && (
            <div data-tone="warn" className="te-chip flex flex-wrap items-center justify-between gap-2 rounded-[7px] border px-3.5 py-3 text-xs">
              <span>{balanceNotice.message}</span>
              <button type="button" onClick={() => void loadStatus(false, true)} className="te-key cursor-pointer rounded-[6px] px-2.5 py-1 text-[11px] font-semibold" style={WARN_KEY}>{t('다시 시도', 'Retry')}</button>
            </div>
          )}
          <div className="grid grid-cols-1 gap-2.5 md:grid-cols-2 lg:grid-cols-3">
            {accounts.map((acc) => (
              <AccountCard key={acc.account_id} acc={acc} lang={lang} privacy={privacy} presentationMode={presentationMode}
                isPinned={apiCreditPins !== undefined ? apiCreditPins[acc.provider] === acc.account_id : status?.active_api_accounts?.[acc.provider] === acc.account_id || Boolean(acc.is_active_api_credit)}
                pinBusy={apiPinBusyId === acc.account_id || localPinBusyIds.has(acc.account_id)}
                syncingBalance={syncingBalanceIds.has(acc.account_id)} canNativeWebBalanceSync={canNativeWebBalanceSync}
                installedBrowsers={installedBrowsers} actions={cardActions} />
            ))}
          </div>
        </div>
      </section>

      <section className="bento-card p-4 sm:p-5">
        <div className="flex flex-wrap items-center justify-between gap-2.5 border-b border-dashed pb-3.5" style={B_COLOR}>
          <SegmentedControl<StudioMode> ariaLabel={t('실행 모드', 'Studio mode')} value={mode} onChange={setMode}
            options={modeTabs.map(({ id, code, icon: Icon, label, disabled }) => ({
              id, disabled, title: disabled ? t('OpenAI API 키 등록 필요', 'Requires an OpenAI API key') : undefined,
              label: <><span className="font-mono-num opacity-75">{code}</span><Icon className="size-3.5" />{label}</>,
            }))} />

          <div className="flex min-w-0 max-w-full flex-wrap items-center gap-2 text-xs">
            {mode === 'chat' && (
              <>
                <select aria-label={t('라우팅 계정', 'Routing account')} value={selectedRoute} onChange={(e) => setSelectedRoute(e.target.value)} className={`${C_SEL} font-medium`} style={SUBTLE_CTRL}>
                  <option value="auto">{t('자동 (고정 우선 · 만료 임박 순)', 'Auto (pinned first · soonest expiry)')}</option>
                  {PROVIDERS.map((p) => readyByProvider[p] > 0 && <option key={`provider:${p}`} value={`provider:${p}`}>{providerMeta(p).name} ({t(`자동 · ${readyByProvider[p]}계정`, `auto · ${readyByProvider[p]}`)})</option>)}
                  {readyAccounts.map((a) => <option key={a.account_id} value={a.account_id}>{a.provider_name} · {a.tier_label} ({maskIdentity(a.label, privacy)})</option>)}
                </select>
                <select aria-label={t('모델 선택', 'Model')} value={selectedModel} onChange={(e) => setSelectedModel(e.target.value)} className={`${C_SEL} font-mono text-[11.5px]`} style={SUBTLE_CTRL}>
                  <option value="">{t('기본 권장 모델', 'Default model')}</option>
                  {modelChoices.map((m) => <option key={m} value={m}>{m}</option>)}
                </select>
                <button type="button" onClick={() => setWebSearch((v) => !v)} aria-pressed={searchOn} disabled={searchDisabled} title={searchTitle}
                  className="te-key inline-flex cursor-pointer items-center gap-1 rounded-[6px] px-2.5 py-1.5 text-xs font-medium disabled:cursor-not-allowed disabled:opacity-40"
                  style={searchOn ? OK_KEY : undefined}>
                  <Globe className="h-3.5 w-3.5" />{t('웹 검색', 'Web search')}
                </button>
              </>
            )}
            {mode === 'compare' && (
              <div className="flex items-center gap-1.5">
                {PROVIDERS.map((p) => {
                  const hasKey = readyByProvider[p] > 0; const on = compareProviders.includes(p) && hasKey; const meta = providerMeta(p);
                  return (
                    <button key={p} type="button" disabled={!hasKey} aria-pressed={on}
                      onClick={() => setCompareProviders((prev) => (prev.includes(p) ? prev.filter((x) => x !== p) : [...prev, p]))}
                      className={on
                        ? 'te-key-primary inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 py-1.5 text-xs font-semibold disabled:cursor-not-allowed disabled:opacity-40'
                        : 'te-key inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 py-1.5 text-xs font-medium disabled:cursor-not-allowed disabled:opacity-40'}
                      style={on ? undefined : MUTED_KEY}>
                      <HardwareLed tone="custom" color={on && p === 'codex' ? 'var(--btn-primary-ink)' : meta.dotColor} size="xs" />{meta.short}
                    </button>
                  );
                })}
                <button type="button" onClick={() => setWebSearch((v) => !v)} aria-pressed={searchOn} disabled={searchDisabled} title={searchTitle}
                  className="te-key inline-flex cursor-pointer items-center gap-1 rounded-[6px] px-2 py-1.5 text-xs font-medium disabled:cursor-not-allowed disabled:opacity-40" style={searchOn ? OK_KEY : undefined}>
                  <Globe className="h-3.5 w-3.5" />{t('웹 검색', 'Web')}
                </button>
              </div>
            )}
            {mode === 'image' && (
              <>
                <select aria-label={t('이미지 크기', 'Image size')} value={imageSize} onChange={(e) => setImageSize(e.target.value as ImageSize)} className={`${C_SEL} font-mono`} style={SUBTLE_CTRL}>
                  {IMAGE_SIZES.map(([id, label]) => <option key={id} value={id}>{label}</option>)}
                </select>
                <select aria-label={t('이미지 품질', 'Image quality')} value={imageQuality} onChange={(e) => setImageQuality(e.target.value as ImageQuality)} className={C_SEL} style={SUBTLE_CTRL}>
                  {IMAGE_QUALITIES.map(([id, k, e]) => <option key={id} value={id}>{t(k, e)} (~${imagePrice(id, imageSize)})</option>)}
                </select>
              </>
            )}
            {mode !== 'image' && (
              <button type="button" aria-pressed={showSystem} onClick={() => setShowSystem((v) => !v)}
                className="te-key cursor-pointer rounded-[6px] px-2.5 py-1.5 text-[11px] font-medium" style={showSystem || system.value.trim() ? OK_KEY : MUTED_KEY}>
                {t('시스템 지시', 'System')}{system.value.trim() ? ' •' : ''}
              </button>
            )}
            {!maskConversation && turns.length > 0 && (
              <button type="button" onClick={() => setTurns([])} className="te-key inline-flex cursor-pointer items-center gap-1 rounded-[6px] px-2 py-1.5 text-[11px] font-medium" style={MUTED_KEY}>
                <RotateCcw className="h-3 w-3" />{t('비우기', 'Clear')}
              </button>
            )}
          </div>
        </div>

        {showSystem && mode !== 'image' && (
          <div className="mt-3">
            <input type="text" {...system} onChange={(e) => setSystemPrompt(e.target.value)}
              placeholder={t('시스템 프롬프트 (선택 사항)', 'Optional system instructions')}
              className="w-full rounded-[7px] border px-3 py-2 text-xs outline-none" style={SUBTLE_CTRL} />
          </div>
        )}

        <div className="mt-4 space-y-4">
          {maskConversation ? (
            <p className="te-well rounded-[9px] px-4 py-8 text-center text-xs" style={SECONDARY}>{presentationMode
              ? t('데모 모드에서는 대화와 입력 내용이 숨겨집니다.', 'Conversation and drafts are hidden in demo mode.')
              : t('대화를 보고 입력하려면 프라이버시 모드를 꺼 주세요.', 'Turn off privacy mode to view and edit this conversation.')}</p>
          ) : turns.length === 0 && !activeRun ? (
            <div className="te-well rounded-[9px] border-dashed px-4 py-8 text-center">
              {readyAccounts.length === 0 ? (
                <div className="mx-auto max-w-md space-y-2">
                  <div className="mx-auto flex h-9 w-9 items-center justify-center rounded-[7px] border" style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border-strong)' }}>
                    <KeyRound className="h-4.5 w-4.5" style={MUTED} />
                  </div>
                  <p className="text-sm font-semibold">{t('위 카드에서 계정에 맞는 브라우저를 골라 [발급 열기] 후 API 키를 붙여넣으세요', 'Pick each account’s browser above, click Open, and paste its API key')}</p>
                  <p className="text-xs leading-relaxed" style={SECONDARY}>{t('계정마다 사용하는 브라우저(Firefox·Comet·Chrome·Safari·Brave 등)를 선택해 열고 키를 붙여넣으면 자동 검증 후 macOS Keychain에 저장됩니다.', 'Choose the browser signed into each account (Firefox, Comet, Chrome, Safari, Brave, etc.), open the key page, or copy its URL, then paste directly into the matching card.')}</p>
                </div>
              ) : (
                <div className="space-y-3">
                  <p className="font-mono text-xs font-medium" style={SECONDARY}>{t(`지금 바로 무료 크레딧(${fmtUsd(status?.total_remaining_ready_usd ?? 0)} 남음)으로 실행해 보세요`, `Ready to run with ${fmtUsd(status?.total_remaining_ready_usd ?? 0)} in free API credits`)}</p>
                  <div className="mx-auto grid max-w-2xl grid-cols-1 gap-2 sm:grid-cols-2">
                    {quickPrompts.map((q, i) => (
                      <button key={i} type="button" onClick={() => void handleRun(q)} disabled={running}
                        className="te-key cursor-pointer rounded-[7px] px-3 py-2 text-left text-xs leading-snug disabled:opacity-50">
                        <span className="te-label block">{t('예시', 'PRESET')} 0{i + 1}</span>
                        <span className="mt-0.5 block font-medium" style={INK}>{q}</span>
                      </button>
                    ))}
                  </div>
                </div>
              )}
            </div>
          ) : (
            <div className="max-h-[540px] space-y-4 overflow-y-auto pr-1">
              {turns.map((turn) => <TurnRow key={turn.id} turn={turn} ko={ko} privacy={privacy} onDownloadImage={handleDownloadImage} onCopyError={handleCopyError} />)}
              {activeRun && <ActiveTurn run={activeRun} ko={ko} />}
              <div ref={transcriptEndRef} />
            </div>
          )}
          <PromptComposer ko={ko} mode={mode} running={running} masked={maskConversation} readyCount={readyAccounts.length} hasCodexReady={hasCodexReady} compareCount={activeCompareProviders.length} onSubmit={handleRun} onAbort={handleAbort} />
        </div>
      </section>

      <section className="grid grid-cols-1 gap-4 lg:grid-cols-5">
        <ProxySnippetsCard ko={ko} privacy={privacy} openaiProxyUrl={openaiProxyUrl} anthropicProxyUrl={anthropicProxyUrl} proxyToken={presentationMode ? undefined : status?.proxy_token} onCopyError={handleCopyError} />
        <RecentCallsCard calls={recentCalls} ko={ko} privacy={privacy} />
      </section>
    </main>
  );
}
