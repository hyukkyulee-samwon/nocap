import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Bot,
  Clock,
  Inbox,
  Layers,
  Loader2,
  Plus,
  Presentation,
  RefreshCw,
  Shield,
  Undo2,
  X,
} from 'lucide-react';
import type { Lang } from '../../i18n';
import { HttpError } from '../../api';
import type { ProtectedCapacityPolicy, ProviderKind, PublicAccount } from '../../types';
import { providerAccent } from '../../utils';
import { BOTS_TEXT, botsTr, gateDenyLabel } from '../../botsI18n';
import { HardwareLed, SegmentedControl, ToneChip } from '../InstrumentPrimitives';
import { ModalShell, Notice, useEscape, useLatest } from '../modalShared';
import { BotCard } from './BotCard';
import { BotEditorModal, type BotDraftSnapshot, type BotEditorSeed } from './BotEditorModal';
import { BotRunsDrawer } from './BotRunsDrawer';
import { botsApi } from './botsApi';
import {
  botDeferredUntil,
  FALLBACK_BOT_TEMPLATES,
  maskBotName,
  type BotsNavigation,
  type BotTemplate,
  type BotView,
  type CreateBotRequest,
  type DryRunResponse,
  type NeedsYouItem,
  type UpdateBotRequest,
} from './botsTypes';
import { NeedsYouInbox } from './NeedsYouInbox';
import { TemplatePickerModal } from './TemplatePickerModal';

export interface BotsViewProps {
  active?: boolean;
  lang: Lang;
  privacy: boolean;
  presentationMode: boolean;
  accounts: PublicAccount[];
  protectedCapacity?: ProtectedCapacityPolicy[];
  navigation?: BotsNavigation | null;
  onNavigated?: (nav: BotsNavigation) => void;
  onCountsChange?: (counts: { activeRuns: number; pendingNeedsYou: number }) => void;
  onToast: (msg: string) => void;
}

