import { memo, useEffect, useId, useImperativeHandle, useLayoutEffect, useRef, useState, useSyncExternalStore, type FocusEvent, type Ref } from 'react';
import {
  CheckCircle2,
  Clock,
  Copy,
  EyeOff,
  FileDiff,
  GitBranch,
  History,
  Inbox,
  Loader2,
  RefreshCw,
  Search,
  X,
} from 'lucide-react';
import type { Lang } from '../../i18n';
import { Countdown, formatShortDate, providerMeta, RelativeTime } from '../../utils';
import { BOTS_TEXT, botsTr, formatTruncatedLines, needsYouActionLabel, needsYouStatusLabel } from '../../botsI18n';
import { HardwareLed, SegmentedControl, ToneChip, type Tone } from '../InstrumentPrimitives';
import { Input } from '../modalShared';
import { maskBotName, maskBotPath, type NeedsYouAction, type NeedsYouItem, type NeedsYouStatus } from './botsTypes';

export interface NeedsYouInboxHandle {
  /** What Enter does on a card: toggle its diff preview or, when there is none to show, open the bot's runs. */
  activateItem: (id: string) => void;
}

export interface NeedsYouHighlight { id: string; seq: number }

export function needsYouExpiryLabel(item: Pick<NeedsYouItem, 'worktree_path'>, lang: Lang) {
  const txt = BOTS_TEXT[lang];
  return item.worktree_path?.trim() ? txt.nyChangesDeletedIn : txt.nyExpiresIn;
}

export function needsYouHighlightAction({ seq }: NeedsYouHighlight, missing: boolean, widenedFor: number | null, revealedFor: number | null) {
  if (seq === revealedFor) return null;
  if (!missing) return 'reveal';
  return seq === widenedFor ? null : 'widen';
}

type Notes = ReadonlyMap<string, string>;
export function pendingDecisionNotes(notes: Notes, items: readonly Pick<NeedsYouItem, 'id' | 'status'>[]): Notes {
  if (!notes.size) return notes;
  const pending = new Set(items.filter(i => i.status === 'pending').map(i => i.id));
  const kept = new Map([...notes].filter(([id]) => pending.has(id)));
  return kept.size === notes.size ? notes : kept;
}

// In memory only. The inbox unmounts on tab changes and a response can finish while it is gone.
let drafts: Notes = new Map();
const listeners = new Set<() => void>();
function publishNotes(next: Notes) {
  if (next === drafts) return;
  drafts = next;
  listeners.forEach(fn => fn());
}
export const decisionNotes = {
  read: () => drafts,
  subscribe(fn: () => void) { listeners.add(fn); return () => { listeners.delete(fn); }; },
  write(id: string, text: string) {
    if ((drafts.get(id) ?? '') === text) return;
    const next = new Map(drafts);
    if (text) next.set(id, text); else next.delete(id);
    publishNotes(next);
  },
  prune(items: readonly NeedsYouItem[]) { publishNotes(pendingDecisionNotes(drafts, items)); },
};

export interface NeedsYouInboxProps {
  ref?: Ref<NeedsYouInboxHandle>;
  items: readonly NeedsYouItem[];
  filter: 'pending' | 'all';
  loading: boolean;
  lang: Lang;
  privacy: boolean;
  presentationMode: boolean;
  highlight?: NeedsYouHighlight | null;
  busyKeys?: ReadonlySet<string>;
  botIndexById?: ReadonlyMap<string, number>;
  /** `items` holds only the matches of a text search over `totalCount` items. */
  hasActiveSearch?: boolean;
  totalCount?: number;
  onClearSearch?: () => void;
  /** The card arrow keys continue from. `focusVisible` is false when a pointer put it there, which needs no ring. */
  focusedId?: string | null;
  focusVisible?: boolean;
  onFocusItem?: (id: string, visible?: boolean) => void;
  onFilterChange: (filter: 'pending' | 'all') => void;
  onRefresh: () => void;
  onRespond: (item: NeedsYouItem, actionId: string, note: string) => Promise<void>;
  onOpenBotRuns?: (botId: string) => void;
}

/** Keyboard focus ring of the cards in both bots lists. */
export const CARD_FOCUS_RING = 'ring-2 ring-[var(--signal)] ring-offset-2 ring-offset-[var(--bg)]';

