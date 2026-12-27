import { memo, useEffect, useId, useMemo, useState, useSyncExternalStore } from 'react';
import { Activity, ArrowLeftRight, ChevronDown, Clock3, ExternalLink, Layers3, Play, Plus, Radar, RotateCcw, SlidersHorizontal } from 'lucide-react';
import type { BurnRecommendation, ProtectedCapacityPolicy, ProviderKind, PublicAccount, QuotaWindow } from '../types';
import { TEXT, tr, type Lang } from '../i18n';
import {
  formatCountdown, formatTokens, is5hSessionWindow, isAggregateWeeklyWindow, isAuthError, isWindowResetElapsed,
  maskIdentity, providerMeta, resolveSession5hMode, useNow,
} from '../utils';
import type { AdvisorHeroProps } from './AdvisorHero';
import { canStartTimer, useAccountTimer } from './AccountCard';
import { HardwareLed, LedMeter, ToneChip } from './InstrumentPrimitives';

export const CHANNELS = ['codex', 'claude', 'antigravity'] as const;
export const channelNumber = (provider: ProviderKind) => '0' + (1 + CHANNELS.indexOf(provider));

export function channelAliases(accounts: PublicAccount[]) {
  const counts = { codex: 0, claude: 0, antigravity: 0 };
  return new Map(accounts.map(({ id, provider }) => {
    let n = ++counts[provider], suffix = '';
    while (n > 0) {
      suffix = String.fromCharCode(65 + (n - 1) % 26) + suffix;
      n = Math.floor((n - 1) / 26);
    }
    return [id, `CH-${channelNumber(provider)}${suffix}`];
  }));
}

// Backward-compatible dashboard: share just the playhead when the parent doesn't own it.
let playhead: number | null = null;
const listeners = new Set<() => void>();
function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}
export function setPlayhead(value: number | null) {
  if (value === playhead) return;
  playhead = value;
  listeners.forEach(notify => notify());
}
export function usePlayhead(controlled?: number | null) {
  const value = useSyncExternalStore(subscribe, () => controlled === undefined ? playhead : controlled);
  return Math.max(0, value ?? 0);
}
export const offsetLabel = (mins: number) => `+${Math.floor(mins / 60)}h ${mins % 60}m`;
export const percent = (n: number | null) => n == null ? '—' : n > 0 && n < 1 ? '<1%' : `${Math.round(n)}%`;

function quotaWindow(window: QuotaWindow | undefined, fallback: number | null | undefined, duration: number, refills: boolean) {
  const raw = window?.remaining_percent ?? fallback;
  const resetsAt = window?.resets_at ? Date.parse(window.resets_at) : NaN;
  return {
    pct: raw == null ? null : Math.max(0, Math.min(100, raw)),
    reset: Number.isFinite(resetsAt) ? resetsAt : null,
    duration: (window?.window_seconds || duration) * 1000,
    refills,
  };
}

export function accountQuota(account: PublicAccount, rec?: BurnRecommendation, now?: number) {
  const weeklyOnly = (rec?.session_5h_mode ?? resolveSession5hMode(account)) === 'weekly_only';
  const sessions = weeklyOnly ? [] : account.windows.filter(is5hSessionWindow);
  const weeks = account.windows.filter(isAggregateWeeklyWindow);
  // Keep the two windows in the same Antigravity pool, matching the advisor's order.
  if (account.provider === 'antigravity' && (sessions.length > 1 || weeks.length > 1)) {
    const pools = [/gemini/i, /claude|3p/i].map(pattern => ({
      session: sessions.find(w => pattern.test(`${w.id} ${w.label}`)),
      week: weeks.find(w => pattern.test(`${w.id} ${w.label}`)),
    })).filter(pool => pool.session || pool.week);
    const refills = !isAuthError(account.last_error);
    const remaining = (w: QuotaWindow) => refills && now != null && isWindowResetElapsed(w, now) ? 100 : w.remaining_percent;
    const isDepleted = (p: typeof pools[number]) =>
      [p.session, p.week].some(w => w != null && (remaining(w) ?? Infinity) <= 1);
    const hasKnownRoom = (p: typeof pools[number]) =>
      !isDepleted(p) && [p.session, p.week].some(w => w != null && (remaining(w) ?? 0) > 1);
    const pool = pools.find(hasKnownRoom) ?? pools.find(p => !isDepleted(p)) ?? pools[0];
    if (pool) {
      return makeQuota(account, rec, weeklyOnly, pool.session, pool.week);
    }
  }
  return makeQuota(account, rec, weeklyOnly, sessions[0], weeks[0]);
}

