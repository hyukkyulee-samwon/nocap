import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowDown,
  ArrowLeftRight,
  ArrowUp,
  ArrowUpRight,
  ChevronDown,
  Copy,
  Download,
  FileText,
  FolderOpen,
  PanelLeftClose,
  PanelLeftOpen,
  Plus,
  RefreshCw,
  Search,
  Smartphone,
  Square,
  Terminal,
  X,
} from 'lucide-react';
import { api } from '../api';
import type { Lang } from '../i18n';
import type { BurnRecommendation, HarnessThreadSummary, LiveRateLimit, ProviderCapabilities, ProviderKind, ProviderSettings, PublicAccount, SessionDetail, SessionMessage, SessionSummary, ThreadRunStatus } from '../types';
import {
  formatCountdown,
  formatShortDate,
  formatTokens,
  maskIdentity,
  providerMeta,
  quotaFillColor,
} from '../utils';
import { useCommandId, useHarnessStream } from './studio/useHarnessStream';
import ProviderControlsBar, { accentStyle, AvailabilityBanner, defaultSettingsFor, ProviderMark, providerStyle, withoutDangerousModes } from './studio/ProviderControlsBar';
import ChatItemRenderer, { itemDiff, reconcileHistory, PlanCard, PriorConversation, Transcript, type HistoryBoundary } from './studio/ChatItemRenderer';
import ApprovalCard from './studio/ApprovalCard';
import DiffDrawer, { DiffStat } from './studio/DiffDrawer';

const providers: ProviderKind[] = ['codex', 'claude', 'antigravity'];
// How far from the end a transcript may sit before "jump to latest" is offered.
const LATEST_THRESHOLD = 80;
const fieldClass = 'w-full rounded-xl border border-[var(--border-strong)] bg-[var(--surface-subtle)] px-3 py-2 text-xs text-[var(--ink)] outline-none transition-shadow focus:border-[var(--ink-muted)] focus:ring-2 focus:ring-[var(--ink)]/10';
const latestButton = 'absolute bottom-3 left-1/2 z-10 inline-flex -translate-x-1/2 items-center gap-1 rounded-full border border-[var(--border-strong)] bg-[var(--surface)] px-3 py-1.5 text-xs font-medium text-[var(--ink)] shadow-md hover:bg-[var(--surface-hover)]';

// The chat pane's chrome. Colours resolve inside the pane's `data-provider-skin`
// scope; the title face and pill shape are each provider's own.
const headerBar = 'flex min-h-[52px] shrink-0 flex-wrap items-center gap-x-3 gap-y-1.5 border-b border-[var(--chat-header-border)] bg-[var(--chat-header-bg)] px-4 py-1.5';
const titleFace: Record<ProviderKind, string> = {
  codex: 'text-[14.5px] font-semibold tracking-[-0.01em]',
  claude: 'font-serif text-[16px] font-medium',
  antigravity: 'text-[14.5px] font-medium tracking-[-0.005em]',
};
const headerPill = 'inline-flex shrink-0 items-center gap-1.5 border border-[var(--chat-pill-border)] bg-[var(--chat-pill-bg)] px-2.5 py-1 text-[11.5px] font-medium text-[var(--ink-secondary)]';
const headerAction = ' transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:opacity-45';
const iconButton = 'rounded-lg p-1.5 text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:opacity-45';
const tintedPill = 'inline-flex shrink-0 items-center gap-1.5 rounded-full border border-[color-mix(in_srgb,var(--chat-accent)_28%,transparent)] bg-[var(--chat-accent-soft)] px-2.5 py-1 text-[11.5px] font-medium text-[var(--chat-accent-ink)]';

interface Props {
  lang: Lang;
  privacy: boolean;
  accounts: PublicAccount[];
  recommendations: BurnRecommendation[];
  onActivateCodex: (account: PublicAccount) => void;
  onOpenPairing: () => void;
  onToast: (msg: string) => void;
}

function useComposerGuard() {
  const composing = useRef<EventTarget | null>(null);
  const imeKey = useRef(false);
  const composingTap = useRef(false);
  const isComposing = () => composing.current instanceof Element && composing.current.isConnected;
  const formEvents = {
    onCompositionStart: (e: React.CompositionEvent) => { composing.current = e.target; },
    onCompositionEnd: () => { composing.current = null; },
    onKeyDownCapture: (e: React.KeyboardEvent) => {
      composingTap.current = false;
      imeKey.current = e.nativeEvent.isComposing || e.keyCode === 229;
    },
    onKeyUpCapture: () => { imeKey.current = false; },
    onPointerDownCapture: () => {
      // A submit button may blur the field and end composition before its click.
      composingTap.current = isComposing() || imeKey.current;
      imeKey.current = false;
    },
    onClickCapture: (e: React.MouseEvent) => {
      if (composingTap.current && e.target instanceof Element && e.target.closest('button[type="submit"]')) {
        e.preventDefault();
      }
      composingTap.current = false;
    },
    onBlur: (e: React.FocusEvent) => {
      if (composing.current === e.target) composing.current = null;
      imeKey.current = false;
    },
  };
  const blocked = () => isComposing() || imeKey.current;
  return { formEvents, blocked, submit: (event: React.FormEvent, action: () => void) => {
    event.preventDefault();
    if (!blocked()) action();
  } };
}

