import { memo, useEffect, useRef, useState } from 'react';
import {
  CheckCircle2,
  Clock,
  EyeOff,
  FileDiff,
  GitBranch,
  History,
  Inbox,
  Loader2,
  RefreshCw,
} from 'lucide-react';
import type { Lang } from '../../i18n';
import { Countdown, formatShortDate, providerMeta, RelativeTime } from '../../utils';
import { BOTS_TEXT, botsTr, formatTruncatedLines, needsYouActionLabel, needsYouStatusLabel } from '../../botsI18n';
import { HardwareLed, SegmentedControl, ToneChip, type Tone } from '../InstrumentPrimitives';
import { Input } from '../modalShared';
import { maskBotName, maskBotPath, type NeedsYouAction, type NeedsYouItem, type NeedsYouStatus } from './botsTypes';

export interface NeedsYouInboxProps {
  items: readonly NeedsYouItem[];
  filter: 'pending' | 'all';
  loading: boolean;
  lang: Lang;
  privacy: boolean;
  presentationMode: boolean;
  highlightId?: string | null;
  busyKeys?: ReadonlySet<string>;
  botIndexById?: ReadonlyMap<string, number>;
  onFilterChange: (filter: 'pending' | 'all') => void;
  onRefresh: () => void;
  onRespond: (item: NeedsYouItem, actionId: string, note: string) => Promise<void>;
  onOpenBotRuns?: (botId: string) => void;
}

function statusChipTone(status: NeedsYouStatus): Tone {
  switch (status) {
    case 'pending':
      return 'signal';
    case 'resolved':
      return 'ok';
    case 'dismissed':
    case 'expired':
      return 'muted';
  }
}

export const UnifiedDiffView = memo(function UnifiedDiffView({
  diff,
  maxLines = 180,
  lang = 'en',
}: {
  diff: string;
  maxLines?: number;
  lang?: Lang;
}) {
  const lines = diff.split('\n');
  const shown = lines.slice(0, maxLines);
  const truncated = lines.length - shown.length;

  return (
    <div className="te-well max-h-72 overflow-auto p-2.5 font-mono-num text-[11px] leading-relaxed">
      {shown.map((line, i) => {
        const isAdd = line.startsWith('+') && !line.startsWith('+++');
        const isDel = line.startsWith('-') && !line.startsWith('---');
        const isHunk = line.startsWith('@@') || line.startsWith('diff --git');
        const isNote = line.startsWith('\\'); // e.g. "\ No newline at end of file"
        return (
          <div
            key={i}
            data-tone={isAdd ? 'ok' : isDel ? 'danger' : undefined}
            className={
              isAdd || isDel
                ? 'te-chip rounded-[2px] border-0 px-1.5 whitespace-pre'
                : isHunk
                  ? 'px-1.5 font-semibold text-[var(--ink-muted)] whitespace-pre'
                  : isNote
                    ? 'px-1.5 italic text-[10.5px] text-[var(--ink-muted)] whitespace-pre'
                    :'px-1.5 text-[var(--ink-on-well)] whitespace-pre'
            }
          >
            {line || ' '}
          </div>
        );
      })}
      {truncated > 0 && (
        <div className="mt-1.5 border-t border-dashed border-[var(--border)] px-1.5 pt-1 text-[10.5px] text-[var(--ink-muted)]">
          {formatTruncatedLines(truncated, lang)}
        </div>
      )}
    </div>
  );
});

function actionButtonClass(action: NeedsYouAction): { className: string; tone?: 'danger' } {
  if (action.style === 'primary') {
    return {
      className:
        'te-key-primary inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-3 py-1.5 text-xs font-semibold disabled:cursor-not-allowed disabled:opacity-45',
    };
  }
  if (action.style === 'danger') {
    return {
      tone: 'danger',
      className:
        'te-key inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-3 py-1.5 text-xs font-semibold disabled:cursor-not-allowed disabled:opacity-45',
    };
  }
  return {
    className:
      'te-key inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-3 py-1.5 text-xs font-semibold disabled:cursor-not-allowed disabled:opacity-45',
  };
}

