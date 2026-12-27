import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  Bot,
  Clock,
  Inbox,
  Layers,
  Loader2,
  Plus,
  Presentation,
  RefreshCw,
  Search,
  Shield,
  Undo2,
  X,
} from 'lucide-react';
import type { Lang } from '../../i18n';
import { HttpError } from '../../api';
import type { ProtectedCapacityPolicy, ProviderKind, PublicAccount } from '../../types';
import { shortcutOf } from '../../shortcuts';
import { isAggregateWeeklyWindow, providerAccent } from '../../utils';
import { botOutcomeLabel, botPauseWarnings, BOTS_TEXT, botsTr, botStatusLabel, gateDenyLabel } from '../../botsI18n';
import { HardwareLed, SegmentedControl, ToneChip } from '../InstrumentPrimitives';
import { isModalOpen, ModalShell, Notice, useEscape, useLatest, useSearchEscape } from '../modalShared';
import { BotCard, type BotCardAccount } from './BotCard';
import { BotEditorModal, BotPauseDialog, canRestoreBotDraft, restoreBotDraft, type BotDraftSnapshot, type BotEditorSeed } from './BotEditorModal';
import { BotRunsDrawer } from './BotRunsDrawer';
import { botsApi } from './botsApi';
import {
  botDeferredUntil,
  FALLBACK_BOT_TEMPLATES,
  maskBotName,
  maskBotPath,
  type BotsNavigation,
  type BotTemplate,
  type BotView,
  type CreateBotRequest,
  type DryRunResponse,
  type NeedsYouItem,
  type UpdateBotRequest,
} from './botsTypes';
import {
  CARD_FOCUS_RING,
  decisionNotes,
  foldSearchText,
  isCardFocusVisible,
  NeedsYouInbox,
  needsYouSearchText,
  type NeedsYouHighlight,
  type NeedsYouInboxHandle,
} from './NeedsYouInbox';
import { TemplatePickerModal } from './TemplatePickerModal';

export interface BotsViewProps {
  active?: boolean;
  lang: Lang;
  privacy: boolean;
  presentationMode: boolean;
  discardedDraft: BotDraftSnapshot | null;
  setDiscardedDraft: (draft: BotDraftSnapshot | null) => void;
  accounts: PublicAccount[];
  protectedCapacity?: ProtectedCapacityPolicy[];
  navigation?: BotsNavigation | null;
  onNavigated?: (nav: BotsNavigation) => void;
  onCountsChange?: (counts: { activeRuns: number; pendingNeedsYou: number }) => void;
  onToast: (msg: string) => void;
}

type BotsTab = 'bots' | 'needs_you';
type ProviderFilter = 'all' | 'auto' | ProviderKind;

export function botLinkTargets(nav: BotsNavigation) {
  const target = nav.targetId ?? null;
  return nav.tab === 'needs_you'
    ? { runs: null, decision: target }
    : { runs: target, decision: null };
}

export function inboxItems<T extends Pick<NeedsYouItem, 'status'>>(items: T[], filter: 'pending' | 'all') {
  return filter === 'pending' ? items.filter(i => i.status === 'pending') : items;
}

const EDITABLE = 'input, textarea, select, [contenteditable]:not([contenteditable="false"])';
const INTERACTIVE = `button, a, summary, [role="button"], ${EDITABLE}`;
const LIST_KEYS = new Set(['ArrowDown', 'ArrowUp', 'Enter', 'Escape']);
const SEARCH_KEYCAPS = ['⌘F', '↑↓', '↵'];
const RESPONSE_TOASTS: Record<string, [ko: string, en: string]> = {
  merge_worktree: ['변경 사항이 기준 브랜치에 반영되었습니다. (민감 파일 제외)', 'Changes are in your base branch, except sensitive files.'],
  discard_worktree: ['변경 사항을 폐기했습니다.', 'Discarded.'],
  acknowledge: ['확인 처리했습니다.', 'Acknowledged.'],
  dismiss: ['항목을 닫았습니다.', 'Dismissed.'],
  snooze_4h: ['4시간 더 보관합니다.', 'Kept for 4 more hours.'],
};

export function botWorktreeError(raw: string, lang: Lang, privacy: boolean): string | undefined {
  const t = botsTr(lang);
  // The API may replace a sensitive path and its trailing punctuation with [path].
  const files = !privacy && /^(?:merge_conflict|would_overwrite_ignored): (.+?);? (?:merge aborted|nothing was merged)/.exec(raw)?.[1];
  const suffix = files && files !== '[path]' ? ' · ' + files : '';
  switch (raw.split(':', 1)[0]) {
    case 'base_branch_not_checked_out': {
      const base = !privacy && /^base_branch_not_checked_out: check out (.+) first$/.exec(raw)?.[1];
      return base && base !== '[path]' ? t(`먼저 ${base} 브랜치를 체크아웃해 주세요.`, `Check out ${base} first.`)
        : t('기준 브랜치를 먼저 체크아웃해 주세요.', 'Check out the base branch first.');
    }
    case 'base_branch_unknown':
      return t('이 작업이 시작된 브랜치를 알 수 없어 병합하지 않았습니다. 브랜치는 그대로 있으니 Git에서 직접 병합해 주세요.',
        'Not merged: nocap does not know which branch this work was started from. The branch is still there; merge it yourself with git.');
    case 'invalid_base_branch':
      return t('병합 대상 브랜치가 올바르지 않아 병합하지 않았습니다. Git에서 대상 브랜치를 확인해 주세요.', 'Not merged: invalid destination branch. Check the branch in Git.');
    case 'base_dirty':
      return raw.startsWith('base_dirty: git status failed')
        ? t('병합 대상 브랜치의 상태를 확인하지 못해 병합하지 않았습니다. Git 상태를 확인한 뒤 다시 시도해 주세요.', 'Not merged: could not check the destination. Check git status and retry.')
        : t('병합하지 않았습니다. 병합 대상 브랜치를 체크아웃한 폴더에서 변경 사항을 커밋하거나 스태시한 뒤 다시 시도해 주세요.',
          'Not merged: commit or stash changes where the destination branch is checked out, then retry.');
    case 'would_overwrite_ignored':
      return t('병합하지 않았습니다. 원본 폴더의 Git 무시 파일을 덮어쓰게 됩니다. 파일을 옮기거나 이름을 바꾼 뒤 다시 시도해 주세요.',
        'Not merged: it would overwrite git-ignored files in your folder. Move or rename them, then retry.') + suffix;
    case 'merge_abort_failed':
      return t('Git이 병합을 중단하지 못했습니다. 다시 시도하기 전에 병합 대상 폴더에서 git status를 실행해 주세요.',
        'Git could not abort the merge. Run git status in the destination folder before retrying.');
    case 'merge_conflict':
      return t('충돌이 있어 병합을 취소했습니다. Git에서 충돌을 해결한 뒤 다시 시도해 주세요.', 'Merge canceled. Resolve the conflicts in Git and retry.') + suffix;
    case 'merge_signing_failed':
      return t('병합 커밋에 서명하지 못해 병합하지 않았습니다. GPG 설정을 확인하거나 터미널에서 병합해 주세요.',
        'Not merged: the merge commit could not be signed. Check your GPG setup, or merge in a terminal.');
    case 'merge_failed':
      return t('병합하지 못했습니다. Git 상태를 확인하거나 터미널에서 병합해 주세요.', 'Merge failed. Check git status or merge in a terminal.');
    case 'worktree_sensitive_commit':
      return t('민감 파일을 변경한 커밋이 있어 병합하지 않았습니다. 워크트리에서 커밋 내역을 확인해 주세요.',
        'Merge stopped because a commit changed a sensitive file. Review the worktree history.');
    case 'worktree_sensitive_only':
      return t('민감 파일만 남아 병합하지 않았습니다. 워크트리에서 직접 확인해 주세요.', 'Not merged: only sensitive files remain. Review them in the worktree.');
    case 'worktree_dirty':
      return t('병합하지 않았습니다. 워크트리의 Git 상태와 변경 사항을 확인한 뒤 다시 시도해 주세요.', 'Not merged. Check git status and review the worktree changes before retrying.');
    case 'worktree_autocommit_failed':
      return t('변경 사항을 자동으로 커밋하지 못해 병합하지 않았습니다. 워크트리에서 직접 커밋한 뒤 다시 시도해 주세요.', 'Not merged: automatic commit failed. Commit the changes in the worktree and retry.');
    case 'tampered_worktree_gitfile':
      return t('워크트리의 Git 정보가 바뀌어 있어 병합하지 않고 워크트리와 브랜치를 삭제했습니다.', 'Not merged: the worktree’s Git metadata had been changed, so nocap deleted the worktree and its branch.');
    case 'not_a_nocap_worktree':
      return t('nocap 워크트리인지 확인할 수 없어 병합하지 않았습니다. Git에서 브랜치를 확인해 주세요.', 'Not merged: could not verify the nocap worktree. Check the branch in Git.');
    case 'worktree_not_found':
    case 'cwd_not_found':
      return t('워크트리 폴더를 찾지 못해 병합하지 않았습니다. Git에서 브랜치를 확인해 주세요.', 'Not merged: worktree folder not found. Check the branch in Git.');
    case 'worktree_create_failed':
      return t('임시 워크트리를 만들지 못해 병합하지 않았습니다. 폴더 권한과 디스크 공간을 확인해 주세요.', 'Not merged: could not create a temporary worktree. Check folder permissions and disk space.');
    case 'not_a_git_repo':
    case 'git_repo_has_no_commits':
      return t('병합할 저장소나 커밋을 찾지 못했습니다. Git에서 저장소와 커밋을 확인해 주세요.', 'Not merged: check that the folder is a Git repository with commits.');
    case 'git_unavailable':
      return t('Git을 사용할 수 없어 병합하지 않았습니다. Git이 정상적으로 실행되는지 확인한 뒤 다시 시도해 주세요.', 'Not merged: Git is unavailable. Check that Git runs and retry.');
    case 'worktree_inspection_failed':
      return t('워크트리 상태를 확인하지 못해 병합하지 않았습니다. Git 상태를 확인한 뒤 다시 시도해 주세요.', 'Not merged: could not inspect the worktree. Check git status and retry.');
    default:
      if (/^git (?:symbolic-ref|status|rev-list) /.test(raw)) return t('Git 명령이 실패해 병합하지 않았습니다. Git 상태를 확인한 뒤 다시 시도해 주세요.', 'Not merged: a Git command failed. Check git status and retry.');
  }
}