/** Whether a card itself, not a control inside it, took keyboard focus. */
export const isCardFocusVisible = (e: FocusEvent<HTMLElement>) =>
  e.target === e.currentTarget && e.currentTarget.matches(':focus-visible');

/** Joins what a search may look at. NFC because macOS can hand out Korean paths decomposed. */
export const foldSearchText = (parts: readonly (string | null | undefined)[]) =>
  parts.filter(Boolean).join('\n').normalize('NFC').toLowerCase();

const utf8 = new TextDecoder();

/** File paths named by a diff's header lines, untracked files included. Git writes non-ASCII names as octal bytes. */
function diffPaths(diff: string | null | undefined): string[] {
  return (diff ?? '')
    .split('\n')
    .flatMap(line => /^(?:diff --git|---|\+\+\+|\?\?) (.+)$/.exec(line)?.[1] ?? [])
    .filter(path => path !== '/dev/null')
    .map(path =>
      path.replace(/(?:\\[0-3][0-7]{2})+/g, bytes =>
        utf8.decode(Uint8Array.from(bytes.split('\\').slice(1), octal => parseInt(octal, 8))),
      ),
    );
}

/** The text a card can be found by. Whatever the masks hide stays out of it. */
export function needsYouSearchText(
  item: NeedsYouItem,
  botIndex: number,
  lang: Lang,
  privacy: boolean,
  presentationMode: boolean,
): string {
  return foldSearchText([
    maskBotName(item.bot_name, botIndex, presentationMode),
    item.provider,
    item.status,
    needsYouStatusLabel(item.status, lang),
    ...(privacy || presentationMode
      ? []
      : [
          item.title,
          item.summary,
          item.worktree_branch,
          item.worktree_path,
          item.note,
          ...diffPaths(item.diff_preview),
        ]),
  ]);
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

/** The server accepts this for any pending item, whether or not it suggests it. */
const SNOOZE_ACTION: NeedsYouAction = {
  id: 'snooze_4h',
  label_en: 'Keep 4h longer',
  label_ko: '4시간 더 보관',
  style: 'secondary',
};

/** How long a freshly shown confirm row ignores clicks, so a double-click cannot answer it. */
const CONFIRM_GUARD_MS = 700;

interface ArmedAction {
  itemId: string;
  actionId: string;
  armedAt: number;
}

/** Merging and anything that deletes a worktree. The server also deletes it on a plain dismiss. */
function needsConfirm(item: NeedsYouItem, actionId: string): boolean {
  if (actionId === 'merge_worktree') return true;
  return (actionId === 'discard_worktree' || actionId === 'dismiss') && Boolean(item.worktree_path?.trim());
}

function CopyButton({ value, label, lang }: { value: string; label: string; lang: Lang }) {
  const t = botsTr(lang);
  const [result, setResult] = useState<{ ok: boolean } | null>(null);
  useEffect(() => {
    if (!result) return;
    const timer = window.setTimeout(() => setResult(null), 1_800);
    return () => window.clearTimeout(timer);
  }, [result]);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(value);
      setResult({ ok: true });
    } catch {
      setResult({ ok: false });
    }
  };

  return (
    <span className="inline-flex shrink-0 items-center gap-1 text-[10.5px] text-[var(--ink-muted)]">
      <button
        type="button"
        onClick={() => void copy()}
        aria-label={label}
        title={label}
        className="te-key inline-flex size-5 cursor-pointer items-center justify-center rounded-[4px]"
      >
        <Copy className="h-3 w-3" aria-hidden />
      </button>
      <span role="status" className={result ? undefined : 'sr-only'}>
        {result && (result.ok ? t('복사됨', 'Copied') : t('복사 실패', 'Copy failed'))}
      </span>
    </span>
  );
}