function makeQuota(account: PublicAccount, rec: BurnRecommendation | undefined, weeklyOnly: boolean, session?: QuotaWindow, week?: QuotaWindow) {
  const end = account.next_renewal_iso ?? account.billing.next_renewal_date;
  const cutoff = !account.billing.auto_renew && end
    ? Date.parse(/^\d{4}-\d{2}-\d{2}$/.test(end) ? end + 'T23:59:59.999' : end) : Infinity;
  // No sync can confirm a refill for a login that stopped working, so its last known numbers stand (as in the advisor).
  const refills = !isAuthError(account.last_error);
  return {
    weeklyOnly, cutoff, enabled: account.enabled,
    five: quotaWindow(session, weeklyOnly ? null : rec?.session_remaining, 5 * 3600, refills),
    week: quotaWindow(week, rec?.weekly_remaining, 7 * 86400, refills),
  };
}

type Quota = ReturnType<typeof accountQuota>;
type Meter = Quota['week'];
const recovered = (meter: Meter, at: number) => meter.refills && meter.reset != null && meter.reset <= at;

// Project only announced windows. No assumed usage, repeated 5h starts or banked redemption.
export function projectQuota(quota: Quota, now: number, at = now) {
  const closed = at >= quota.cutoff;
  const remaining = (meter: Meter) => closed ? 0 : recovered(meter, at) ? 100 : meter.pct;
  const five = quota.weeklyOnly ? null : remaining(quota.five);
  const week = remaining(quota.week);
  const available = !quota.enabled ? null : five == null ? week : week == null ? five : Math.min(five, week);
  return { five, week, available, closed };
}

const protection = (policy: ProtectedCapacityPolicy | undefined, at: number) =>
  !policy || (policy.protected_until && Date.parse(policy.protected_until) <= at)
    ? 0 : Math.min(80, Math.max(0, policy.protected_pct));

const keyStyle = 'inline-flex items-center justify-center gap-1 cursor-pointer rounded-[5px] px-2 py-1 text-[11px] font-semibold disabled:cursor-not-allowed disabled:opacity-50';
const key = 'te-key ' + keyStyle;
const signalKey = 'te-key-signal ' + keyStyle;

function WindowMeter({ label, meter, value, provider, now, at, reserved, lang }: {
  label: '5H' | '7D'; meter?: Meter; value: number | null; provider: ProviderKind;
  now: number; at: number; reserved: number; lang: Lang;
}) {
  const t = tr(lang);
  const reset = meter?.reset;
  const resetIn = reset != null ? reset - at : 0;
  const pin = meter && resetIn > 0 ? Math.min(100, resetIn / meter.duration * 100) : null;
  const countdown = meter && recovered(meter, at) ? t(recovered(meter, now) ? '충전됨' : '충전 예상', 'Refilled')
    : reset != null && resetIn > 0 ? formatCountdown(new Date(reset).toISOString(), lang, at)
    : label === '5H' && value != null && value >= 99 ? t('대기', 'Idle') : '—';
  return (
    <div title={pin != null ? t(`권장 잔여선 ${percent(pin)}`, `Pace target ${percent(pin)}`) : undefined}>
      <div className="flex items-center gap-1.5 font-mono-num text-[11px] text-(--ink-on-well)">
        <span className="font-bold tracking-wide">{label}</span>
        <span className="ml-auto inline-flex items-center gap-1">{resetIn > 0 && <Clock3 className="size-3" />}{countdown}</span>
        <strong className="min-w-9 text-right text-xs text-(--ink)">{percent(value)}</strong>
      </div>
      <LedMeter pct={value} provider={provider} pacePin={pin} protectedPct={value != null ? reserved : 0}
        segments={20} height="md" glow={(value ?? 0) > 40} />
    </div>
  );
}