/** The text a bot can be found by. Whatever the masks hide stays out of it. */
function botSearchText(bot: BotView, index: number, lang: Lang, privacy: boolean, presentationMode: boolean): string {
  const { spec, status, last_outcome: outcome } = bot;
  return foldSearchText([
    maskBotName(spec.name, index, presentationMode),
    maskBotPath(spec.cwd, privacy, presentationMode),
    spec.model,
    spec.provider ?? `auto ${BOTS_TEXT[lang].labelAutoProvider}`,
    status,
    botStatusLabel(status, lang),
    outcome,
    outcome && botOutcomeLabel(outcome, lang),
    ...(privacy || presentationMode ? [] : [spec.prompt, spec.description]),
  ]);
}

/** Keeps previous object identities for unchanged polled rows so memoized cards skip rendering. */
function reuseUnchanged<T>(prev: T[], next: T[], idOf: (item: T) => string): T[] {
  const prevById = new Map(prev.map(item => [idOf(item), item] as const));
  let changed = prev.length !== next.length;
  const merged = next.map((item, i) => {
    const old = prevById.get(idOf(item));
    const kept = old !== undefined && JSON.stringify(old) === JSON.stringify(item) ? old : item;
    if (kept !== prev[i]) changed = true;
    return kept;
  });
  return changed ? merged : prev;
}