type ProviderFilter = 'all' | 'auto' | ProviderKind;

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
  accounts,
  protectedCapacity,
  navigation,
  onNavigated,
  onCountsChange,
  onToast,
}: BotsViewProps) {
  const txt = BOTS_TEXT[lang];
  const t = botsTr(lang);

  const [tab, setTab] = useState<'bots' | 'needs_you'>('bots');
  const [providerFilter, setProviderFilter] = useState<ProviderFilter>('all');
  const [bots, setBots] = useState<BotView[]>([]);
  const [activeRunCount, setActiveRunCount] = useState(0);
  const [pendingNeedsYouCount, setPendingNeedsYouCount] = useState(0);
  const [templates, setTemplates] = useState<readonly BotTemplate[]>(FALLBACK_BOT_TEMPLATES);

  const [needsYouFilter, setNeedsYouFilter] = useState<'pending' | 'all'>('pending');
  const [needsYouItems, setNeedsYouItems] = useState<NeedsYouItem[]>([]);
  const [highlightNeedsYouId, setHighlightNeedsYouId] = useState<string | null>(null);

  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const [dryRunMap, setDryRunMap] = useState<Record<string, DryRunResponse>>({});
  const [cardBusy, setCardBusy] = useState<Record<string, 'run' | 'dry_run' | 'toggle' | 'delete'>>({});
  const [needsYouBusyKeys, setNeedsYouBusyKeys] = useState<ReadonlySet<string>>(() => new Set());

  const [templatePickerOpen, setTemplatePickerOpen] = useState(false);
  const [editorSeed, setEditorSeed] = useState<BotEditorSeed | null>(null);
  const [discardedDraft, setDiscardedDraft] = useState<BotDraftSnapshot | null>(null);
  const [runsTargetId, setRunsTargetId] = useState<string | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<{ bot: BotView; index: number } | null>(null);
  const [deleteBusy, setDeleteBusy] = useState(false);

  const privacyRef = useRef(privacy);
  privacyRef.current = privacy;
  const countsCbRef = useRef(onCountsChange);
  countsCbRef.current = onCountsChange;
  const fleetReqSeqRef = useRef(0);
  const needsYouInFlightRef = useRef<Set<string>>(new Set());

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
          botsApi.listNeedsYou(needsYouFilter),
        ]);
        if (seq !== fleetReqSeqRef.current) return;
        setBots(prev => reuseUnchanged(prev, fleetRes.bots, b => b.spec.id));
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
    [needsYouFilter, safeErr, t],
  );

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
  }, [active, hasActiveRuns, loadFleet]);

  // Handle incoming deep-link navigation (`window.__nocapOpenBots` / notifications)
  useEffect(() => {
    if (!navigation) return;
    setTab(navigation.tab);
    if (navigation.tab === 'needs_you') {
      setHighlightNeedsYouId(navigation.targetId ?? null);
    } else if (navigation.targetId) {
      setRunsTargetId(navigation.targetId);
    }
    onNavigated?.(navigation);
  }, [navigation, onNavigated]);

  // The Undo offer expires on its own, and an open editor supersedes it.
  useEffect(() => {
    if (!discardedDraft) return;
    if (editorSeed) { setDiscardedDraft(null); return; }
    const timer = window.setTimeout(() => setDiscardedDraft(null), 20_000);
    return () => window.clearTimeout(timer);
  }, [discardedDraft, editorSeed]);
  const restoreDiscardedDraft = () => {
    if (!discardedDraft) return;
    const { seed, form, name, description, cwd, prompt } = discardedDraft;
    setEditorSeed({ ...seed, draft: form ?? { name, description, cwd, prompt } });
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
      setHighlightNeedsYouId(first?.id ?? null);
      setTab('needs_you');
    },
    [needsYouItemsRef],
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

  const handleToggleEnabled = useCallback(
    async (bot: BotView) => {
      if (presentationMode) return;
      const id = bot.spec.id;
      const label = botDisplayLabel(bot);
      const nextEnabled = !bot.spec.enabled;
      setBotBusy(id, 'toggle');
      try {
        const updated = await botsApi.updateBot(id, { enabled: nextEnabled });
        setBots(prev => prev.map(b => (b.spec.id === id ? updated : b)));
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
    [botDisplayLabel, loadFleet, onToast, presentationMode, safeErr, setBotBusy, t],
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
      const label = botDisplayLabel(updated);
      onToast(t(`"${label}" 설정을 저장했습니다.`, `Saved "${label}".`));
      void loadFleet(true);
    },
    [botDisplayLabel, loadFleet, onToast, t],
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
      setDeleteTarget(null);
      onToast(t(`"${name}" 봇을 삭제했습니다.`, `Deleted "${name}".`));
      void loadFleet(true);
    } catch (e) {
      onToast(safeErr(e, t('봇을 삭제하지 못했습니다.', 'Failed to delete bot.')));
    } finally {
      setDeleteBusy(false);
      setBotBusy(id, null);
    }
  }, [botDisplayLabel, deleteTarget, loadFleet, onToast, presentationMode, safeErr, setBotBusy, t]);

  useEscape(Boolean(deleteTarget), () => setDeleteTarget(null), () => deleteBusy);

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
        onToast(
          res.message ||
            t('결정 항목을 처리했습니다.', 'Decision applied.'),
        );
        await loadFleet(true);
      } catch (e) {
        if (e instanceof HttpError && e.status === 409) {
          onToast(t('이미 다른 곳에서 처리된 항목입니다. 목록을 갱신했습니다.', 'Already resolved elsewhere. Refreshed inbox.'));
          void loadFleet(true);
        } else {
          onToast(safeErr(e, t('결정 처리를 완료하지 못했습니다.', 'Failed to apply decision.')));
        }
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
    [loadFleet, onToast, presentationMode, safeErr, t, txt.privacyMergeBlockedHint],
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

  const filteredBots = useMemo(() => {
    if (providerFilter === 'all') return bots;
    if (providerFilter === 'auto') return bots.filter(b => !b.spec.provider);
    return bots.filter(b => b.spec.provider === providerFilter);
  }, [bots, providerFilter]);

  const defaultCwd = useMemo(() => bots[0]?.spec.cwd ?? '', [bots]);
  const runsTargetBot = useMemo(
    () => (runsTargetId ? bots.find(b => b.spec.id === runsTargetId) ?? null : null),
    [bots, runsTargetId],
  );
  const runsTargetIdx = useMemo(
    () => (runsTargetId ? (botIndexById.get(runsTargetId) ?? 0) : 0),
    [botIndexById, runsTargetId],
  );

  return (
    <div className="space-y-4">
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
              <ToneChip tone="muted">
                <Shield className="h-3 w-3" aria-hidden />
                <span>{txt.zeroInjectionBadge}</span>
              </ToneChip>
              {summary.queued > 0 && (
                <ToneChip tone="signal">
                  <Clock className="h-3 w-3" aria-hidden />
                  <span>{t(`쿼터 리셋 대기열 ${summary.queued}`, `${summary.queued} queued for quota reset`)}</span>
                </ToneChip>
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
              onChange={setTab}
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
              <span>+ {txt.btnNewBot}</span>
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
            onClick={() => setTab('needs_you')}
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

      {/* Active Sub-View: Bots Fleet vs Needs You Inbox */}
      {loading ? (
        <div className="flex items-center justify-center gap-2 py-20 font-mono-num text-xs text-[var(--ink-muted)]">
          <Loader2 className="h-4 w-4 animate-spin" aria-hidden />
          <span>{t('불러오는 중...', 'Loading bots...')}</span>
        </div>
      ) : tab === 'needs_you' ? (
        <NeedsYouInbox
          items={needsYouItems}
          filter={needsYouFilter}
          loading={refreshing}
          lang={lang}
          privacy={privacy}
          presentationMode={presentationMode}
          highlightId={highlightNeedsYouId}
          busyKeys={needsYouBusyKeys}
          botIndexById={botIndexById}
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

          {filteredBots.length === 0 ? (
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
                    <span>+ {txt.btnNewBot}</span>
                  </button>
                </div>
              )}
            </div>
          ) : (
            <div className="grid grid-cols-1 gap-3.5 md:grid-cols-2">
              {filteredBots.map((b, idx) => {
                const fleetIdx = botIndexById.get(b.spec.id) ?? idx;
                return (
                  <BotCard
                    key={b.spec.id}
                    bot={b}
                    index={fleetIdx}
                    lang={lang}
                    privacy={privacy}
                    presentationMode={presentationMode}
                    accounts={accounts}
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

      {!presentationMode && (
        <BotEditorModal
          open={Boolean(editorSeed)}
          seed={editorSeed}
          lang={lang}
          privacy={privacy}
          presentationMode={presentationMode}
          accounts={accounts}
          onClose={() => setEditorSeed(null)}
          onSaveCreate={handleSaveCreate}
          onSaveUpdate={handleSaveUpdate}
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
            onClick={restoreDiscardedDraft}
            className="te-key-primary inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 py-1 text-xs font-semibold"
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
        bot={runsTargetBot}
        botIndex={runsTargetIdx}
        lang={lang}
        privacy={privacy}
        presentationMode={presentationMode}
        onClose={() => setRunsTargetId(null)}
        onOpenNeedsYouItem={nyId => {
          setHighlightNeedsYouId(nyId);
          setTab('needs_you');
        }}
      />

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
              disabled={deleteBusy}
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