export const NeedsYouInbox = memo(function NeedsYouInbox({
  items,
  filter,
  loading,
  lang,
  privacy,
  presentationMode,
  highlightId,
  busyKeys,
  botIndexById,
  onFilterChange,
  onRefresh,
  onRespond,
  onOpenBotRuns,
}: NeedsYouInboxProps) {
  const [notes, setNotes] = useState<Record<string, string>>({});
  const [expandedDiffs, setExpandedDiffs] = useState<Record<string, boolean>>({});
  const txt = BOTS_TEXT[lang];
  const t = botsTr(lang);
  const ko = lang === 'ko';
  const blindMergeBlocked = privacy && !presentationMode;

  // Widen to the full history once per highlight, so a later manual switch back to "pending" sticks.
  const widenedFor = useRef<string | null>(null);
  const highlightMissing = highlightId != null && !items.some(i => i.id === highlightId);
  useEffect(() => {
    if (highlightId == null) { widenedFor.current = null; return; }
    if (loading || filter !== 'pending' || !highlightMissing || widenedFor.current === highlightId) return;
    widenedFor.current = highlightId;
    onFilterChange('all');
  }, [filter, highlightId, highlightMissing, loading, onFilterChange]);

  // Reveal the highlighted card once, when it first appears; polling and re-renders never steal focus back.
  const highlightRef = useRef<HTMLElement | null>(null);
  const revealedFor = useRef<string | null>(null);
  useEffect(() => {
    if (highlightId == null) { revealedFor.current = null; return; }
    const el = highlightRef.current;
    if (highlightMissing || !el || revealedFor.current === highlightId) return;
    revealedFor.current = highlightId;
    const reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    el.scrollIntoView({ behavior: reduced ? 'auto' : 'smooth', block: 'center' });
    el.focus({ preventScroll: true });
  }, [highlightId, highlightMissing]);

  return (
    <section className="space-y-3">
      {/* Filter & Refresh Strip */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <SegmentedControl
          ariaLabel={txt.tabNeedsYou}
          value={filter}
          onChange={onFilterChange}
          options={[
            { id: 'pending', label: txt.filterPending },
            { id: 'all', label: txt.filterHistory },
          ]}
        />
        <button
          type="button"
          onClick={onRefresh}
          disabled={loading}
          className="te-key inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 py-1 text-xs font-semibold text-[var(--ink-secondary)] disabled:opacity-45"
        >
          <RefreshCw className={`h-3.5 w-3.5 ${loading ? 'animate-spin' : ''}`} aria-hidden />
          <span>{txt.btnRefresh}</span>
        </button>
      </div>

      {items.length === 0 ? (
        <div className="bento-card space-y-2 px-6 py-12 text-center">
          <div className="mx-auto flex size-9 items-center justify-center rounded-[8px] border border-[var(--border)] bg-[var(--surface-subtle)] text-[var(--ink-muted)]">
            <Inbox className="h-4 w-4" aria-hidden />
          </div>
          <h3 className="text-sm font-bold text-[var(--ink)]">{txt.emptyNeedsYouTitle}</h3>
          <p className="mx-auto max-w-md text-xs leading-relaxed text-[var(--ink-muted)]">
            {txt.emptyNeedsYouBody}
          </p>
        </div>
      ) : (
        <div className="space-y-3">
          {items.map((item, idx) => {
            const pMeta = providerMeta(item.provider);
            const isPending = item.status === 'pending';
            const isHighlighted = highlightId === item.id;
            const note = notes[item.id] ?? '';
            const showDiff = expandedDiffs[item.id] ?? true;
            let itemBusy = false;
            if (busyKeys && busyKeys.size > 0) {
              const prefix = `${item.id}:`;
              for (const k of busyKeys) {
                if (k.startsWith(prefix)) {
                  itemBusy = true;
                  break;
                }
              }
            }
            const botIdx = botIndexById?.get(item.bot_id) ?? idx;
            const botLabel = maskBotName(item.bot_name, botIdx, presentationMode);
            const hasMergeAction =
              isPending && item.suggested_actions.some(act => act.id === 'merge_worktree');

            return (
              <article
                key={item.id}
                ref={isHighlighted ? highlightRef : undefined}
                tabIndex={isHighlighted ? -1 : undefined}
                data-active={isHighlighted ? 'true' : undefined}
                className="bento-card min-w-0 space-y-3 p-4 outline-none"
              >
                {/* Header */}
                <div className="flex flex-wrap items-start justify-between gap-2">
                  <div className="min-w-0 flex-1 space-y-1">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <HardwareLed
                        tone={isPending ? 'signal' : item.status === 'resolved' ? 'ok' : 'idle'}
                        size="sm"
                      />
                      <span
                        data-provider={item.provider}
                        className="te-provider-chip inline-flex shrink-0 items-center gap-1.5 rounded-[4px] border px-1.5 py-0.5 font-mono-num text-[10.5px] font-semibold text-[var(--ink)]"
                      >
                        <span className="te-provider-mark" aria-hidden="true" />
                        <span>{pMeta.short}</span>
                      </span>
                      <span className="min-w-0 max-w-full truncate font-mono-num text-xs font-semibold text-[var(--ink-secondary)]">
                        {botLabel}
                      </span>
                      <ToneChip tone={statusChipTone(item.status)}>
                        {needsYouStatusLabel(item.status, lang)}
                      </ToneChip>
                      {item.worktree_branch && !privacy && (
                        <span className="te-well inline-flex min-w-0 max-w-full items-center gap-1 px-1.5 py-0.5 font-mono-num text-[10.5px] text-[var(--ink-secondary)]">
                          <GitBranch className="h-3 w-3 shrink-0" aria-hidden />
                          <span className="min-w-0 truncate">{item.worktree_branch}</span>
                        </span>
                      )}
                    </div>
                    <h3 className="min-w-0 break-words wrap-anywhere text-[13.5px] font-bold text-[var(--ink)]">
                      {privacy ? `${botLabel} — ${txt.tabNeedsYou}` : item.title}
                    </h3>
                  </div>

                  {/* Timestamps & Expiry */}
                  <div className="flex shrink-0 flex-wrap items-center gap-1.5 font-mono-num text-[11px]">
                    <span className="text-[var(--ink-muted)]">
                      <RelativeTime iso={item.created_at} lang={lang} />
                    </span>
                    {isPending && item.expires_at && (
                      <ToneChip tone="warn" title={formatShortDate(item.expires_at, lang, true)}>
                        <Clock className="h-3 w-3" aria-hidden />
                        <span>
                          {txt.nyExpiresIn} <Countdown iso={item.expires_at} lang={lang} />
                        </span>
                      </ToneChip>
                    )}
                    {onOpenBotRuns && (
                      <button
                        type="button"
                        onClick={() => onOpenBotRuns(item.bot_id)}
                        className="te-key inline-flex cursor-pointer items-center gap-1 rounded-[5px] px-2 py-0.5 text-[10.5px] font-semibold"
                      >
                        <History className="h-3 w-3" aria-hidden />
                        <span>{txt.btnRuns}</span>
                      </button>
                    )}
                  </div>
                </div>

                {/* Summary & Optional Worktree Path */}
                <p className="whitespace-pre-line break-words wrap-anywhere text-xs leading-relaxed text-[var(--ink-secondary)]">
                  {presentationMode
                    ? t(
                        '격리 워크트리에서 변경 사항이 준비되었습니다. 데모 모드를 끄면 원본 내용을 검토하고 병합할 수 있습니다.',
                        'Changes prepared inside an isolated git worktree. Disable Demo mode to review and apply.',
                      )
                    : privacy
                      ? txt.privacyHiddenSummary
                      : item.summary}
                </p>

                {item.worktree_path && !privacy && (
                  <div className="min-w-0 truncate break-all font-mono-num text-[11px] text-[var(--ink-muted)]">
                    {t('워크트리 경로', 'Worktree')}: {maskBotPath(item.worktree_path, privacy, presentationMode)}
                  </div>
                )}

                {/* Redacted Diff Preview */}
                {item.diff_preview && !privacy && (
                  <div className="space-y-1.5">
                    <button
                      type="button"
                      onClick={() => setExpandedDiffs(p => ({ ...p, [item.id]: !showDiff }))}
                      className="inline-flex cursor-pointer items-center gap-1.5 font-mono-num text-[11px] font-semibold text-[var(--ink-secondary)] hover:text-[var(--ink)]"
                    >
                      <FileDiff className="h-3.5 w-3.5 text-[var(--ink-muted)]" aria-hidden />
                      <span>{txt.nyDiffPreview}</span>
                      <span className="text-[var(--ink-muted)]">{showDiff ? '▾' : '▸'}</span>
                    </button>
                    {showDiff && <UnifiedDiffView diff={item.diff_preview} lang={lang} />}
                  </div>
                )}

                {/* Pending Action Controls vs Resolution Footer */}
                {isPending ? (
                  <div className="space-y-2.5 border-t border-dashed border-[var(--border)] pt-3">
                    {hasMergeAction && blindMergeBlocked && (
                      <div
                        data-tone="warn"
                        className="te-chip flex items-start gap-2 rounded-[5px] border px-2.5 py-1.5 text-[11px] leading-relaxed"
                      >
                        <EyeOff className="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden />
                        <span>{txt.privacyMergeBlockedHint}</span>
                      </div>
                    )}
                    <Input
                      value={note}
                      disabled={presentationMode || itemBusy}
                      onChange={v => setNotes(p => ({ ...p, [item.id]: v }))}
                      placeholder={txt.nyNotePlaceholder}
                      aria-label={txt.nyNotePlaceholder}
                      className="w-full rounded-[6px] border px-2.5 py-1.5 text-xs disabled:opacity-45"
                    />
                    <div className="flex flex-wrap items-center gap-2">
                      {item.suggested_actions.map(act => {
                        const { className, tone } = actionButtonClass(act);
                        const thisBusy = Boolean(busyKeys?.has(`${item.id}:${act.id}`));
                        const isBlindMerge = act.id === 'merge_worktree' && blindMergeBlocked;
                        const label = ko ? act.label_ko : act.label_en;
                        return (
                          <button
                            key={act.id}
                            type="button"
                            data-tone={tone}
                            disabled={presentationMode || itemBusy || isBlindMerge}
                            title={
                              presentationMode
                                ? txt.demoReadOnlyBanner
                                : isBlindMerge
                                  ? txt.privacyMergeBlockedHint
                                  : undefined
                            }
                            onClick={() => void onRespond(item, act.id, note)}
                            className={className}
                          >
                            {thisBusy && <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden />}
                            <span>{label}</span>
                          </button>
                        );
                      })}
                    </div>
                  </div>
                ) : (
                  <div className="flex flex-wrap items-center justify-between gap-2 border-t border-dashed border-[var(--border)] pt-2.5 font-mono-num text-[11px] text-[var(--ink-muted)]">
                    <div className="flex items-center gap-1.5">
                      <CheckCircle2 className="h-3.5 w-3.5 text-[var(--ok-ink)]" aria-hidden />
                      <span>
                        {txt.nyResolvedAs}: <strong className="text-[var(--ink)]">{needsYouActionLabel(item, lang)}</strong>
                      </span>
                      {item.note && !privacy && (
                        <span className="text-[var(--ink-secondary)]">· “{item.note}”</span>
                      )}
                    </div>
                    {item.resolved_at && <span>{formatShortDate(item.resolved_at, lang, true)}</span>}
                  </div>
                )}
              </article>
            );
          })}
        </div>
      )}
    </section>
  );
});