export function BotsView({
  active = true,
  lang,
  privacy,
  presentationMode,
  discardedDraft,
  setDiscardedDraft,
  accounts,
  protectedCapacity,
  navigation,
  onNavigated,
  onCountsChange,
  onToast,
}: BotsViewProps) {
  const txt = BOTS_TEXT[lang];
  const t = botsTr(lang);

  const [tab, setTab] = useState<BotsTab>('bots');
  const [providerFilter, setProviderFilter] = useState<ProviderFilter>('all');
  const [query, setQuery] = useState('');
  // The card arrow keys continue from. Only keyboard focus draws the ring (`visible`); a click just moves the position.
  const [focusedCard, setFocusedCard] = useState<{ id: string; visible: boolean } | null>(null);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const inboxRef = useRef<NeedsYouInboxHandle | null>(null);
  const [bots, setBots] = useState<BotView[]>([]);
  const [activeRunCount, setActiveRunCount] = useState(0);
  const [pendingNeedsYouCount, setPendingNeedsYouCount] = useState(0);
  const [templates, setTemplates] = useState<readonly BotTemplate[]>(FALLBACK_BOT_TEMPLATES);

  const [needsYouFilter, setNeedsYouFilter] = useState<'pending' | 'all'>('pending');
  const currentFilter = useLatest(needsYouFilter);
  const [needsYouItems, setNeedsYouItems] = useState<NeedsYouItem[]>([]);
  const [highlight, setHighlight] = useState<NeedsYouHighlight | null>(null);
  const highlightSeq = useRef(0);

  const [loading, setLoading] = useState(true);
  const [fleetLoaded, setFleetLoaded] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const [dryRunMap, setDryRunMap] = useState<Record<string, DryRunResponse>>({});
  const [cardBusy, setCardBusy] = useState<Record<string, 'run' | 'dry_run' | 'toggle' | 'delete'>>({});
  const [needsYouBusyKeys, setNeedsYouBusyKeys] = useState<ReadonlySet<string>>(() => new Set());

  const [templatePickerOpen, setTemplatePickerOpen] = useState(false);
  const [editorSeed, setEditorSeed] = useState<BotEditorSeed | null>(null);
  const [runsTargetId, setRunsTargetId] = useState<string | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<{ bot: BotView; index: number } | null>(null);
  const [deleteBusy, setDeleteBusy] = useState(false);
  const [pauseTargetId, setPauseTargetId] = useState<string | null>(null);
  const [cliInfoOpen, setCliInfoOpen] = useState(false);
  const cliInfoId = useId();

  const privacyRef = useRef(privacy);
  privacyRef.current = privacy;
  const countsCbRef = useRef(onCountsChange);
  countsCbRef.current = onCountsChange;
  const fleetReqSeqRef = useRef(0);
  const needsYouInFlightRef = useRef<Set<string>>(new Set());
  const cardAccountsRef = useRef<BotCardAccount[]>([]);
  const cardAccounts = useMemo(() => (cardAccountsRef.current = reuseUnchanged<BotCardAccount>(cardAccountsRef.current, accounts.map(a => ({
    id: a.id, label: a.label, provider: a.provider, source: a.source, enabled: a.enabled, is_active_local: a.is_active_local,
    remaining_pct: (a.windows.find(isAggregateWeeklyWindow) ?? a.windows[0])?.remaining_percent ?? null,
  })), a => a.id)), [accounts]);

  const safeErr = useCallback(
    (e: unknown, fallback: string) =>
      !privacyRef.current && e instanceof Error && e.message ? e.message : fallback,
    [],
  );

  const loadFleet = useCallback(
    async (quiet = false) => {
      const seq = ++fleetReqSeqRef.current;
      if (!quiet) setRefreshing(true);
      try {
        const [fleetRes, nyRes] = await Promise.all([
          botsApi.listBots(),
          botsApi.listNeedsYou(currentFilter.current),
        ]);
        if (seq !== fleetReqSeqRef.current) return;
        setBots(prev => reuseUnchanged(prev, fleetRes.bots, b => b.spec.id));
        setFleetLoaded(true);
        setActiveRunCount(fleetRes.active_run_count);
        const pending = nyRes.pending_count ?? fleetRes.pending_needs_you_count;
        setPendingNeedsYouCount(pending);
        setNeedsYouItems(prev => reuseUnchanged(prev, nyRes.items, n => n.id));
        setLoadError(null);
        countsCbRef.current?.({
          activeRuns: fleetRes.active_run_count,
          pendingNeedsYou: pending,
        });
      } catch (e) {
        if (seq !== fleetReqSeqRef.current) return;
        setLoadError(safeErr(e, t('봇 상태를 불러오지 못했습니다.', 'Could not load bots fleet.')));
      } finally {
        if (seq === fleetReqSeqRef.current) {
          setLoading(false);
          setRefreshing(false);
        }
      }
    },
    [currentFilter, safeErr, t],
  );

  // A poll from a previous mount can finish after a new note was started.
  useEffect(() => {
    if (!loading && !loadError) decisionNotes.prune(needsYouItems);
  }, [loading, loadError, needsYouItems]);

  // Initial templates fetch (best-effort; falls back cleanly to FALLBACK_BOT_TEMPLATES)
  useEffect(() => {
    botsApi
      .getTemplates()
      .then(list => {
        if (list.length > 0) setTemplates(list);
      })
      .catch(() => {});
  }, []);

  // Poll fleet while active & visible (faster 4s cadence while runs are in flight)
  const hasActiveRuns = activeRunCount > 0;
  useEffect(() => {
    if (!active) return;
    void loadFleet(true);
    const ms = hasActiveRuns ? 4_000 : 15_000;
    const tick = () => {
      if (document.visibilityState !== 'hidden') void loadFleet(true);
    };
    const id = window.setInterval(tick, ms);
    document.addEventListener('visibilitychange', tick);
    return () => {
      window.clearInterval(id);
      document.removeEventListener('visibilitychange', tick);
    };
  }, [active, hasActiveRuns, loadFleet, needsYouFilter]);

  const switchTab = useCallback((next: BotsTab) => {
    setTab(next);
    setFocusedCard(null);
    // Coming back to the inbox later must not jump to an old item again.
    if (next !== 'needs_you') setHighlight(null);
  }, []);

  /** Opens the inbox on one item. A search left over from before must not hide it. */
  const revealNeedsYou = useCallback(
    (id: string | null) => {
      setQuery('');
      setHighlight(id == null ? null : { id, seq: ++highlightSeq.current });
      switchTab('needs_you');
    },
    [switchTab],
  );

  // Handle incoming deep-link navigation (`window.__nocapOpenBots` / notifications)
  useLayoutEffect(() => {
    if (!navigation) return;
    const { runs, decision } = botLinkTargets(navigation);
    setTemplatePickerOpen(false);
    setEditorSeed(null);
    setDeleteTarget(null);
    setPauseTargetId(null);
    setRunsTargetId(runs);
    if (navigation.tab === 'needs_you') revealNeedsYou(decision);
    else switchTab('bots');
    onNavigated?.(navigation);
  }, [navigation, onNavigated, revealNeedsYou, switchTab]);

  // Text typed before a mask went on can itself name what the mask hides.
  useLayoutEffect(() => {
    if (privacy || presentationMode) setQuery('');
  }, [privacy, presentationMode]);

  const runsTargetBot = useMemo(
    () => (runsTargetId ? bots.find(b => b.spec.id === runsTargetId) ?? null : null),
    [bots, runsTargetId],
  );
  // A notification can replace the editor with a run drawer that covers Undo.
  const undoReady = !!discardedDraft && canRestoreBotDraft(discardedDraft.seed.mode, fleetLoaded, !!runsTargetBot);
  // The Undo offer expires on its own, and an open editor supersedes it.
  useEffect(() => {
    if (!discardedDraft || presentationMode || !active) return;
    if (editorSeed) { setDiscardedDraft(null); return; }
    if (!undoReady) return;
    const timer = window.setTimeout(() => setDiscardedDraft(null), 20_000);
    return () => window.clearTimeout(timer);
  }, [discardedDraft, editorSeed, undoReady, presentationMode, active, setDiscardedDraft]);
  const restoreDiscardedDraft = () => {
    if (!discardedDraft || !undoReady) return;
    setEditorSeed(restoreBotDraft(discardedDraft, bots));
    setDiscardedDraft(null);
  };

  const setBotBusy = useCallback(
    (botId: string, state: 'run' | 'dry_run' | 'toggle' | 'delete' | null) => {
      setCardBusy(prev => {
        if (!state) {
          const next = { ...prev };
          delete next[botId];
          return next;
        }
        return { ...prev, [botId]: state };
      });
    },
    [],
  );

  const botIndexById = useMemo(() => new Map(bots.map((b, i) => [b.spec.id, i])), [bots]);
  const botIndexByIdRef = useLatest(botIndexById);
  const needsYouItemsRef = useLatest(needsYouItems);

  const botDisplayLabel = useCallback(
    (bot: BotView, fallbackIdx = 0) => {
      const found = botIndexByIdRef.current.get(bot.spec.id);
      return maskBotName(bot.spec.name, found ?? fallbackIdx, presentationMode);
    },
    [botIndexByIdRef, presentationMode],
  );

  const handleRefresh = useCallback(() => void loadFleet(false), [loadFleet]);
  const handleOpenRuns = useCallback((bot: BotView) => setRunsTargetId(bot.spec.id), []);
  const handleEdit = useCallback((bot: BotView) => setEditorSeed({ mode: 'edit', bot }), []);
  const handleRequestDelete = useCallback(
    (bot: BotView) => setDeleteTarget({ bot, index: botIndexByIdRef.current.get(bot.spec.id) ?? 0 }),
    [botIndexByIdRef],
  );
  const handleOpenNeedsYou = useCallback(
    (botId: string) => {
      const first = needsYouItemsRef.current.find(n => n.bot_id === botId && n.status === 'pending');
      revealNeedsYou(first?.id ?? null);
    },
    [needsYouItemsRef, revealNeedsYou],
  );

  const handleDryRun = useCallback(
    async (bot: BotView) => {
      const id = bot.spec.id;
      const label = botDisplayLabel(bot);
      setBotBusy(id, 'dry_run');
      try {
        const res = await botsApi.dryRunBot(id);
        setDryRunMap(prev => ({ ...prev, [id]: res }));
        onToast(
          res.admitted
            ? `${label}: ${txt.simAdmitted}`
            : `${label}: ${gateDenyLabel(res.deny_reason, lang) || txt.simDenied}`,
        );
      } catch (e) {
        onToast(safeErr(e, t('드라이런 평가에 실패했습니다.', 'Dry-run evaluation failed.')));
      } finally {
        setBotBusy(id, null);
      }
    },
    [botDisplayLabel, lang, onToast, safeErr, setBotBusy, t, txt.simAdmitted, txt.simDenied],
  );

  const handleRunNow = useCallback(
    async (bot: BotView) => {
      if (presentationMode) return;
      const id = bot.spec.id;
      const label = botDisplayLabel(bot);
      setBotBusy(id, 'run');
      try {
        const res = await botsApi.runBot(id, { bypass_schedule: true, bypass_gate: false });
        if (res.gate) {
          const gate = res.gate;
          setDryRunMap(prev => ({
            ...prev,
            [id]: { ...gate, next_scheduled_runs: gate.next_scheduled_runs ?? [] },
          }));
        }
        if (res.ok) {
          onToast(t(`"${label}" 실행을 시작했습니다.`, `Started "${label}".`));
        } else {
          let reason: string;
          if (res.status === 'already_running' || res.gate?.deny_reason === 'already_running') {
            reason = txt.runConflictAlreadyRunning;
          } else if (res.status === 'concurrency_limited') {
            reason = txt.runConflictConcurrencyLimited;
          } else if (res.gate?.deny_reason) {
            reason = gateDenyLabel(res.gate.deny_reason, lang);
          } else {
            reason = txt.simDenied;
          }
          onToast(`${label}: ${reason}`);
        }
        await loadFleet(true);
      } catch (e) {
        if (e instanceof HttpError && (e.status === 409 || e.status === 429)) {
          const isConcurrency = e.status === 429 || /concurren/i.test(e.message);
          const reason = isConcurrency
            ? txt.runConflictConcurrencyLimited
            : txt.runConflictAlreadyRunning;
          onToast(`${label}: ${reason}`);
          void loadFleet(true);
        } else {
          onToast(safeErr(e, t('봇 실행 요청에 실패했습니다.', 'Failed to trigger bot run.')));
        }
      } finally {
        setBotBusy(id, null);
      }
    },
    [
      botDisplayLabel,
      lang,
      loadFleet,
      onToast,
      presentationMode,
      safeErr,
      setBotBusy,
      t,
      txt.runConflictAlreadyRunning,
      txt.runConflictConcurrencyLimited,
      txt.simDenied,
    ],
  );

  /** A dry run of the previous settings says nothing about the saved ones. */
  const clearDryRun = useCallback((id: string) => {
    setDryRunMap(prev => {
      if (!(id in prev)) return prev;
      const next = { ...prev };
      delete next[id];
      return next;
    });
  }, []);

  const handleToggleEnabled = useCallback(
    async (bot: BotView, confirmed = false) => {
      if (presentationMode) return;
      const id = bot.spec.id;
      // Pausing expires what is waiting for a decision and keeps a running result out of the inbox.
      if (!confirmed && bot.spec.enabled && botPauseWarnings(bot, lang).length) {
        setPauseTargetId(id);
        return;
      }
      const label = botDisplayLabel(bot);
      const nextEnabled = !bot.spec.enabled;
      setBotBusy(id, 'toggle');
      try {
        const updated = await botsApi.updateBot(id, { enabled: nextEnabled });
        setBots(prev => prev.map(b => (b.spec.id === id ? updated : b)));
        clearDryRun(id);
        onToast(
          nextEnabled
            ? t(`"${label}" 스케줄을 활성화했습니다.`, `Enabled "${label}".`)
            : t(`"${label}" 스케줄을 일시정지했습니다.`, `Paused "${label}".`),
        );
        void loadFleet(true);
      } catch (e) {
        onToast(safeErr(e, t('상태를 변경하지 못했습니다.', 'Failed to update bot state.')));
      } finally {
        setBotBusy(id, null);
      }
    },
    [botDisplayLabel, clearDryRun, lang, loadFleet, onToast, presentationMode, safeErr, setBotBusy, t],
  );

  const handleSaveCreate = useCallback(
    async (req: CreateBotRequest) => {
      const created = await botsApi.createBot(req);
      setBots(prev => [created, ...prev]);
      const label = maskBotName(created.spec.name, 0, presentationMode);
      onToast(t(`"${label}" 봇을 생성했습니다.`, `Created bot "${label}".`));
      void loadFleet(true);
    },
    [loadFleet, onToast, presentationMode, t],
  );

  const handleSaveUpdate = useCallback(
    async (id: string, req: UpdateBotRequest) => {
      const updated = await botsApi.updateBot(id, req);
      setBots(prev => prev.map(b => (b.spec.id === id ? updated : b)));
      clearDryRun(id);
      const label = botDisplayLabel(updated);
      onToast(t(`"${label}" 설정을 저장했습니다.`, `Saved "${label}".`));
      void loadFleet(true);
    },
    [botDisplayLabel, clearDryRun, loadFleet, onToast, t],
  );

  const handleConfirmDelete = useCallback(async () => {
    if (!deleteTarget || presentationMode) return;
    const id = deleteTarget.bot.spec.id;
    const name = botDisplayLabel(deleteTarget.bot, deleteTarget.index);
    setDeleteBusy(true);
    setBotBusy(id, 'delete');
    try {
      await botsApi.deleteBot(id);
      setBots(prev => prev.filter(b => b.spec.id !== id));
      setDeleteTarget(current => current === deleteTarget ? null : current);
      onToast(t(`"${name}" 봇을 삭제했습니다.`, `Deleted "${name}".`));
      void loadFleet(true);
    } catch (e) {
      const running = e instanceof HttpError && e.status === 409 && e.message.includes('run is active');
      onToast(running ? txt.deleteWhileRunning : safeErr(e, t('봇을 삭제하지 못했습니다.', 'Failed to delete bot.')));
      if (running) void loadFleet(true);
    } finally {
      setDeleteBusy(false);
      setBotBusy(id, null);
    }
  }, [botDisplayLabel, deleteTarget, loadFleet, onToast, presentationMode, safeErr, setBotBusy, t, txt.deleteWhileRunning]);

  useEscape(Boolean(deleteTarget), () => setDeleteTarget(null), () => deleteBusy);
  const deleteTargetRunning =
    deleteTarget != null && bots.find(b => b.spec.id === deleteTarget.bot.spec.id)?.status === 'running';

  const pauseTarget = pauseTargetId ? bots.find(b => b.spec.id === pauseTargetId && b.spec.enabled) ?? null : null;

  const handleRespondNeedsYou = useCallback(
    async (item: NeedsYouItem, actionId: string, note: string) => {
      if (presentationMode) return;
      if (actionId === 'merge_worktree' && privacyRef.current && !presentationMode) {
        onToast(txt.privacyMergeBlockedHint);
        return;
      }
      if (needsYouInFlightRef.current.has(item.id)) return;
      needsYouInFlightRef.current.add(item.id);
      const key = `${item.id}:${actionId}`;
      setNeedsYouBusyKeys(prev => {
        const next = new Set(prev);
        next.add(key);
        return next;
      });
      try {
        const res = await botsApi.respondNeedsYou(item.id, {
          action_id: actionId,
          note: note.trim() || null,
        });
        if (res.item.status !== 'pending') decisionNotes.write(item.id, '');
        // The server's message is English only, and a merge names the bot's branch.
        const [ko, en] = RESPONSE_TOASTS[actionId] ?? ['결정 항목을 처리했습니다.', 'Decision applied.'];
        onToast((lang === 'en' && !privacyRef.current && res.message) || t(ko, en));
        await loadFleet(true);
      } catch (e) {
        // Every refusal is a 409, also those that leave the item pending, so the message decides.
        const conflict = e instanceof HttpError && e.status === 409 ? e.message : '';
        const worktreeMessage = botWorktreeError(conflict, lang, privacyRef.current);
        let msg: string;
        if (e instanceof HttpError && e.status === 504) {
          msg = t('서버에서 아직 처리 중입니다. 새로고침합니다.', 'Still working on the server. Refreshing.');
        } else if (worktreeMessage) {
          msg = worktreeMessage;
        } else if (conflict.includes('no longer pending')) {
          msg = t('이미 다른 곳에서 처리된 항목입니다. 목록을 갱신했습니다.', 'Already resolved elsewhere. Refreshed inbox.');
        } else if (conflict.includes('already in progress')) {
          msg = t('아직 처리 중입니다.', 'Still being processed.');
        } else {
          msg = safeErr(e, t('결정 처리를 완료하지 못했습니다.', 'Failed to apply decision.'));
        }
        onToast(msg);
        void loadFleet(true);
      } finally {
        needsYouInFlightRef.current.delete(item.id);
        setNeedsYouBusyKeys(prev => {
          if (!prev.has(key)) return prev;
          const next = new Set(prev);
          next.delete(key);
          return next;
        });
      }
    },
    [lang, loadFleet, onToast, presentationMode, safeErr, t, txt.privacyMergeBlockedHint],
  );

  const summary = useMemo(() => {
    let armed = 0;
    let gated = 0;
    let queued = 0;
    for (const b of bots) {
      if (b.spec.enabled) armed++;
      if (b.status === 'blocked_by_gate') gated++;
      if (botDeferredUntil(b)) queued++;
    }
    return { armed, running: activeRunCount, gated, queued, needsYou: pendingNeedsYouCount };
  }, [activeRunCount, bots, pendingNeedsYouCount]);

  const searchTokens = useMemo(() => foldSearchText([query]).split(/\s+/).filter(Boolean), [query]);
  const hasActiveSearch = searchTokens.length > 0;

  const filteredBots = useMemo(() => {
    if (providerFilter === 'all' && !hasActiveSearch) return bots;
    return bots.filter((b, index) => {
      if (providerFilter !== 'all' && (b.spec.provider || 'auto') !== providerFilter) return false;
      if (!hasActiveSearch) return true;
      const text = botSearchText(b, index, lang, privacy, presentationMode);
      return searchTokens.every(token => text.includes(token));
    });
  }, [bots, hasActiveSearch, lang, presentationMode, privacy, providerFilter, searchTokens]);

  // Items of a deleted bot are numbered by their place in the full list, so filtering never renames a masked card.
  const needsYouIndexById = useMemo(() => {
    const index = new Map(botIndexById);
    needsYouItems.forEach((item, i) => {
      if (!index.has(item.bot_id)) index.set(item.bot_id, i);
    });
    return index;
  }, [botIndexById, needsYouItems]);

  const inbox = useMemo(() => inboxItems(needsYouItems, needsYouFilter), [needsYouItems, needsYouFilter]);
  const filteredNeedsYou = useMemo(() => {
    if (!hasActiveSearch) return inbox;
    return inbox.filter(item => {
      const text = needsYouSearchText(item, needsYouIndexById.get(item.bot_id) ?? 0, lang, privacy, presentationMode);
      return searchTokens.every(token => text.includes(token));
    });
  }, [hasActiveSearch, inbox, lang, needsYouIndexById, presentationMode, privacy, searchTokens]);

  const shownCount = tab === 'bots' ? filteredBots.length : filteredNeedsYou.length;
  const totalCount = tab === 'bots' ? bots.length : inbox.length;
  const searchLabel =
    tab === 'bots'
      ? t('봇 이름, 작업 경로(cwd), 모델, 프롬프트, 상태 검색...', 'Search bots by name, workspace/cwd, model, prompt, or status...')
      : t('봇 이름, 요약, 변경 파일 경로 검색...', 'Search Needs You by bot name, summary, or diff paths...');

  const clearSearch = useCallback(() => {
    setQuery('');
    searchInputRef.current?.focus();
  }, []);
  const clearFilters = () => {
    setProviderFilter('all');
    clearSearch();
  };

  /** Moves the arrow-key position to a card. A card that already shows its ring keeps it. */
  const focusCard = useCallback((id: string, visible = false) => {
    setFocusedCard(cur => (cur?.id === id && (cur.visible || !visible) ? cur : { id, visible }));
  }, []);

  const searchEscape = useSearchEscape(query, () => setQuery(''), active);

  const handleKeyRef = useLatest((e: KeyboardEvent) => {
    if (!active || isModalOpen() || e.defaultPrevented) return;
    const input = searchInputRef.current;
    const target = e.target instanceof Element ? e.target : null;
    const chord = e.metaKey || e.ctrlKey;

    if (shortcutOf(e) === 'f') {
      if (!input) return;
      e.preventDefault();
      input.focus();
      input.select();
      return;
    }

    if (!LIST_KEYS.has(e.key) || e.isComposing || e.keyCode === 229) return;
    const editing = Boolean(target?.closest(EDITABLE));
    const cardAttr = tab === 'bots' ? 'data-bot-card-id' : 'data-ny-card-id';
    const cards = Array.from(rootRef.current?.querySelectorAll<HTMLElement>(`[${cardAttr}]`) ?? []);
    const at = focusedCard ? cards.findIndex(el => el.getAttribute(cardAttr) === focusedCard.id) : -1;

    if (e.key === 'Escape') {
      if (editing) return;
      if (query) {
        e.preventDefault();
        setQuery('');
      } else if (at >= 0) {
        e.preventDefault();
        setFocusedCard(null);
        if (document.activeElement === cards[at]) cards[at].blur();
      }
      return;
    }

    if (loading || chord || e.altKey || e.shiftKey) return;
    if (editing && !(target === input && e.key === 'ArrowDown')) return;

    const moveTo = (index: number) => {
      const el = cards[index];
      if (!el) return;
      e.preventDefault();
      focusCard(el.getAttribute(cardAttr) ?? '', true);
      el.focus({ preventScroll: true });
      el.scrollIntoView({ block: 'nearest' });
    };

    if (e.key === 'ArrowDown') {
      moveTo(target === input ? 0 : Math.min(at + 1, cards.length - 1));
    } else if (e.key === 'ArrowUp') {
      if (at === 0 && input) {
        e.preventDefault();
        input.focus();
      } else {
        moveTo(Math.max(at - 1, 0));
      }
    } else if (e.key === 'Enter' && focusedCard && at >= 0) {
      // Only a card that shows its focus, or holds it, answers to Enter. Its buttons keep their own.
      if (target?.closest(INTERACTIVE) || !(focusedCard.visible || target === cards[at])) return;
      e.preventDefault();
      if (e.repeat) return;
      if (tab === 'needs_you') {
        inboxRef.current?.activateItem(focusedCard.id);
      } else {
        const bot = filteredBots.find(b => b.spec.id === focusedCard.id);
        if (bot) handleOpenRuns(bot);
      }
    }
  });
  useEffect(() => {
    if (!active) return;
    const onKeyDown = (e: KeyboardEvent) => handleKeyRef.current(e);
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [active, handleKeyRef]);

  const defaultCwd = useMemo(() => bots[0]?.spec.cwd ?? '', [bots]);
  const runsTargetIdx = useMemo(
    () => (runsTargetId ? (botIndexById.get(runsTargetId) ?? 0) : 0),
    [botIndexById, runsTargetId],
  );

  return (
    <div ref={rootRef} className="space-y-4">
      {/* Top Field Instrument Control Deck */}
      <section className="bento-hero space-y-4 p-4 sm:p-5">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="min-w-0 flex-1 space-y-1">
            <div className="flex flex-wrap items-center gap-2">
              <HardwareLed
                tone={summary.running > 0 || summary.needsYou > 0 ? 'signal' : 'ok'}
                size="sm"
              />
              <span className="te-label">{txt.deckTag}</span>
              <button
                type="button"
                data-tone="muted"
                aria-expanded={cliInfoOpen}
                aria-controls={cliInfoId}
                onClick={() => setCliInfoOpen(open => !open)}
                className="te-chip inline-flex cursor-pointer items-center gap-1 rounded-[4px] border px-1.5 py-px font-mono-num text-[11px] font-semibold"
              >
                <Shield className="h-3 w-3" aria-hidden />
                <span>{t('순정 CLI · 하네스 무주입', 'Pure Native CLI · Zero-Injection')}</span>
                <span aria-hidden>{cliInfoOpen ? '▾' : '▸'}</span>
              </button>
              {summary.queued > 0 && (
                <ToneChip tone="signal">
                  <Clock className="h-3 w-3" aria-hidden />
                  <span>{t(`쿼터 리셋 대기열 ${summary.queued}`, `${summary.queued} queued for quota reset`)}</span>
                </ToneChip>
              )}
            </div>
            <div
              id={cliInfoId}
              hidden={!cliInfoOpen}
              className="te-well max-w-3xl px-3 py-2 text-xs leading-relaxed text-[var(--ink-secondary)]"
            >
              {t(
                '설치된 CLI를 작성한 프롬프트로 실행하며 시스템 프롬프트·스킬·MCP 서버를 추가하지 않습니다. CLI 기본 설정 파일은 그대로 적용되지만 API 키·엔드포인트 같은 환경 변수 재정의는 제거합니다. 샌드박스·권한 플래그는 nocap이 지정하고 Claude 원격 제어는 끕니다. API 크레딧을 쓰는 봇은 nocap 로컬 프록시를 거칩니다. 예약 실행과 즉시 실행 전에는 마지막으로 동기화된 쿼터가 보호 용량 + 안전 마진 + 최소 잉여 이상인지 확인합니다.',
                "nocap runs your installed CLI with your prompt and adds no system prompt, skills or MCP servers. Your CLI's default config files still apply, but environment overrides such as API keys and endpoints are removed. nocap does set sandbox/permission flags, and turns off Claude remote control. Bots that use API credit go through nocap's local proxy. Before scheduled runs and runs you start here, the gate checks that the last synced quota is at least Protected Capacity + safety margin + minimum surplus.",
              )}
            </div>
            <h1 className="text-base font-bold tracking-tight text-[var(--ink)] sm:text-lg">
              {txt.deckTitle}
            </h1>
            <p className="max-w-3xl text-xs leading-relaxed text-[var(--ink-secondary)]">
              {txt.deckSubtitle}
            </p>
          </div>

          {/* Primary Deck Controls */}
          <div className="flex flex-wrap items-center gap-2">
            <SegmentedControl
              ariaLabel={txt.deckTitle}
              value={tab}
              onChange={switchTab}
              options={[
                {
                  id: 'bots',
                  label: (
                    <span className="inline-flex items-center gap-1.5">
                      <Bot className="h-3.5 w-3.5" aria-hidden />
                      <span>{txt.tabBots}</span>
                      <span className="font-mono-num text-[10.5px] opacity-75">{bots.length}</span>
                    </span>
                  ),
                },
                {
                  id: 'needs_you',
                  label: (
                    <span className="inline-flex items-center gap-1.5">
                      <Inbox className="h-3.5 w-3.5" aria-hidden />
                      <span>{txt.tabNeedsYou}</span>
                      {summary.needsYou > 0 && (
                        <span
                          data-tone="signal"
                          className="te-chip rounded-[3px] border px-1 py-0 font-mono-num text-[10px] font-bold"
                        >
                          {summary.needsYou}
                        </span>
                      )}
                    </span>
                  ),
                },
              ]}
            />

            <button
              type="button"
              onClick={() => void loadFleet(false)}
              disabled={refreshing}
              title={txt.btnRefresh}
              className="te-key inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 py-1.5 text-xs font-semibold text-[var(--ink-secondary)] disabled:opacity-45"
            >
              <RefreshCw className={`h-3.5 w-3.5 ${refreshing ? 'animate-spin' : ''}`} aria-hidden />
              <span className="hidden sm:inline">{txt.btnRefresh}</span>
            </button>

            <button
              type="button"
              disabled={presentationMode}
              title={presentationMode ? txt.demoReadOnlyBanner : txt.btnFromTemplate}
              onClick={() => setTemplatePickerOpen(true)}
              className="te-key-primary inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-3 py-1.5 text-xs font-semibold disabled:cursor-not-allowed disabled:opacity-45"
            >
              <Layers className="h-3.5 w-3.5" aria-hidden />
              <span>+ {txt.btnFromTemplate}</span>
            </button>

            <button
              type="button"
              disabled={presentationMode}
              title={presentationMode ? txt.demoReadOnlyBanner : txt.btnNewBot}
              onClick={() => setEditorSeed({ mode: 'create', defaultCwd })}
              className="te-key-primary inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-3 py-1.5 text-xs font-semibold disabled:cursor-not-allowed disabled:opacity-45"
            >
              <Plus className="h-3.5 w-3.5" aria-hidden />
              <span>{txt.btnNewBot}</span>
            </button>
          </div>
        </div>

        {presentationMode && (
          <div className="te-well flex items-center gap-2 px-3 py-2 text-xs text-[var(--ink-secondary)]">
            <Presentation className="h-3.5 w-3.5 shrink-0 text-[var(--signal)]" aria-hidden />
            <span>{txt.demoReadOnlyBanner}</span>
          </div>
        )}

        {/* 4-Channel Summary Telemetry Strip */}
        <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-4">
          <div className="te-well flex items-center justify-between px-3 py-2.5">
            <div>
              <div className="te-label">{txt.metricArmed}</div>
              <div className="te-readout mt-1 text-[20px]">{summary.armed}</div>
            </div>
            <HardwareLed tone={summary.armed > 0 ? 'ok' : 'idle'} size="sm" />
          </div>

          <div className="te-well flex items-center justify-between px-3 py-2.5">
            <div>
              <div className="te-label">{txt.metricRunning}</div>
              <div className="te-readout mt-1 text-[20px]">{summary.running}</div>
            </div>
            <HardwareLed tone={summary.running > 0 ? 'signal' : 'idle'} size="sm" />
          </div>

          <div className="te-well flex items-center justify-between px-3 py-2.5">
            <div>
              <div className="te-label">{txt.metricGated}</div>
              <div className="te-readout mt-1 text-[20px]">{summary.gated}</div>
            </div>
            <HardwareLed tone={summary.gated > 0 ? 'warn' : 'idle'} size="sm" />
          </div>

          <button
            type="button"
            onClick={() => switchTab('needs_you')}
            className="te-well flex cursor-pointer items-center justify-between px-3 py-2.5 text-left transition-colors hover:bg-[var(--surface-hover)]"
          >
            <div>
              <div className="te-label">{txt.metricNeedsYou}</div>
              <div
                className="te-readout mt-1 text-[20px]"
                style={summary.needsYou > 0 ? { color: 'var(--signal)' } : undefined}
              >
                {summary.needsYou}
              </div>
            </div>
            <HardwareLed tone={summary.needsYou > 0 ? 'signal' : 'idle'} size="sm" />
          </button>
        </div>
      </section>

      {loadError && <Notice tone="warn">{loadError}</Notice>}

      {/* Search Instrument: one bar for both sub-views */}
      {!loading && (
        <div
          role="search"
          className="te-well flex min-w-0 items-center gap-2.5 px-3 py-2 transition-shadow focus-within:border-[var(--ink-muted)] focus-within:ring-2 focus-within:ring-[var(--ink)]/10"
        >
          <Search className="h-3.5 w-3.5 shrink-0 text-[var(--ink-muted)]" aria-hidden />
          <input
            ref={searchInputRef}
            type="text"
            role="searchbox"
            value={query}
            onChange={e => setQuery(e.target.value)}
            onFocus={() => setFocusedCard(null)}
            {...searchEscape}
            placeholder={searchLabel}
            aria-label={searchLabel}
            aria-keyshortcuts="Meta+F Control+F"
            autoComplete="off"
            spellCheck={false}
            className="min-w-0 flex-1 scroll-mt-20 bg-transparent text-xs text-ellipsis text-[var(--ink)] outline-none placeholder:text-[var(--ink-muted)] focus-visible:outline-none"
          />
          {query && (
            <button
              type="button"
              onClick={clearSearch}
              aria-label={t('검색 지우기', 'Clear search')}
              title={t('검색 지우기', 'Clear search') + ' · Esc'}
              className="shrink-0 cursor-pointer rounded-[4px] p-0.5 text-[var(--ink-muted)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]"
            >
              <X className="h-3.5 w-3.5" aria-hidden />
            </button>
          )}
          <span
            aria-hidden
            className={`shrink-0 font-mono-num text-[11px] font-semibold ${shownCount < totalCount ? 'text-[var(--ink)]' : 'text-[var(--ink-muted)]'}`}
          >
            {shownCount} / {totalCount}
          </span>
          <span role="status" className="sr-only">
            {t(`${totalCount}개 중 ${shownCount}개 표시`, `Showing ${shownCount} of ${totalCount}`)}
          </span>
          <span
            aria-hidden
            title={t('⌘F 검색 · ↑↓ 이동 · ↵ 열기', '⌘F search · ↑↓ move · ↵ open')}
            className="hidden shrink-0 items-center gap-1 border-l border-dashed border-[var(--border)] pl-2.5 md:flex"
          >
            {SEARCH_KEYCAPS.map(cap => (
              <kbd
                key={cap}
                className="rounded-[4px] border border-[var(--border-strong)] bg-[var(--surface)] px-1.5 py-0.5 font-mono-num text-[10px] leading-none text-[var(--ink-muted)] shadow-[0_1px_0_var(--border-strong)]"
              >
                {cap}
              </kbd>
            ))}
          </span>
        </div>
      )}

      {/* Active Sub-View: Bots Fleet vs Needs You Inbox */}
      {loading ? (
        <div className="flex items-center justify-center gap-2 py-20 font-mono-num text-xs text-[var(--ink-muted)]">
          <Loader2 className="h-4 w-4 animate-spin" aria-hidden />
          <span>{t('불러오는 중...', 'Loading bots...')}</span>
        </div>
      ) : tab === 'needs_you' ? (
        <NeedsYouInbox
          ref={inboxRef}
          items={filteredNeedsYou}
          filter={needsYouFilter}
          loading={refreshing}
          lang={lang}
          privacy={privacy}
          presentationMode={presentationMode}
          highlight={highlight}
          busyKeys={needsYouBusyKeys}
          botIndexById={needsYouIndexById}
          hasActiveSearch={hasActiveSearch}
          totalCount={inbox.length}
          onClearSearch={clearSearch}
          focusedId={focusedCard?.id ?? null}
          focusVisible={focusedCard?.visible}
          onFocusItem={focusCard}
          onFilterChange={setNeedsYouFilter}
          onRefresh={handleRefresh}
          onRespond={handleRespondNeedsYou}
          onOpenBotRuns={setRunsTargetId}
        />
      ) : (
        <section className="space-y-3">
          {bots.length > 0 && (
            <div className="flex flex-wrap items-center gap-1.5">
              {(
                [
                  ['all', txt.filterAll],
                  ['auto', txt.filterAuto],
                  ['codex', 'Codex'],
                  ['claude', 'Claude'],
                  ['antigravity', 'Antigravity'],
                ] as const
              ).map(([id, label]) => {
                const activeFilter = providerFilter === id;
                const isProvider = id === 'codex' || id === 'claude' || id === 'antigravity';
                return (
                  <button
                    key={id}
                    type="button"
                    onClick={() => setProviderFilter(id)}
                    className={`inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 py-1 text-xs font-semibold ${
                      activeFilter ? 'te-key-primary' : 'te-key text-[var(--ink-secondary)]'
                    }`}
                  >
                    {isProvider && (
                      <HardwareLed
                        tone="custom"
                        color={id === 'codex' && activeFilter ? 'var(--btn-primary-ink)' : providerAccent[id]}
                        size="xs"
                      />
                    )}
                    <span>{label}</span>
                  </button>
                );
              })}
            </div>
          )}

          {bots.length > 0 && filteredBots.length === 0 ? (
            <div className="bento-card space-y-3 px-6 py-12 text-center">
              <div className="mx-auto flex size-10 items-center justify-center rounded-[8px] border border-[var(--border)] bg-[var(--surface-subtle)] text-[var(--ink-muted)]">
                <Search className="h-5 w-5" aria-hidden />
              </div>
              <h3 className="text-sm font-bold text-[var(--ink)]">
                {t('일치하는 봇이 없습니다', 'No bots match the current filter')}
              </h3>
              <button
                type="button"
                onClick={clearFilters}
                className="te-key inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-3 py-1.5 text-xs font-semibold"
              >
                <X className="h-3.5 w-3.5" aria-hidden />
                <span>{t('필터 초기화', 'Clear filters')}</span>
              </button>
            </div>
          ) : bots.length === 0 ? (
            <div className="bento-card space-y-3 px-6 py-12 text-center">
              <div className="mx-auto flex size-10 items-center justify-center rounded-[8px] border border-[var(--border)] bg-[var(--surface-subtle)] text-[var(--ink-muted)]">
                <Bot className="h-5 w-5" aria-hidden />
              </div>
              <div className="space-y-1">
                <h3 className="text-sm font-bold text-[var(--ink)]">{txt.emptyFleetTitle}</h3>
                <p className="mx-auto max-w-md text-xs leading-relaxed text-[var(--ink-muted)]">
                  {txt.emptyFleetBody}
                </p>
              </div>
              {!presentationMode && (
                <div className="flex flex-wrap items-center justify-center gap-2 pt-1">
                  <button
                    type="button"
                    onClick={() => setTemplatePickerOpen(true)}
                    className="te-key-primary inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-3 py-1.5 text-xs font-semibold"
                  >
                    <Layers className="h-3.5 w-3.5" aria-hidden />
                    <span>+ {txt.btnFromTemplate}</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => setEditorSeed({ mode: 'create', defaultCwd })}
                    className="te-key inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-3 py-1.5 text-xs font-semibold"
                  >
                    <Plus className="h-3.5 w-3.5" aria-hidden />
                    <span>{txt.btnNewBot}</span>
                  </button>
                </div>
              )}
            </div>
          ) : (
            <div className="grid grid-cols-1 gap-3.5 md:grid-cols-2">
              {filteredBots.map((b, idx) => {
                const fleetIdx = botIndexById.get(b.spec.id) ?? idx;
                const isFocused = focusedCard?.id === b.spec.id;
                return (
                  // A one-column grid, so the card still fills its row like the direct grid child it used to be.
                  <div
                    key={b.spec.id}
                    data-bot-card-id={b.spec.id}
                    role="group"
                    aria-label={maskBotName(b.spec.name, fleetIdx, presentationMode)}
                    tabIndex={isFocused ? 0 : -1}
                    onPointerDown={() => focusCard(b.spec.id)}
                    onFocus={e => focusCard(b.spec.id, isCardFocusVisible(e))}
                    className={`grid min-w-0 scroll-mt-20 scroll-mb-4 grid-cols-1 rounded-[10px] outline-none ${
                      isFocused && focusedCard.visible ? CARD_FOCUS_RING : ''
                    }`}
                  >
                    <BotCard
                      bot={b}
                      index={fleetIdx}
                      lang={lang}
                      privacy={privacy}
                      presentationMode={presentationMode}
                      accounts={cardAccounts}
                      protectedCapacity={protectedCapacity}
                      dryRunResult={dryRunMap[b.spec.id] ?? null}
                      busyAction={cardBusy[b.spec.id] ?? null}
                      onDryRun={handleDryRun}
                      onRunNow={handleRunNow}
                      onOpenRuns={handleOpenRuns}
                      onEdit={handleEdit}
                      onToggleEnabled={handleToggleEnabled}
                      onDelete={handleRequestDelete}
                      onOpenNeedsYou={handleOpenNeedsYou}
                    />
                  </div>
                );
              })}
            </div>
          )}
        </section>
      )}

      {/* Modals & Drawers */}
      {!presentationMode && (
        <TemplatePickerModal
          open={templatePickerOpen}
          lang={lang}
          templates={templates}
          onClose={() => setTemplatePickerOpen(false)}
          onSelect={tpl => {
            setTemplatePickerOpen(false);
            setEditorSeed({ mode: 'create', template: tpl, defaultCwd });
          }}
        />
      )}

      {!presentationMode && editorSeed && (
        <BotEditorModal
          open
          seed={editorSeed}
          liveBot={editorSeed?.bot && bots.find(b => b.spec.id === editorSeed.bot?.spec.id)}
          lang={lang}
          privacy={privacy}
          presentationMode={presentationMode}
          accounts={accounts}
          onClose={() => setEditorSeed(current => current === editorSeed ? null : current)}
          onSaveCreate={handleSaveCreate}
          onSaveUpdate={handleSaveUpdate}
          onToast={onToast}
          onDiscardDraft={setDiscardedDraft}
        />
      )}

      {/* Undo strip: names no bot, so it is safe under privacy masking. */}
      {discardedDraft && !presentationMode && active && (
        <div
          role="status"
          className="fixed bottom-5 left-1/2 z-40 flex max-w-[calc(100vw-1.5rem)] -translate-x-1/2 items-center gap-3 rounded-[8px] border border-[var(--border-strong)] bg-[var(--surface)] px-3.5 py-2 text-xs font-semibold text-[var(--ink)] shadow-xl"
        >
          <span>{t('저장하지 않은 변경 사항을 버렸습니다.', 'Unsaved changes discarded.')}</span>
          <button
            type="button"
            disabled={!undoReady}
            onClick={restoreDiscardedDraft}
            className="te-key-primary inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 py-1 text-xs font-semibold disabled:cursor-not-allowed disabled:opacity-45"
          >
            <Undo2 className="h-3.5 w-3.5" aria-hidden />
            <span>{t('복원', 'Undo')}</span>
          </button>
          <button
            type="button"
            onClick={() => setDiscardedDraft(null)}
            aria-label={txt.btnClose}
            className="te-key inline-flex size-6 cursor-pointer items-center justify-center rounded-[5px] text-[var(--ink-muted)]"
          >
            <X className="h-3.5 w-3.5" aria-hidden />
          </button>
        </div>
      )}

      <BotRunsDrawer
        key={runsTargetId}
        bot={runsTargetBot}
        botIndex={runsTargetIdx}
        lang={lang}
        privacy={privacy}
        presentationMode={presentationMode}
        onClose={() => setRunsTargetId(null)}
        onOpenNeedsYouItem={revealNeedsYou}
        onToast={onToast}
      />

      {pauseTarget && !presentationMode && (
        <BotPauseDialog
          bot={pauseTarget}
          lang={lang}
          onClose={() => setPauseTargetId(null)}
          onConfirm={() => { setPauseTargetId(null); void handleToggleEnabled(pauseTarget, true); }}
        />
      )}

      {deleteTarget && !presentationMode && (
        <ModalShell
          framed
          labelledBy="bot-delete-confirm-title"
          onClose={() => setDeleteTarget(null)}
          canClose={() => !deleteBusy}
          className="max-w-md p-5"
        >
          <h3 id="bot-delete-confirm-title" className="text-sm font-bold tracking-tight">
            {txt.confirmDeleteTitle}
          </h3>
          <p className="mt-2 text-xs leading-relaxed text-[var(--ink-secondary)]">
            <strong className="text-[var(--ink)]">
              {botDisplayLabel(deleteTarget.bot, deleteTarget.index)}
            </strong>{' '}
            — {txt.confirmDeleteBody}
          </p>
          {deleteTargetRunning && (
            <p role="status" className="mt-2 text-xs font-semibold text-[var(--warn-ink)]">{txt.deleteWhileRunning}</p>
          )}
          <div className="mt-5 flex items-center justify-end gap-2">
            <button
              type="button"
              disabled={deleteBusy}
              onClick={() => setDeleteTarget(null)}
              className="te-key cursor-pointer rounded-[6px] px-3 py-1.5 text-xs font-semibold text-[var(--ink-secondary)] disabled:opacity-45"
            >
              {txt.btnCancel}
            </button>
            <button
              type="button"
              data-tone="danger"
              disabled={deleteBusy || deleteTargetRunning}
              onClick={() => void handleConfirmDelete()}
              className="te-key inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-3.5 py-1.5 text-xs font-bold disabled:opacity-50"
            >
              {deleteBusy && <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden />}
              <span>{txt.btnDelete}</span>
            </button>
          </div>
        </ModalShell>
      )}
    </div>
  );
}

export default BotsView;