export const NeedsYouInbox = memo(function NeedsYouInbox({
  ref,
  items,
  filter,
  loading,
  lang,
  privacy,
  presentationMode,
  highlight,
  busyKeys,
  botIndexById,
  hasActiveSearch = false,
  totalCount = items.length,
  onClearSearch,
  focusedId,
  focusVisible = true,
  onFocusItem,
  onFilterChange,
  onRefresh,
  onRespond,
  onOpenBotRuns,
}: NeedsYouInboxProps) {
  const notes = useSyncExternalStore(decisionNotes.subscribe, decisionNotes.read, decisionNotes.read);
  const [focusedNoteId, setFocusedNoteId] = useState<string | null>(null);
  const [expandedDiffs, setExpandedDiffs] = useState<Record<string, boolean>>({});
  const headingPrefix = useId();
  const txt = BOTS_TEXT[lang];
  const t = botsTr(lang);
  const ko = lang === 'ko';
  const blindMergeBlocked = privacy && !presentationMode;

  const toggleDiff = (id: string) => setExpandedDiffs(p => ({ ...p, [id]: !(p[id] ?? true) }));
  useImperativeHandle(ref, () => ({
    activateItem: id => {
      const item = items.find(i => i.id === id);
      if (!item) return;
      if (item.diff_preview && !privacy) toggleDiff(id);
      else onOpenBotRuns?.(item.bot_id);
    },
  }), [items, onOpenBotRuns, privacy]);

  // Only an explicit open can reveal the same decision again after it was answered.
  const widenedFor = useRef<number | null>(null);
  const revealedFor = useRef<number | null>(null);
  const highlightMissing = highlight != null && !items.some(i => i.id === highlight.id);
  const highlightRef = useRef<HTMLElement | null>(null);
  useEffect(() => {
    if (!highlight) return;
    const action = needsYouHighlightAction(highlight, highlightMissing, widenedFor.current, revealedFor.current);
    if (action === 'widen' && !loading && !hasActiveSearch && filter === 'pending') {
      widenedFor.current = highlight.seq;
      onFilterChange('all');
    }
    const el = highlightRef.current;
    if (action !== 'reveal' || !el) return;
    revealedFor.current = highlight.seq;
    const reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    el.scrollIntoView({ behavior: reduced ? 'auto' : 'smooth', block: 'center' });
    el.focus({ preventScroll: true });
  }, [filter, hasActiveSearch, highlight, highlightMissing, loading, onFilterChange]);

  const [armed, setArmed] = useState<ArmedAction | null>(null);
  const lastArmed = useRef<ArmedAction | null>(null);
  const sectionRef = useRef<HTMLElement | null>(null);
  const cancelRef = useRef<HTMLButtonElement | null>(null);

  useLayoutEffect(() => {
    if (privacy || presentationMode) setArmed(null);
  }, [privacy, presentationMode]);

  useEffect(() => {
    if (armed && !items.some(i => i.id === armed.itemId && i.status === 'pending')) setArmed(null);
  }, [armed, items]);

  // Swapping the row removes the focused button. Pick focus up again only if nothing else has taken it.
  useLayoutEffect(() => {
    const previous = lastArmed.current;
    lastArmed.current = armed;
    if (armed) {
      cancelRef.current?.focus();
      return;
    }
    if (!previous || (document.activeElement && document.activeElement !== document.body)) return;
    const card = sectionRef.current?.querySelector<HTMLElement>(`[data-ny-card-id="${CSS.escape(previous.itemId)}"]`);
    const button = card?.querySelector<HTMLElement>(`[data-ny-action="${CSS.escape(previous.actionId)}"]`);
    for (const el of [button, card, sectionRef.current]) {
      el?.focus({ preventScroll: true });
      if (el && document.activeElement === el) break;
    }
  }, [armed]);

  const respond = async (item: NeedsYouItem, actionId: string) => {
    if (presentationMode || (actionId === 'merge_worktree' && blindMergeBlocked)) return;
    await onRespond(item, actionId, notes.get(item.id) ?? '');
  };
  const isGuarded = (a: ArmedAction) => performance.now() - a.armedAt < CONFIRM_GUARD_MS;
  const confirmArmed = (item: NeedsYouItem, current: ArmedAction) => {
    if (isGuarded(current)) return;
    void respond(item, current.actionId).finally(() => setArmed(cur => (cur === current ? null : cur)));
  };

  return (
    <section ref={sectionRef} tabIndex={-1} className="space-y-3 outline-none">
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

      {items.length === 0 && hasActiveSearch && totalCount > 0 ? (
        <div className="bento-card space-y-3 px-6 py-12 text-center">
          <div className="mx-auto flex size-9 items-center justify-center rounded-[8px] border border-[var(--border)] bg-[var(--surface-subtle)] text-[var(--ink-muted)]">
            <Search className="h-4 w-4" aria-hidden />
          </div>
          <h3 className="text-sm font-bold text-[var(--ink)]">
            {t('검색어와 일치하는 결정 항목이 없습니다', 'No Needs You items match your search')}
          </h3>
          {onClearSearch && (
            <button
              type="button"
              onClick={onClearSearch}
              className="te-key inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-3 py-1.5 text-xs font-semibold"
            >
              <X className="h-3.5 w-3.5" aria-hidden />
              <span>{t('검색 지우기', 'Clear search')}</span>
            </button>
          )}
        </div>
      ) : items.length === 0 ? (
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
            const isHighlighted = highlight?.id === item.id;
            const isFocused = focusedId === item.id;
            const headingId = `${headingPrefix}-${item.id}`;
            const note = presentationMode ? '' : notes.get(item.id) ?? '';
            // Notes outlive the inbox, so one typed before the mask went on can come back. Only a focused field shows it.
            const noteHidden = privacy && note !== '' && focusedNoteId !== item.id;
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
            const actions =
              item.expires_at && !item.suggested_actions.some(act => act.id === SNOOZE_ACTION.id)
                ? [...item.suggested_actions, SNOOZE_ACTION]
                : item.suggested_actions;
            const armedHere = armed?.itemId === item.id ? armed : null;
            const armedAction = armedHere && actions.find(act => act.id === armedHere.actionId);
            // Next to "Cancel", a plain "Dismiss" would read as a second way out.
            const confirmAction: NeedsYouAction | null | undefined =
              armedAction?.id === 'dismiss'
                ? { ...armedAction, label_en: 'Dismiss and delete', label_ko: '닫고 삭제', style: 'danger' }
                : armedAction;
            const confirmTextId = `${headingId}-confirm`;

            const actionButton = (act: NeedsYouAction, onClick: () => void) => {
              const { className, tone } = actionButtonClass(act);
              const thisBusy = Boolean(busyKeys?.has(`${item.id}:${act.id}`));
              const isBlindMerge = act.id === 'merge_worktree' && blindMergeBlocked;
              return (
                <button
                  key={act.id}
                  type="button"
                  data-tone={tone}
                  data-ny-action={act.id}
                  // The busy button itself is only aria-disabled: disabling it would drop keyboard focus.
                  disabled={presentationMode || isBlindMerge || (itemBusy && !thisBusy)}
                  aria-disabled={thisBusy || undefined}
                  aria-busy={thisBusy || undefined}
                  title={
                    presentationMode
                      ? txt.demoReadOnlyBanner
                      : isBlindMerge
                        ? txt.privacyMergeBlockedHint
                        : undefined
                  }
                  onClick={() => { if (!itemBusy) onClick(); }}
                  className={`${className} aria-disabled:cursor-not-allowed aria-disabled:opacity-45`}
                >
                  {thisBusy && <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden />}
                  <span>{ko ? act.label_ko : act.label_en}</span>
                </button>
              );
            };

            return (
              <article
                key={item.id}
                ref={isHighlighted ? highlightRef : undefined}
                data-ny-card-id={item.id}
                tabIndex={isFocused || isHighlighted ? 0 : -1}
                aria-labelledby={headingId}
                data-active={isHighlighted ? 'true' : undefined}
                onPointerDown={() => onFocusItem?.(item.id)}
                onFocus={e => onFocusItem?.(item.id, isCardFocusVisible(e))}
                onKeyDown={e => {
                  // A held Enter would keep arming and cancelling the confirm row.
                  if (e.key === 'Enter' && e.repeat && e.target instanceof HTMLButtonElement) {
                    e.preventDefault();
                    return;
                  }
                  if (!armedAction || e.key !== 'Escape' || e.nativeEvent.isComposing || e.keyCode === 229) return;
                  // Escape answers the confirm row only, not the list shortcuts in BotsView.
                  e.preventDefault();
                  e.stopPropagation();
                  if (!itemBusy) setArmed(null);
                }}
                // The highlight style is unlayered CSS with its own box-shadow, so there the ring has to be important.
                className={`bento-card min-w-0 scroll-mt-20 scroll-mb-4 space-y-3 p-4 outline-none ${
                  isFocused && focusVisible ? `${CARD_FOCUS_RING} ${isHighlighted ? 'ring-2!' : ''}` : ''
                }`}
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
                      {item.worktree_branch && !privacy && !presentationMode && (
                        <CopyButton value={item.worktree_branch} label={t('브랜치 이름 복사', 'Copy branch name')} lang={lang} />
                      )}
                    </div>
                    <h3 id={headingId} className="min-w-0 break-words wrap-anywhere text-[13.5px] font-bold text-[var(--ink)]">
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
                          {needsYouExpiryLabel(item, lang)} <Countdown iso={item.expires_at} lang={lang} />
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
                  <div className="flex min-w-0 items-center gap-1.5">
                    <div className="min-w-0 truncate break-all font-mono-num text-[11px] text-[var(--ink-muted)]">
                      {t('워크트리 경로', 'Worktree')}: {maskBotPath(item.worktree_path, privacy, presentationMode)}
                    </div>
                    {!presentationMode && (
                      <CopyButton value={item.worktree_path} label={t('워크트리 경로 복사', 'Copy worktree path')} lang={lang} />
                    )}
                  </div>
                )}

                {/* Redacted Diff Preview */}
                {item.diff_preview && !privacy && (
                  <div className="space-y-1.5">
                    <button
                      type="button"
                      aria-expanded={showDiff}
                      onClick={() => toggleDiff(item.id)}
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
                      value={noteHidden ? '••••••' : note}
                      disabled={presentationMode || itemBusy}
                      onChange={v => { if (!noteHidden) decisionNotes.write(item.id, v); }}
                      onFocus={() => setFocusedNoteId(item.id)}
                      onBlur={() => setFocusedNoteId(null)}
                      placeholder={txt.nyNotePlaceholder}
                      aria-label={txt.nyNotePlaceholder}
                      className="w-full rounded-[6px] border px-2.5 py-1.5 text-xs disabled:opacity-45"
                    />
                    {armedHere && armedAction && confirmAction ? (
                      <div
                        key="confirm"
                        role="group"
                        aria-label={ko ? confirmAction.label_ko : confirmAction.label_en}
                        aria-describedby={confirmTextId}
                        className="space-y-2"
                      >
                        <p id={confirmTextId} className="text-xs leading-relaxed text-[var(--ink)]">
                          {armedAction.id === 'merge_worktree'
                            ? t(
                                '이 작업이 시작된 브랜치에 병합한 뒤 이 워크트리를 삭제합니다. 커밋되지 않은 민감 파일(.env, 키, .claude/ 등)과 Git 무시 파일은 병합되지 않고 함께 삭제됩니다.',
                                'Merges into the branch this work was started from, then deletes this worktree. Uncommitted sensitive files (.env, keys, .claude/ and similar) and git-ignored files are not merged and are deleted with it.',
                              )
                            : t(
                                '이 워크트리와 병합되지 않은 변경을 삭제합니다. 여기서는 되돌릴 수 없습니다.',
                                "Deletes this worktree and its unmerged changes. This can't be undone here.",
                              )}
                          {armedAction.id === 'merge_worktree' && (
                            <>
                              {' '}
                              {t(
                                '여기 표시되는 Diff는 전체가 아닐 수 있습니다. 병합하기 전에 워크트리에서 전체 변경을 확인하세요.',
                                'The diff shown here may be incomplete. Review the full changes in the worktree before merging.',
                              )}
                            </>
                          )}
                        </p>
                        <div className="flex flex-wrap items-center gap-2">
                          <button
                            ref={cancelRef}
                            type="button"
                            disabled={itemBusy}
                            onClick={() => { if (!isGuarded(armedHere)) setArmed(null); }}
                            className="te-key inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-3 py-1.5 text-xs font-semibold disabled:cursor-not-allowed disabled:opacity-45"
                          >
                            {txt.btnCancel}
                          </button>
                          {actionButton(confirmAction, () => confirmArmed(item, armedHere))}
                        </div>
                      </div>
                    ) : (
                      <div key="actions" className="flex flex-wrap items-center gap-2">
                        {actions.map(act =>
                          actionButton(act, () => {
                            if (needsConfirm(item, act.id)) {
                              setArmed({ itemId: item.id, actionId: act.id, armedAt: performance.now() });
                            } else {
                              void respond(item, act.id);
                            }
                          }),
                        )}
                      </div>
                    )}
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