function stripMarkdownPreview(raw: string): string {
  return raw
    .replace(/```[\s\S]*?```/g, ' [code] ')
    .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
    .replace(/[*_`#>~]+/g, '')
    .replace(/\s+/g, ' ')
    .trim();
}

function groupBucket(iso: string, ko: boolean): string {
  const d = new Date(iso);
  const now = new Date();
  const startOfToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  const startOfYesterday = startOfToday - 86400_000;
  const startOf7d = startOfToday - 7 * 86400_000;
  const t = d.getTime();
  if (t >= startOfToday) return ko ? '오늘' : 'Today';
  if (t >= startOfYesterday) return ko ? '어제' : 'Yesterday';
  if (t >= startOf7d) return ko ? '지난 7일' : 'Previous 7 Days';
  return ko ? '이전' : 'Earlier';
}

export default function SessionsView({ lang, privacy, accounts, recommendations, onActivateCodex, onOpenPairing, onToast }: Props) {
  const ko = lang === 'ko';
  const privacyRef = useRef(privacy);
  useLayoutEffect(() => { privacyRef.current = privacy; }, [privacy]);
  const [sessions, setSessions] = useState<SessionSummary[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [sidebarOpen, setSidebarOpen] = useState<boolean>(
    () => localStorage.getItem('nocap-sessions-sidebar') !== '0',
  );
  const [sortMode, setSortMode] = useState<'priority' | 'recent'>(() =>
    localStorage.getItem('nocap-sessions-sort') === 'recent' ? 'recent' : 'priority',
  );
  const [providerFilter, setProviderFilter] = useState<'all' | ProviderKind>(() => {
    const saved = localStorage.getItem('nocap-sessions-provider');
    return saved === 'codex' || saved === 'claude' || saved === 'antigravity' ? saved : 'all';
  });
  const [query, setQuery] = useState('');

  const [selectedKey, setSelectedKey] = useState<string | null>(
    () => localStorage.getItem('nocap-sessions-selected') || null,
  );
  const liveId = selectedKey?.startsWith('live:') ? selectedKey.slice(5) : null;
  const clearMissingThread = useCallback((id: string) => {
    setSelectedKey(key => key === 'live:' + id ? null : key);
  }, []);
  const stream = useHarnessStream(liveId, clearMissingThread);
  const command = useCommandId();
  const top = recommendations.find(r => r.rank === 1);
  const remaining = top?.session_remaining ?? top?.weekly_remaining;
  const topAccount = accounts.find(a => a.id === top?.account_id);
  const visibleThreads = stream.threads.filter(t =>
    (providerFilter === 'all' || t.provider === providerFilter) &&
    [t.title, t.cwd, t.provider].some(s => s?.toLowerCase().includes(query.trim().toLowerCase())));
  const [loadedDetail, setDetail] = useState<SessionDetail | null>(null);
  const detail = loadedDetail && selectedKey === `${loadedDetail.summary.provider}:${loadedDetail.summary.id}` ? loadedDetail : null;
  const [loadingDetail, setLoadingDetail] = useState(false);
  const [draftsByKey, setDraftsByKey] = useState<Record<string, string>>({});
  const [archivedSettingsByKey, setArchivedSettingsByKey] = useState<Record<string, ProviderSettings>>({});
  const [priorMessagesByThreadId, setPriorMessagesByThreadId] = useState<Record<string, SessionMessage[]>>({});
  const [archiveLinks, setArchiveLinks] = useState<Record<string, HistoryBoundary & { threadId: string }>>({});
  const draftPrompt = selectedKey ? draftsByKey[selectedKey] ?? '' : '';
  function setDraftPrompt(update: React.SetStateAction<string>) {
    if (selectedKey) setDraftsByKey(previous => ({ ...previous, [selectedKey]:
      typeof update === 'function' ? update(previous[selectedKey] ?? '') : update }));
  }
  const newComposer = useComposerGuard();
  const [launching, setLaunching] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [newChatOpen, setNewChatOpen] = useState(false);
  const [newSettings, setNewSettings] = useState<ProviderSettings>({ provider: 'codex' });
  const newChatProvider = newSettings.provider;
  const newCap = stream.capabilities.find(c => c.provider === newChatProvider);
  const [newChatCwd, setNewChatCwd] = useState('');
  const [newChatPrompt, setNewChatPrompt] = useState('');
  const [startingNewChat, setStartingNewChat] = useState(false);
  // Until a provider is picked by hand, a new chat starts on the #1 cook-order one.
  const providerPicked = useRef(false);
  const cookProvider = useMemo(() => [...recommendations].sort((a, b) => a.rank - b.rank)
    .find(r => stream.capabilities.find(c => c.provider === r.provider)?.available !== false)?.provider,
  [recommendations, stream.capabilities]);
  const [showScrollBottom, setShowScrollBottom] = useState(false);
  const [expandedQuotaProv, setExpandedQuotaProv] = useState<ProviderKind | null>(null);

  const scrollContainerRef = useRef<HTMLDivElement | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const lastSessionIdRef = useRef<string | null>(null);
  const isNearBottomRef = useRef(true);

  const scrollToBottom = useCallback((smooth = true) => {
    const el = scrollContainerRef.current;
    if (!el) return;
    el.scrollTo({
      top: el.scrollHeight,
      behavior: smooth ? 'smooth' : 'auto',
    });
    isNearBottomRef.current = true;
    setShowScrollBottom(false);
  }, []);

  const handleThreadScroll = useCallback(() => {
    const el = scrollContainerRef.current;
    if (!el) return;
    const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    const near = distanceFromBottom <= LATEST_THRESHOLD;
    isNearBottomRef.current = near;
    setShowScrollBottom(!near);
  }, []);

  // Global ChatGPT-like keyboard shortcuts (Cmd+K search, Cmd+\ sidebar toggle)
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setSidebarOpen(true);
        setTimeout(() => searchInputRef.current?.focus(), 20);
      } else if ((e.metaKey || e.ctrlKey) && e.key === '\\') {
        e.preventDefault();
        setSidebarOpen((v) => !v);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  useEffect(() => {
    localStorage.setItem('nocap-sessions-sidebar', sidebarOpen ? '1' : '0');
  }, [sidebarOpen]);

  useEffect(() => {
    localStorage.setItem('nocap-sessions-sort', sortMode);
  }, [sortMode]);

  useEffect(() => {
    localStorage.setItem('nocap-sessions-provider', providerFilter);
  }, [providerFilter]);

  useEffect(() => {
    if (selectedKey) {
      localStorage.setItem('nocap-sessions-selected', selectedKey);
    } else localStorage.removeItem('nocap-sessions-selected');
  }, [selectedKey]);

  // Provider burn-priority score map (highest enabled account score per provider)
  const providerPriorityScore = useMemo(() => {
    const map: Record<ProviderKind, number> = { codex: 0, claude: 0, antigravity: 0 };
    for (const a of accounts) {
      if (a.enabled && a.burn_score > map[a.provider]) {
        map[a.provider] = a.burn_score;
      }
    }
    return map;
  }, [accounts]);

  const loadSessions = useCallback(async (showSpinner = false) => {
    if (showSpinner) setRefreshing(true);
    try {
      const list = await api.getSessions(50);
      setSessions(list);
      setSelectedKey((prev) => {
        if (prev?.startsWith('live:')) return prev;
        if (prev && list.some((s) => `${s.provider}:${s.id}` === prev)) return prev;
        // Default selection: prefer actively running session first
        const running = list.find((s) => s.status === 'active') ?? list[0];
        return running ? `${running.provider}:${running.id}` : null;
      });
    } catch (e) {
      console.error(e);
    } finally {
      setLoading(false);
      setRefreshing(false);
    }
  }, []);

  useEffect(() => {
    loadSessions(false);
    const id = setInterval(() => loadSessions(false), 5000);
    const onFocus = () => loadSessions(false);
    window.addEventListener('focus', onFocus);
    return () => {
      clearInterval(id);
      window.removeEventListener('focus', onFocus);
    };
  }, [loadSessions]);

  const selectedSummary = useMemo(() => {
    if (!selectedKey) return null;
    return sessions.find((s) => `${s.provider}:${s.id}` === selectedKey) ?? null;
  }, [sessions, selectedKey]);

  const selectedCap = stream.capabilities.find(c => c.provider === selectedSummary?.provider);
  const linkedId = selectedKey ? archiveLinks[selectedKey]?.threadId : undefined;
  const findLinked = (threads: HarnessThreadSummary[]) => selectedSummary &&
    threads.find(t => isThreadOf(t, selectedSummary, linkedId));
  const linkedThread = findLinked(stream.threads);
  // Every archived session that already has a live thread, so the sidebar can
  // show one row for the pair instead of two.
  const linkedThreads = useMemo(() => {
    const map = new Map<string, HarnessThreadSummary>();
    for (const s of sessions) {
      const key = `${s.provider}:${s.id}`;
      const linked = archiveLinks[key]?.threadId;
      const thread = stream.threads.find(t => isThreadOf(t, s, linked));
      if (thread) map.set(key, thread);
    }
    return map;
  }, [sessions, archiveLinks, stream.threads]);
  const archivedSettings = selectedSummary && selectedKey
    ? archivedSettingsByKey[selectedKey] ?? defaultSettingsFor(selectedSummary.provider, selectedSummary.model, selectedCap)
    : null;
  const linkedActive = !!linkedThread && isActiveThread(linkedThread);
  const archiveCanSteer = linkedThread?.status === 'running' && !!linkedThread.active_turn_id && !!selectedCap?.supports_steer;
  const safeCopy = selectedCap?.provider === 'antigravity' && !selectedCap.available;
  const observedModels = useMemo(() => Array.from(new Set(sessions.flatMap(s => {
    const model = s.provider === 'antigravity' && defaultSettingsFor('antigravity', s.model).model;
    return model ? [model] : [];
  }))), [sessions]);

  // Claude and agy expose their native conversation ID in the init artifact,
  // while their thread summaries use a daemon-assigned ID.
  const init = stream.snapshot?.items.find(i => i.kind === 'artifact' && i.id === 'session:' + liveId)?.metadata;
  const liveProvider = stream.snapshot?.thread.provider;
  const nativeId = init && typeof init === 'object' && !Array.isArray(init)
    ? init[liveProvider === 'claude' ? 'session_id' : 'conversation_id'] : undefined;
  useEffect(() => {
    if (!liveId || !liveProvider || typeof nativeId !== 'string') return;
    const archive = sessions.find(s => s.provider === liveProvider && (s.resume_id === nativeId || s.id === nativeId));
    if (!archive) return;
    const key = liveProvider + ':' + archive.id;
    setArchiveLinks(prev => prev[key]?.threadId === liveId ? prev : { ...prev, [key]: { threadId: liveId } });
  }, [liveId, liveProvider, nativeId, sessions]);

  const detailReqSeqRef = useRef(0);
  const activeThreadKeyRef = useRef<string | null>(null);
  const pendingTimersRef = useRef<number[]>([]);

  const clearPendingTimers = useCallback(() => {
    for (const id of pendingTimersRef.current) {
      window.clearTimeout(id);
    }
    pendingTimersRef.current = [];
  }, []);

  const scheduleTimer = useCallback((fn: () => void, ms: number) => {
    const id = window.setTimeout(() => {
      pendingTimersRef.current = pendingTimersRef.current.filter((x) => x !== id);
      fn();
    }, ms);
    pendingTimersRef.current.push(id);
    return id;
  }, []);

  useEffect(() => clearPendingTimers, [clearPendingTimers]);

  const loadDetail = useCallback(
    async (provider: ProviderKind, id: string, showLoader: boolean) => {
      const reqSeq = ++detailReqSeqRef.current;
      const reqKey = `${provider}:${id}`;
      if (showLoader) setLoadingDetail(true);
      try {
        const res = await api.getSessionDetail(provider, id);
        if (reqSeq !== detailReqSeqRef.current || activeThreadKeyRef.current !== reqKey) {
          return;
        }
        setDetail(res);
      } catch {
        // Only clear detail on initial foreground load failure; never wipe visible chat on transient poll hiccup!
        if (showLoader && reqSeq === detailReqSeqRef.current && activeThreadKeyRef.current === reqKey) {
          setDetail(null);
        }
      } finally {
        if (showLoader && reqSeq === detailReqSeqRef.current) {
          setLoadingDetail(false);
        }
      }
    },
    [],
  );

  useEffect(() => {
    clearPendingTimers();
    if (!selectedSummary) {
      activeThreadKeyRef.current = null;
      detailReqSeqRef.current += 1;
      setDetail(null);
      return;
    }
    const prov = selectedSummary.provider;
    const sid = selectedSummary.id;
    const key = `${prov}:${sid}`;
    activeThreadKeyRef.current = key;
    const switchingThread = lastSessionIdRef.current !== key;
    loadDetail(prov, sid, switchingThread);

    // Fast 2.5s live sync for the open conversation + immediate sync on window focus
    const timer = window.setInterval(() => loadDetail(prov, sid, false), 2500);
    const onFocus = () => loadDetail(prov, sid, false);
    window.addEventListener('focus', onFocus);
    return () => {
      window.clearInterval(timer);
      window.removeEventListener('focus', onFocus);
    };
  }, [selectedSummary?.provider, selectedSummary?.id, loadDetail, clearPendingTimers]);

  // Smart scroll: always jump to bottom when switching sessions; only auto-follow if already near bottom
  useEffect(() => {
    if (!detail) return;
    const key = `${detail.summary.provider}:${detail.summary.id}`;
    const isNewThread = lastSessionIdRef.current !== key;
    lastSessionIdRef.current = key;
    if (isNewThread || isNearBottomRef.current) {
      const frame = requestAnimationFrame(() => {
        if (isNewThread || isNearBottomRef.current) scrollToBottom(false);
      });
      return () => cancelAnimationFrame(frame);
    } else {
      handleThreadScroll();
    }
  }, [detail, scrollToBottom, handleThreadScroll]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    return sessions.filter((s) => {
      if (providerFilter !== 'all' && s.provider !== providerFilter) return false;
      if (!q) return true;
      return (
        s.title.toLowerCase().includes(q) ||
        (s.project && s.project.toLowerCase().includes(q)) ||
        (s.last_user_message && s.last_user_message.toLowerCase().includes(q)) ||
        (s.last_assistant_message && s.last_assistant_message.toLowerCase().includes(q))
      );
    });
  }, [sessions, providerFilter, query]);

  const groupedSessions = useMemo(() => {
    if (sortMode === 'priority') {
      // A session whose live thread is mid-turn counts as running.
      const state = (s: SessionSummary) => {
        const thread = linkedThreads.get(`${s.provider}:${s.id}`);
        return thread && isActiveThread(thread) ? 'active' : s.status;
      };
      const rankWeight = (s: SessionSummary) =>
        state(s) === 'active' ? 2 : state(s) === 'recent' ? 1 : 0;
      const sorted = [...filtered].sort((a, b) => {
        const rw = rankWeight(b) - rankWeight(a);
        if (rw !== 0) return rw;
        if (state(a) === 'idle' && state(b) === 'idle') {
          const ps = providerPriorityScore[b.provider] - providerPriorityScore[a.provider];
          if (Math.abs(ps) >= 5) return ps;
        }
        return new Date(b.updated_at).getTime() - new Date(a.updated_at).getTime();
      });

      const running = sorted.filter((s) => state(s) === 'active');
      const recent = sorted.filter((s) => state(s) === 'recent');
      const rest = sorted.filter((s) => state(s) === 'idle');
      const groups: [string, SessionSummary[]][] = [];
      if (running.length > 0) {
        groups.push([ko ? `실행 중 (${running.length})` : `Running Now (${running.length})`, running]);
      }
      if (recent.length > 0) {
        groups.push([ko ? '최근 활동 (<30분)' : 'Active Recently', recent]);
      }
      if (rest.length > 0) {
        groups.push([ko ? '소진 우선순위순' : 'By Burn Priority', rest]);
      }
      return groups;
    }

    const map = new Map<string, SessionSummary[]>();
    for (const s of filtered) {
      const bucket = groupBucket(s.updated_at, ko);
      const arr = map.get(bucket) ?? [];
      arr.push(s);
      map.set(bucket, arr);
    }
    return Array.from(map.entries());
  }, [filtered, ko, sortMode, providerPriorityScore, linkedThreads]);

  const mergedThreadIds = new Set(filtered.flatMap(s => linkedThreads.get(`${s.provider}:${s.id}`)?.thread_id ?? []));
  const sidebarThreads = visibleThreads.filter(t => !mergedThreadIds.has(t.thread_id));

  const counts = useMemo(
    () => ({
      all: sessions.length,
      codex: sessions.filter((s) => s.provider === 'codex').length,
      claude: sessions.filter((s) => s.provider === 'claude').length,
      antigravity: sessions.filter((s) => s.provider === 'antigravity').length,
    }),
    [sessions],
  );

  // Provider-level live quota pills for the thread header & sidebar strip
  const selectedProviderAccounts = useMemo(() => {
    if (!selectedSummary) return [];
    return accounts
      .filter((a) => a.enabled && a.provider === selectedSummary.provider)
      .sort((a, b) => b.burn_score - a.burn_score);
  }, [accounts, selectedSummary]);

  const claudeAccount = selectedSummary?.provider === 'claude' ? selectedProviderAccounts[0] : undefined;
  const claudeWindow = claudeAccount?.windows.find(w => w.window_seconds === 18000 && w.remaining_percent != null);
  const archiveRate = claudeAccount && claudeWindow?.remaining_percent != null ? {
    status: maskIdentity(claudeAccount.label, privacy),
    window_label: ko ? `5시간 잔여 ${Math.round(claudeWindow.remaining_percent)}%` : `5h remaining ${Math.round(claudeWindow.remaining_percent)}%`,
    resets_at: claudeWindow.resets_at ?? undefined,
  } : undefined;

  const providerQuotaSummary = useMemo(() => {
    return providers
      .map((prov) => {
        const list = accounts
          .filter((a) => a.enabled && a.provider === prov)
          .sort((a, b) => b.burn_score - a.burn_score);
        if (list.length === 0) return null;
        let remTok = 0;
        let capTok = 0;
        let totalAvail = 0;
        let banked = 0;
        let minSession5h: number | null = null;
        let priorityScore = 0;
        for (const a of list) {
          if (a.burn_score > priorityScore) {
            priorityScore = a.burn_score;
          }
          if (a.token_estimate.remaining_weekly_tokens != null && a.token_estimate.weekly_capacity_tokens > 0) {
            remTok += a.token_estimate.remaining_weekly_tokens;
            capTok += a.token_estimate.weekly_capacity_tokens;
          }
          totalAvail += a.token_estimate.total_available_tokens ?? 0;
          banked += a.banked_resets.length;
          const s5 = a.windows.find(
            (w) =>
              w.window_seconds === 18000 ||
              w.label.toLowerCase().includes('5h') ||
              w.label.toLowerCase().includes('session'),
          );
          if (s5?.remaining_percent != null) {
            const val = Math.round(s5.remaining_percent);
            minSession5h = minSession5h === null ? val : Math.min(minSession5h, val);
          }
        }
        const pct =
          capTok > 0
            ? Math.round((remTok / capTok) * 100)
            : (() => {
                const p = list[0].windows[0]?.remaining_percent;
                return p != null ? Math.round(p) : null;
              })();
        return { prov, meta: providerMeta(prov), pct, minSession5h, totalAvail, banked, priorityScore, list };
      })
      .filter((x): x is NonNullable<typeof x> => x !== null)
      .sort((a, b) => b.priorityScore - a.priorityScore);
  }, [accounts]);

  function enterLive(thread: HarnessThreadSummary, messages: SessionMessage[], boundary?: HistoryBoundary) {
    if (!selectedKey) return;
    const threadId = thread.thread_id;
    setPriorMessagesByThreadId(prev => prev[threadId]?.length ? prev : { ...prev, [threadId]: messages });
    setArchiveLinks(prev => {
      const earlier = prev[selectedKey];
      if (earlier?.threadId === threadId && earlier.capturedAt) return prev;
      return { ...prev, [selectedKey]: { threadId, ...boundary, capturedAt: thread.updated_at } };
    });
    stream.remember(thread);
    setSelectedKey(prev => prev === selectedKey ? 'live:' + threadId : prev);
  }

  // A linked session opens straight into its live thread; its earlier history
  // is fetched once so the transcript reads as one conversation.
  function openLinked(session: SessionSummary, thread: HarnessThreadSummary) {
    const key = `${session.provider}:${session.id}`;
    const threadId = thread.thread_id;
    setArchiveLinks(prev => prev[key]?.threadId === threadId ? prev : { ...prev, [key]: { threadId } });
    setSelectedKey('live:' + threadId);
    if (priorMessagesByThreadId[threadId]) return;
    api.getSessionDetail(session.provider, session.id).then(loaded =>
      setPriorMessagesByThreadId(prev => prev[threadId]?.length ? prev : { ...prev, [threadId]: loaded.messages }),
    ).catch(() => { /* The live thread still renders without its archive. */ });
  }

  function openNewChat() {
    if (!privacy && !newChatCwd && recentCwds[0]) setNewChatCwd(recentCwds[0]);
    // The last chat's model and effort carry over; a mode that skips the sandbox or approvals does not.
    setNewSettings(!providerPicked.current && cookProvider && cookProvider !== newSettings.provider
      ? { provider: cookProvider } : withoutDangerousModes(newSettings));
    setNewChatOpen(true);
  }

  const handleOpenApp = async (
    provider: ProviderKind,
    prompt?: string,
    appOverride?: string,
    targetSession?: SessionSummary | null,
  ) => {
    const trimmedPrompt = prompt?.trim() || '';
    const sessionCtx =
      targetSession !== undefined
        ? targetSession
        : selectedSummary && selectedSummary.provider === provider
          ? selectedSummary
          : null;
    const isDirectThreadSend =
      Boolean(trimmedPrompt) &&
      !appOverride &&
      sessionCtx != null &&
      sessionCtx.provider === provider;
    const direct = provider !== 'antigravity' || selectedCap?.available === true;
    if (launching) return;

    setLaunching(true);
    try {
      if (isDirectThreadSend && direct && sessionCtx && selectedKey) {
        const settings = archivedSettings ?? defaultSettingsFor(provider, sessionCtx.model, selectedCap);
        const messages = detail?.messages ?? (await api.getSessionDetail(provider, sessionCtx.id)).messages;
        let thread = linkedThread;
        if (!thread) {
          if (!sessionCtx.resume_id) throw Error(ko ? '이 기록에 원본 대화 ID가 없습니다.' : 'This transcript has no native resume ID.');
          const body = { provider, cwd: sessionCtx.cwd ?? undefined, resume_id: sessionCtx.resume_id, settings, initial_prompt: trimmedPrompt };
          try {
            thread = await command(body, command_id => api.createHarnessThread({ ...body, command_id }));
            enterLive(thread, messages, { firstNewTurn: thread.active_turn_id, initialPrompt: trimmedPrompt });
            setDraftPrompt(prev => prev === prompt ? '' : prev);
            return;
          } catch (error) {
            // Another window may have resumed it after our last thread-index update.
            if (!(error instanceof Error) || !error.message.includes('thread_already_open')) throw error;
            thread = findLinked(await api.getHarnessThreads());
            if (!thread) throw error;
          }
        }
        const steerable = thread.status === 'running' && thread.active_turn_id && selectedCap?.supports_steer;
        if (isActiveThread(thread) && !steerable) {
          enterLive(thread, messages);
          onToast(ko ? '현재 턴이 끝나면 보낼 수 있습니다. 입력한 초안은 기존 세션에 보관했습니다.' : 'A turn is running. Your draft is saved in the archived session.');
          return;
        }
        const firstNewTurn = await sendToThread(command, thread, trimmedPrompt, ko);
        enterLive(thread, messages, { firstNewTurn });
        setDraftPrompt(prev => prev === prompt ? '' : prev);
        return;
      }

      const res = await api.openNativeApp({
        provider,
        prompt: trimmedPrompt || undefined,
        app_override: appOverride,
        resume_id: !appOverride ? sessionCtx?.resume_id : undefined,
        cwd: !appOverride ? sessionCtx?.cwd : undefined,
        auto_paste: false,
        auto_send: false,
      });
      if (res.copied_prompt) setDraftPrompt(prev => prev === prompt ? '' : prev);
      const privateToast = privacy || privacyRef.current;
      if (!res.deep_linked && res.paste_hint) {
        if (!privateToast) onToast(res.paste_hint);
        else if (res.copied_prompt) onToast(ko ? '앱에서 대화를 선택하고 복사한 프롬프트를 붙여넣으세요.' : 'Select the conversation in the app and paste the copied prompt.');
        else onToast(ko ? '앱을 열었습니다. 앱에서 대화를 선택하세요.' : 'App opened. Select the conversation in the app.');
        return;
      }
      const appName = provider === 'claude' && privateToast ? 'Claude' : res.app_opened;
      onToast(
        provider === 'antigravity' && res.copied_prompt
          ? (ko ? '프롬프트를 복사했습니다. 앱에서 대화를 선택하고 붙여넣으세요.' : 'Prompt copied. Select the conversation in Antigravity and paste.')
          : res.deep_linked
          ? ko
            ? `${appName}의 해당 대화로 바로 이동했습니다.`
            : `Opened exact thread in ${appName}.`
          : provider === 'antigravity'
            ? ko
              ? 'Antigravity 앱을 열었습니다. (외부 대화 딥링크 미지원 — 앱에서 대화를 선택해 주세요)'
              : 'Focused Antigravity app (Antigravity has no external thread deep link yet).'
            : ko
              ? `${appName} 앱을 열었습니다.`
              : `Opened ${appName}`,
      );
    } catch (e) {
      const rawMsg = e instanceof Error ? e.message : 'Failed to send prompt';
      if (rawMsg.startsWith('CODEX_ACTIVE_WRITER:') || rawMsg.includes('already has an active writer')) {
        onToast(
          ko
            ? '이 스레드가 Codex 앱에서 이미 열려 있어 충돌했습니다. 아래 [Codex 해당 스레드 열기]로 바로 이어서 보내세요.'
            : 'This thread is already active in Codex Desktop. Click "Open Thread in Codex" to continue directly.',
        );
      } else {
        onToast(privacy || privacyRef.current ? (ko ? '요청 실패' : 'Request failed') : rawMsg);
      }
    } finally {
      setLaunching(false);
    }
  };

  const buildSessionMarkdown = () => {
    if (!detail) return '';
    const s = detail.summary;
    const title = privacy ? `${s.provider_name} Session` : s.title;
    const proj = s.project ? (privacy ? 'workspace' : s.project) : null;
    const lines: string[] = [
      `# ${title}`,
      '',
      `- **Provider**: ${s.provider_name}`,
      ...(proj ? [`- **Project**: \`${proj}\``] : []),
      ...(s.model ? [`- **Model**: \`${s.model}\``] : []),
      `- **Updated**: ${new Date(s.updated_at).toLocaleString()}`,
      '',
      '---',
      '',
    ];
    for (const m of detail.messages) {
      const heading = m.role === 'user' ? '## User' : `## ${s.provider_name}`;
      lines.push(heading);
      if (m.timestamp) {
        lines.push(`*${new Date(m.timestamp).toLocaleString()}*`);
      }
      lines.push('');
      lines.push(privacy ? `[${m.role} message redacted in privacy mode]` : m.text);
      lines.push('');
    }
    return lines.join('\n');
  };

  const handleCopySessionMarkdown = async () => {
    const md = buildSessionMarkdown();
    if (!md) return;
    try {
      await navigator.clipboard.writeText(md);
      onToast(ko ? '대화를 Markdown으로 복사했습니다.' : 'Copied session as Markdown.');
    } catch {
      onToast(ko ? '복사 실패' : 'Copy failed');
    }
  };

  const handleDownloadSessionMarkdown = () => {
    if (!detail) return;
    const md = buildSessionMarkdown();
    if (!md) return;
    const safeName = (privacy ? detail.summary.provider : detail.summary.title)
      .replace(/[^\p{L}\p{N}\-_ ]/gu, '')
      .trim()
      .slice(0, 48)
      .replace(/\s+/g, '-') || 'session';
    const blob = new Blob([md], { type: 'text/markdown;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `${safeName}.md`;
    document.body.appendChild(a);
    a.click();
    a.remove();
    URL.revokeObjectURL(url);
    onToast(ko ? `${safeName}.md 파일로 저장했습니다.` : `Saved ${safeName}.md`);
  };

  const recentCwds = useMemo(() => {
    const seen = new Set<string>();
    const dirs: string[] = [];
    for (const s of sessions) {
      if (s.cwd && !s.cwd.includes('/scratch-workspaces/') && !seen.has(s.cwd)) {
        seen.add(s.cwd);
        dirs.push(s.cwd);
      }
    }
    return dirs;
  }, [sessions]);

  const handleStopRun = async () => {
    if (!selectedSummary || stopping) return;
    const stopProv = selectedSummary.provider;
    const stopId = selectedSummary.id;
    setStopping(true);
    try {
      if (linkedThread?.active_turn_id && selectedCap?.supports_interrupt) {
        await interruptThread(command, linkedThread, ko);
        await stream.refresh();
        return;
      }
      await api.stopSessionRun({
        provider: stopProv,
        session_id: stopId,
      });
      setDetail(prev => prev?.summary.provider === stopProv && prev.summary.id === stopId ? { ...prev, active_run: false } : prev);
      onToast(ko ? '실행을 중단했습니다.' : 'Stopped active run.');
      scheduleTimer(() => loadDetail(stopProv, stopId, false), 500);
    } catch {
      onToast(ko ? '중단 요청 실패' : 'Failed to stop run');
    } finally {
      setStopping(false);
    }
  };

  const handleStartNewChat = async () => {
    const prompt = newChatPrompt.trim();
    if (startingNewChat || !newCap?.available) return;
    setStartingNewChat(true);
    try {
      const body = { provider: newChatProvider, cwd: newChatCwd.trim() || undefined,
        initial_prompt: prompt || undefined, settings: newSettings };
      const thread = await command(body, command_id => api.createHarnessThread({ ...body, command_id }));
      stream.remember(thread);
      setSelectedKey('live:' + thread.thread_id);
      setNewChatPrompt('');
      setNewChatOpen(false);
    } catch (e) {
      onToast(e instanceof Error ? e.message : 'Failed to start new chat');
    } finally {
      setStartingNewChat(false);
    }
  };

  const continuation = liveId ? Object.values(archiveLinks).find(link => link.threadId === liveId) : undefined;
  const maskText = (txt: string, fallback: string) => (privacy ? fallback : txt);

  return (
    <div
      className="flex h-[calc(100vh-53px)] w-full overflow-hidden"
      style={{ backgroundColor: 'var(--surface)' }}
    >
      {/* Left ChatGPT-style Sidebar */}
      {sidebarOpen && (
        <aside
          className="flex w-[276px] shrink-0 flex-col border-r"
          style={{
            backgroundColor: 'var(--bg)',
            borderColor: 'var(--border)',
          }}
        >
          {/* Search + Refresh */}
          <div className="space-y-2.5 p-3">
            <div className="flex items-center gap-1.5">
              <div className="flex flex-1 items-center gap-2 rounded-xl border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1.5 transition-shadow focus-within:border-[var(--ink-muted)] focus-within:ring-2 focus-within:ring-[var(--ink)]/10">
                <Search className="h-3.5 w-3.5 shrink-0" style={{ color: 'var(--ink-muted)' }} />
                <input
                  ref={searchInputRef}
                  type="text"
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  placeholder={ko ? '대화 검색 (⌘K)...' : 'Search chats (⌘K)...'}
                  className="w-full bg-transparent text-xs outline-none"
                  style={{ color: 'var(--ink)' }}
                />
              </div>
              <button
                type="button"
                onClick={openNewChat}
                title={ko ? '새 대화' : 'New Chat'}
                className="rounded-xl border p-2 transition hover:opacity-80 cursor-pointer"
                style={{
                  backgroundColor: 'var(--btn-primary-bg)',
                  borderColor: 'transparent',
                  color: 'var(--btn-primary-ink)',
                }}
              >
                <Plus className="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                onClick={() => { loadSessions(true); stream.refresh(); }}
                disabled={refreshing}
                title={ko ? '새로고침' : 'Refresh'}
                className="rounded-xl border p-2 transition hover:opacity-75 cursor-pointer"
                style={{
                  backgroundColor: 'var(--surface)',
                  borderColor: 'var(--border)',
                  color: 'var(--ink-secondary)',
                }}
              >
                <RefreshCw className={`h-3.5 w-3.5 ${refreshing ? 'animate-spin' : ''}`} />
              </button>
            </div>

            {/* Compact Provider Filter Pills */}
            <div className="flex items-center gap-0.5">
              {(['all', ...providers] as const).map((id) => {
                const active = providerFilter === id;
                const label = id === 'all' ? (ko ? '전체' : 'All') : id === 'antigravity' ? 'AGY' : providerMeta(id).name;
                return (
                  <button
                    key={id}
                    type="button"
                    aria-pressed={active}
                    onClick={() => setProviderFilter(id)}
                    className="inline-flex flex-auto items-center justify-center gap-1 rounded-lg border border-transparent px-1 py-1 text-[11px] font-medium text-[var(--ink-muted)] transition cursor-pointer aria-pressed:border-[var(--border)] aria-pressed:bg-[var(--surface)] aria-pressed:text-[var(--ink)] aria-pressed:shadow-xs"
                  >
                    {id !== 'all' && (
                      <span className="h-1.5 w-1.5 shrink-0 rounded-full" style={{ backgroundColor: providerMeta(id).dotColor }} />
                    )}
                    <span>{label}</span>
                    <span className="font-mono-num text-[9.5px] opacity-70">{counts[id]}</span>
                  </button>
                );
              })}
            </div>
            {/* Sort Toggle (Priority default: Running Now first) */}
            <div
              className="grid grid-cols-2 gap-0.5 rounded-lg p-0.5 text-[11px]"
              style={{ backgroundColor: 'var(--surface-subtle)', border: '1px solid var(--border)' }}
            >
              {(
                [
                  { id: 'priority', label: ko ? '실행 중 · 우선순위' : 'Priority' },
                  { id: 'recent', label: ko ? '최신순' : 'Recent' },
                ] as const
              ).map((m) => {
                const active = sortMode === m.id;
                return (
                  <button
                    key={m.id}
                    type="button"
                    onClick={() => setSortMode(m.id)}
                    className="rounded-md py-1 font-semibold transition cursor-pointer"
                    style={
                      active
                        ? {
                            backgroundColor: 'var(--surface)',
                            color: 'var(--ink)',
                            boxShadow: '0 1px 2px rgba(0,0,0,0.06)',
                          }
                        : { color: 'var(--ink-muted)' }
                    }
                  >
                    {m.label}
                  </button>
                );
              })}
            </div>
          </div>

          {/* Grouped Chat List */}
          <div className="flex-1 space-y-4 overflow-y-auto px-2 pb-3">
            {(['needs_approval', 'running', 'other'] as const).map(group => {
              const bucket = sidebarThreads.filter(t => (t.pending_approval_count || t.status === 'needs_approval'
                ? 'needs_approval' : ['running', 'stopping'].includes(t.status) ? 'running' : 'other') === group)
                .sort((a, b) => b.updated_at.localeCompare(a.updated_at));
              if (!bucket.length) return null;
              return <section key={group}>
                <h3 className="flex items-center gap-2 px-2.5 pb-1 text-[11px] font-semibold text-[var(--ink-muted)]">
                  {group !== 'other' && <span className={'h-2 w-2 animate-pulse rounded-full ' +
                    (group === 'needs_approval' ? 'bg-amber-500' : 'bg-emerald-500')}/>}
                  {group === 'needs_approval' ? (ko ? '승인 필요' : 'Needs Approval') : group === 'running'
                    ? (ko ? '스트리밍 중' : 'Streaming') : (ko ? '라이브 대화' : 'Live chats')}
                </h3>
                {bucket.map(t => <button type="button" key={t.thread_id} onClick={() => setSelectedKey('live:' + t.thread_id)}
                  aria-pressed={liveId === t.thread_id}
                  className="flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs hover:bg-[var(--surface-hover)] aria-pressed:bg-[var(--surface-hover)]">
                  <span className="h-2 w-2 shrink-0 rounded-full" style={{ background: providerStyle[t.provider].color }}/>
                  <span className="truncate">{maskText(t.title, providerStyle[t.provider].name)}</span>
                  {t.pending_approval_count > 0 && <span className="ml-auto rounded-full bg-amber-500/15 px-2">{t.pending_approval_count}</span>}
                </button>)}
              </section>;
            })}
            {loading ? (
              <div className="py-10 text-center text-xs" style={{ color: 'var(--ink-muted)' }}>
                {ko ? '세션 불러오는 중...' : 'Loading sessions...'}
              </div>
            ) : groupedSessions.length === 0 ? (
              <div hidden={sidebarThreads.length > 0} className="py-10 text-center text-xs" style={{ color: 'var(--ink-muted)' }}>
                {ko ? '표시할 대화가 없습니다.' : 'No sessions found.'}
              </div>
            ) : (
              groupedSessions.map(([bucket, items]) => {
                const isRunningBucket = bucket.startsWith('Running') || bucket.startsWith('실행 중');
                return (
                  <div key={bucket}>
                    <div
                      className="flex items-center gap-1.5 px-2.5 pb-1 text-[11px] font-semibold"
                      style={{ color: isRunningBucket ? 'var(--ok-ink)' : 'var(--ink-muted)' }}
                    >
                      {isRunningBucket && (
                        <span
                          className="h-1.5 w-1.5 animate-pulse rounded-full"
                          style={{ backgroundColor: 'var(--ok-ink)' }}
                        />
                      )}
                      <span>{bucket}</span>
                    </div>
                    <div className="space-y-0.5">
                      {items.map((s) => {
                        const key = `${s.provider}:${s.id}`;
                        const linked = linkedThreads.get(key);
                        const isSelected = key === selectedKey || (!!linked && linked.thread_id === liveId);
                        const meta = providerMeta(s.provider);
                        const approvals = linked ? linked.pending_approval_count || (linked.status === 'needs_approval' ? 1 : 0) : 0;
                        const streaming = !!linked && (linked.status === 'running' || linked.status === 'stopping');
                        const badge = 'shrink-0 rounded-full px-1.5 py-0.5 text-[9.5px] font-semibold ';
                        return (
                          <div
                            key={key}
                            onClick={() => linked ? openLinked(s, linked) : setSelectedKey(key)}
                            className="group flex cursor-pointer items-center gap-2 rounded-lg px-2.5 py-2 transition"
                            style={{
                              backgroundColor: isSelected ? 'var(--surface-hover)' : 'transparent',
                              color: 'var(--ink)',
                            }}
                          >
                            <span
                              className={`h-2 w-2 shrink-0 rounded-full ${s.status === 'active' || streaming ? 'animate-pulse' : ''}`}
                              style={{ backgroundColor: meta.dotColor }}
                              title={meta.name}
                            />
                            <div className="min-w-0 flex-1">
                              <div className="truncate text-[13px] leading-snug">
                                {maskText(stripMarkdownPreview(s.title), ko ? `${meta.name} 대화` : `${meta.name} chat`)}
                              </div>
                              <ClaudeProfilePill session={s} privacy={privacy} ko={ko} compact/>
                            </div>
                            {/* The live thread's state lives on this row; it has no row of its own. */}
                            {approvals > 0 ? (
                              <span className={badge + 'bg-[var(--warn-bg)] text-[var(--warn-ink)]'}>
                                {ko ? '승인 필요' : 'Approve'}{approvals > 1 ? ` ${approvals}` : ''}
                              </span>
                            ) : streaming ? (
                              <span className={badge + 'bg-[var(--ok-bg)] text-[var(--ok-ink)]'}>{ko ? '스트리밍' : 'Streaming'}</span>
                            ) : linked ? (
                              <span className={badge + 'border border-[var(--border)] text-[var(--ink-secondary)]'}>{ko ? '라이브' : 'Live'}</span>
                            ) : s.status === 'active' && (
                              <span className={badge + 'bg-[var(--ok-bg)] text-[var(--ok-ink)]'}>{ko ? '실행 중' : 'Running'}</span>
                            )}
                            <button
                              type="button"
                              onClick={(e) => {
                                e.stopPropagation();
                                handleOpenApp(s.provider, undefined, undefined, s);
                              }}
                              title={ko ? `${meta.name} 앱에서 열기` : `Open in ${meta.name}`}
                              className="shrink-0 rounded p-0.5 opacity-0 transition group-hover:opacity-100 hover:bg-black/5 cursor-pointer"
                              style={{ color: 'var(--ink-muted)' }}
                            >
                              <ArrowUpRight className="h-3.5 w-3.5" />
                            </button>
                          </div>
                        );
                      })}
                    </div>
                  </div>
                );
              })
            )}
          </div>

          {/* Expandable Live Quota Mini-Strip + Terminal-Only Dock */}
          <div className="border-t p-2.5 space-y-2" style={{ borderColor: 'var(--border)' }}>
            <div className="space-y-1 rounded-xl border border-[var(--border)] bg-[var(--surface)] p-2.5">
              <div className="flex items-center justify-between gap-2">
                <strong className="text-[11px]">{ko ? '소진 순서' : 'Cook Order'}</strong>
                <button type="button" onClick={onOpenPairing} className="flex items-center gap-1 rounded-md px-1.5 py-1 text-[10px] hover:bg-[var(--surface-hover)]">
                  <Smartphone size={12}/>{ko ? '모바일 페어링' : 'Mobile Pair'}
                </button>
              </div>
              {top ? <div className="flex items-center gap-2 text-xs">
                <strong>#1</strong><span className="truncate">{maskIdentity(top.label, privacy)}</span>
                <span className="ml-auto shrink-0 font-mono-num">{remaining == null ? '—' : (top.session_remaining != null ? '5h ' : 'Week ') + Math.round(remaining) + '%'}</span>
                {topAccount?.provider === 'codex' && !topAccount.is_active_local && <button type="button" className="underline" onClick={() => onActivateCodex(topAccount)}>{ko ? '전환' : 'Switch'}</button>}
              </div> : <p className="text-[11px] text-[var(--ink-muted)]">{ko ? '추천 계정 없음' : 'No recommendation'}</p>}
            </div>
            {providerQuotaSummary.length > 0 && (
              <div
                className="max-h-[260px] space-y-1 overflow-y-auto rounded-xl border p-2"
                style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}
              >
                {providerQuotaSummary.map((item, idx) => {
                  const isOpen = expandedQuotaProv === item.prov;
                  const rank = idx + 1;
                  return (
                    <div
                      key={item.prov}
                      className="rounded-lg transition"
                      style={{
                        backgroundColor: isOpen ? 'var(--surface-subtle)' : 'transparent',
                      }}
                    >
                      <button
                        type="button"
                        onClick={() =>
                          setExpandedQuotaProv((prev) => (prev === item.prov ? null : item.prov))
                        }
                        className="w-full space-y-1 rounded-lg px-1.5 py-1 text-left transition hover:opacity-85 cursor-pointer"
                      >
                        <div className="flex items-center justify-between text-[10.5px]">
                          <span className="inline-flex items-center gap-1.5 font-medium">
                            <span
                              className="font-mono-num text-[9.5px] font-bold"
                              style={{
                                color: rank === 1 ? 'var(--ink)' : 'var(--ink-muted)',
                              }}
                            >
                              #{rank}
                            </span>
                            <span
                              className="h-1.5 w-1.5 rounded-full"
                              style={{ backgroundColor: item.meta.dotColor }}
                            />
                            <span>{item.meta.name}</span>
                            <ChevronDown
                              className={`h-3 w-3 opacity-50 transition-transform ${isOpen ? 'rotate-180' : ''}`}
                            />
                          </span>
                          <span className="font-mono-num" style={{ color: 'var(--ink-secondary)' }}>
                            {item.minSession5h !== null && (
                              <span
                                className="mr-1 font-semibold"
                                style={{
                                  color:
                                    item.minSession5h <= 20
                                      ? 'var(--danger-ink)'
                                      : 'var(--ink)',
                                }}
                              >
                                5h {item.minSession5h}%
                              </span>
                            )}
                            {item.pct !== null ? `Wk ${item.pct}%` : ''}
                            {item.banked > 0 ? ` · +${item.banked}BR` : ''}
                          </span>
                        </div>
                        <div
                          className="h-1 w-full overflow-hidden rounded-full"
                          style={{ backgroundColor: isOpen ? 'var(--border)' : 'var(--surface-subtle)' }}
                        >
                          <div
                            className="h-full rounded-full"
                            style={{
                              width: `${item.pct ?? 0}%`,
                              backgroundColor: quotaFillColor(item.pct),
                            }}
                          />
                        </div>
                      </button>

                      {isOpen && (
                        <div
                          className="space-y-2 border-t px-2 pb-2 pt-1.5 text-[10px]"
                          style={{ borderColor: 'var(--border)' }}
                        >
                          {item.list.map((acc) => {
                            const earliestBr = acc.banked_resets[0];
                            return (
                              <div key={acc.id} className="space-y-1">
                                <div className="flex items-center justify-between gap-1.5">
                                  <span
                                    className="truncate font-semibold"
                                    style={{ color: 'var(--ink)' }}
                                    title={maskIdentity(acc.label, privacy)}
                                  >
                                    {maskIdentity(acc.label, privacy)}
                                  </span>
                                  <span
                                    className="shrink-0 font-mono-num"
                                    style={{ color: 'var(--ink-muted)' }}
                                  >
                                    {acc.token_estimate.tier_label.split('·')[0].trim()}
                                  </span>
                                </div>
                                <div
                                  className="flex items-center justify-between font-mono-num"
                                  style={{ color: 'var(--ink-secondary)' }}
                                >
                                  <span>
                                    {acc.token_estimate.total_available_tokens != null
                                      ? `~${formatTokens(acc.token_estimate.total_available_tokens)} tok`
                                      : '—'}
                                    {acc.token_estimate.total_available_value_usd != null &&
                                    acc.token_estimate.total_available_value_usd > 0
                                      ? ` · ≈$${Math.round(acc.token_estimate.total_available_value_usd)}`
                                      : ''}
                                  </span>
                                  {acc.banked_resets.length > 0 && (
                                    <span
                                      className="font-semibold"
                                      style={{
                                        color:
                                          acc.earliest_banked_expiry_hours != null &&
                                          acc.earliest_banked_expiry_hours <= 120
                                            ? 'var(--danger-ink)'
                                            : 'var(--ink-secondary)',
                                      }}
                                    >
                                      +{acc.banked_resets.length}BR
                                      {earliestBr?.expires_at
                                        ? ` (${formatCountdown(earliestBr.expires_at, lang)})`
                                        : ''}
                                    </span>
                                  )}
                                </div>
                                <div className="space-y-0.5">
                                  {acc.windows.slice(0, 3).map((w) => {
                                    const p =
                                      w.remaining_percent != null
                                        ? Math.round(w.remaining_percent)
                                        : null;
                                    return (
                                      <div
                                        key={w.label}
                                        className="flex items-center justify-between gap-1 font-mono-num"
                                        style={{ color: 'var(--ink-muted)' }}
                                      >
                                        <span className="truncate">{w.label}</span>
                                        <span className="shrink-0">
                                          {w.resets_at && (
                                            <span className="mr-1 opacity-80">
                                              {formatCountdown(w.resets_at, lang)} ·{' '}
                                              {formatShortDate(w.resets_at, lang)}
                                            </span>
                                          )}
                                          <strong
                                            style={{
                                              color:
                                                p !== null && p <= 15
                                                  ? 'var(--danger-ink)'
                                                  : 'var(--ink)',
                                            }}
                                          >
                                            {p !== null ? `${p}%` : '—'}
                                          </strong>
                                        </span>
                                      </div>
                                    );
                                  })}
                                </div>
                              </div>
                            );
                          })}
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            )}

            <button
              type="button"
              onClick={() => handleOpenApp('codex', undefined, 'Terminal')}
              className="inline-flex w-full items-center justify-between rounded-lg border px-2.5 py-1.5 text-[11px] font-medium transition hover:opacity-80 cursor-pointer"
              style={{
                backgroundColor: 'var(--surface)',
                borderColor: 'var(--border)',
                color: 'var(--ink-secondary)',
              }}
            >
              <span className="inline-flex items-center gap-1.5 truncate">
                <Terminal className="h-3.5 w-3.5 shrink-0 opacity-70" />
                <span className="truncate">Terminal</span>
              </span>
              <ArrowUpRight className="h-3 w-3 shrink-0 opacity-50" />
            </button>
          </div>
        </aside>
      )}

      {liveId ? <LivePane key={liveId} threadId={liveId} stream={stream} ko={ko} privacy={privacy} onToast={onToast}
        draft={draftPrompt} setDraft={setDraftPrompt} observedModels={observedModels}
        priorMessages={priorMessagesByThreadId[liveId]} boundary={continuation}
        accounts={accounts} onActivateCodex={onActivateCodex}
        sidebarOpen={sidebarOpen} toggleSidebar={() => setSidebarOpen(v => !v)}/> : <section data-provider-skin={selectedSummary?.provider} className="relative flex min-w-0 flex-1 flex-col">
        {/* The provider's own top bar */}
        <header className={headerBar}>
          <div className="flex min-w-0 flex-auto items-center gap-2.5">
            <button
              type="button"
              onClick={() => setSidebarOpen((v) => !v)}
              title={sidebarOpen ? (ko ? '사이드바 숨기기 (⌘\\)' : 'Hide sidebar (⌘\\)') : (ko ? '사이드바 보기 (⌘\\)' : 'Show sidebar (⌘\\)')}
              className={iconButton + ' cursor-pointer'}
            >
              {sidebarOpen ? (
                <PanelLeftClose className="h-4 w-4" />
              ) : (
                <PanelLeftOpen className="h-4 w-4" />
              )}
            </button>

            {selectedSummary && (
              <div className="contents">
                <ThreadTitle provider={selectedSummary.provider} className="max-w-64"
                  title={privacy ? providerStyle[selectedSummary.provider].name : stripMarkdownPreview(selectedSummary.title)}/>
                <ClaudeProfilePill session={selectedSummary} privacy={privacy} ko={ko}/>
                {linkedThread && <button type="button" disabled={!detail || launching}
                  onClick={() => detail && enterLive(linkedThread, detail.messages)}
                  className={headerPill + headerAction + ' ' + providerStyle[selectedSummary.provider].pill}>
                  {ko ? '라이브 대화 보기' : 'View live chat'} <ArrowUpRight size={12}/>
                </button>}
                {selectedSummary.project && <WorkspacePill provider={selectedSummary.provider}
                  label={maskText(selectedSummary.project, 'workspace')} title={privacy ? undefined : selectedSummary.cwd ?? undefined}/>}
                {selectedSummary.model && <ModelPill provider={selectedSummary.provider} model={selectedSummary.model} cap={selectedCap}/>}
                {selectedSummary.provider === 'codex' && <CodexAccountPill accounts={accounts} privacy={privacy} ko={ko} onActivate={onActivateCodex}/>}
                {selectedSummary.provider === 'claude' && archiveRate && <RatePill provider="claude" rate={archiveRate} ko={ko}/>}
              </div>
            )}
          </div>

          {selectedSummary && (
            <div className="ml-auto flex shrink-0 items-center gap-2">
              {/* Live Token / Quota Pills for this provider right in the spacious header */}
              {selectedProviderAccounts.length > 0 && (
                <div className="hidden items-center gap-1.5 lg:flex">
                  {selectedProviderAccounts.slice(0, 2).map((acc) => {
                    const s5 = acc.windows.find(
                      (w) =>
                        w.window_seconds === 18000 ||
                        w.label.toLowerCase().includes('5h') ||
                        w.label.toLowerCase().includes('session'),
                    );
                    const wk =
                      acc.windows.find(
                        (w) =>
                          w.window_seconds === 604800 ||
                          w.label.toLowerCase().includes('weekly') ||
                          w.label.toLowerCase().includes('7d'),
                      ) ?? acc.windows[0];
                    const s5Pct = s5?.remaining_percent != null ? Math.round(s5.remaining_percent) : null;
                    const wkPct = wk?.remaining_percent != null ? Math.round(wk.remaining_percent) : null;
                    const tightestPct =
                      s5Pct !== null && wkPct !== null
                        ? Math.min(s5Pct, wkPct)
                        : (s5Pct ?? wkPct);
                    return (
                      <div
                        key={acc.id}
                        className="inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 font-mono-num text-[11px]"
                        style={{
                          backgroundColor: 'var(--chat-pill-bg)',
                          borderColor:
                            s5Pct !== null && s5Pct <= 15 ? 'var(--danger-border)' : 'var(--chat-pill-border)',
                          color: 'var(--ink)',
                        }}
                        title={`${acc.token_estimate.tier_label}${s5 ? ` · 5h ${s5Pct ?? '—'}% (${formatCountdown(s5.resets_at, lang)})` : ''}${wk ? ` · Wk ${wkPct ?? '—'}%` : ''}`}
                      >
                        <span
                          className="h-1.5 w-1.5 rounded-full"
                          style={{ backgroundColor: quotaFillColor(tightestPct) }}
                        />
                        <span style={{ color: 'var(--ink-secondary)' }}>
                          {acc.token_estimate.tier_label.split('·')[0].trim()}
                        </span>
                        {s5Pct !== null && (
                          <span
                            className="font-bold"
                            style={{
                              color:
                                s5Pct <= 15
                                  ? 'var(--danger-ink)'
                                  : s5Pct <= 35
                                    ? 'var(--warn-ink)'
                                    : 'var(--ink)',
                            }}
                          >
                            5h {s5Pct}%
                            {s5?.resets_at && (
                              <span className="ml-0.5 font-normal">
                                ({formatCountdown(s5.resets_at, lang)})
                              </span>
                            )}
                          </span>
                        )}
                        {wkPct !== null && (
                          <span style={{ color: s5Pct !== null ? 'var(--ink-secondary)' : 'var(--ink)' }} className={s5Pct === null ? 'font-bold' : ''}>
                            Wk {wkPct}%
                          </span>
                        )}
                        {s5Pct === null && acc.token_estimate.total_available_tokens != null && (
                          <span style={{ color: 'var(--ink-muted)' }}>
                            ~{formatTokens(acc.token_estimate.total_available_tokens)}
                          </span>
                        )}
                        {acc.banked_resets.length > 0 && (
                          <span
                            className="font-semibold"
                            style={{
                              color:
                                acc.earliest_banked_expiry_hours != null &&
                                acc.earliest_banked_expiry_hours <= 120
                                  ? 'var(--danger-ink)'
                                  : 'var(--ink-secondary)',
                            }}
                          >
                            +{acc.banked_resets.length}BR
                          </span>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}

              {detail && detail.messages.length > 0 && (
                <div
                  className="hidden items-center rounded-lg border p-0.5 sm:flex"
                  style={{ backgroundColor: 'var(--chat-pill-bg)', borderColor: 'var(--chat-pill-border)' }}
                >
                  <button
                    type="button"
                    onClick={handleCopySessionMarkdown}
                    title={ko ? '대화 전체 Markdown 복사' : 'Copy full thread as Markdown'}
                    className="inline-flex items-center gap-1 rounded-md px-2 py-1 text-[11px] font-medium transition hover:bg-[var(--surface-hover)] cursor-pointer"
                    style={{ color: 'var(--ink-secondary)' }}
                  >
                    <FileText className="h-3 w-3" />
                    <span>MD</span>
                  </button>
                  <button
                    type="button"
                    onClick={handleDownloadSessionMarkdown}
                    title={ko ? '.md 파일로 내보내기' : 'Download .md file'}
                    className="rounded-md p-1 transition hover:bg-[var(--surface-hover)] cursor-pointer"
                    style={{ color: 'var(--ink-secondary)' }}
                  >
                    <Download className="h-3 w-3" />
                  </button>
                </div>
              )}

              <button
                type="button"
                onClick={() => {
                  loadSessions(false);
                  loadDetail(selectedSummary.provider, selectedSummary.id, false);
                }}
                title={ko ? '이 대화 새로고침' : 'Sync this conversation'}
                className={iconButton + ' cursor-pointer'}
              >
                <RefreshCw className="h-3.5 w-3.5" />
              </button>
              {!safeCopy && <button
                type="button"
                disabled={launching}
                onClick={() => handleOpenApp(selectedSummary.provider, undefined, undefined, selectedSummary)}
                title={
                  selectedSummary.provider === 'codex' || selectedSummary.provider === 'claude'
                    ? ko
                      ? '딥링크로 이 대화 스레드로 바로 이동'
                      : 'Jump directly to this thread via deep link'
                    : ko
                      ? 'Antigravity 앱으로 이동 (앱에서 대화 선택)'
                      : 'Focus Antigravity app'
                }
                className={headerPill + headerAction + ' cursor-pointer ' + providerStyle[selectedSummary.provider].pill}
              >
                <span>
                  {selectedSummary.provider === 'codex' || selectedSummary.provider === 'claude'
                    ? ko
                      ? `${selectedSummary.provider_name} 스레드 열기`
                      : `Open ${selectedSummary.provider_name} Thread`
                    : ko
                      ? 'Antigravity 앱 열기'
                      : 'Open Antigravity App'}
                </span>
                <ArrowUpRight className="h-3.5 w-3.5" />
              </button>}
            </div>
          )}
        </header>

        {/* The transcript, on the provider's own canvas */}
        <div className="relative min-h-0 flex-1">
        <div
          ref={scrollContainerRef}
          onScroll={handleThreadScroll}
          className="h-full overflow-y-auto px-4"
        >
          <div className="mx-auto max-w-3xl py-6 pb-10">
            {!selectedSummary ? (
              <div
                className="py-24 text-center text-sm"
                style={{ color: 'var(--ink-muted)' }}
              >
                {ko ? '좌측에서 대화를 선택하세요.' : 'Select a conversation from the sidebar.'}
              </div>
            ) : loadingDetail ? (
              <div
                className="py-24 text-center text-xs"
                style={{ color: 'var(--ink-muted)' }}
              >
                {ko ? '대화 불러오는 중...' : 'Loading conversation...'}
              </div>
            ) : !detail || detail.messages.length === 0 ? (
              <div
                className="py-24 text-center text-xs"
                style={{ color: 'var(--ink-muted)' }}
              >
                {ko ? '표시할 메시지가 없습니다.' : 'No messages found in this session.'}
              </div>
            ) : (
              <div className="space-y-5">
                <Transcript messages={detail.messages} provider={selectedSummary.provider} ko={ko}
                  redacted={privacy} streaming={detail.active_run}/>

                {detail.active_run && (
                  <div className="flex items-center gap-2 pl-10">
                    <div
                      className="inline-flex items-center gap-2 rounded-full border px-3.5 py-1.5 text-xs font-medium"
                      style={{
                        backgroundColor: 'var(--chat-pill-bg)',
                        borderColor: 'var(--chat-pill-border)',
                        color: 'var(--ink-secondary)',
                      }}
                    >
                      <span
                        className="h-2 w-2 animate-pulse rounded-full"
                        style={{ backgroundColor: 'var(--chat-accent)' }}
                      />
                      <span>
                        {ko
                          ? `네이티브 ${selectedSummary.provider_name}에서 실행 중... (자동 동기화)`
                          : `Cooking in native ${selectedSummary.provider_name}... (live sync)`}
                      </span>
                    </div>
                    <button
                      type="button"
                      disabled={stopping}
                      onClick={handleStopRun}
                      className="inline-flex items-center gap-1 rounded-full border px-2.5 py-1.5 text-[11px] font-semibold transition hover:underline cursor-pointer disabled:opacity-50"
                      style={{
                        backgroundColor: 'var(--danger-bg)',
                        borderColor: 'var(--danger-border)',
                        color: 'var(--danger-ink)',
                      }}
                    >
                      <Square className="h-2.5 w-2.5 fill-current" />
                      <span>{ko ? '중단' : 'Stop'}</span>
                    </button>
                  </div>
                )}

                {detail.last_run_error && (
                  <div
                    className="flex flex-wrap items-center justify-between gap-2 rounded-xl border px-3.5 py-2.5 text-xs"
                    style={{
                      backgroundColor: 'var(--danger-bg)',
                      borderColor: 'var(--danger-border)',
                      color: 'var(--danger-ink)',
                    }}
                  >
                    <span className="min-w-0 flex-1 leading-relaxed">
                      {detail.last_run_error.startsWith('CODEX_ACTIVE_WRITER:') ||
                      detail.last_run_error.includes('already has an active writer')
                        ? ko
                          ? '이 스레드가 Codex 앱(또는 다른 터미널)에서 이미 열려 있어 직접 쓰기가 충돌했습니다. Codex 앱에서 해당 스레드를 열어 바로 보내시거나, 앱에서 스레드를 닫은 뒤 다시 시도해 주세요.'
                          : 'This thread is already active in Codex Desktop (or another CLI). Open this thread in Codex Desktop to continue directly, or close it there first.'
                        : privacy ? (ko ? '실행 실패' : 'Run failed') : detail.last_run_error}
                    </span>
                    {selectedSummary.provider === 'codex' &&
                      (detail.last_run_error.startsWith('CODEX_ACTIVE_WRITER:') ||
                        detail.last_run_error.includes('already has an active writer')) && (
                        <button
                          type="button"
                          onClick={async () => {
                            try {
                              const res = await api.openNativeApp({
                                provider: 'codex',
                                prompt: draftPrompt.trim() || undefined,
                                resume_id: selectedSummary.resume_id,
                                cwd: selectedSummary.cwd,
                                auto_paste: false,
                                auto_send: false,
                              });
                              onToast(
                                res.copied_prompt
                                  ? ko
                                    ? '프롬프트를 복사하고 Codex 해당 스레드로 바로 이동했습니다 (⌘V로 붙여넣기).'
                                    : 'Copied prompt & opened exact thread in Codex (press ⌘V).'
                                  : ko
                                    ? 'Codex 해당 스레드로 바로 이동했습니다.'
                                    : 'Opened exact thread in Codex.',
                              );
                            } catch {
                              onToast(ko ? 'Codex 열기 실패' : 'Failed to open Codex');
                            }
                          }}
                          className="inline-flex shrink-0 items-center gap-1 rounded-lg border px-2.5 py-1 text-[11px] font-semibold transition hover:underline cursor-pointer"
                          style={{
                            backgroundColor: 'var(--surface)',
                            borderColor: 'var(--danger-border)',
                            color: 'var(--ink)',
                          }}
                        >
                          <ArrowUpRight className="h-3 w-3" />
                          <span>{ko ? 'Codex 해당 스레드 열기' : 'Open Thread in Codex'}</span>
                        </button>
                      )}
                  </div>
                )}
              </div>
            )}
          </div>
        </div>

        {/* Floats over the transcript, so showing it never moves the layout. */}
        {showScrollBottom && <button type="button" onClick={() => scrollToBottom(true)} className={latestButton}>
          <ArrowDown size={13}/>{ko ? '최신 메시지' : 'Latest messages'}
        </button>}
        </div>
        {selectedSummary && selectedKey && archivedSettings && <StudioComposer key={selectedKey}
          settings={linkedThread?.settings ?? archivedSettings} cap={selectedCap} allowModelInput={!linkedThread} observedModels={observedModels}
          cwd={selectedSummary.cwd} ko={ko} privacy={privacy} draft={draftPrompt} setDraft={setDraftPrompt}
          safeCopy={safeCopy} onError={onToast} steering={archiveCanSteer}
          settingsDisabled={launching || (linkedActive && !selectedCap?.supports_live_settings)}
          // A live thread owns its settings: a send no longer carries any, so a change is saved at once.
          onSettingsChange={settings => linkedThread
            ? void api.updateHarnessSettings(linkedThread.thread_id, settings).then(stream.remember, e => onToast(e instanceof Error ? e.message : String(e)))
            : setArchivedSettingsByKey(prev => ({ ...prev, [selectedKey]: settings }))}
          canSend={!launching && !!draftPrompt.trim() && (!!selectedCap?.available || safeCopy) && (!linkedActive || archiveCanSteer)}
          onSend={() => handleOpenApp(selectedSummary.provider, draftPrompt)}
          onStop={detail?.active_run || (linkedActive && linkedThread.active_turn_id && selectedCap?.supports_interrupt) ? handleStopRun : undefined}
          stopDisabled={stopping || launching || linkedThread?.status === 'stopping'}
        />}
      </section>}

      {newChatOpen && (
        <ModalDialog labelledBy="new-chat-title" locked={startingNewChat} onClose={() => setNewChatOpen(false)}>
          <div className="flex items-center justify-between border-b border-[var(--border)] px-5 py-4">
            <div>
              <h3 id="new-chat-title" className="text-sm font-bold">{ko ? '새 대화' : 'New chat'}</h3>
              <p className="mt-0.5 text-[11px] text-[var(--ink-secondary)]">
                {ko ? '프로젝트와 모델 설정을 선택하세요.' : 'Choose a workspace and model settings.'}
              </p>
            </div>
            <button
              type="button"
              aria-label={ko ? '닫기 (Esc)' : 'Close (Esc)'}
              title={ko ? '닫기 (Esc)' : 'Close (Esc)'}
              disabled={startingNewChat} onClick={() => setNewChatOpen(false)}
              className="rounded-lg p-1.5 text-[var(--ink-muted)] transition hover:opacity-70 cursor-pointer"
            >
              <X className="h-4 w-4" />
            </button>
          </div>

          <form
            {...newComposer.formEvents}
            onSubmit={e => newComposer.submit(e, handleStartNewChat)}
            className="space-y-4 p-5"
          >
            <div className="grid grid-cols-3 gap-2">
              {providers.map((id) => (
                <button
                  key={id}
                  type="button"
                  aria-pressed={newChatProvider === id}
                  style={accentStyle(id)}
                  disabled={startingNewChat}
                  onClick={() => { providerPicked.current = true; setNewSettings({ provider: id }); }}
                  className="relative flex items-center justify-center gap-2 rounded-xl border border-[var(--border)] bg-[var(--surface-subtle)] py-2.5 text-xs font-semibold text-[var(--ink-secondary)] transition cursor-pointer aria-pressed:border-[var(--accent)] aria-pressed:bg-[color-mix(in_srgb,var(--accent)_9%,transparent)] aria-pressed:text-[var(--ink)]"
                >
                  <span className="h-2 w-2 rounded-full bg-[var(--accent)]" />
                  <span>{providerStyle[id].name}</span>
                  {cookProvider === id && (
                    <span title={ko ? '소진 순서 1순위' : 'First in cook order'}
                      className="absolute -top-1.5 right-1.5 rounded-full bg-[var(--btn-primary-bg)] px-1.5 text-[9px] font-bold leading-4 text-[var(--btn-primary-ink)]">#1</span>
                  )}
                </button>
              ))}
            </div>

            <ProviderControlsBar allowModelInput observedModels={observedModels} settings={newSettings} cap={newCap} onChange={setNewSettings} disabled={startingNewChat} ko={ko}/>
            <AvailabilityBanner cap={newCap} ko={ko} onError={onToast}/>
            {!newCap && <p role="status" className="text-xs">{stream.error
              ? (ko ? '라이브 연결을 사용할 수 없습니다. nocap이 실행 중인지 확인하세요.' : 'Live connection unavailable. Check that nocap is running.')
              : (ko ? '연결 중…' : 'Connecting…')}</p>}
            <div className="space-y-1.5">
              <label htmlFor="new-chat-cwd" className="flex items-center gap-1.5 text-[11px] font-semibold text-[var(--ink-secondary)]">
                <FolderOpen className="h-3.5 w-3.5" />
                <span>{ko ? '프로젝트 경로 (선택)' : 'Workspace directory (optional)'}</span>
              </label>
              <input
                id="new-chat-cwd"
                type={privacy ? 'password' : 'text'}
                autoComplete="off" disabled={startingNewChat}
                value={newChatCwd}
                onChange={(e) => setNewChatCwd(e.target.value)}
                placeholder="~/Documents/my-project"
                className={fieldClass + ' font-mono-num'}
              />
              {recentCwds.length > 0 && !privacy && (
                <div className="flex flex-wrap gap-1 pt-0.5">
                  {recentCwds.slice(0, 5).map((dir) => {
                    const base = dir.split('/').filter(Boolean).pop() || dir;
                    return (
                      <button
                        key={dir}
                        type="button"
                        aria-pressed={newChatCwd === dir}
                        onClick={() => setNewChatCwd(dir)}
                        title={dir}
                        className="rounded-full border border-[var(--border)] bg-[var(--surface)] px-2 py-0.5 text-[10.5px] text-[var(--ink-secondary)] transition hover:opacity-80 cursor-pointer aria-pressed:border-transparent aria-pressed:bg-[var(--btn-primary-bg)] aria-pressed:text-[var(--btn-primary-ink)]"
                      >
                        {base}
                      </button>
                    );
                  })}
                </div>
              )}
            </div>

            <div className="space-y-1.5">
              <label htmlFor="new-chat-prompt" className="block text-[11px] font-semibold text-[var(--ink-secondary)]">
                {ko ? '첫 프롬프트 (선택)' : 'First prompt (optional)'}
              </label>
              <textarea
                id="new-chat-prompt"
                rows={3}
                data-autofocus
                disabled={startingNewChat}
                value={newChatPrompt}
                onChange={(e) => setNewChatPrompt(e.target.value)}
                onKeyDown={(e) => {
                  if (newComposer.blocked()) return;
                  // Same as the main composer: ↵ sends, ⇧↵ breaks the line.
                  if (e.key === 'Enter' && !e.shiftKey && (newChatPrompt.trim() || e.metaKey || e.ctrlKey)) {
                    e.preventDefault();
                    e.currentTarget.form?.requestSubmit();
                  }
                }}
                placeholder={ko ? '어떤 작업을 시작할까요?' : 'What would you like to cook?'}
                className={fieldClass + ' resize-none leading-relaxed'}
              />
            </div>

            <div className="flex items-center justify-end gap-2 pt-1">
              <span className="mr-auto text-[10.5px] text-[var(--ink-muted)]">{ko ? '↵ 시작 · ⇧↵ 줄바꿈 · Esc 닫기' : '↵ start · ⇧↵ new line · Esc close'}</span>
              <button
                type="button"
                disabled={startingNewChat} onClick={() => setNewChatOpen(false)}
                className="rounded-lg border border-[var(--border)] bg-[var(--surface)] px-3 py-1.5 text-xs font-medium text-[var(--ink-secondary)] transition hover:opacity-80 cursor-pointer"
              >
                {ko ? '취소' : 'Cancel'}
              </button>
              <button
                type="submit"
                disabled={startingNewChat || !newCap?.available}
                className="rounded-lg bg-[var(--btn-primary-bg)] px-4 py-1.5 text-xs font-semibold text-[var(--btn-primary-ink)] transition hover:opacity-90 cursor-pointer disabled:opacity-40"
              >
                {startingNewChat ? (ko ? '시작 중...' : 'Starting...') : (ko ? '대화 시작' : 'Start Chat')}
              </button>
            </div>
          </form>
        </ModalDialog>
      )}
    </div>
  );
}

// A native modal: Esc and the backdrop close it, and focus stays inside.
function ModalDialog({ labelledBy, locked, onClose, children }: {
  labelledBy: string; locked?: boolean; onClose: () => void; children: React.ReactNode;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const pressedBackdrop = useRef(false);
  useEffect(() => {
    dialog.current?.showModal();
    // showModal focuses the first control (Close); start in the marked field instead.
    dialog.current?.querySelector<HTMLElement>('[data-autofocus]')?.focus();
  }, []);
  return <dialog ref={dialog} aria-labelledby={labelledBy} onClose={onClose}
    onCancel={e => { if (locked) e.preventDefault(); }}
    onPointerDown={e => { pressedBackdrop.current = e.target === dialog.current; }}
    onClick={e => { if (pressedBackdrop.current && e.target === dialog.current && !locked) onClose(); }}
    className="fixed inset-0 m-auto max-h-[90dvh] w-[min(32rem,94vw)] overflow-y-auto rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-0 text-[var(--ink)] shadow-2xl backdrop:bg-black/45">
    {children}
  </dialog>;
}

// The provider's mark beside the conversation title, in that app's title face.
function ThreadTitle({ provider, title, className = '' }: { provider: ProviderKind; title: string; className?: string }) {
  return <>
    <ProviderMark provider={provider} size={provider === 'codex' ? 19 : 21} className="text-[var(--ink)]"/>
    <h2 title={title} className={'min-w-0 truncate text-[var(--ink)] ' + titleFace[provider] + ' ' + className}>{title}</h2>
  </>;
}

function ClaudeProfilePill({ session, privacy, ko, compact = false }: {
  session: SessionSummary; privacy: boolean; ko: boolean; compact?: boolean;
}) {
  const label = session.profile_label?.trim();
  if (session.provider !== 'claude' || !label) return null;
  const display = privacy ? (ko ? '전용 프로필' : 'Isolated profile') : label;
  return <span title={display} className={'block w-fit min-w-0 truncate rounded-full border border-[var(--border)] bg-[var(--surface-subtle)] text-[var(--ink-secondary)] ' +
    (compact ? 'mt-0.5 max-w-full px-1.5 text-[10px]' : 'max-w-48 px-2 py-0.5 text-[11.5px]')}>{display}</span>;
}

function WorkspacePill({ provider, label, title }: { provider: ProviderKind; label: string; title?: string }) {
  return <span title={title} className={headerPill + ' hidden min-w-0 max-w-48 sm:inline-flex ' + providerStyle[provider].pill}>
    <FolderOpen size={12} aria-hidden="true" className="shrink-0 opacity-80"/><span className="truncate font-mono-num">{label}</span>
  </span>;
}

// Antigravity names its active model in a blue chip; the other two set it as quiet type.
function ModelPill({ provider, model, cap }: { provider: ProviderKind; model: string; cap?: ProviderCapabilities }) {
  const name = cap?.models.find(m => m.id === model)?.display_name ?? model;
  if (provider === 'antigravity') return <span title={model} className={tintedPill + ' hidden max-w-52 md:inline-flex'}><span className="truncate">{name}</span></span>;
  return <span title={model} className="hidden max-w-44 shrink-0 truncate font-mono-num text-[11.5px] text-[var(--ink-muted)] md:inline">{name}</span>;
}

function RatePill({ provider, rate, ko }: { provider: ProviderKind; rate: LiveRateLimit; ko: boolean }) {
  return <span title={rate.resets_at} className={headerPill + ' max-w-full ' + providerStyle[provider].pill}>
    {ko ? '사용 제한' : 'Rate limit'} · {[rate.status, rate.window_label, rate.utilization].filter(v => v != null && v !== '').join(' · ')}
  </span>;
}

// Which account the Codex CLI is signed in as, and a way to move it to another.
function CodexAccountPill({ accounts, privacy, ko, onActivate }: {
  accounts: PublicAccount[]; privacy: boolean; ko: boolean; onActivate: (account: PublicAccount) => void;
}) {
  const codex = accounts.filter(a => a.provider === 'codex' && a.enabled);
  const current = codex.find(a => a.is_active_local);
  const others = codex.filter(a => a !== current && a.has_credentials);
  if (!current && !others.length) return null;
  const name = ko ? 'Codex 계정 전환' : 'Switch Codex account';
  return <label title={name} className={headerPill + ' relative hidden rounded-full focus-within:ring-2 focus-within:ring-current xl:inline-flex ' +
    (others.length ? 'hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]' : '')}>
    <ArrowLeftRight size={12} aria-hidden="true" className="shrink-0 opacity-80"/>
    <span className="max-w-32 truncate">{current ? maskIdentity(current.label, privacy) : (ko ? '계정 선택' : 'Choose account')}</span>
    {others.length > 0 && <>
      <ChevronDown size={11} aria-hidden="true" className="shrink-0 opacity-60"/>
      {/* Choosing an account opens the app's confirmation; the pill follows once it has switched. */}
      <select aria-label={name} value={current?.id ?? ''} className="absolute inset-0 h-full w-full cursor-pointer opacity-0"
        onChange={e => { const next = others.find(a => a.id === e.target.value); if (next) onActivate(next); }}>
        {current ? <option value={current.id}>{maskIdentity(current.label, privacy)} ✓</option> : <option value="" disabled hidden>{name}</option>}
        {others.map(a => <option key={a.id} value={a.id}>{maskIdentity(a.label, privacy)}</option>)}
      </select>
    </>}
  </label>;
}

function statusLabel(status: ThreadRunStatus, ko: boolean) {
  const labels = {
    idle: ['Ready', '준비됨'], running: ['Streaming', '스트리밍 중'], stopping: ['Stopping', '중단 중'],
    needs_approval: ['Needs approval', '승인 필요'], error: ['Failed', '실패'],
  };
  return labels[status][ko ? 1 : 0];
}

// Claude and agy threads carry a daemon ID, with the conversation's own ID beside it.
function isThreadOf(thread: HarnessThreadSummary, session: SessionSummary, linkedId?: string) {
  return thread.provider === session.provider && (thread.thread_id === linkedId ||
    [session.resume_id, session.id].some(id => !!id && (thread.thread_id === id || thread.native_resume_id === id)));
}

function isActiveThread(thread: HarnessThreadSummary) {
  return !!thread.active_turn_id || thread.status === 'running' || thread.status === 'needs_approval' || thread.status === 'stopping';
}

async function sendToThread(command: ReturnType<typeof useCommandId>, thread: HarnessThreadSummary, prompt: string, ko: boolean) {
  const id = thread.thread_id;
  const turn = thread.active_turn_id;
  if (turn) {
    const result = await command(['steer', id, turn, prompt], command_id =>
      api.steerHarnessTurn(id, { expected_turn_id: turn, prompt, command_id }));
    if (!result.ok) throw Error(ko ? '방향 조정 실패' : 'Steer failed');
    return;
  }
  // No settings: a tab holding a stale copy must not undo a safety downgrade made elsewhere.
  const result = await command(['send', id, prompt], command_id =>
    api.sendHarnessTurn(id, { prompt, command_id }));
  if (!result.ok) throw Error(ko ? '전송 실패' : 'Send failed');
  return result.turn_id ?? undefined;
}

async function interruptThread(command: ReturnType<typeof useCommandId>, thread: HarnessThreadSummary, ko: boolean) {
  const id = thread.thread_id;
  const turn_id = thread.active_turn_id;
  const result = await command(['interrupt', id, turn_id], command_id => api.interruptHarnessTurn(id, { turn_id, command_id }));
  if (!result.ok) throw Error(ko ? '중단 실패' : 'Interrupt failed');
}

function LivePane({ threadId, stream, draft, setDraft, ko, privacy, sidebarOpen, toggleSidebar, onToast, priorMessages, boundary, observedModels, accounts, onActivateCodex }: {
  priorMessages?: SessionMessage[]; boundary?: HistoryBoundary; observedModels: string[];
  accounts: PublicAccount[]; onActivateCodex: (account: PublicAccount) => void;
  draft: string; setDraft: React.Dispatch<React.SetStateAction<string>>;
  threadId: string; stream: ReturnType<typeof useHarnessStream>; ko: boolean; privacy: boolean;
  sidebarOpen: boolean; toggleSidebar: () => void; onToast: (message: string) => void;
}) {
  const { snapshot, connected, capabilities } = stream;
  const listed = stream.threads.find(t => t.thread_id === threadId);
  const thread = listed && (!snapshot || (listed.epoch === snapshot.epoch && listed.last_seq >= snapshot.seq))
    ? listed : snapshot?.thread;
  const cap = capabilities.find(c => c.provider === thread?.provider);
  const [busy, setBusy] = useState(false);
  const [showDiff, setShowDiff] = useState(false);
  const [behind, setBehind] = useState(false);
  const follow = useRef(true);
  const viewport = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const pending = useRef(false);
  const command = useCommandId();
  const latestDiff = snapshot?.latest_diff;
  const items = snapshot?.items;
  // Codex keeps a running turn diff. The other providers report each edit as
  // an item, so their turn diff is the edits of the latest turn that made any.
  const diff = useMemo(() => {
    if (latestDiff) return latestDiff;
    if (!items) return '';
    let last;
    for (let i = items.length - 1; i >= 0 && !last; i--) if (itemDiff(items[i])) last = items[i];
    if (!last) return '';
    return items.filter(item => item.turn_id === last.turn_id).map(itemDiff).filter(Boolean).join('\n');
  }, [latestDiff, items]);
  const rate = snapshot?.rate_limit;
  const pendingApprovals = snapshot?.pending_approvals ?? [];
  const ready = !!(connected && stream.synchronized && cap?.available && snapshot);
  const active = !!thread && isActiveThread(thread);
  const timeline = useMemo(() => reconcileHistory(priorMessages ?? [], snapshot?.items ?? [], boundary),
    [priorMessages, snapshot?.items, boundary]);
  const history = timeline.prior;
  const canSteer = thread?.status === 'running' && !!thread.active_turn_id && cap?.supports_steer;
  const canSend = ready && !busy && draft.trim().length > 0 && (!active || canSteer);
  const measure = useCallback(() => {
    const el = viewport.current;
    if (!el) return;
    const distance = el.scrollHeight - el.clientHeight - el.scrollTop;
    follow.current = distance <= 3;
    setBehind(distance > LATEST_THRESHOLD);
  }, []);
  useLayoutEffect(() => {
    const el = viewport.current;
    const body = content.current;
    if (!el || !body) return;
    // Includes delayed Markdown layout and the composer or approval dock resizing.
    const observer = new ResizeObserver(() => {
      if (follow.current) el.scrollTop = el.scrollHeight;
      else measure();
    });
    observer.observe(body);
    observer.observe(el);
    return () => observer.disconnect();
  }, [measure]);
  useLayoutEffect(() => {
    if (follow.current && viewport.current) viewport.current.scrollTop = viewport.current.scrollHeight;
  }, [snapshot]);
  async function perform(action: () => Promise<void>) {
    if (pending.current) return;
    pending.current = true;
    setBusy(true);
    try { await action(); await stream.refresh(); }
    catch (e) { onToast(privacy ? (ko ? '요청 실패' : 'Request failed') : e instanceof Error ? e.message : String(e)); }
    finally { pending.current = false; setBusy(false); }
  }
  function sendDraft() {
    if (!thread || !canSend) return;
    void perform(async () => {
      await sendToThread(command, thread, draft.trim(), ko);
      setDraft(previous => previous === draft ? '' : previous);
    });
  }
  const pill = thread ? providerStyle[thread.provider].pill : '';
  const model = thread?.model ?? thread?.settings.model;
  const folder = thread?.cwd?.split('/').filter(Boolean).pop();
  // The whole pane wears its provider's skin, so a thread reads as that company's app at a glance.
  return <section data-provider-skin={thread?.provider} className="relative flex min-w-0 flex-1 flex-col">
    <header className={headerBar}>
      <div className="flex min-w-0 flex-auto items-center gap-2.5">
        <button type="button" onClick={toggleSidebar} className={iconButton}
          title={sidebarOpen ? (ko ? '사이드바 숨기기 (⌘\\)' : 'Hide sidebar (⌘\\)') : (ko ? '사이드바 보기 (⌘\\)' : 'Show sidebar (⌘\\)')}>
          {sidebarOpen ? <PanelLeftClose size={16}/> : <PanelLeftOpen size={16}/>}
        </button>
        {thread && <>
          <ThreadTitle provider={thread.provider} title={privacy ? (ko ? '라이브 대화' : 'Live chat') : thread.title}/>
          {folder && <WorkspacePill provider={thread.provider} label={privacy ? 'workspace' : folder} title={privacy ? undefined : thread.cwd}/>}
          {model && <ModelPill provider={thread.provider} model={model} cap={cap}/>}
        </>}
      </div>
      {thread && <div className="ml-auto flex shrink-0 flex-wrap items-center gap-2">
        <span className={'shrink-0 rounded-full px-2 py-0.5 text-[11.5px] font-medium ' + (!connected ? 'text-[var(--ink-muted)]'
          : pendingApprovals.length || thread.status === 'needs_approval' ? 'bg-[var(--warn-bg)] text-[var(--warn-ink)]'
          : thread.status === 'error' ? 'bg-[var(--danger-bg)] text-[var(--danger-ink)]'
          : thread.status === 'running' ? 'bg-[var(--ok-bg)] text-[var(--ok-ink)]' : 'text-[var(--ink-muted)]')}>
          {connected ? statusLabel(thread.status, ko) : (ko ? '재연결 중' : 'Reconnecting')}</span>
        {thread.provider === 'codex' && <CodexAccountPill accounts={accounts} privacy={privacy} ko={ko} onActivate={onActivateCodex}/>}
        {rate && <RatePill provider={thread.provider} rate={rate} ko={ko}/>}
        <button type="button" role="switch" aria-checked={thread.remote_shared} disabled={busy || !connected}
          title={thread.remote_shared ? (ko ? '페어링된 휴대전화에 이 대화가 보입니다. 눌러서 숨기기' : 'Paired phones can see this chat. Click to hide it')
            : (ko ? '페어링된 휴대전화에서 이 대화가 숨겨져 있습니다. 눌러서 공유' : 'Hidden from paired phones. Click to share it')}
          onClick={() => void perform(async () => {
            stream.remember(await api.setThreadRemoteShared(threadId, !thread.remote_shared));
          })}
          className={headerPill + headerAction + ' aria-checked:border-[var(--ok-ink)]/35 aria-checked:bg-[var(--ok-bg)] aria-checked:text-[var(--ok-ink)] ' + pill}>
          <Smartphone size={12} aria-hidden="true"/>{ko ? '모바일 공유' : 'Mobile'} {thread.remote_shared ? 'ON' : 'OFF'}
        </button>
        {!!diff && !privacy && <button type="button" className={headerPill + headerAction + ' ' + pill} onClick={() => setShowDiff(true)}>
          {ko ? '턴 변경 사항' : 'Turn Diff'}<DiffStat diff={diff}/>
        </button>}
        <button type="button" className={iconButton} title={ko ? '앱 열기' : 'Open native app'} aria-label={ko ? '앱 열기' : 'Open native app'}
          onClick={() => api.openNativeApp({
            provider: thread.provider,
            resume_id: thread.native_resume_id || undefined,
            cwd: thread.cwd,
            auto_paste: false,
            auto_send: false,
          }).then(res => {
            const safeApp = thread.provider === 'claude' && privacy ? 'Claude' : res.app_opened;
            if (!res.deep_linked && res.paste_hint) {
              onToast(privacy
                ? (ko ? '대상 Claude 창을 열었습니다. 앱에서 해당 대화를 선택해 주세요.' : 'Opened the target Claude window. Select the thread in Claude.')
                : res.paste_hint);
            } else if (res.deep_linked) {
              onToast(ko ? `${safeApp}의 해당 대화로 이동했습니다.` : `Opened thread in ${safeApp}.`);
            }
          }).catch(e => onToast(privacy ? (ko ? '앱을 열지 못했습니다.' : 'Could not open app.') : String(e)))}><ArrowUpRight size={15}/></button>
      </div>}
    </header>

    <div className="relative min-h-0 flex-1">
      <div ref={viewport} onScroll={measure} className="h-full overflow-y-auto px-4">
        <div ref={content} className="mx-auto max-w-3xl space-y-5 py-6">
          {stream.error && <p role="alert" className="text-xs text-[var(--danger-ink)]">{privacy ? (ko ? '연결 오류' : 'Connection error') : stream.error}</p>}
          {!privacy && thread && history.length > 0 && <PriorConversation messages={history} provider={thread.provider} ko={ko}/>}
          {!snapshot ? <p role="status" hidden={!!stream.error || (!privacy && !!history.length)} className="py-10 text-center text-sm text-[var(--ink-muted)]">
            {connected ? (ko ? '대화 불러오는 중…' : 'Loading conversation…') : (ko ? '연결 중…' : 'Connecting…')}
          </p> : privacy ? <p className="text-center text-sm text-[var(--ink-muted)]">
            {ko ? '프라이버시 모드에서 대화와 승인 세부 정보를 숨깁니다.' : 'Conversation and approval details are hidden in privacy mode.'}
          </p> : <>
            {!history.length && !snapshot.items.length && !pendingApprovals.length && thread &&
              <div className="py-16 text-center">
                <ProviderMark provider={thread.provider} size={40} className="mx-auto mb-4 text-[var(--ink)]"/>
                <h3 className={'text-2xl ' + (thread.provider === 'claude' ? 'font-serif' : 'font-semibold tracking-tight')}>{providerStyle[thread.provider].name}</h3>
                <p className="mt-2 text-xs text-[var(--ink-muted)]">{thread.cwd || (ko ? '새 대화' : 'New conversation')}</p>
              </div>}
            <ChatItemRenderer items={timeline.items} provider={snapshot.thread.provider} ko={ko} streaming={active}/>
            {!!snapshot.latest_plan.length && !snapshot.items.some(i => i.kind === 'plan') &&
              <div className="pl-10"><PlanCard steps={snapshot.latest_plan} ko={ko}/></div>}
            {thread?.last_error && !snapshot.items.some(i => i.kind === 'error' && thread.last_error?.includes(i.text)) &&
              <p role="alert" className="pl-10 text-sm text-[var(--danger-ink)]">{thread.last_error}</p>}
          </>}
        </div>
      </div>
      {/* Floats over the transcript, so showing it never moves the layout. */}
      {behind && <button type="button" className={latestButton} onClick={() => {
        follow.current = true;
        if (viewport.current) viewport.current.scrollTop = viewport.current.scrollHeight;
        setBehind(false);
      }}><ArrowDown size={13}/>{ko ? '최신 메시지' : 'Latest messages'}</button>}
    </div>

    {/* Pending approvals dock on the composer, so they never scroll out of view. */}
    {pendingApprovals.length > 0 && <div className="shrink-0 px-4 pt-2">
      <div className="mx-auto max-h-[62vh] max-w-3xl space-y-2 overflow-y-auto">
        {privacy ? <p role="status" className="rounded-xl border border-[var(--warn-border)] bg-[var(--warn-bg)] px-3 py-2 text-xs text-[var(--warn-ink)]">
          {ko ? `승인 대기 ${pendingApprovals.length}건 — 세부 정보를 보려면 프라이버시 모드를 끄세요.`
            : `${pendingApprovals.length} approval${pendingApprovals.length > 1 ? 's' : ''} waiting — turn off privacy mode to review.`}
        </p> : pendingApprovals.map(a => <ApprovalCard key={a.approval_id + ':' + a.revision}
          approval={a} ko={ko} disabled={!ready} hotkeys={pendingApprovals.length === 1} resolve={async resolution => {
            const result = await api.resolveHarnessApproval(a.approval_id, resolution);
            if (!result.ok) throw Error(ko ? '승인 처리 실패' : 'Approval request failed');
            stream.refresh();
          }}/>)}
      </div>
    </div>}

    {thread && <StudioComposer settings={thread.settings} cap={cap} observedModels={observedModels}
      draft={draft} setDraft={setDraft} cwd={thread.cwd} ko={ko} privacy={privacy} onError={onToast}
      settingsDisabled={!ready || busy || (active && !cap?.supports_live_settings)}
      onSettingsChange={settings => void perform(async () => {
        stream.remember(await api.updateHarnessSettings(threadId, settings));
      })}
      canSend={!!canSend} steering={!!canSteer} onSend={sendDraft}
      onStop={active && cap?.supports_interrupt ? () => void perform(() => interruptThread(command, thread, ko)) : undefined}
      stopDisabled={!ready || busy || !thread.active_turn_id || thread.status === 'stopping'}
    />}
    {showDiff && !privacy && <DiffDrawer diff={diff} ko={ko} onClose={() => setShowDiff(false)}/>}
  </section>;
}

// One line per well-known command; anything else a CLI advertises is listed bare.
const slashHelp: Record<string, [string, string]> = {
  compact: ['Summarize the conversation to free up context', '대화를 요약해 컨텍스트 확보'],
  init: ['Write project instructions for this repo', '이 저장소의 프로젝트 지침 작성'],
  review: ['Review the current changes', '현재 변경 사항 리뷰'],
  'security-review': ['Check pending changes for security issues', '변경 사항 보안 점검'],
  clear: ['Start over with an empty context', '컨텍스트를 비우고 새로 시작'],
  context: ['Show what is using the context window', '컨텍스트 사용량 보기'],
  cost: ['Show token use and cost for this session', '이 세션의 토큰 사용량과 비용'],
  usage: ['Show plan usage and limits', '요금제 사용량과 한도 보기'],
  status: ['Show version, model and account', '버전·모델·계정 상태 보기'],
  model: ['Switch the model', '모델 변경'],
  plan: ['Plan first, without editing files', '파일 수정 없이 계획부터'],
  diff: ['Show the working tree diff', '작업 트리 변경 사항 보기'],
  memory: ['Edit the memory files', '메모리 파일 편집'],
  mcp: ['List connected MCP servers', '연결된 MCP 서버 보기'],
  agents: ['Manage subagents', '하위 에이전트 관리'],
  help: ['List the available commands', '사용 가능한 명령 보기'],
};

function StudioComposer({ settings, cap, observedModels, allowModelInput, draft, setDraft, cwd, ko, privacy, safeCopy,
  settingsDisabled, onSettingsChange, canSend, steering, onSend, onStop, stopDisabled, onError }: {
  settings: ProviderSettings; cap?: ProviderCapabilities; observedModels: string[]; allowModelInput?: boolean;
  draft: string; setDraft: (value: string) => void; cwd?: string | null; ko: boolean; privacy: boolean;
  safeCopy?: boolean; settingsDisabled: boolean; onSettingsChange: (settings: ProviderSettings) => void;
  canSend: boolean; steering: boolean; onSend: () => void; onStop?: () => void; stopDisabled?: boolean;
  onError: (message: string) => void;
}) {
  const provider = settings.provider;
  const brand = providerStyle[provider];
  const guard = useComposerGuard();
  const field = useRef<HTMLTextAreaElement>(null);
  const [highlight, setHighlight] = useState(-1);
  const [dismissed, setDismissed] = useState(false);
  // Every provider gets its advertised commands. Only Claude has a built-in
  // fallback, because only its CLI runs slash commands sent as a message.
  const advertised = cap?.slash_commands ?? [];
  const commands = (advertised.length ? advertised : provider === 'claude' ? ['compact', 'init'] : [])
    .map(c => c.startsWith('/') ? c : '/' + c);
  const typed = draft.toLowerCase();
  const slash = cap?.available && !dismissed && /^\/[^\s]*$/.test(draft)
    ? commands.filter(c => c.toLowerCase().startsWith(typed)).slice(0, 8) : [];
  const action = safeCopy ? (ko ? '복사 후 앱 열기' : 'Copy and open app') : steering
    ? (ko ? '방향 조정' : 'Steer') : (ko ? '전송' : 'Send');
  // Each app greets its composer in its own words.
  const placeholder = safeCopy ? (ko ? 'Antigravity에 붙여넣을 메시지…' : 'Draft a message to paste in Antigravity…')
    : provider === 'claude' ? (ko ? 'Claude에게 답장하기...' : 'Reply to Claude...')
    : provider === 'antigravity' ? (ko ? 'Antigravity에게 물어보기...' : 'Ask Antigravity...')
    : (ko ? 'Codex에게 무엇이든 물어보세요' : 'Ask Codex anything');
  const folder = privacy ? (ko ? '작업공간' : 'Workspace') : cwd?.split('/').filter(Boolean).pop() || cwd;
  // The send button is each app's signature: a solid circle for Codex and
  // Antigravity, a terracotta rounded square for Claude.
  const button = 'inline-flex size-9 shrink-0 items-center justify-center transition-colors disabled:opacity-35 ' + brand.send;
  const solid = button + ' bg-[var(--chat-send-bg)] text-[var(--chat-send-ink)] enabled:hover:bg-[var(--chat-send-hover)]';
  const outlined = button + ' border border-[var(--border-strong)] text-[var(--ink)] enabled:hover:bg-[var(--surface-hover)]';
  const sending = !onStop || steering || canSend;
  useLayoutEffect(() => {
    const el = field.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = Math.min(144, el.scrollHeight) + 'px';
  }, [draft]);
  function complete(command: string) {
    setDraft(command + ' ');
    setHighlight(-1);
    field.current?.focus();
  }
  return <div className="shrink-0 px-4 pb-3 pt-2">
    <form {...guard.formEvents} onSubmit={e => guard.submit(e, () => { if (canSend) onSend(); })}
      style={{ boxShadow: 'var(--chat-composer-shadow)' }}
      className={'relative mx-auto max-w-3xl border border-[var(--chat-composer-border)] bg-[var(--chat-composer-bg)] px-3 pb-2.5 pt-3 transition-colors focus-within:border-[var(--chat-composer-focus)] ' + brand.composer}>
      <div className="mb-2 empty:hidden"><AvailabilityBanner cap={cap} ko={ko} onError={onError} safeCopy={safeCopy}/></div>
      <textarea ref={field} rows={1} value={draft} aria-label={ko ? '메시지' : 'Message'}
        aria-autocomplete={commands.length ? 'list' : undefined} aria-controls={slash.length ? 'studio-slash-commands' : undefined}
        aria-activedescendant={slash[highlight] ? 'studio-command-' + highlight : undefined}
        placeholder={placeholder}
        className="block max-h-36 min-h-9 w-full resize-none bg-transparent px-1.5 py-1 text-[15px] leading-relaxed text-[var(--ink)] outline-none placeholder:text-[var(--ink-muted)]"
        onChange={e => { setDraft(e.target.value); setHighlight(-1); setDismissed(false); }}
        onKeyDown={e => {
          if (guard.blocked()) return;
          if (slash.length && !e.shiftKey) {
            if (e.key === 'Escape') { e.preventDefault(); setDismissed(true); return; }
            if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
              e.preventDefault();
              setHighlight(i => e.key === 'ArrowDown' ? (i + 1) % slash.length : (i <= 0 ? slash.length - 1 : i - 1));
              return;
            }
            if (e.key === 'Tab' || (e.key === 'Enter' && slash[highlight])) {
              e.preventDefault(); complete(slash[highlight] ?? slash[0]); return;
            }
          }
          if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); e.currentTarget.form?.requestSubmit(); }
        }}/>
      {!!slash.length && <div id="studio-slash-commands" role="listbox" aria-label={ko ? '명령어' : 'Slash commands'}
        className="absolute bottom-full left-2 z-20 mb-1.5 max-h-56 w-80 max-w-[calc(100%-1rem)] overflow-auto rounded-xl border border-[var(--border-strong)] bg-[var(--surface)] p-1 shadow-lg">
        {slash.map((c, i) => {
          const help = slashHelp[c.slice(1).toLowerCase()]?.[ko ? 1 : 0];
          return <button key={c} id={'studio-command-' + i} type="button" role="option" aria-selected={i === highlight}
            className="flex w-full items-baseline gap-2 rounded-lg px-2 py-1 text-left text-xs text-[var(--ink)] hover:bg-[var(--surface-hover)] aria-selected:bg-[var(--surface-hover)]"
            onClick={() => complete(c)}>
            <span className="shrink-0 font-mono">{c}</span>
            {help && <span className="min-w-0 truncate text-[11px] text-[var(--ink-muted)]">{help}</span>}
          </button>;
        })}
      </div>}
      <div className="mt-1.5 flex items-end gap-2">
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-x-1.5 gap-y-1">
          <ProviderControlsBar settings={settings} cap={cap} allowModelInput={allowModelInput} observedModels={observedModels} ko={ko} disabled={settingsDisabled} onChange={onSettingsChange}/>
          {cwd && <span title={privacy ? undefined : cwd} className={'inline-flex min-w-0 max-w-44 items-center gap-1 px-2 py-1 text-[11.5px] text-[var(--ink-muted)] ' + brand.pill +
            (provider === 'antigravity' ? ' border border-[var(--chat-pill-border)]' : '')}>
            <FolderOpen size={12} aria-hidden="true" className="shrink-0"/><span className="truncate font-mono-num">{folder}</span>
          </span>}
        </div>
        <div className="flex shrink-0 gap-1.5">
          {/* While a turn runs the send button gives way to Stop; a steerable turn keeps both. */}
          {onStop && <button type="button" title={ko ? '중단' : 'Stop'} aria-label={ko ? '중단' : 'Stop'} disabled={stopDisabled}
            onClick={onStop} className={sending ? outlined : solid}><Square size={12} fill="currentColor"/></button>}
          {sending && <button type="submit" title={action} aria-label={action} disabled={!canSend} className={solid}>
            {safeCopy ? <Copy size={15}/> : steering ? <ArrowUpRight size={18}/> : <ArrowUp size={18} strokeWidth={2.25}/>}
          </button>}
        </div>
      </div>
    </form>
    {(cap?.cli_version || commands.length > 0) && <p className="mx-auto mt-1.5 flex max-w-3xl flex-wrap justify-center gap-x-2 px-2 text-[10.5px] text-[var(--ink-muted)]">
      {cap?.cli_version && <span className="font-mono-num">{provider === 'antigravity' ? 'agy' : provider} {cap.cli_version}</span>}
      {commands.length > 0 && <span>{ko ? '/ 로 명령 입력' : 'Type / for commands'}</span>}
    </p>}
  </div>;
}