function mixerBase(accounts: PublicAccount[], recommendations: BurnRecommendation[], now: number, privacy: boolean, presentationMode?: boolean) {
  const aliases = presentationMode ? channelAliases(accounts) : undefined;
  const ranked = new Map(recommendations.map((rec, index) => [rec.account_id, { rec, index }]));
  return accounts.map(account => {
    const { rec, index = Infinity } = ranked.get(account.id) ?? {};
    const name = aliases ? aliases.get(account.id)! : maskIdentity(account.label, privacy);
    return { account, rec, index, quota: accountQuota(account, rec, now), name };
  });
}

function mixerRows(base: ReturnType<typeof mixerBase>, policies: ProtectedCapacityPolicy[], now: number, at: number) {
  return base.map(({ account, rec, index, quota, name }) => {
    const projection = projectQuota(quota, now, at);
    const { available, closed } = projection;
    const policy = policies.find(p => p.provider === account.provider);
    const reserved = protection(policy, at);
    const reserveBase = projection.week ?? projection.five;
    const eligible = reserveBase == null ? null : Math.max(0, reserveBase - reserved);
    const restored = recovered(quota.week, at) || recovered(quota.five, at);
    const usable = account.enabled && !closed && (available == null ? reserved === 0 : available > 1 && (eligible == null || eligible > 0));
    return { account, rec, index, quota, ...projection, name, eligible,
      candidate: usable && (!!rec || (restored && available != null)) };
  });
}

type Row = ReturnType<typeof mixerRows>[number];

// Two unranked rows give Infinity - Infinity = NaN, which is falsy and falls through to burn score.
const byAdvisor = (a: Row, b: Row) => a.index - b.index || b.account.burn_score - a.account.burn_score;
const windowsText = (row: Row) => `${row.quota.weeklyOnly ? '' : `5H ${percent(row.five)} · `}7D ${percent(row.week)}`;

// Display only: the account in use leads, then the advisor's picks, then the rest.
function channelView(rows: Row[], ranked: Row[]): { focus?: Row; top?: Row; order: Row[] } {
  // Duplicate Codex logins can all be active. Show the tightest enabled, open one; unknown capacity goes last.
  const active: Row | undefined = rows.filter(row => row.account.is_active_local).sort((a, b) =>
    Number(b.account.enabled) - Number(a.account.enabled) || Number(a.closed) - Number(b.closed)
    || (a.available ?? Infinity) - (b.available ?? Infinity))[0];
  const own = ranked.filter(row => rows.includes(row));
  const top: Row | undefined = own[0];
  const focus: Row | undefined = active ?? top ?? rows.find(row => row.account.enabled) ?? rows[0];
  return { focus, top, order: focus ? [...new Set([focus, ...own, ...rows])] : [] };
}

function AccountLine({ row, next, props, now }: { row: Row; next: boolean; props: AdvisorHeroProps; now: number }) {
  const { account, name, rec, eligible } = row;
  const { lang, activatingId, onActivateCodex, onActivateClaude, onActivateAntigravity, onOpenClaudeApp, onOpenUsage } = props;
  const t = tr(lang);
  const activate = { codex: onActivateCodex, claude: onActivateClaude, antigravity: onActivateAntigravity }[account.provider];
  const timer = useAccountTimer(account.id);
  const days = account.renewal_days_left;
  return (
    <li className="flex flex-wrap items-center justify-between gap-2 py-2 text-[11px]">
      <div className="flex min-w-0 flex-wrap items-center gap-1.5">
        <button type="button" className="max-w-full cursor-pointer truncate text-xs font-bold hover:underline" onClick={() => props.onSelectAccount(account.id)}>{name}</button>
        {account.is_active_local && <ToneChip tone="ok"><HardwareLed tone="ok" size="xs" />{t('활성', 'ACTIVE')}</ToneChip>}
        {!account.enabled && <ToneChip tone="muted">{t('비활성', 'Disabled')}</ToneChip>}
        <span className="font-mono-num text-(--ink-secondary)">{windowsText(row)} · {t('가용', 'Eligible')} {percent(eligible)}</span>
        {rec && !props.presentationMode && <span className="text-(--ink-secondary)">{rec.tier_label}</span>}
        {days != null && days <= 14 && (
          <ToneChip tone={account.billing.auto_renew ? 'muted' : 'danger'}>
            {account.billing.auto_renew ? t('갱신', 'Renews') : t('종료', 'Ends')} D-{Math.max(0, days)}
          </ToneChip>
        )}
        {account.banked_resets.length > 0 && (
          <ToneChip tone={account.banked_resets.some(r => r.cutoff_by_subscription) ? 'warn' : 'muted'}>
            {t('리셋권', 'Resets')} ×{account.banked_resets.length}
          </ToneChip>
        )}
      </div>
      <div className="flex flex-wrap gap-1.5">
        {activate && account.enabled && account.has_credentials && !account.is_active_local && (
          <button type="button" className={next ? signalKey : key} disabled={!!activatingId}
            aria-label={t(`${name} 계정으로 전환`, `Switch to ${name}`)} onClick={() => activate(account)}>
            <ArrowLeftRight className="size-3" />{activatingId === account.id ? t('전환 중', 'Switching') : t('전환', 'Switch')}
          </button>
        )}
        {timer && account.windows.filter(w => canStartTimer(account, w, now)).map(w => (
          <button type="button" key={w.id} className={key} disabled={timer.starting.split('\0').includes(w.id)}
            title={t('최소 요청으로 5시간 타이머 시동', 'Send a minimal request to start the 5h timer')}
            onClick={() => timer.start(account, w.id)}>
            <Play className="size-3" />{t('5h 시동', 'Start 5h')}{account.provider === 'antigravity' && !props.presentationMode && ` · ${w.label}`}
          </button>
        ))}
        {onOpenUsage && <button type="button" className={key} onClick={() => onOpenUsage(account)}>{t('사용량', 'Usage')}<ExternalLink className="size-3" /></button>}
        {account.provider === 'claude' && onOpenClaudeApp && <button type="button" className={key} onClick={() => onOpenClaudeApp(account)}>{t('Claude 앱', 'Claude app')}</button>}
      </div>
    </li>
  );
}

