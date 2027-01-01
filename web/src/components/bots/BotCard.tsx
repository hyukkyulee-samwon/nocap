import { sourceOfBot } from './chatBot';
import { memo, useCallback, useMemo, type ReactNode } from 'react';
import {
  Clock,
  FolderGit2,
  Gauge,
  History,
  Inbox,
  Loader2,
  Pause,
  Pencil,
  Play,
  ShieldAlert,
  Trash2,
} from 'lucide-react';
import type { Lang } from '../../i18n';
import type { ProtectedCapacityPolicy, ProviderKind, PublicAccount } from '../../types';
import {
  Countdown,
  formatShortDate,
  has5hShape, quotaPool,
  maskIdentity,
  providerMeta,
  RelativeTime,
  useNow,
} from '../../utils';
import {
  botOutcomeLabel,
  botPermissionLabel,
  BOTS_TEXT,
  botsTr,
  botStatusLabel,
  gateDenyDetail,
  gateDenyLabel,
  gateResultLabel,
} from '../../botsI18n';
import { HardwareLed, LedMeter, ToneChip, type Tone } from '../InstrumentPrimitives';
import {
  botDeferredUntil,
  formatAgeSecs,
  formatScheduleSummary,
  maskBotName,
  maskBotPath,
  type BotRunOutcome,
  type BotStatus,
  type BotView,
  type DryRunResponse,
  type GateDecision,
} from './botsTypes';

/** Everything the card reads from an account. A new read must be added here and in BotsView. */
export type BotCardAccount = Pick<PublicAccount, 'id' | 'label' | 'provider' | 'source' | 'enabled' | 'is_active_local'> & { windows: PublicAccount['windows']; weeklyOnly: boolean };

export function botMeterRemaining(account: BotCardAccount, model?: string | null) {
  const { windows } = quotaPool(account, account.weeklyOnly, 1, undefined, model);
  const remaining = (w: PublicAccount['windows'][number]) => w.remaining_percent ?? Infinity;
  const lowest = Math.min(...windows.map(remaining));
  if (lowest <= 1) return lowest;
  if (!windows.length || windows.some(w => w.remaining_percent == null)) return null;
  const weekly = windows.filter(w => !has5hShape(w));
  return weekly.length ? Math.min(...weekly.map(remaining)) : lowest;
}

export interface BotCardProps {
  bot: BotView;
  index: number;
  lang: Lang;
  privacy: boolean;
  presentationMode: boolean;
  accounts: BotCardAccount[];
  protectedCapacity?: ProtectedCapacityPolicy[];
  dryRunResult?: DryRunResponse | null;
  busyAction?: 'run' | 'dry_run' | 'toggle' | 'delete' | null;
  onDryRun: (bot: BotView) => void;
  onRunNow: (bot: BotView) => void;
  onOpenRuns: (bot: BotView) => void;
  onEdit: (bot: BotView) => void;
  onToggleEnabled: (bot: BotView) => void;
  onDelete: (bot: BotView) => void;
  onOpenNeedsYou: (botId: string) => void;
}

function statusLedTone(status: BotStatus): 'signal' | 'ok' | 'warn' | 'danger' | 'idle' {
  switch (status) {
    case 'running':
    case 'needs_you':
      return 'signal';
    case 'idle':
      return 'ok';
    case 'blocked_by_gate':
      return 'warn';
    case 'error':
      return 'danger';
    case 'paused':
      return 'idle';
  }
}

function statusChipTone(status: BotStatus): Tone {
  switch (status) {
    case 'running':
    case 'needs_you':
      return 'signal';
    case 'idle':
      return 'ok';
    case 'blocked_by_gate':
      return 'warn';
    case 'error':
      return 'danger';
    case 'paused':
      return 'muted';
  }
}

function outcomeChipTone(outcome: BotRunOutcome): Tone {
  switch (outcome) {
    case 'success':
      return 'ok';
    case 'needs_you':
      return 'signal';
    case 'skipped_by_gate':
    case 'cancelled':
      return 'warn';
    case 'failed':
    case 'timed_out':
      return 'danger';
  }
}

