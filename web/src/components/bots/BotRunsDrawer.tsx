import { useCallback, useEffect, useRef, useState } from 'react';
import {
  ArrowUpRight,
  Check,
  Copy,
  FileDiff,
  GitBranch,
  History,
  Inbox,
  Loader2,
  RefreshCw,
  ShieldCheck,
  Terminal,
  Wrench,
} from 'lucide-react';
import type { Lang } from '../../i18n';
import type { ProviderKind } from '../../types';
import { formatShortDate, maskIdentity, providerMeta, RelativeTime } from '../../utils';
import { botOutcomeLabel, BOTS_TEXT, botsTr, botTriggerLabel } from '../../botsI18n';
import { HardwareLed, SegmentedControl, ToneChip, type Tone } from '../InstrumentPrimitives';
import { CloseButton, modalHeader, ModalShell, Notice, useEscape } from '../modalShared';
import { botsApi } from './botsApi';
import {
  formatDurationMs,
  maskBotName,
  maskBotPath,
  type BotRunOutcome,
  type BotRunRecord,
  type BotView,
} from './botsTypes';
import { UnifiedDiffView } from './NeedsYouInbox';

export interface BotRunFixHandoff {
  cwd: string;
  prompt: string;
  provider?: ProviderKind;
  isolate: boolean;
}

export function buildBotRunFixPrompt(botName: string, output: string, lang: Lang): string {
  const MAX_REPORT_CHARS = 24_000;
  const trimmed = output.trim();
  const clipped =
    trimmed.length > MAX_REPORT_CHARS
      ? `${trimmed.slice(0, MAX_REPORT_CHARS)}\n\n[…truncated]`
      : trimmed;
  return lang === 'ko'
    ? `아래 [${botName}] 실행 결과에서 발견된 문제를 실제 코드에서 재확인하고 안전하게 수정한 뒤 관련 테스트·빌드를 검증해 주세요.\n\n---\n${clipped}`
    : `Review the findings from [${botName}] below against the actual code, implement safe fixes, and verify relevant tests/builds.\n\n---\n${clipped}`;
}

export function formatBotRunCostBadge(
  estCostUsd: number,
  usesApiCredit: boolean,
  lang: Lang,
): { label: string; title: string } {
  const amount = estCostUsd.toFixed(3);
  if (usesApiCredit) {
    return lang === 'ko'
      ? { label: `크레딧 $${amount}`, title: '월간 API 크레딧 추정 소진액' }
      : { label: `Credit $${amount}`, title: 'Estimated monthly API credit used' };
  }
  return lang === 'ko'
    ? {
        label: `API 환산 ~$${amount}`,
        title: '구독 쿼터로 실행됨 (실제 추가 과금 $0) · 같은 분량을 종량제 API로 실행했을 때의 환산 참고치',
      }
    : {
        label: `API equiv. ~$${amount}`,
        title: 'Ran on subscription quota ($0 extra charge) · Pay-as-you-go API equivalent reference',
      };
}

export interface BotRunsDrawerProps {
  bot: BotView | null;
  botIndex?: number;
  lang: Lang;
  privacy: boolean;
  presentationMode: boolean;
  onClose: () => void;
  onOpenNeedsYouItem?: (needsYouId: string) => void;
  onFixInSessions?: (handoff: BotRunFixHandoff) => void;
  onToast?: (msg: string) => void;
}