function Channel({ provider, rows, focus, top, next, expanded, onExpand, panelId, reserved, adjust, saving, previewing, lang, now, at }: {
  provider: ProviderKind; rows: Row[]; focus?: Row; top?: Row; next: boolean; expanded: boolean; onExpand: () => void; panelId: string;
  reserved: number; adjust: (amount: number) => void; saving: boolean; previewing: boolean; lang: Lang; now: number; at: number;
}) {
  const t = tr(lang);
  const { name } = providerMeta(provider);
  const other = top && top !== focus && (next || !top.account.is_active_local) ? top : undefined;
  const running = rows.filter(row => row.account.enabled && !row.closed && (row.quota.five.reset ?? 0) > at).length;
  const state = !focus ? t('미연결', 'Offline') : !focus.account.enabled ? t('비활성', 'Disabled')
    : focus.closed ? t('종료', 'Ended')
    // Eligible follows the weekly window, so say when an empty 5h window is what blocks the account.
    : focus.available != null && focus.available <= 1
      ? (focus.week ?? 0) > 1 ? t('5H 소진', '5H depleted') : t('소진', 'Depleted')
    : focus.eligible == null ? t('측정 중', 'Measuring') : '';
  const status = [state, focus?.name].filter(Boolean).join(' · ');
  const hide5h = Boolean(focus?.quota.weeklyOnly);
  return (
    <article className="te-mixer-channel flex flex-col" data-provider={provider} data-next={next} data-expanded={expanded}>
      <button type="button" className="block w-full cursor-pointer rounded-t-[6px] px-3 pt-3 pb-2.5 text-left"
        onClick={onExpand} aria-expanded={expanded} aria-controls={panelId}>
        <span className="flex items-center gap-1.5 font-mono-num text-xs font-bold tracking-wide">
          <span className="text-(--ink-muted)">{channelNumber(provider)}</span>
          <span aria-hidden="true" className="te-provider-mark" />
          <span>{name.toUpperCase()}</span>
          <span className="ml-auto inline-flex items-center gap-1 text-[11px] text-(--ink-secondary)">
            {rows.length}<ChevronDown className={`size-3.5 ${expanded ? 'rotate-180' : ''}`} />
          </span>
        </span>
        <span className="mt-2 flex min-h-5 items-center gap-1 font-mono-num text-[11px]">
          {focus?.account.is_active_local && <ToneChip tone="ok" title={focus.name}><HardwareLed tone="ok" size="xs" />{t('활성', 'ACTIVE')}</ToneChip>}
          {running > 0 && <span className="inline-flex items-center gap-1 font-semibold text-(--ink-on-well)" title={t('실행 중인 5시간 타이머', 'Running 5h timers')}>
            <Activity className="size-3.5" /><span className="te-run-label">{t('실행 중', 'RUN')}</span> {running}
          </span>}
          {!running && !focus?.account.is_active_local && <span className="te-label">{rows.length ? t('대기', 'STANDBY') : t('비어 있음', 'EMPTY')}</span>}
          {next && !other && <ToneChip tone="signal" className="ml-auto">▶ {t('다음', 'NEXT')}</ToneChip>}
        </span>
        <span className="mt-2.5 flex items-end justify-between gap-1.5">
          <span className="min-w-0">
            <span className="te-label block">{t('가용 잔여', 'Eligible')}</span>
            <span className="block truncate text-[11px] font-medium text-(--ink-secondary)">{status}</span>
          </span>
          <strong className="te-readout shrink-0 text-[28px]">{percent(focus?.eligible ?? null)}</strong>
        </span>
        {other && <span className="mt-1.5 flex items-center gap-1 font-mono-num text-[11px] text-(--ink-secondary)">
          {next ? <ToneChip tone="signal" className="shrink-0">▶ {t('다음', 'NEXT')}</ToneChip> : <span className="te-label shrink-0">{t('추천', 'Top')}</span>}
          {at === now && Number.isFinite(other.index) && <span>#{other.index + 1}</span>}
          <span className="min-w-0 truncate">{other.name}</span>
          <strong className="ml-auto shrink-0 text-(--ink)">{percent(other.eligible)}</strong>
        </span>}
      </button>
      <div className="te-well mx-2.5 flex flex-1 flex-col justify-center space-y-2.5 px-2.5 pt-2 pb-3" data-single={hide5h || undefined}>
        {!hide5h && (
          <WindowMeter label="5H" meter={focus?.quota.five} value={focus?.five ?? null}
            provider={provider} now={now} at={at} reserved={reserved} lang={lang} />
        )}
        <WindowMeter label="7D" meter={focus?.quota.week} value={focus?.week ?? null}
          provider={provider} now={now} at={at} reserved={reserved} lang={lang} />
      </div>
      <div className="mx-2.5 flex flex-wrap items-center justify-between gap-1 py-2.5">
        <span className="te-label inline-flex items-center gap-1"><i aria-hidden className="te-hatch-key" />{t('보호', 'Protected')}</span>
        <div className="flex items-center font-mono-num" role="group" aria-label={t(`${name} 보호 용량`, `${name} protected capacity`)}>
          <button type="button" className={key} aria-label={t(`${name} 보호 5% 감소`, `Decrease ${name} protection by 5%`)}
            disabled={reserved <= 0 || saving || previewing} onClick={() => adjust(reserved - 5)}>−</button>
          <output className="w-10 text-center text-xs font-bold">{reserved}%</output>
          <button type="button" className={key} aria-label={t(`${name} 보호 5% 증가`, `Increase ${name} protection by 5%`)}
            disabled={reserved >= 80 || saving || previewing} onClick={() => adjust(reserved + 5)}>+</button>
        </div>
      </div>
    </article>
  );
}

export const ThreeChannelMixer = memo(function ThreeChannelMixer(props: AdvisorHeroProps) {
  const { lang, accounts, recommendations, onDiscover, onAddAccount, onJumpToValue, onOpenRelay,
    activeRunningCount, pendingApprovalsCount, protectedCapacity, onUpdateProtectedCapacity } = props;
  const t = tr(lang);
  const txt = TEXT[lang];
  const panelId = useId();
  const [expanded, setExpanded] = useState<ProviderKind | null>(null);
  const [draft, setDraft] = useState<ProtectedCapacityPolicy[] | null>(null);
  const [saving, setSaving] = useState(false);
  const [failed, setFailed] = useState(false);
  const now = useNow(60_000);
  const offset = usePlayhead(props.previewOffsetMins);
  const at = now + offset * 60_000;
  const fromAdvisor = useMemo(() => CHANNELS.flatMap(provider => {
    const pct = recommendations.find(rec => rec.provider === provider)?.protected_pct;
    return pct ? [{ provider, protected_pct: pct }] : [];
  }), [recommendations]);
  const policies = draft ?? protectedCapacity ?? fromAdvisor;
  useEffect(() => { setDraft(null); }, [protectedCapacity]);

  const adjust = async (provider: ProviderKind, value: number) => {
    if (offset > 0) return;
    const protected_pct = Math.min(80, Math.max(0, Math.round(value / 5) * 5));
    const previous = policies.find(p => p.provider === provider);
    const policy: ProtectedCapacityPolicy = { ...previous, provider, protected_pct };
    if (policy.protected_until && Date.parse(policy.protected_until) <= now) delete policy.protected_until;
    const updated = previous ? policies.map(p => p.provider === provider ? policy : p) : [...policies, policy];
    setFailed(false);
    setDraft(updated);
    if (!onUpdateProtectedCapacity) return;
    setSaving(true);
    try {
      await onUpdateProtectedCapacity(updated);
    } catch {
      setDraft(draft);
      setFailed(true);
    } finally {
      setSaving(false);
    }
  };

  // Live routing keeps advisor order. Re-rank future capacity only after a window changes.
  const base = useMemo(() => mixerBase(accounts, recommendations, now, props.privacy, props.presentationMode),
    [accounts, recommendations, now, props.privacy, props.presentationMode]);
  const rows = useMemo(() => mixerRows(base, policies, now, at), [base, policies, now, at]);
  const changed = offset > 0 && rows.some(({ quota }) => [quota.week, quota.five].some(m => recovered(m, at) && !recovered(m, now)));
  const candidates = rows.filter(row => row.candidate).sort((a, b) =>
    (changed && (b.eligible ?? 0) - (a.eligible ?? 0)) || byAdvisor(a, b));
  const next = candidates[0];
  const views = CHANNELS.map(provider =>
    ({ provider, ...channelView(rows.filter(row => row.account.provider === provider), candidates) }));
  const enabled = rows.filter(row => row.account.enabled);
  const depleted = enabled.length > 0 && enabled.every(row => row.available != null && row.available <= 1);
  const tokens = enabled.reduce((sum, row) => sum + (row.account.token_estimate.total_available_tokens ?? 0), 0);
  const value = enabled.reduce((sum, row) => sum + (row.account.token_estimate.total_available_value_usd ?? 0), 0);
  const resets = enabled.reduce((sum, row) => sum + row.account.banked_resets.length, 0);
  const relay = <>
    <Activity className="size-3.5" />
    {activeRunningCount ?? 0} {t('실행 중', 'running')}
    {!!pendingApprovalsCount && <ToneChip tone="warn">{pendingApprovalsCount} {t('승인 대기', 'pending')}</ToneChip>}
  </>;

  return (
    <section className="bento-hero te-mixer min-w-0 overflow-hidden" aria-label={t('AI 용량 믹서', 'AI capacity mixer')}>
      <header className="flex flex-wrap items-center justify-between gap-2 border-b border-dashed border-(--border) px-3.5 py-2.5">
        <h2 className="inline-flex items-center gap-2 font-mono-num text-xs font-bold tracking-wider">
          <SlidersHorizontal className="size-4" />{t('AI 믹서', 'AI MIXER')} <span className="te-label">{t('/ 3채널', '/ 03 CH')}</span>
        </h2>
        <div className="flex flex-wrap items-center gap-2">
          {!onUpdateProtectedCapacity && <span className="te-label" title={t('보호 비율은 현재 화면에만 적용됩니다.', 'Protected percentages apply to this view only.')}>{t('로컬 미리보기', 'Local limits')}</span>}
          {onOpenRelay ? <button type="button" onClick={onOpenRelay} className={key}>{relay}<span>↗</span></button>
            : (activeRunningCount != null || pendingApprovalsCount != null) && <span className="inline-flex items-center gap-1 text-[11px]">{relay}</span>}
        </div>
      </header>
      {offset > 0 && (
        <div role="status" className="flex flex-wrap items-center gap-2 border-b border-(--signal-border) bg-(--graph-hover) px-3.5 py-2 text-[11px]">
          <ToneChip tone="signal">{offsetLabel(offset)} PREVIEW</ToneChip>
          <span>{t('추가 사용 없이 예정된 충전 반영', 'Scheduled refills with no new usage')}</span>
          <button type="button" className={key + ' ml-auto'} onClick={() => { setPlayhead(null); props.onClearPreview?.(); }}>
            <RotateCcw className="size-3" />{t('현재로 복귀', 'Reset to NOW')}
          </button>
        </div>
      )}
      {failed && <p role="alert" className="px-3.5 pt-2 text-xs text-(--danger-ink)">{t('보호 용량을 저장하지 못해 이전 값으로 복원했습니다.', 'Could not save protection. Previous limits restored.')}</p>}
      <div className="te-mixer-bank grid gap-2 bg-(--surface-subtle)/60 p-2.5">
        {views.map(({ provider, focus, top, order }) => {
          const selected = expanded === provider;
          return (
            <Channel key={provider} provider={provider} rows={order}
              focus={focus} top={top} next={next?.account.provider === provider}
              expanded={selected} onExpand={() => setExpanded(selected ? null : provider)}
              panelId={panelId} reserved={protection(policies.find(p => p.provider === provider), at)}
              adjust={value => void adjust(provider, value)} saving={saving} previewing={offset > 0 || !!props.presentationMode} lang={lang} now={now} at={at} />
          );
        })}
      </div>
      <div id={panelId} hidden={!expanded} className="border-t border-(--border) px-3.5 py-2">
        {expanded && <>
          <div className="flex items-center justify-between gap-2">
            <h3 className="te-label">{providerMeta(expanded).name} / {t('계정', 'Accounts')}</h3>
            <button type="button" className={key} onClick={onAddAccount}><Plus className="size-3" />{txt.addAccount}</button>
          </div>
          <ul className="divide-y divide-dashed divide-(--border)">
            {views.find(view => view.provider === expanded)?.order.map(row => (
              <AccountLine key={row.account.id} row={row} next={next === row} props={props} now={now} />
            ))}
          </ul>
        </>}
      </div>
      {!accounts.length ? (
        <div className="flex flex-wrap items-center gap-2 border-t border-(--border) p-3.5 text-xs">
          <strong className="mr-auto">{t('연결된 계정이 없습니다', 'No accounts connected yet')}</strong>
          <button type="button" onClick={onDiscover} className={key}><Radar className="size-3.5" />{txt.discover}</button>
          <button type="button" onClick={onAddAccount} className={signalKey}><Plus className="size-3.5" />{txt.addAccount}</button>
        </div>
      ) : (
        <div className="border-t border-(--border) px-3.5 py-2.5 text-[11px]">
          {!next && <p role="status" className="mb-2 font-semibold text-(--warn-ink)">
            {depleted ? t('한도 소진 · 다음 충전 대기 중', 'All quotas depleted · waiting for reset')
              : t('현재 추천할 수 있는 계정이 없습니다.', 'No eligible recommendation right now.')}
          </p>}
          <details>
            <summary className="cursor-pointer font-mono-num font-semibold text-(--ink-on-well)">
              {t('포트폴리오', 'PORTFOLIO')} · {enabled.length}/{accounts.length} {t('사용 설정', 'enabled')} · {candidates.length} {t('가용', 'eligible')}
            </summary>
            <div className="mt-2.5 space-y-2 border-t border-dashed border-(--border) pt-2">
              <div className="flex flex-wrap items-center gap-2">
                <span className="te-label">{t('현재', 'NOW')}</span>
                <span className="font-mono-num">{formatTokens(tokens)} tok · {resets} {t('리셋권', 'resets')}</span>
                {value > 0 && <span className="font-mono-num font-semibold">≈ ${value < 10 ? value.toFixed(2) : Math.round(value).toLocaleString()}</span>}
                {onJumpToValue && <button type="button" className={key + ' ml-auto'} onClick={onJumpToValue}><Layers3 className="size-3" />{t('본전 통계', 'Analytics')}</button>}
              </div>
              {next?.rec && !offset && !props.presentationMode && !props.privacy && (
                <p className="text-(--ink-secondary)"><strong>{next.rec.headline}</strong> {next.rec.action_tip} {next.rec.native_app_note}</p>
              )}
              {candidates.map(({ account, eligible, name }) => (
                <button type="button" className="flex w-full cursor-pointer items-center gap-2 text-left hover:underline" key={account.id}
                  onClick={() => props.onSelectAccount(account.id)}>
                  <span className="te-label">{providerMeta(account.provider).short}</span>
                  <span className="truncate">{name}</span>
                  <strong className="ml-auto font-mono-num">{percent(eligible)}</strong>
                </button>
              ))}
            </div>
          </details>
        </div>
      )}
    </section>
  );
});