/** Protected capacity as the gate sees it (`advisor::active_policy`): the highest policy that has not expired. */
function activeProtectedPct(policies: ProtectedCapacityPolicy[] | undefined, provider: ProviderKind): number {
  const now = Date.now();
  return (policies ?? [])
    .filter(p => p.provider === provider && (!p.protected_until || Date.parse(p.protected_until) > now))
    .reduce((max, p) => Math.max(max, p.protected_pct), 0);
}

/** Why the bot is or is not running. A leaf, so a backoff that runs out re-renders only this. */
function BotStatusLine({
  bot,
  lang,
  privacy = false,
  presentationMode = false,
}: {
  bot: BotView;
  lang: Lang;
  privacy?: boolean;
  presentationMode?: boolean;
}) {
  const now = useNow(30_000);
  const t = botsTr(lang);
  const denial = bot.last_gate_denial;
  const deferredUntil = botDeferredUntil(bot);
  const atLastCheck = t('마지막 확인 시:', 'At the last check:');
  const errDetail = !privacy && !presentationMode ? bot.last_error?.trim() : undefined;

  let tone: 'warn' | 'danger' | undefined;
  let line: ReactNode;
  if (bot.status === 'running') {
    line = bot.spec.enabled
      ? t('실행 중입니다.', 'Running now.')
      : t('일시정지됨. 현재 실행은 끝까지 진행됩니다.', 'Paused. The current run will still finish.');
  } else if (!bot.spec.enabled) {
    line = (
      <>
        <div>{t('일시정지됨. 예약 실행이 꺼져 있습니다.', 'Paused. Scheduled runs are off.')}</div>
        {/* Pausing keeps the last denial. "Bot paused" itself would only repeat the line above. */}
        {denial && denial !== 'bot_disabled' && (
          <div className="text-[10.5px]">{atLastCheck} {gateDenyLabel(denial, lang)}</div>
        )}
      </>
    );
  } else if (bot.backoff_until && Date.parse(bot.backoff_until) > now) {
    tone = 'warn';
    line = (
      <>
        <div className="font-mono-num font-semibold">
          {BOTS_TEXT[lang].labelBackoffUntil}: {formatShortDate(bot.backoff_until, lang, true)}
        </div>
        {errDetail && (
          <div className="mt-0.5 line-clamp-2 break-words text-[10.5px] opacity-90" title={errDetail}>
            {errDetail}
          </div>
        )}
      </>
    );
  } else if (denial) {
    tone = 'warn';
    line = (
      <>
        <div className="font-semibold">{atLastCheck} {gateDenyLabel(denial, lang)}</div>
        <div className="text-[10.5px] opacity-90">
          {/* The gate gives this one reason for both cases; only a dry run tells them apart. */}
          {denial === 'no_matching_accounts'
            ? t(
                '조건에 맞는 활성 계정이 없거나 로컬 CLI가 다른 계정으로 로그인되어 있습니다. 드라이런으로 확인하세요.',
                'No enabled account matches, or your local CLI is signed in to a different one. Use Dry-Run to check.',
              )
            : gateDenyDetail(denial, lang)}
        </div>
        {deferredUntil && (
          <div className="text-[10.5px] opacity-90">
            {t(
              `보류 중. 다음 재시도 예정: ${formatShortDate(deferredUntil, lang, true)}. 게이트가 먼저 열리면 더 일찍 실행될 수 있습니다.`,
              `Held. Next planned retry ${formatShortDate(deferredUntil, lang, true)}, or sooner if the gate opens.`,
            )}
          </div>
        )}
      </>
    );
  } else if (bot.status === 'error') {
    tone = 'danger';
    line = errDetail ? (
      <span className="line-clamp-2 break-words" title={errDetail}>
        {t(`최근 실행 실패: ${errDetail}`, `Last run failed: ${errDetail}`)}
      </span>
    ) : (
      t('최근 실행 실패. 실행 기록을 확인하세요.', 'Last run failed. See Runs.')
    );
  } else if (bot.status === 'needs_you') {
    // Pending items do not hold the schedule or the gate back.
    line = t(
      '결정 대기함에서 결정을 기다리고 있습니다. 새 실행은 계속 시작될 수 있습니다.',
      'Waiting for your decision in Needs You. New runs can still start.',
    );
  } else {
    line = t('실행 전에 남은 쿼터를 확인합니다.', 'Ready. The gate is checked before each run.');
  }

  return (
    <div
      data-tone={tone}
      className={
        tone
          ? 'te-chip flex items-start gap-2 rounded-[5px] border px-2.5 py-1.5 text-[11px]'
          : 'text-[11px] text-[var(--ink-secondary)]'
      }
    >
      {tone && <ShieldAlert className="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden />}
      <div className="min-w-0 flex-1">{line}</div>
    </div>
  );
}

export function dryRunCandidate({ candidates, selected_account_id, admitted, deny_reason }: GateDecision) {
  const selected = candidates.find(c => c.account_id === selected_account_id);
  if (selected) return selected;
  if (admitted) return candidates.find(c => c.admitted);
  return (
    candidates.find(c => deny_reason && c.deny_reason === deny_reason) ??
    candidates.find(c => c.admitted) ??
    candidates[0]
  );
}

export const BotCard = memo(function BotCard({
  bot,
  index,
  lang,
  privacy,
  presentationMode,
  accounts,
  protectedCapacity,
  dryRunResult,
  busyAction = null,
  onDryRun,
  onRunNow,
  onOpenRuns,
  onEdit,
  onToggleEnabled,
  onDelete,
  onOpenNeedsYou,
}: BotCardProps) {
  const txt = BOTS_TEXT[lang];
  const t = botsTr(lang);
  const { spec } = bot;

  const accountName = useCallback(
    (id: string, label: string) => {
      if (!presentationMode) return maskIdentity(label, privacy);
      const i = accounts.findIndex(a => a.id === id);
      return i < 0 ? 'AGENT' : `AGENT ${String(i + 1).padStart(2, '0')}`;
    },
    [accounts, presentationMode, privacy],
  );

  // The gauge follows the live accounts. A dry run keeps its own numbers in the snapshot below it.
  const usesApiCredit = spec.gate.trigger.kind === 'expiring_api_credit';
  const dryRunPick = dryRunResult && dryRunCandidate(dryRunResult);
  const judged5h = dryRunPick?.deny_reason === 'session_5h_headroom_low';
  const judgedPct = judged5h ? dryRunPick?.session_5h_remaining_pct : dryRunPick?.remaining_pct;
  const meterState = useMemo(() => {
    // The gate only admits the account the local CLI is signed in to, unless the bot runs on API credit.
    const signedIn = new Set(accounts.filter(acc => acc.is_active_local).map(acc => acc.provider));
    const candidates = accounts.filter(acc => {
      if (!acc.enabled) return false;
      if (!usesApiCredit && signedIn.has(acc.provider) && !acc.is_active_local) return false;
      if (spec.account_id && acc.id !== spec.account_id) return false;
      if (spec.provider && acc.provider !== spec.provider) return false;
      if (!spec.gate.allow_manual_accounts && acc.source === 'manual') return false;
      return true;
    });

    let best: {
      id: string;
      provider: ProviderKind;
      label: string;
      rem: number | null;
      prot: number;
      surplus: number | null;
    } | null = null;

    for (const acc of candidates) {
      const rem = botMeterRemaining(acc, spec.model);
      const prot = activeProtectedPct(protectedCapacity, acc.provider);
      const surplus = rem !== null ? rem - prot - spec.gate.safety_margin_pct : null;
      if (!best || (surplus ?? -999) > (best.surplus ?? -999)) {
        best = { id: acc.id, provider: acc.provider, label: acc.label, rem, prot, surplus };
      }
    }

    const fallbackProvider = spec.provider ?? best?.provider;
    const prot = best?.prot ?? (fallbackProvider ? activeProtectedPct(protectedCapacity, fallbackProvider) : 0);
    const floor = prot + spec.gate.safety_margin_pct;

    return {
      provider: best?.provider ?? spec.provider ?? undefined,
      accountLabel: best ? accountName(best.id, best.label) : null,
      remainingPct: best?.rem ?? null,
      floorPct: floor,
      admitPinPct: Math.min(100, floor + spec.gate.min_surplus_pct),
    };
  }, [accountName, accounts, protectedCapacity, spec.account_id, spec.gate, spec.provider, spec.model, usesApiCredit]);

  const sourceThread = !privacy && !presentationMode && sourceOfBot(spec.id);
  const displayName = maskBotName(spec.name, index, presentationMode);
  const displayCwd = maskBotPath(spec.cwd, privacy, presentationMode);
  const scheduleSummary = formatScheduleSummary(spec.schedule, lang);
  const pinnedProvider = spec.provider ?? null;
  const pMeta = pinnedProvider ? providerMeta(pinnedProvider) : null;
  const anyBusy = busyAction !== null;
  const deferredUntil = botDeferredUntil(bot);

  return (
    <article
      data-active={bot.status === 'running' ? 'true' : undefined}
      className="bento-card flex min-w-0 flex-col justify-between gap-3 p-4"
    >
      <div className="min-w-0 space-y-3">
        {/* Top Hardware Header */}
        <div className="flex items-start justify-between gap-2.5">
          <div className="min-w-0 flex-1 space-y-1">
            <div className="flex flex-wrap items-center gap-1.5">
              <HardwareLed tone={statusLedTone(bot.status)} size="sm" />
              <h3 className="min-w-0 max-w-full truncate text-[13.5px] font-bold tracking-tight text-[var(--ink)]">
                {displayName}
              </h3>
              <ToneChip tone={statusChipTone(bot.status)}>
                {botStatusLabel(bot.status, lang)}
              </ToneChip>
              {deferredUntil && (
                <ToneChip tone="signal" title={formatShortDate(deferredUntil, lang, true)}>
                  <Clock className="h-3 w-3 shrink-0" aria-hidden />
                  <span>{t('쿼터 리셋 대기열', 'Queued for quota reset')}</span>
                  <span><Countdown iso={deferredUntil} lang={lang} /></span>
                </ToneChip>
              )}
              {sourceThread && <button type="button" className="te-key rounded px-2 py-1 text-[11px]" onClick={() => window.__nocapOpenThread?.(sourceThread)}>
                {t('원래 대화 열기', 'Open source chat')}
              </button>}
              {bot.pending_needs_you_count > 0 && (
                <button
                  type="button"
                  onClick={() => onOpenNeedsYou(spec.id)}
                  className="te-key-signal inline-flex cursor-pointer items-center gap-1 rounded-[4px] px-1.5 py-0.5 font-mono-num text-[10.5px] font-bold"
                >
                  <Inbox className="h-3 w-3" aria-hidden />
                  <span>{bot.pending_needs_you_count} {txt.tabNeedsYou}</span>
                </button>
              )}
            </div>
            {!privacy && !presentationMode && (spec.description || spec.prompt) && (
              <p className="line-clamp-2 break-words wrap-anywhere text-xs text-[var(--ink-secondary)]">{spec.description || spec.prompt}</p>
            )}
          </div>

          {/* Provider & Permission Chips */}
          <div className="flex shrink-0 flex-wrap items-center justify-end gap-1.5">
            {pinnedProvider && pMeta ? (
              <span
                data-provider={pinnedProvider}
                className="te-provider-chip inline-flex items-center gap-1.5 rounded-[4px] border px-1.5 py-0.5 font-mono-num text-[10.5px] font-semibold text-[var(--ink)]"
              >
                <span className="te-provider-mark" aria-hidden="true" />
                <span>{pMeta.short}</span>
              </span>
            ) : (
              <ToneChip tone="info">{txt.labelAutoProvider}</ToneChip>
            )}
            <ToneChip tone={spec.permission_mode === 'worktree_write' ? 'warn' : 'ok'}>
              {botPermissionLabel(spec.permission_mode, lang)}
            </ToneChip>
          </div>
        </div>

        {/* Schedule & Workspace Metadata */}
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[11.5px] text-[var(--ink-secondary)]">
          <span className="inline-flex min-w-0 max-w-full items-center gap-1 font-mono-num">
            <Clock className="h-3 w-3 shrink-0 text-[var(--ink-muted)]" aria-hidden />
            <span className="break-all">{scheduleSummary}</span>
          </span>
          <span className="inline-flex min-w-0 max-w-full items-center gap-1 font-mono-num text-[var(--ink-muted)]">
            <FolderGit2 className="h-3 w-3 shrink-0" aria-hidden />
            <span className="min-w-0 truncate">{displayCwd}</span>
          </span>
        </div>

        {/* Quota Gate Fuel Reserve Meter Well */}
        <div className="te-well space-y-2 p-2.5">
          <div className="flex flex-wrap items-center justify-between gap-1.5 font-mono-num text-[11px]">
            <div className="flex min-w-0 flex-1 items-center gap-1.5">
              <Gauge className="h-3 w-3 shrink-0 text-[var(--ink-muted)]" aria-hidden />
              <span className="te-label shrink-0">
                {t('사용 가능한 쿼터', 'QUOTA GATE RESERVE')}
              </span>
              {meterState.accountLabel && (
                <span className="min-w-0 truncate text-[var(--ink-secondary)]">· {meterState.accountLabel}</span>
              )}
            </div>
            <div className="flex shrink-0 items-center gap-2">
              <span className="text-[var(--ink-muted)]">
                {txt.simColFloor} {Math.round(meterState.floorPct)}% · +{Math.round(spec.gate.min_surplus_pct)}%
              </span>
              <span className="font-bold text-[var(--ink)]">
                {meterState.remainingPct !== null ? `${Math.round(meterState.remainingPct)}%` : '—'}
              </span>
            </div>
          </div>

          <LedMeter
            pct={meterState.remainingPct}
            provider={meterState.provider}
            protectedPct={meterState.floorPct}
            pacePin={meterState.admitPinPct}
            paceTitle={t(
              `게이트 통과 최소선: ${Math.round(meterState.admitPinPct)}% (보호+안전마진 ${Math.round(meterState.floorPct)}% + 잉여 ${Math.round(spec.gate.min_surplus_pct)}%)`,
              `Gate admission threshold: ${Math.round(meterState.admitPinPct)}% (floor ${Math.round(meterState.floorPct)}% + surplus ${Math.round(spec.gate.min_surplus_pct)}%)`,
            )}
            height="sm"
          />

          {/* Telemetry Readout Grid */}
          <div className="grid grid-cols-2 gap-2 border-t border-dashed border-[var(--border)] pt-2 font-mono-num text-[11px] sm:grid-cols-4">
            <div>
              <div className="te-label text-[9.5px]">{txt.labelNextRun}</div>
              <div className="mt-0.5 truncate font-semibold text-[var(--ink)]" title={formatShortDate(bot.next_run_at, lang, true)}>
                {!spec.enabled
                  ? botStatusLabel('paused', lang)
                  : bot.next_run_at
                    ? <Countdown iso={bot.next_run_at} lang={lang} />
                    : spec.schedule.schedule.kind === 'manual_only' ? txt.labelManualOnly : t('예정 시간 미정', 'Not scheduled yet')}
              </div>
            </div>
            <div>
              <div className="te-label text-[9.5px]">{txt.labelLastRun}</div>
              <div className="mt-0.5 flex items-center gap-1 truncate font-semibold text-[var(--ink)]">
                {bot.last_run_at ? <RelativeTime iso={bot.last_run_at} lang={lang} /> : <span>{txt.labelNeverRun}</span>}
                {bot.last_outcome && (
                  <ToneChip tone={outcomeChipTone(bot.last_outcome)} className="px-1 py-0 text-[9.5px]">
                    {botOutcomeLabel(bot.last_outcome, lang)}
                  </ToneChip>
                )}
              </div>
            </div>
            <div>
              <div className="te-label text-[9.5px]">{txt.labelRunsToday}</div>
              <div className="mt-0.5 font-semibold text-[var(--ink)]">
                {bot.runs_today} / {spec.gate.max_runs_per_day}
              </div>
            </div>
            <div
              title={
                usesApiCredit
                  ? t('오늘 소진한 월간 API 크레딧 추정액', 'Estimated monthly API credit used today')
                  : t(
                      '구독 쿼터로 실행됨 (실제 추가 과금 $0) · 같은 분량을 종량제 API로 실행했을 때의 오늘 누적 환산 참고치',
                      'Ran on subscription quota ($0 extra charge) · Pay-as-you-go API equivalent reference today',
                    )
              }
            >
              <div className="te-label text-[9.5px]">
                {usesApiCredit ? txt.labelSpendToday : txt.labelApiEquivToday}
              </div>
              <div className="mt-0.5 font-semibold text-[var(--ink)]">
                {usesApiCredit ? '$' : '~$'}
                {bot.spend_today_usd.toFixed(2)}
                {spec.gate.max_daily_spend_usd != null ? ` / $${spec.gate.max_daily_spend_usd.toFixed(2)}` : ''}
              </div>
            </div>
          </div>

          <BotStatusLine bot={bot} lang={lang} privacy={privacy} presentationMode={presentationMode} />

          {/* Inline Dry-Run Snapshot */}
          {dryRunResult && (
            <div
              data-tone={dryRunResult.admitted ? 'ok' : 'warn'}
              className="te-chip space-y-1 rounded-[5px] border px-2.5 py-2 text-[11px]"
            >
              <div className="flex flex-wrap items-center justify-between gap-1.5 font-mono-num">
                <span>
                  <span className="font-bold">{gateResultLabel(dryRunResult, lang)}</span>
                  {' · '}
                  <RelativeTime iso={dryRunResult.evaluated_at} lang={lang} />
                </span>
                {dryRunResult.admitted && dryRunResult.selected_provider && (
                  <span className="min-w-0 max-w-full truncate">
                    {providerMeta(dryRunResult.selected_provider).name}
                    {dryRunPick ? ` · ${accountName(dryRunPick.account_id, dryRunPick.label)}` : ''}
                    {dryRunPick?.surplus_pct != null ? ` (+${Math.round(dryRunPick.surplus_pct)}%)` : ''}
                    {dryRunPick?.quota_age_secs != null ? ` · ${formatAgeSecs(dryRunPick.quota_age_secs, lang)}` : ''}
                  </span>
                )}
                {!dryRunResult.admitted && dryRunPick && (
                  <span className="flex min-w-0 max-w-full items-center gap-1.5">
                    <span className="truncate">{accountName(dryRunPick.account_id, dryRunPick.label)}</span>
                    <span className="shrink-0">{judged5h ? txt.simCol5h : txt.simColRem} {judgedPct != null ? `${Math.round(judgedPct)}%` : '—'}</span>
                  </span>
                )}
              </div>
              {!dryRunResult.admitted && dryRunResult.deny_reason && (
                <div className="text-[10.5px]">
                  {dryRunResult.deny_reason === 'no_matching_accounts' && dryRunResult.candidates.length > 0 ? (
                    txt.otherAccountSignedIn
                  ) : (
                    <>
                      <span className="font-semibold">{gateDenyLabel(dryRunResult.deny_reason, lang)}: </span>
                      <span>{gateDenyDetail(dryRunResult.deny_reason, lang)}</span>
                    </>
                  )}
                </div>
              )}
            </div>
          )}
        </div>
      </div>

      {/* 1-Click Tactile Action Keycaps */}
      <div className="flex flex-wrap items-center justify-between gap-1.5 border-t border-dashed border-[var(--border)] pt-2.5">
        <div className="flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            disabled={anyBusy}
            onClick={() => onDryRun(bot)}
            className="te-key inline-flex cursor-pointer items-center gap-1 rounded-[5px] px-2.5 py-1 text-[11.5px] font-semibold disabled:cursor-not-allowed disabled:opacity-45"
          >
            {busyAction === 'dry_run' ? <Loader2 className="h-3 w-3 animate-spin" aria-hidden /> : <Gauge className="h-3 w-3" aria-hidden />}
            <span>{txt.btnDryRun}</span>
          </button>

          <button
            type="button"
            disabled={presentationMode || anyBusy || bot.status === 'running'}
            onClick={() => onRunNow(bot)}
            title={
              presentationMode
                ? txt.demoReadOnlyBanner
                : t(
                    '스케줄과 활성 시간대만 건너뛰며 쿼터 게이트는 적용됩니다.',
                    'Skips the schedule and active hours, not the quota gate.',
                  )
            }
            className="te-key-primary inline-flex cursor-pointer items-center gap-1 rounded-[5px] px-2.5 py-1 text-[11.5px] font-semibold disabled:cursor-not-allowed disabled:opacity-45"
          >
            {busyAction === 'run' || bot.status === 'running' ? (
              <Loader2 className="h-3 w-3 animate-spin" aria-hidden />
            ) : (
              <Play className="h-3 w-3" aria-hidden />
            )}
            <span>{txt.btnRunNow}</span>
          </button>

          <button
            type="button"
            onClick={() => onOpenRuns(bot)}
            className="te-key inline-flex cursor-pointer items-center gap-1 rounded-[5px] px-2.5 py-1 text-[11.5px] font-semibold"
          >
            <History className="h-3 w-3" aria-hidden />
            <span>{txt.btnRuns}</span>
          </button>
        </div>

        <div className="flex items-center gap-1">
          <button
            type="button"
            disabled={presentationMode || anyBusy}
            onClick={() => onToggleEnabled(bot)}
            title={presentationMode ? txt.demoReadOnlyBanner : spec.enabled ? txt.btnPause : txt.btnEnable}
            className="te-key inline-flex cursor-pointer items-center gap-1 rounded-[5px] px-2 py-1 text-[11px] font-semibold text-[var(--ink-secondary)] disabled:cursor-not-allowed disabled:opacity-45"
          >
            {busyAction === 'toggle' ? (
              <Loader2 className="h-3 w-3 animate-spin" aria-hidden />
            ) : spec.enabled ? (
              <Pause className="h-3 w-3" aria-hidden />
            ) : (
              <Play className="h-3 w-3" aria-hidden />
            )}
            <span>{spec.enabled ? txt.btnPause : txt.btnEnable}</span>
          </button>

          <button
            type="button"
            disabled={presentationMode || anyBusy}
            onClick={() => onEdit(bot)}
            title={presentationMode ? txt.demoReadOnlyBanner : txt.btnEdit}
            aria-label={txt.btnEdit}
            className="te-key inline-flex h-7 gap-1 px-2 text-xs cursor-pointer items-center justify-center rounded-[5px] text-[var(--ink-secondary)] disabled:cursor-not-allowed disabled:opacity-45"
          >
            <Pencil className="h-3.5 w-3.5" aria-hidden /><span>{txt.btnEdit}</span>
          </button>

          <button
            type="button"
            disabled={presentationMode || anyBusy || bot.status === 'running'}
            onClick={() => onDelete(bot)}
            title={presentationMode ? txt.demoReadOnlyBanner : bot.status === 'running' ? txt.deleteWhileRunning : txt.btnDelete}
            aria-label={txt.btnDelete}
            className="te-key inline-flex size-7 cursor-pointer items-center justify-center rounded-[5px] text-[var(--danger-ink)] disabled:cursor-not-allowed disabled:opacity-45"
          >
            {busyAction === 'delete' ? <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden /> : <Trash2 className="h-3.5 w-3.5" aria-hidden />}
          </button>
        </div>
      </div>
    </article>
  );
});