function outcomeTone(outcome: BotRunOutcome): Tone {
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

function outcomeLed(outcome: BotRunOutcome): 'ok' | 'signal' | 'warn' | 'danger' {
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

export function BotRunsDrawer({
  bot,
  botIndex = 0,
  lang,
  privacy,
  presentationMode,
  onClose,
  onOpenNeedsYouItem,
  onFixInSessions,
  onToast,
}: BotRunsDrawerProps) {
  const txt = BOTS_TEXT[lang];
  const t = botsTr(lang);
  const open = Boolean(bot);

  const [runs, setRuns] = useState<BotRunRecord[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [paneTab, setPaneTab] = useState<'output' | 'diff'>('output');
  const [copied, setCopied] = useState(false);
  const runsReqSeqRef = useRef(0);

  const botId = bot?.spec.id ?? null;

  const loadRuns = useCallback(async (quiet = false) => {
    if (!botId) return;
    const seq = ++runsReqSeqRef.current;
    if (!quiet) setLoading(true);
    try {
      const list = await botsApi.listRuns(botId, 30);
      if (seq !== runsReqSeqRef.current) return;
      setRuns(list);
      setError(null);
      setSelectedId(cur => (cur && list.some(r => r.id === cur) ? cur : list[0]?.id ?? null));
    } catch (e) {
      if (quiet || seq !== runsReqSeqRef.current) return;
      const fallback = t('실행 기록을 불러오지 못했습니다.', 'Could not load bot run history.');
      setError(!privacy && e instanceof Error && e.message ? e.message : fallback);
    } finally {
      if (seq === runsReqSeqRef.current) {
        setLoading(false);
      }
    }
  }, [botId, privacy, t]);

  useEffect(() => {
    if (!botId) {
      runsReqSeqRef.current += 1;
      setRuns([]);
      setSelectedId(null);
      setError(null);
      setLoading(false);
      return;
    }
    setPaneTab('output');
    void loadRuns();
  }, [botId, loadRuns]);

  // A run that starts or ends while the drawer is open shows up without a manual refresh.
  const running = bot?.status === 'running';
  const runsMark = bot ? `${bot.spec.id}|${running}|${bot.last_run_at ?? ''}` : null;
  const loadedMark = useRef<string | null>(null);
  useEffect(() => {
    const previous = loadedMark.current;
    loadedMark.current = runsMark;
    if (runsMark && previous && previous !== runsMark && previous.split('|')[0] === botId) void loadRuns(true);
  }, [botId, loadRuns, runsMark]);

  useEscape(open, onClose);
  if (!bot) return null;

  const selected = runs.find(r => r.id === selectedId) ?? runs[0] ?? null;
  const displayBotName = maskBotName(bot.spec.name, botIndex, presentationMode);
  const usesApiCredit = bot.spec.gate.trigger.kind === 'expiring_api_credit';

  const handleCopy = async (text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1600);
    } catch {
      onToast?.(t('클립보드에 복사하지 못했습니다.', 'Could not copy to the clipboard.'));
    }
  };

  return (
    <ModalShell framed labelledBy="bot-runs-title" onClose={onClose} className="max-w-5xl">
      <header className={modalHeader}>
        <HardwareLed tone="ok" size="sm" />
        <History className="h-4 w-4 text-[var(--ink-secondary)]" aria-hidden />
        <div className="min-w-0 flex-1">
          <h2 id="bot-runs-title" className="truncate text-sm font-bold tracking-tight">
            {displayBotName} — {txt.runsTitle}
          </h2>
        </div>
        <button
          type="button"
          onClick={() => void loadRuns()}
          disabled={loading}
          className="te-key inline-flex cursor-pointer items-center gap-1 rounded-[5px] px-2.5 py-1 text-xs font-semibold text-[var(--ink-secondary)] disabled:opacity-45"
        >
          <RefreshCw className={`h-3.5 w-3.5 ${loading ? 'animate-spin' : ''}`} aria-hidden />
          <span>{txt.btnRefresh}</span>
        </button>
        <CloseButton onClick={onClose} label={txt.btnClose} />
      </header>

      <div className="min-h-0 flex-1 overflow-y-auto px-5 py-4">
        {error && <Notice tone="danger" className="mb-3 mt-0">{error}</Notice>}
        {running && (
          <div role="status" className="te-well mb-3 flex items-center gap-2 px-3 py-2 text-xs font-semibold text-[var(--ink-secondary)]">
            <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin" aria-hidden />
            <span>{t('실행 중입니다. 끝나면 여기에 기록이 추가됩니다.', 'Running now. The result appears here when it ends.')}</span>
          </div>
        )}

        {loading && runs.length === 0 ? (
          <div className="flex items-center justify-center gap-2 py-16 font-mono-num text-xs text-[var(--ink-muted)]">
            <Loader2 className="h-4 w-4 animate-spin" aria-hidden />
            <span>{t('불러오는 중...', 'Loading runs...')}</span>
          </div>
        ) : runs.length === 0 ? (
          <div className="te-well space-y-1.5 px-6 py-12 text-center">
            <div className="text-sm font-bold text-[var(--ink)]">{txt.emptyRunsTitle}</div>
            <p className="mx-auto max-w-md text-xs text-[var(--ink-muted)]">{txt.emptyRunsBody}</p>
          </div>
        ) : (
          <div className="grid grid-cols-1 gap-4 lg:grid-cols-12">
            {/* Left List: Run Records */}
            <div className="max-h-[62dvh] min-w-0 space-y-1.5 overflow-y-auto pr-1 lg:col-span-4">
              {runs.map(r => {
                const active = selected?.id === r.id;
                return (
                  <button
                    key={r.id}
                    type="button"
                    onClick={() => {
                      setSelectedId(r.id);
                      if (paneTab === 'diff' && !r.diff_redacted) setPaneTab('output');
                    }}
                    className={`w-full cursor-pointer rounded-[8px] border p-2.5 text-left transition-colors ${
                      active
                        ? 'border-[var(--border-strong)] bg-[var(--surface-hover)]'
                        : 'border-[var(--border)] bg-[var(--surface)] hover:bg-[var(--surface-subtle)]'
                    }`}
                  >
                    <div className="flex items-center justify-between gap-1.5">
                      <div className="flex items-center gap-1.5">
                        <HardwareLed tone={outcomeLed(r.outcome)} size="xs" />
                        <ToneChip tone={outcomeTone(r.outcome)}>
                          {botOutcomeLabel(r.outcome, lang)}
                        </ToneChip>
                      </div>
                      <span className="font-mono-num text-[10.5px] text-[var(--ink-muted)]">
                        <RelativeTime iso={r.started_at} lang={lang} />
                      </span>
                    </div>

                    <div className="mt-1.5 flex flex-wrap items-center gap-x-2 gap-y-0.5 font-mono-num text-[10.5px] text-[var(--ink-secondary)]">
                      <span>{botTriggerLabel(r.trigger, lang)}</span>
                      <span>·</span>
                      <span>{formatDurationMs(r.duration_ms)}</span>
                      {r.exit_code != null && (
                        <>
                          <span>·</span>
                          <span>{txt.runsExitCode} {r.exit_code}</span>
                        </>
                      )}
                    </div>

                    {r.summary && !privacy && (
                      <p className="mt-1 line-clamp-2 break-words wrap-anywhere text-[11px] text-[var(--ink-muted)]">{r.summary}</p>
                    )}
                  </button>
                );
              })}
            </div>

            {/* Right Detail: Redacted Output & Unified Diff */}
            {selected && (
              <div className="min-w-0 space-y-3 lg:col-span-8">
                {/* Metadata Strip */}
                <div className="te-well flex flex-wrap items-center justify-between gap-2 p-2.5 font-mono-num text-[11px]">
                  <div className="flex min-w-0 max-w-full flex-wrap items-center gap-2">
                    {selected.provider && (
                      <span
                        data-provider={selected.provider}
                        className="te-provider-chip inline-flex shrink-0 items-center gap-1.5 rounded-[4px] border px-1.5 py-0.5 text-[10.5px] font-semibold text-[var(--ink)]"
                      >
                        <span className="te-provider-mark" aria-hidden="true" />
                        <span>{providerMeta(selected.provider).short}</span>
                      </span>
                    )}
                    {selected.account_label && (
                      <span className="min-w-0 max-w-full truncate font-semibold text-[var(--ink)]">
                        {maskIdentity(selected.account_label, privacy)}
                      </span>
                    )}
                    {selected.model && (
                      <span className="min-w-0 max-w-full truncate text-[var(--ink-muted)]">· {selected.model}</span>
                    )}
                    <span className="text-[var(--ink-muted)]">
                      · {formatShortDate(selected.started_at, lang, true)}
                    </span>
                  </div>

                  <div className="flex flex-wrap items-center gap-1.5">
                    <ToneChip tone={selected.redactions_applied > 0 ? 'warn' : 'ok'}>
                      <ShieldCheck className="h-3 w-3" aria-hidden />
                      <span>
                        {selected.redactions_applied > 0
                          ? `${selected.redactions_applied} ${txt.runsRedactedBadge}`
                          : txt.runsVaultClean}
                      </span>
                    </ToneChip>
                    {selected.est_cost_usd != null && (() => {
                      const costBadge = formatBotRunCostBadge(selected.est_cost_usd, usesApiCredit, lang);
                      return (
                        <span title={costBadge.title}>
                          <ToneChip tone="muted">{costBadge.label}</ToneChip>
                        </span>
                      );
                    })()}
                  </div>
                </div>

                {/* Worktree & Needs You Link */}
                {((!privacy && selected.worktree_branch) || selected.worktree_path || selected.needs_you_id) && (
                  <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                    <div className="flex min-w-0 max-w-full flex-wrap items-center gap-2 font-mono-num text-[11px] text-[var(--ink-secondary)]">
                      {selected.worktree_branch && !privacy && (
                        <span className="te-well inline-flex min-w-0 max-w-full items-center gap-1 px-2 py-0.5">
                          <GitBranch className="h-3 w-3 shrink-0" aria-hidden />
                          <span className="min-w-0 truncate">{selected.worktree_branch}</span>
                        </span>
                      )}
                      {selected.worktree_path && (
                        <span className="min-w-0 max-w-full truncate break-all text-[var(--ink-muted)]">
                          {maskBotPath(selected.worktree_path, privacy, presentationMode)}
                        </span>
                      )}
                    </div>

                    {selected.needs_you_id && onOpenNeedsYouItem && (
                      <button
                        type="button"
                        onClick={() => {
                          const nyId = selected.needs_you_id!;
                          onClose();
                          onOpenNeedsYouItem(nyId);
                        }}
                        className="te-key-signal inline-flex cursor-pointer items-center gap-1.5 rounded-[5px] px-2.5 py-1 text-xs font-bold"
                      >
                        <Inbox className="h-3.5 w-3.5" aria-hidden />
                        <span>{txt.runsOpenNeedsYou}</span>
                      </button>
                    )}
                  </div>
                )}

                {/* Summary Box */}
                {selected.summary && !privacy && (
                  <div className="bento-card break-words wrap-anywhere p-3 text-xs leading-relaxed text-[var(--ink-secondary)]">
                    {selected.summary}
                  </div>
                )}

                {/* Output / Diff Switcher */}
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <SegmentedControl
                    ariaLabel={txt.runsTitle}
                    value={paneTab}
                    onChange={setPaneTab}
                    options={[
                      {
                        id: 'output',
                        label: (
                          <span className="inline-flex items-center gap-1">
                            <Terminal className="h-3 w-3" aria-hidden />
                            <span>{txt.runsTabOutput}</span>
                          </span>
                        ),
                      },
                      {
                        id: 'diff',
                        label: (
                          <span className="inline-flex items-center gap-1">
                            <FileDiff className="h-3 w-3" aria-hidden />
                            <span>{txt.runsTabDiff}</span>
                          </span>
                        ),
                      },
                    ]}
                  />

                  {!privacy && (
                    <div className="flex flex-wrap items-center gap-1.5">
                      {!presentationMode && onFixInSessions && Boolean(selected.output_redacted?.trim()) && (
                        <button
                          type="button"
                          onClick={() => {
                            const prompt = buildBotRunFixPrompt(
                              bot.spec.name,
                              selected.output_redacted,
                              lang,
                            );
                            onClose();
                            onFixInSessions({
                              cwd: bot.spec.cwd,
                              prompt,
                              provider: selected.provider ?? bot.spec.provider ?? undefined,
                              isolate: true,
                            });
                          }}
                          className="te-key-signal inline-flex cursor-pointer items-center gap-1.5 rounded-[5px] px-2.5 py-1 text-[11px] font-bold"
                        >
                          <Wrench className="h-3 w-3 shrink-0" aria-hidden />
                          <span>{t('세션에서 에이전트로 수정', 'Fix with Agent in Sessions')}</span>
                          <ArrowUpRight className="h-3 w-3 shrink-0" aria-hidden />
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() =>
                          void handleCopy(
                            paneTab === 'diff'
                              ? selected.diff_redacted ?? ''
                              : selected.output_redacted ?? '',
                          )
                        }
                        className="te-key inline-flex cursor-pointer items-center gap-1 rounded-[5px] px-2.5 py-1 text-[11px] font-semibold"
                      >
                        {copied ? <Check className="h-3 w-3 text-[var(--ok-ink)]" aria-hidden /> : <Copy className="h-3 w-3" aria-hidden />}
                        <span>{copied ? txt.btnCopied : txt.btnCopy}</span>
                      </button>
                    </div>
                  )}
                </div>

                {/* Redacted Viewer Body */}
                {privacy ? (
                  <div className="te-well px-4 py-8 text-center font-mono-num text-xs text-[var(--ink-muted)]">
                    {presentationMode ? txt.demoReadOnlyBanner : txt.privacyHiddenRuns}
                  </div>
                ) : paneTab === 'diff' ? (
                  selected.diff_redacted ? (
                    <UnifiedDiffView diff={selected.diff_redacted} maxLines={400} lang={lang} />
                  ) : (
                    <div className="te-well px-4 py-8 text-center font-mono-num text-xs text-[var(--ink-muted)]">
                      {txt.runsNoDiff}
                    </div>
                  )
                ) : selected.output_redacted ? (
                  <pre className="te-well max-h-[46dvh] overflow-auto p-3 font-mono-num text-[11px] leading-relaxed whitespace-pre-wrap break-words wrap-anywhere text-[var(--ink-on-well)]">
                    {selected.output_redacted}
                  </pre>
                ) : (
                  <div className="te-well px-4 py-8 text-center font-mono-num text-xs text-[var(--ink-muted)]">
                    {txt.runsNoOutput}
                  </div>
                )}
              </div>
            )}
          </div>
        )}
      </div>
    </ModalShell>
  );
}
