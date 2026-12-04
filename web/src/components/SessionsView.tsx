import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowDown,
  ArrowUp,
  ArrowUpRight,
  Check,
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
import type { BurnRecommendation, ProviderKind, ProviderSettings, PublicAccount, SessionDetail, SessionSummary, ThreadRunStatus } from '../types';
import {
  formatCountdown,
  formatShortDate,
  formatTokens,
  maskIdentity,
  providerMeta,
  quotaFillColor,
} from '../utils';
import { LazyMarkdownContent } from './LazyMarkdownContent';

import { useCommandId, useHarnessStream } from './studio/useHarnessStream';
import ProviderControlsBar, { AvailabilityBanner, providerStyle } from './studio/ProviderControlsBar';
import ChatItemRenderer, { PlanCard } from './studio/ChatItemRenderer';
import ApprovalCard from './studio/ApprovalCard';
import DiffDrawer from './studio/DiffDrawer';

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
  const [detail, setDetail] = useState<SessionDetail | null>(null);
  const [loadingDetail, setLoadingDetail] = useState(false);
  const [liveDrafts, setLiveDrafts] = useState<Record<string, string>>({});
  const [archiveDrafts, setArchiveDrafts] = useState<Record<string, string>>({});
  const draftPrompt = selectedKey ? archiveDrafts[selectedKey] ?? '' : '';
  function setDraftPrompt(update: React.SetStateAction<string>) {
    if (selectedKey) setArchiveDrafts(previous => ({ ...previous, [selectedKey]:
      typeof update === 'function' ? update(previous[selectedKey] ?? '') : update }));
  }
  const archivedComposer = useComposerGuard();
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
  const [copiedIdx, setCopiedIdx] = useState<number | null>(null);
  const [showScrollBottom, setShowScrollBottom] = useState(false);
  const [expandedQuotaProv, setExpandedQuotaProv] = useState<ProviderKind | null>(null);

  const scrollContainerRef = useRef<HTMLDivElement | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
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
    const near = distanceFromBottom <= 3;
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

  // Auto-resize composer textarea cleanly
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(el.scrollHeight, 144)}px`;
  }, [draftPrompt]);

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
      const rankWeight = (s: SessionSummary) =>
        s.status === 'active' ? 2 : s.status === 'recent' ? 1 : 0;
      const sorted = [...filtered].sort((a, b) => {
        const rw = rankWeight(b) - rankWeight(a);
        if (rw !== 0) return rw;
        if (a.status === 'idle' && b.status === 'idle') {
          const ps = providerPriorityScore[b.provider] - providerPriorityScore[a.provider];
          if (Math.abs(ps) >= 5) return ps;
        }
        return new Date(b.updated_at).getTime() - new Date(a.updated_at).getTime();
      });

      const running = sorted.filter((s) => s.status === 'active');
      const recent = sorted.filter((s) => s.status === 'recent');
      const rest = sorted.filter((s) => s.status === 'idle');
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
  }, [filtered, ko, sortMode, providerPriorityScore]);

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

  const providerQuotaSummary = useMemo(() => {
    const providers: ProviderKind[] = ['codex', 'claude', 'antigravity'];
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
    const isCliDirect = provider === 'codex' || provider === 'claude';

    if (launching) return;

    setLaunching(true);
    try {
      if (isDirectThreadSend && sessionCtx && isCliDirect) {
        if (!sessionCtx.resume_id) throw Error(ko ? '이 기록에 원본 대화 ID가 없습니다.' : 'This transcript has no native resume ID.');
        const body = { provider, cwd: sessionCtx.cwd ?? undefined, resume_id: sessionCtx.resume_id, initial_prompt: trimmedPrompt };
        const thread = await command(body, command_id => api.createHarnessThread({ ...body, command_id }));
        stream.remember(thread);
        setSelectedKey(prev => prev === selectedKey ? 'live:' + thread.thread_id : prev);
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
      onToast(
        provider === 'antigravity' && res.copied_prompt
          ? (ko ? '프롬프트를 복사했습니다. 앱에서 대화를 선택하고 붙여넣으세요.' : 'Prompt copied. Select the conversation in Antigravity and paste.')
          : res.deep_linked
          ? ko
            ? `${res.app_opened}의 해당 대화로 바로 이동했습니다.`
            : `Opened exact thread in ${res.app_opened}.`
          : provider === 'antigravity'
            ? ko
              ? 'Antigravity 앱을 열었습니다. (외부 대화 딥링크 미지원 — 앱에서 대화를 선택해 주세요)'
              : 'Focused Antigravity app (Antigravity has no external thread deep link yet).'
            : ko
              ? `${res.app_opened} 앱을 열었습니다.`
              : `Opened ${res.app_opened}`,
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
        onToast(rawMsg);
      }
    } finally {
      setLaunching(false);
    }
  };

  const handleCopyMessage = (idx: number, text: string) => {
    navigator.clipboard.writeText(text).catch(() => {});
    setCopiedIdx(idx);
    setTimeout(() => setCopiedIdx((prev) => (prev === idx ? null : prev)), 1500);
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
      await api.stopSessionRun({
        provider: stopProv,
        session_id: stopId,
      });
      setDetail((prev) => (prev ? { ...prev, active_run: false } : prev));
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
              <div
                className="flex flex-1 items-center gap-2 rounded-xl border px-2.5 py-1.5"
                style={{
                  backgroundColor: 'var(--surface)',
                  borderColor: 'var(--border)',
                }}
              >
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
                onClick={() => {
                  if (!privacy && !newChatCwd && recentCwds[0]) setNewChatCwd(recentCwds[0]);
                  setNewChatOpen(true);
                }}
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
            <div className="flex items-center gap-1">
              {(
                [
                  { id: 'all', label: ko ? '전체' : 'All', count: counts.all },
                  { id: 'codex', label: 'Codex', count: counts.codex, dot: '#10b981' },
                  { id: 'claude', label: 'Claude', count: counts.claude, dot: '#d97706' },
                  { id: 'antigravity', label: 'AGY', count: counts.antigravity, dot: '#2563eb' },
                ] as const
              ).map((tab) => {
                const active = providerFilter === tab.id;
                return (
                  <button
                    key={tab.id}
                    type="button"
                    onClick={() => setProviderFilter(tab.id)}
                    className="inline-flex flex-1 items-center justify-center gap-1 rounded-lg py-1 text-[11px] font-medium transition cursor-pointer"
                    style={
                      active
                        ? {
                            backgroundColor: 'var(--surface)',
                            color: 'var(--ink)',
                            boxShadow: '0 1px 2px rgba(0,0,0,0.06)',
                            border: '1px solid var(--border)',
                          }
                        : { color: 'var(--ink-muted)' }
                    }
                  >
                    {'dot' in tab && (
                      <span
                        className="h-1.5 w-1.5 rounded-full"
                        style={{ backgroundColor: tab.dot }}
                      />
                    )}
                    <span>{tab.label}</span>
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
              const bucket = visibleThreads.filter(t => (t.pending_approval_count || t.status === 'needs_approval'
                ? 'needs_approval' : ['running', 'stopping'].includes(t.status) ? 'running' : 'other') === group)
                .sort((a, b) => b.updated_at.localeCompare(a.updated_at));
              if (!bucket.length) return null;
              return <section key={group}>
                <h3 className="flex items-center gap-2 px-2.5 pb-1 text-[11px] font-semibold text-[var(--ink-muted)]">
                  {group !== 'other' && <span className={'h-2 w-2 animate-pulse rounded-full ' +
                    (group === 'needs_approval' ? 'bg-amber-500' : 'bg-emerald-500')}/>}
                  {group === 'needs_approval' ? (ko ? '승인 필요' : 'Needs Approval') : group === 'running'
                    ? (ko ? '스트리밍 중' : 'Live Streaming') : (ko ? '라이브 대화' : 'Harness threads')}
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
              <div hidden={visibleThreads.length > 0} className="py-10 text-center text-xs" style={{ color: 'var(--ink-muted)' }}>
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
                        const isSelected = key === selectedKey;
                        const meta = providerMeta(s.provider);
                        return (
                          <div
                            key={key}
                            onClick={() => setSelectedKey(key)}
                            className="group flex cursor-pointer items-center gap-2 rounded-lg px-2.5 py-2 transition"
                            style={{
                              backgroundColor: isSelected ? 'var(--surface-hover)' : 'transparent',
                              color: 'var(--ink)',
                            }}
                          >
                            <span
                              className={`h-2 w-2 shrink-0 rounded-full ${s.status === 'active' ? 'animate-pulse' : ''}`}
                              style={{ backgroundColor: meta.dotColor }}
                              title={meta.name}
                            />
                            <div className="min-w-0 flex-1">
                              <div className="truncate text-[13px] leading-snug">
                                {maskText(stripMarkdownPreview(s.title), `${meta.name} Session`)}
                              </div>
                            </div>
                            {s.status === 'active' && (
                              <span
                                className="shrink-0 rounded-full px-1.5 py-0.5 text-[9.5px] font-semibold"
                                style={{ backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }}
                              >
                                Live
                              </span>
                            )}
                            <button
                              type="button"
                              onClick={(e) => {
                                e.stopPropagation();
                                handleOpenApp(s.provider, undefined, undefined, s);
                              }}
                              title={`Open ${meta.name}`}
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
        draft={liveDrafts[liveId] ?? ''} setDraft={update => setLiveDrafts(previous => ({ ...previous,
          [liveId]: typeof update === 'function' ? update(previous[liveId] ?? '') : update }))}
        toggleSidebar={() => setSidebarOpen(v => !v)}/> : <section className="relative flex min-w-0 flex-1 flex-col">
        {/* Minimal Airy Header */}
        <div
          className="flex h-12 shrink-0 items-center justify-between gap-3 px-4"
          style={{ borderBottom: '1px solid var(--border)' }}
        >
          <div className="flex min-w-0 items-center gap-2.5">
            <button
              type="button"
              onClick={() => setSidebarOpen((v) => !v)}
              title={sidebarOpen ? 'Hide sidebar (⌘\\)' : 'Show sidebar (⌘\\)'}
              className="rounded-lg p-1.5 transition hover:opacity-75 cursor-pointer"
              style={{ color: 'var(--ink-secondary)' }}
            >
              {sidebarOpen ? (
                <PanelLeftClose className="h-4 w-4" />
              ) : (
                <PanelLeftOpen className="h-4 w-4" />
              )}
            </button>

            {selectedSummary && (
              <div className="flex min-w-0 items-center gap-2">
                <span
                  className="h-2 w-2 shrink-0 rounded-full"
                  style={{ backgroundColor: providerMeta(selectedSummary.provider).dotColor }}
                />
                <span className="truncate text-sm font-semibold">
                  {selectedSummary.provider_name}
                </span>
                {selectedSummary.project && (
                  <span
                    className="hidden truncate rounded-md px-1.5 py-0.5 font-mono-num text-[11px] sm:inline"
                    style={{ backgroundColor: 'var(--surface-subtle)', color: 'var(--ink-secondary)' }}
                  >
                    {maskText(selectedSummary.project, 'workspace')}
                  </span>
                )}
                {selectedSummary.model && (
                  <span
                    className="hidden font-mono-num text-[11px] md:inline"
                    style={{ color: 'var(--ink-muted)' }}
                  >
                    {selectedSummary.model}
                  </span>
                )}
              </div>
            )}
          </div>

          {selectedSummary && (
            <div className="flex shrink-0 items-center gap-2">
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
                          backgroundColor: 'var(--surface-subtle)',
                          borderColor:
                            s5Pct !== null && s5Pct <= 15 ? 'var(--danger-border)' : 'var(--border)',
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
                              <span className="ml-0.5 font-normal opacity-70">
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
                  style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}
                >
                  <button
                    type="button"
                    onClick={handleCopySessionMarkdown}
                    title={ko ? '대화 전체 Markdown 복사' : 'Copy full thread as Markdown'}
                    className="inline-flex items-center gap-1 rounded-md px-2 py-1 text-[11px] font-medium transition hover:opacity-75 cursor-pointer"
                    style={{ color: 'var(--ink-secondary)' }}
                  >
                    <FileText className="h-3 w-3" />
                    <span>MD</span>
                  </button>
                  <button
                    type="button"
                    onClick={handleDownloadSessionMarkdown}
                    title={ko ? '.md 파일로 내보내기' : 'Download .md file'}
                    className="rounded-md p-1 transition hover:opacity-75 cursor-pointer"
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
                className="rounded-lg p-1.5 transition hover:opacity-75 cursor-pointer"
                style={{ color: 'var(--ink-secondary)' }}
              >
                <RefreshCw className="h-3.5 w-3.5" />
              </button>
              <button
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
                className="inline-flex items-center gap-1 rounded-full border px-3 py-1 text-xs font-medium transition hover:opacity-80 cursor-pointer"
                style={{
                  backgroundColor: 'var(--surface-subtle)',
                  borderColor: 'var(--border-strong)',
                  color: 'var(--ink)',
                }}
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
              </button>
            </div>
          )}
        </div>

        {/* Centered Editorial Chat Thread */}
        <div
          ref={scrollContainerRef}
          onScroll={handleThreadScroll}
          className="flex-1 overflow-y-auto px-4 sm:px-6"
        >
          <div className="mx-auto max-w-[740px] py-6 pb-10">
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
              <div className="space-y-7">
                {detail.messages.map((msg, i) => {
                  const isUser = msg.role === 'user';
                  if (isUser) {
                    return (
                      <div key={i} className="group flex flex-col items-end gap-1">
                        <div
                          className="max-w-[78%] whitespace-pre-wrap break-words rounded-3xl px-5 py-3 text-[14.5px] leading-relaxed"
                          style={{
                            backgroundColor: 'var(--surface-subtle)',
                            color: 'var(--ink)',
                          }}
                        >
                          {privacy
                            ? '[Prompt hidden in privacy mode]'
                            : msg.text.length > 4000
                              ? `${msg.text.slice(0, 4000)}\n…`
                              : msg.text}
                        </div>
                        {!privacy && (
                          <button
                            type="button"
                            onClick={() => handleCopyMessage(i, msg.text)}
                            className="mr-2 inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] opacity-0 transition group-hover:opacity-100 cursor-pointer"
                            style={{ color: 'var(--ink-muted)' }}
                          >
                            {copiedIdx === i ? (
                              <>
                                <Check className="h-3 w-3" /> {ko ? '복사됨' : 'Copied'}
                              </>
                            ) : (
                              <>
                                <Copy className="h-3 w-3" /> {ko ? '복사' : 'Copy'}
                              </>
                            )}
                          </button>
                        )}
                      </div>
                    );
                  }

                  return (
                    <div key={i} className="group space-y-1.5">
                      <div
                        className="flex items-center gap-2 text-[11px] font-medium"
                        style={{ color: 'var(--ink-muted)' }}
                      >
                        <span
                          className="h-2 w-2 rounded-full"
                          style={{ backgroundColor: providerMeta(selectedSummary.provider).dotColor }}
                        />
                        <span>{selectedSummary.provider_name}</span>
                        {msg.timestamp && (
                          <span className="font-mono-num">
                            · {formatShortDate(msg.timestamp, lang)}
                          </span>
                        )}
                      </div>
                      <div className="pl-0.5">
                        {privacy ? (
                          <p className="text-sm" style={{ color: 'var(--ink-secondary)' }}>
                            [Assistant response hidden in privacy mode]
                          </p>
                        ) : (
                          <LazyMarkdownContent
                            text={
                              msg.text.length > 16000
                                ? `${msg.text.slice(0, 16000)}\n\n…`
                                : msg.text
                            }
                          />
                        )}
                      </div>
                      {!privacy && (
                        <div className="flex items-center gap-1 pt-0.5 opacity-0 transition group-hover:opacity-100">
                          <button
                            type="button"
                            onClick={() => handleCopyMessage(i, msg.text)}
                            className="inline-flex items-center gap-1 rounded-md px-1.5 py-1 text-[11px] transition hover:opacity-80 cursor-pointer"
                            style={{ color: 'var(--ink-muted)' }}
                          >
                            {copiedIdx === i ? (
                              <>
                                <Check className="h-3.5 w-3.5" />
                                <span>{ko ? '복사됨' : 'Copied'}</span>
                              </>
                            ) : (
                              <>
                                <Copy className="h-3.5 w-3.5" />
                                <span>{ko ? '복사' : 'Copy'}</span>
                              </>
                            )}
                          </button>
                        </div>
                      )}
                    </div>
                  );
                })}

                {detail.active_run && (
                  <div className="flex items-center gap-2">
                    <div
                      className="inline-flex items-center gap-2 rounded-full border px-3.5 py-1.5 text-xs font-medium"
                      style={{
                        backgroundColor: 'var(--surface-subtle)',
                        borderColor: 'var(--border)',
                        color: 'var(--ink-secondary)',
                      }}
                    >
                      <span
                        className="h-2 w-2 animate-pulse rounded-full"
                        style={{ backgroundColor: providerMeta(selectedSummary.provider).dotColor }}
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
                      className="inline-flex items-center gap-1 rounded-full border px-2.5 py-1.5 text-[11px] font-semibold transition hover:opacity-85 cursor-pointer disabled:opacity-50"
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
                          className="inline-flex shrink-0 items-center gap-1 rounded-lg border px-2.5 py-1 text-[11px] font-semibold transition hover:opacity-85 cursor-pointer"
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

        {/* Floating ChatGPT-style Scroll-to-Bottom Button */}
        {showScrollBottom && (
          <div className="pointer-events-none absolute inset-x-0 bottom-[106px] z-20 flex justify-center">
            <button
              type="button"
              onClick={() => scrollToBottom(true)}
              title={ko ? '맨 아래로 스크롤' : 'Scroll to bottom'}
              className="pointer-events-auto flex h-9 w-9 items-center justify-center rounded-full border shadow-md transition hover:scale-105 cursor-pointer"
              style={{
                backgroundColor: 'var(--surface)',
                borderColor: 'var(--border-strong)',
                color: 'var(--ink)',
              }}
            >
              <ArrowDown className="h-4 w-4" />
            </button>
          </div>
        )}

        {/* Iconic ChatGPT Floating Pill Composer */}
        {selectedSummary && (
          <div className="shrink-0 px-4 pb-4 pt-2 sm:px-6">
            <form
              {...archivedComposer.formEvents}
              onSubmit={e => archivedComposer.submit(e, () => handleOpenApp(selectedSummary.provider, draftPrompt))}
              className="mx-auto max-w-[740px]"
            >
              {selectedSummary.provider === 'antigravity' &&
                <AvailabilityBanner cap={stream.capabilities.find(c => c.provider === 'antigravity')} ko={ko} onError={onToast}/>}
              {selectedSummary.provider === 'antigravity' && (
                <div
                  className="mb-2 flex items-center gap-2 rounded-xl border px-3 py-1.5 text-[11px]"
                  style={{
                    backgroundColor: '#2563eb0d',
                    borderColor: '#2563eb2e',
                    color: 'var(--ink-secondary)',
                  }}
                >
                  <span
                    className="h-1.5 w-1.5 shrink-0 rounded-full"
                    style={{ backgroundColor: '#2563eb' }}
                  />
                  <span>
                    {ko
                      ? 'Antigravity는 외부 대화 딥링크·직접 전송을 아직 미지원합니다. 다른 대화 오염을 막기 위해 Enter 시 프롬프트를 복사하고 앱만 엽니다 — 앱에서 해당 대화를 선택한 뒤 ⌘V 해주세요.'
                      : 'Antigravity does not expose external thread deep links yet. To prevent pasting into the wrong chat, Enter safely copies your prompt & focuses the app — select the matching chat, then press ⌘V.'}
                  </span>
                </div>
              )}
              <div
                className="flex items-end gap-2 rounded-[26px] border px-4 py-2.5 shadow-sm transition"
                style={{
                  backgroundColor: 'var(--surface-subtle)',
                  borderColor: 'var(--border-strong)',
                }}
              >
                <textarea
                  ref={textareaRef}
                  rows={1}
                  value={draftPrompt}
                  onChange={(e) => setDraftPrompt(e.target.value)}
                  onKeyDown={(e) => {
                    if (archivedComposer.blocked()) return;
                    if (e.key === 'Enter' && !e.shiftKey) {
                      e.preventDefault();
                      if (!launching && draftPrompt.trim()) {
                        e.currentTarget.form?.requestSubmit();
                      }
                    }
                  }}
                  placeholder={
                    selectedSummary.provider === 'codex' || selectedSummary.provider === 'claude'
                      ? ko
                        ? `${selectedSummary.provider_name} 스레드에 이어서 보낼 프롬프트 입력...`
                        : `Message ${selectedSummary.provider_name} (resumes exact thread)...`
                      : ko
                        ? 'Antigravity로 안전 복사할 프롬프트 입력 (다른 대화 오염 방지를 위해 자동 전송 안 함)...'
                        : 'Draft prompt for Antigravity (copies safely — never auto-pastes into wrong chat)...'
                  }
                  className="max-h-36 min-h-[28px] flex-1 resize-none bg-transparent py-1 text-[14px] leading-relaxed outline-none"
                  style={{ color: 'var(--ink)' }}
                />
                {detail?.active_run && !draftPrompt.trim() ? (
                  <button
                    type="button"
                    disabled={stopping}
                    onClick={handleStopRun}
                    title={ko ? '실행 중단' : 'Stop run'}
                    className="flex h-8 w-8 shrink-0 items-center justify-center rounded-full transition hover:opacity-85 cursor-pointer disabled:opacity-40"
                    style={{
                      backgroundColor: 'var(--danger-ink)',
                      color: '#ffffff',
                    }}
                  >
                    <Square className="h-3 w-3 fill-current" />
                  </button>
                ) : (
                  <button
                    type="submit"
                    disabled={launching}
                    title={
                      draftPrompt.trim()
                        ? selectedSummary.provider === 'codex' || selectedSummary.provider === 'claude'
                          ? ko
                            ? '이 스레드로 바로 전송'
                            : 'Send directly to this thread'
                          : ko
                            ? '복사 후 앱에서 전송'
                            : 'Paste & send in native app'
                        : ko
                          ? '네이티브 앱 열기'
                          : 'Open App'
                    }
                    className="flex h-8 w-8 shrink-0 items-center justify-center rounded-full transition hover:opacity-85 cursor-pointer disabled:opacity-40"
                    style={{
                      backgroundColor: 'var(--btn-primary-bg)',
                      color: 'var(--btn-primary-ink)',
                    }}
                  >
                    {draftPrompt.trim() ? (
                      <ArrowUp className="h-4 w-4" />
                    ) : (
                      <ArrowUpRight className="h-4 w-4" />
                    )}
                  </button>
                )}
              </div>
              <div className="mt-1.5 flex items-center justify-between px-2 text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                <span>
                  {selectedSummary.provider === 'codex' || selectedSummary.provider === 'claude'
                    ? ko
                      ? `네이티브 ${selectedSummary.provider_name} CLI로 이 대화·프로젝트(${privacy ? 'workspace' : selectedSummary.project || '원본'})에 직접 전송됩니다`
                      : `Resumes this exact ${selectedSummary.provider_name} thread & project (${privacy ? 'workspace' : selectedSummary.project || 'original'}) directly via native CLI`
                    : ko
                      ? '안전 복사 모드: 다른 대화 오염 방지를 위해 복사 후 Antigravity만 엽니다 (해당 대화 선택 후 ⌘V)'
                      : 'Safe copy mode: copies prompt & focuses Antigravity without auto-pasting into the wrong chat (select chat then ⌘V)'}
                </span>
                {selectedSummary.provider === 'codex' || selectedSummary.provider === 'claude' ? (
                  <span
                    className="inline-flex shrink-0 items-center gap-1.5 rounded-full px-2 py-0.5 text-[10px] font-semibold"
                    style={{ backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }}
                  >
                    <span
                      className="h-1.5 w-1.5 rounded-full"
                      style={{ backgroundColor: 'var(--ok-ink)' }}
                    />
                    <span>{ko ? '네이티브 CLI 직접 전송' : 'Direct CLI'}</span>
                  </span>
                ) : (
                  <span
                    className="inline-flex shrink-0 items-center gap-1.5 rounded-full border px-2 py-0.5 text-[10px] font-semibold"
                    style={{
                      backgroundColor: 'var(--surface)',
                      color: 'var(--ink-secondary)',
                      borderColor: 'var(--border)',
                    }}
                  >
                    <span
                      className="h-1.5 w-1.5 rounded-full"
                      style={{ backgroundColor: '#2563eb' }}
                    />
                    <span>{ko ? '안전 복사 (오염 방지)' : 'Safe Copy'}</span>
                  </span>
                )}
              </div>
            </form>
          </div>
        )}
      </section>}

      {/* New Chat Modal (Codex / Claude via Native CLI) */}
      {newChatOpen && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/45 p-4 backdrop-blur-xs"
          onClick={() => !startingNewChat && setNewChatOpen(false)}
        >
          <div
            role="dialog"
            aria-modal="true"
            className="max-h-[90vh] w-full max-w-lg overflow-y-auto rounded-2xl border shadow-2xl"
            style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}
            onClick={(e) => e.stopPropagation()}
          >
            <div
              className="flex items-center justify-between px-5 py-4"
              style={{ borderBottom: '1px solid var(--border)' }}
            >
              <div>
                <h3 className="text-sm font-bold">
                  {ko ? '새 대화 시작 (네이티브 CLI)' : 'New Chat (Native CLI)'}
                </h3>
                <p className="mt-0.5 text-[11px]" style={{ color: 'var(--ink-secondary)' }}>
                  {ko
                    ? '프로젝트와 모델 설정을 선택하세요.'
                    : 'Choose a workspace and model settings.'}
                </p>
              </div>
              <button
                type="button"
                disabled={startingNewChat} onClick={() => setNewChatOpen(false)}
                className="rounded-lg p-1.5 transition hover:opacity-70 cursor-pointer"
                style={{ color: 'var(--ink-muted)' }}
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
                {(
                  [
                    { id: 'codex', label: 'OpenAI Codex', dot: '#10b981' },
                    { id: 'claude', label: 'Claude Code', dot: '#c77750' },
                    { id: 'antigravity', label: 'Antigravity', dot: '#6366f1' },
                  ] as const
                ).map((p) => {
                  const active = newChatProvider === p.id;
                  return (
                    <button
                      key={p.id}
                      type="button"
                      disabled={startingNewChat} onClick={() => setNewSettings({ provider: p.id })}
                      className="flex items-center justify-center gap-2 rounded-xl border py-2.5 text-xs font-semibold transition cursor-pointer"
                      style={
                        active
                          ? {
                              backgroundColor: `${p.dot}16`,
                              borderColor: p.dot,
                              color: 'var(--ink)',
                            }
                          : {
                              backgroundColor: 'var(--surface-subtle)',
                              borderColor: 'var(--border)',
                              color: 'var(--ink-secondary)',
                            }
                      }
                    >
                      <span className="h-2 w-2 rounded-full" style={{ backgroundColor: p.dot }} />
                      <span>{p.label}</span>
                    </button>
                  );
                })}
              </div>

              <ProviderControlsBar settings={newSettings} cap={newCap} onChange={setNewSettings} disabled={startingNewChat} ko={ko}/>
              <AvailabilityBanner cap={newCap} ko={ko} onError={onToast}/>
              {!newCap && <p role="status" className="text-xs">{stream.error
                ? (ko ? '하네스에 연결할 수 없습니다. 데몬 상태를 확인하세요.' : 'Harness unavailable. Check the daemon connection.')
                : (ko ? '하네스 연결 대기 중…' : 'Waiting for harness capabilities…')}</p>}
              <div className="space-y-1.5">
                <label className="flex items-center gap-1.5 text-[11px] font-semibold" style={{ color: 'var(--ink-secondary)' }}>
                  <FolderOpen className="h-3.5 w-3.5" />
                  <span>{ko ? '프로젝트 경로 (선택)' : 'Workspace directory (optional)'}</span>
                </label>
                <input
                  type={privacy ? 'password' : 'text'}
                  autoComplete="off" disabled={startingNewChat}
                  value={newChatCwd}
                  onChange={(e) => setNewChatCwd(e.target.value)}
                  placeholder="~/Documents/my-project"
                  className="w-full rounded-xl border px-3 py-2 font-mono-num text-xs outline-none"
                  style={{
                    backgroundColor: 'var(--surface-subtle)',
                    borderColor: 'var(--border-strong)',
                    color: 'var(--ink)',
                  }}
                />
                {recentCwds.length > 0 && !privacy && (
                  <div className="flex flex-wrap gap-1 pt-0.5">
                    {recentCwds.slice(0, 5).map((dir) => {
                      const base = dir.split('/').filter(Boolean).pop() || dir;
                      return (
                        <button
                          key={dir}
                          type="button"
                          onClick={() => setNewChatCwd(dir)}
                          title={dir}
                          className="rounded-full border px-2 py-0.5 text-[10.5px] transition hover:opacity-80 cursor-pointer"
                          style={{
                            backgroundColor: newChatCwd === dir ? 'var(--btn-primary-bg)' : 'var(--surface)',
                            color: newChatCwd === dir ? 'var(--btn-primary-ink)' : 'var(--ink-secondary)',
                            borderColor: newChatCwd === dir ? 'transparent' : 'var(--border)',
                          }}
                        >
                          {base}
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>

              <div className="space-y-1.5">
                <label className="block text-[11px] font-semibold" style={{ color: 'var(--ink-secondary)' }}>
                  {ko ? '첫 프롬프트 (선택)' : 'First prompt (optional)'}
                </label>
                <textarea
                  rows={3}
                  disabled={startingNewChat}
                  value={newChatPrompt}
                  onChange={(e) => setNewChatPrompt(e.target.value)}
                  onKeyDown={(e) => {
                    if (newComposer.blocked()) return;
                    if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
                      e.preventDefault();
                      e.currentTarget.form?.requestSubmit();
                    }
                  }}
                  placeholder={ko ? '어떤 작업을 시작할까요?' : 'What would you like to cook?'}
                  className="w-full resize-none rounded-xl border px-3 py-2 text-xs leading-relaxed outline-none"
                  style={{
                    backgroundColor: 'var(--surface-subtle)',
                    borderColor: 'var(--border-strong)',
                    color: 'var(--ink)',
                  }}
                />
              </div>

              <div className="flex items-center justify-end gap-2 pt-1">
                <button
                  type="button"
                  disabled={startingNewChat} onClick={() => setNewChatOpen(false)}
                  className="rounded-lg border px-3 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer"
                  style={{
                    backgroundColor: 'var(--surface)',
                    borderColor: 'var(--border)',
                    color: 'var(--ink-secondary)',
                  }}
                >
                  {ko ? '취소' : 'Cancel'}
                </button>
                <button
                  type="submit"
                  disabled={startingNewChat || !newCap?.available}
                  className="rounded-lg px-4 py-1.5 text-xs font-semibold transition hover:opacity-90 cursor-pointer disabled:opacity-40"
                  style={{
                    backgroundColor: 'var(--btn-primary-bg)',
                    color: 'var(--btn-primary-ink)',
                  }}
                >
                  {startingNewChat
                    ? ko
                      ? '시작 중...'
                      : 'Starting...'
                    : ko
                      ? '대화 시작'
                      : 'Start Chat'}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}
    </div>
  );
}

function statusLabel(status: ThreadRunStatus, ko: boolean) {
  const labels = {
    idle: ['Ready', '준비됨'], running: ['Streaming', '스트리밍 중'], stopping: ['Stopping', '중단 중'],
    needs_approval: ['Needs approval', '승인 필요'], error: ['Failed', '실패'],
  };
  return labels[status][ko ? 1 : 0];
}

function LivePane({ threadId, stream, draft, setDraft, ko, privacy, toggleSidebar, onToast }: {
  draft: string; setDraft: React.Dispatch<React.SetStateAction<string>>;
  threadId: string; stream: ReturnType<typeof useHarnessStream>; ko: boolean; privacy: boolean;
  toggleSidebar: () => void; onToast: (message: string) => void;
}) {
  const { snapshot, connected, capabilities } = stream;
  const listed = stream.threads.find(t => t.thread_id === threadId);
  const thread = listed && (!snapshot || (listed.epoch === snapshot.epoch && listed.last_seq >= snapshot.seq))
    ? listed : snapshot?.thread;
  const cap = capabilities.find(c => c.provider === thread?.provider);
  const brand = thread && providerStyle[thread.provider];
  const composer = useComposerGuard();
  const [busy, setBusy] = useState(false);
  const [showDiff, setShowDiff] = useState(false);
  const [following, setFollowing] = useState(true);
  const follow = useRef(true);
  const viewport = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const draftField = useRef<HTMLTextAreaElement>(null);
  const pending = useRef(false);
  const command = useCommandId();
  const diff = snapshot?.latest_diff ?? '';
  const lines = useMemo(() => diff ? diff.trimEnd().split('\n').length : 0, [diff]);
  const rate = snapshot?.rate_limit;
  const ready = !!(connected && stream.synchronized && cap?.available && snapshot);
  const active = !!thread?.active_turn_id || thread?.status === 'running' || thread?.status === 'needs_approval' || thread?.status === 'stopping';
  const canSteer = thread?.status === 'running' && !!thread.active_turn_id && cap?.supports_steer;
  const canSend = ready && !busy && draft.trim().length > 0 && (!active || canSteer);
  const slash = thread?.provider === 'claude' && /^\/[^\s]*$/.test(draft)
    ? (cap?.slash_commands ?? []).map(c => c.startsWith('/') ? c : '/' + c).filter(c => c.startsWith(draft)).slice(0, 8) : [];

  useLayoutEffect(() => {
    const el = viewport.current;
    const body = content.current;
    if (!el || !body) return;
    // Includes delayed Markdown layout, expanding approvals, and composer resize.
    const observer = new ResizeObserver(() => {
      if (follow.current) el.scrollTop = el.scrollHeight;
    });
    observer.observe(body);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);
  useLayoutEffect(() => {
    if (follow.current && viewport.current) viewport.current.scrollTop = viewport.current.scrollHeight;
  }, [snapshot]);
  useLayoutEffect(() => {
    const el = draftField.current;
    if (el) { el.style.height = 'auto'; el.style.height = Math.min(144, el.scrollHeight) + 'px'; }
  }, [draft, thread?.thread_id]);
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
    const prompt = draft.trim();
    const turn = thread.active_turn_id;
    void perform(async () => {
      const result = await command([threadId, turn, prompt, thread.settings], command_id => turn
        ? api.steerHarnessTurn(threadId, { expected_turn_id: turn, prompt, command_id })
        : api.sendHarnessTurn(threadId, { prompt, settings: thread.settings, command_id }));
      if (!result.ok) throw Error(ko ? '전송 실패' : 'Send failed');
      setDraft(previous => previous === draft ? '' : previous);
    });
  }
  const actionClass = 'inline-flex items-center justify-center gap-1 rounded-lg border border-[var(--border)] px-2.5 py-1.5 text-xs font-medium disabled:opacity-45 hover:bg-[var(--surface-hover)]';
  return <section className="relative flex min-w-0 flex-1 flex-col bg-[var(--surface)]">
    <header className="flex min-h-12 flex-wrap items-center gap-2 border-b border-[var(--border)] px-4 py-2">
      <button type="button" onClick={toggleSidebar} title={ko ? '사이드바 전환 (⌘\\)' : 'Toggle sidebar (⌘\\)'} className="p-1"><PanelLeftOpen size={16}/></button>
      {thread && brand && <>
        <span className={'rounded-full px-2.5 py-1 text-[11px] font-semibold ' + brand.badge}>{brand.name}</span>
        <h2 className="min-w-0 flex-1 truncate text-sm font-semibold">{privacy ? (ko ? '라이브 대화' : 'Live thread') : thread.title}</h2>
        <span className="text-[11px] text-[var(--ink-muted)]">{connected ? statusLabel(thread.status, ko) : (ko ? '재연결 중' : 'Reconnecting')}</span>
        {thread.provider === 'codex' && !privacy && <button type="button" className={actionClass} onClick={() => setShowDiff(true)}>
          {ko ? '턴 변경 사항' : 'Turn Diff'}{lines > 0 && <span className="rounded bg-[var(--surface-subtle)] px-1 font-mono">{lines}</span>}
        </button>}
        <button type="button" className={actionClass} title={ko ? '앱 열기' : 'Open native app'}
          onClick={() => api.openNativeApp({ provider: thread.provider, cwd: thread.cwd, auto_paste: false, auto_send: false })
            .catch(e => onToast(String(e)))}><ArrowUpRight size={14}/></button>
      </>}
    </header>

    <div ref={viewport} onScroll={e => {
      const el = e.currentTarget;
      follow.current = el.scrollHeight - el.clientHeight - el.scrollTop <= 3;
      setFollowing(follow.current);
    }} className="min-h-0 flex-1 overflow-y-auto px-4 sm:px-6">
      <div ref={content} className="mx-auto max-w-[740px] space-y-4 py-6">
        {stream.error && <p role="alert" className="text-xs text-[var(--danger-ink)]">{privacy ? (ko ? '연결 오류' : 'Connection error') : stream.error}</p>}
        {!snapshot ? <p role="status" hidden={!!stream.error} className="py-10 text-center text-sm text-[var(--ink-muted)]">
          {connected ? (ko ? '대화 불러오는 중…' : 'Loading conversation…') : (ko ? '하네스 연결 대기 중…' : 'Waiting for harness connection…')}
        </p> : privacy ? <p className="text-center text-sm text-[var(--ink-muted)]">
          {ko ? '프라이버시 모드에서 대화와 승인 세부 정보를 숨깁니다.' : 'Conversation and approval details are hidden in privacy mode.'}
        </p> : <>
          {!snapshot.items.length && !snapshot.pending_approvals.length &&
            <div className="py-14 text-center"><h3 className={'text-xl ' + (thread?.provider === 'claude' ? 'font-serif' : 'font-semibold')}>
              {brand?.name}</h3><p className="mt-2 text-xs text-[var(--ink-muted)]">{thread?.cwd || (ko ? '새 대화' : 'New conversation')}</p></div>}
          <ChatItemRenderer items={snapshot.items} provider={snapshot.thread.provider} ko={ko}/>
          {!!snapshot.latest_plan.length && !snapshot.items.some(i => i.kind === 'plan') &&
            <PlanCard steps={snapshot.latest_plan} ko={ko}/>}
          {snapshot.pending_approvals.map(a => <ApprovalCard key={a.approval_id + ':' + a.revision}
            approval={a} ko={ko} disabled={!ready} resolve={async resolution => {
              const result = await api.resolveHarnessApproval(a.approval_id, resolution);
              if (!result.ok) throw Error(ko ? '승인 처리 실패' : 'Approval request failed');
              stream.refresh();
            }}/>)}
          {thread?.last_error && !snapshot.items.some(i => i.kind === 'error' && thread.last_error?.includes(i.text)) &&
            <p role="alert" className="text-sm text-[var(--danger-ink)]">{thread.last_error}</p>}
        </>}
      </div>
    </div>
    {!following && <button type="button" className={actionClass + ' mx-auto'} onClick={() => {
      follow.current = true;
      if (viewport.current) viewport.current.scrollTop = viewport.current.scrollHeight;
      setFollowing(true);
    }}><ArrowDown size={13}/>{ko ? '최신 메시지' : 'Latest messages'}</button>}

    {thread && brand && <div className="mx-auto w-full max-w-[790px] shrink-0 space-y-2 px-4 py-3">
      <AvailabilityBanner cap={cap} ko={ko} onError={onToast}/>
      <form {...composer.formEvents} onSubmit={e => composer.submit(e, sendDraft)}
        style={{ borderTopColor: brand.color }}
        className={'space-y-2.5 border border-[var(--border)] border-t-2 bg-[var(--surface-subtle)] px-4 py-3 shadow-sm ' + brand.composer}>
        {(cap?.cli_version || rate) && <div className="flex items-center justify-between gap-2 text-[11px] text-[var(--ink-secondary)]">
          {cap?.cli_version && <span className="font-mono">{thread.provider === 'antigravity' ? 'agy' : thread.provider} {cap.cli_version}</span>}
          {rate && <span className="ml-auto rounded-full bg-[var(--surface)] px-2 py-1" title={rate.resets_at}>
            {ko ? '사용 제한' : 'Rate limit'} · {[rate.status, rate.window_label].filter(Boolean).join(' · ')}{rate.utilization != null && ' · ' + rate.utilization}
          </span>}
        </div>}
        <div className="flex items-baseline gap-2">
          {thread.provider === 'claude' && <span aria-hidden="true" className="font-mono text-[var(--warn-ink)]">❯</span>}
          <textarea ref={draftField} rows={1} value={draft} onChange={e => setDraft(e.target.value)}
          aria-label={ko ? '메시지' : 'Message'} placeholder={thread.provider === 'claude'
            ? (ko ? 'Claude에 요청하거나 / 명령을 입력하세요' : 'Ask Claude, or type / for commands')
            : (ko ? brand.name + '에 메시지 보내기…' : 'Message ' + brand.name + '…')}
          className="block max-h-36 min-h-8 w-full resize-none bg-transparent py-1 text-sm outline-none"
          onKeyDown={e => {
            if (composer.blocked()) return;
            if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); e.currentTarget.form?.requestSubmit(); }
            if (e.key === 'Tab' && !e.shiftKey && slash.length) { e.preventDefault(); setDraft(slash[0] + ' '); }
          }}/>
        </div>
        {!!slash.length && <div className="flex flex-wrap gap-1">
          {slash.map(c => <button type="button" key={c} className={actionClass} onClick={() => { setDraft(c + ' '); draftField.current?.focus(); }}>{c}</button>)}
        </div>}
        <div className="flex flex-wrap items-end justify-between gap-2">
          <ProviderControlsBar cap={cap} settings={thread.settings} ko={ko}
            disabled={!ready || busy || (active && !cap?.supports_live_settings)}
            onChange={settings => void perform(async () => {
              stream.remember(await api.updateHarnessSettings(threadId, settings));
            })}/>
          <div className="ml-auto flex gap-1">
            {active && cap?.supports_interrupt && <button type="button" disabled={!ready || busy || !thread.active_turn_id || thread.status === 'stopping'}
              className={actionClass} onClick={() => void perform(async () => {
                const turn_id = thread.active_turn_id;
                const result = await command(['interrupt', threadId, turn_id], command_id => api.interruptHarnessTurn(threadId, { turn_id, command_id }));
                if (!result.ok) throw Error(ko ? '중단 실패' : 'Interrupt failed');
              })}><Square size={12}/>{ko ? '중단' : 'Stop'}</button>}
            {(!active || canSteer) && <button type="submit" disabled={!canSend}
              className="inline-flex items-center gap-1 rounded-lg bg-[var(--btn-primary-bg)] px-3 py-1.5 text-xs font-semibold text-[var(--btn-primary-ink)] disabled:opacity-40">
              <ArrowUp size={14}/>{active ? (ko ? '방향 조정' : 'Steer') : (ko ? '전송' : 'Send')}
            </button>}
          </div>
        </div>
      </form>
    </div>}
    {showDiff && !privacy && <DiffDrawer diff={diff} ko={ko} onClose={() => setShowDiff(false)}/>}
  </section>;
}
