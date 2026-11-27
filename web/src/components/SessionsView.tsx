import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowDown,
  ArrowUp,
  ArrowUpRight,
  Check,
  Copy,
  PanelLeftClose,
  PanelLeftOpen,
  RefreshCw,
  Search,
} from 'lucide-react';
import { api } from '../api';
import type { Lang } from '../i18n';
import type { ProviderKind, PublicAccount, SessionDetail, SessionSummary } from '../types';
import { formatCountdown, formatShortDate, formatTokens, providerMeta, quotaFillColor } from '../utils';
import { MarkdownContent } from './MarkdownContent';

interface Props {
  lang: Lang;
  privacy: boolean;
  accounts: PublicAccount[];
  onOpenSetup: () => void;
  onToast: (msg: string) => void;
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

export function SessionsView({ lang, privacy, accounts, onOpenSetup, onToast }: Props) {
  const ko = lang === 'ko';
  const [sessions, setSessions] = useState<SessionSummary[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [sidebarOpen, setSidebarOpen] = useState(true);
  const [sortMode, setSortMode] = useState<'priority' | 'recent'>('priority');
  const [autoSend, setAutoSend] = useState<boolean>(
    () => localStorage.getItem('nocap-auto-send') !== '0',
  );
  const [providerFilter, setProviderFilter] = useState<'all' | ProviderKind>('all');
  const [query, setQuery] = useState('');

  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [detail, setDetail] = useState<SessionDetail | null>(null);
  const [loadingDetail, setLoadingDetail] = useState(false);
  const [draftPrompt, setDraftPrompt] = useState('');
  const [launching, setLaunching] = useState(false);
  const [copiedIdx, setCopiedIdx] = useState<number | null>(null);
  const [showScrollBottom, setShowScrollBottom] = useState(false);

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
    const near = distanceFromBottom < 120;
    isNearBottomRef.current = near;
    setShowScrollBottom(distanceFromBottom > 160);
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
    localStorage.setItem('nocap-auto-send', autoSend ? '1' : '0');
  }, [autoSend]);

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

  const loadDetail = useCallback(
    async (provider: ProviderKind, id: string, showLoader: boolean) => {
      if (showLoader) setLoadingDetail(true);
      try {
        const res = await api.getSessionDetail(provider, id);
        setDetail(res);
      } catch {
        setDetail(null);
      } finally {
        if (showLoader) setLoadingDetail(false);
      }
    },
    [],
  );

  useEffect(() => {
    if (!selectedSummary) {
      setDetail(null);
      return;
    }
    const prov = selectedSummary.provider;
    const sid = selectedSummary.id;
    const switchingThread = lastSessionIdRef.current !== `${prov}:${sid}`;
    loadDetail(prov, sid, switchingThread);

    // Fast 2.5s live sync for the open conversation + immediate sync on window focus
    const timer = setInterval(() => loadDetail(prov, sid, false), 2500);
    const onFocus = () => loadDetail(prov, sid, false);
    window.addEventListener('focus', onFocus);
    return () => {
      clearInterval(timer);
      window.removeEventListener('focus', onFocus);
    };
  }, [selectedSummary?.provider, selectedSummary?.id, loadDetail]);

  // Smart scroll: always jump to bottom when switching sessions; only auto-follow if already near bottom
  useEffect(() => {
    if (!detail) return;
    const key = `${detail.summary.provider}:${detail.summary.id}`;
    const isNewThread = lastSessionIdRef.current !== key;
    lastSessionIdRef.current = key;
    if (isNewThread || isNearBottomRef.current) {
      requestAnimationFrame(() => scrollToBottom(false));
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
    return accounts.filter((a) => a.enabled && a.provider === selectedSummary.provider);
  }, [accounts, selectedSummary]);

  const providerQuotaSummary = useMemo(() => {
    const providers: ProviderKind[] = ['codex', 'claude', 'antigravity'];
    return providers
      .map((prov) => {
        const list = accounts.filter((a) => a.enabled && a.provider === prov);
        if (list.length === 0) return null;
        let remTok = 0;
        let capTok = 0;
        let totalAvail = 0;
        let banked = 0;
        let minSession5h: number | null = null;
        for (const a of list) {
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
        return { prov, meta: providerMeta(prov), pct, minSession5h, totalAvail, banked };
      })
      .filter((x): x is NonNullable<typeof x> => x !== null);
  }, [accounts]);

  const handleOpenApp = async (
    provider: ProviderKind,
    prompt?: string,
    appOverride?: string,
  ) => {
    const trimmedPrompt = prompt?.trim() || '';
    const isDirectThreadSend =
      Boolean(trimmedPrompt) &&
      !appOverride &&
      selectedSummary != null &&
      selectedSummary.provider === provider;

    // Instant 0ms optimistic render in the open thread
    if (isDirectThreadSend && selectedSummary) {
      setDraftPrompt('');
      setDetail((prev) => {
        if (!prev) return prev;
        return {
          ...prev,
          active_run:
            provider === 'codex' || provider === 'claude' ? true : prev.active_run,
          last_run_error: null,
          messages: [
            ...prev.messages,
            {
              role: 'user',
              text: trimmedPrompt,
              timestamp: new Date().toISOString(),
              model: null,
            },
          ],
        };
      });
      requestAnimationFrame(() => scrollToBottom(true));
    }

    setLaunching(true);
    try {
      if (isDirectThreadSend && selectedSummary) {
        const res = await api.sendSessionPrompt({
          provider,
          session_id: selectedSummary.id,
          resume_id: selectedSummary.resume_id,
          cwd: selectedSummary.cwd,
          prompt: trimmedPrompt,
          auto_send: autoSend,
        });
        if (res.mode === 'native_cli') {
          onToast(
            ko
              ? `${res.target} 해당 세션(${selectedSummary.project || '원본 프로젝트'})으로 직접 실행 중...`
              : `Resumed exact ${res.target} thread${selectedSummary.project ? ` (${selectedSummary.project})` : ''}...`,
          );
        } else if (res.auto_sent) {
          onToast(
            ko
              ? `${res.target}에 바로 전송했습니다.`
              : `Sent straight to ${res.target}.`,
          );
        } else {
          onToast(
            ko
              ? `복사 완료 · 자동 전송은 상단 [설정 안내]에서 손쉬운 사용 권한을 켜주세요 (지금은 ⌘V)`
              : res.hint || `Prompt copied — press ⌘V in ${res.target}`,
          );
          if (res.hint?.toLowerCase().includes('accessibility')) {
            onOpenSetup();
          }
        }
        const p = selectedSummary.provider;
        const sid = selectedSummary.id;
        setTimeout(() => {
          loadSessions(false);
          loadDetail(p, sid, false);
        }, 1200);
        setTimeout(() => loadDetail(p, sid, false), 3000);
        return;
      }

      const res = await api.openNativeApp({
        provider,
        prompt: trimmedPrompt || undefined,
        app_override: appOverride,
        auto_paste: true,
        auto_send: autoSend,
      });
      onToast(ko ? `${res.app_opened} 앱을 열었습니다.` : `Opened ${res.app_opened}`);
    } catch (e) {
      onToast(e instanceof Error ? e.message : 'Failed to send prompt');
    } finally {
      setLaunching(false);
    }
  };

  const handleCopyMessage = (idx: number, text: string) => {
    navigator.clipboard.writeText(text).catch(() => {});
    setCopiedIdx(idx);
    setTimeout(() => setCopiedIdx((prev) => (prev === idx ? null : prev)), 1500);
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
                onClick={() => loadSessions(true)}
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
            {loading ? (
              <div className="py-10 text-center text-xs" style={{ color: 'var(--ink-muted)' }}>
                {ko ? '세션 불러오는 중...' : 'Loading sessions...'}
              </div>
            ) : groupedSessions.length === 0 ? (
              <div className="py-10 text-center text-xs" style={{ color: 'var(--ink-muted)' }}>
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
                                className="shrink-0 rounded-full px-1.5 py-0.2 text-[9.5px] font-semibold"
                                style={{ backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }}
                              >
                                Live
                              </span>
                            )}
                            <button
                              type="button"
                              onClick={(e) => {
                                e.stopPropagation();
                                handleOpenApp(s.provider);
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

          {/* Live Quota Mini-Strip + Compact Bottom Native App Dock */}
          <div className="border-t p-2.5 space-y-2" style={{ borderColor: 'var(--border)' }}>
            {providerQuotaSummary.length > 0 && (
              <div className="space-y-1.5 rounded-xl border p-2.5" style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}>
                {providerQuotaSummary.map((item) => (
                  <div key={item.prov} className="space-y-1">
                    <div className="flex items-center justify-between text-[10.5px]">
                      <span className="inline-flex items-center gap-1.5 font-medium">
                        <span
                          className="h-1.5 w-1.5 rounded-full"
                          style={{ backgroundColor: item.meta.dotColor }}
                        />
                        <span>{item.meta.name}</span>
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
                      style={{ backgroundColor: 'var(--surface-subtle)' }}
                    >
                      <div
                        className="h-full rounded-full"
                        style={{
                          width: `${item.pct ?? 0}%`,
                          backgroundColor: quotaFillColor(item.pct),
                        }}
                      />
                    </div>
                  </div>
                ))}
              </div>
            )}

            <div className="grid grid-cols-2 gap-1.5">
              {(
                [
                  { provider: 'antigravity' as const, label: 'Antigravity', app: 'Antigravity', dot: '#2563eb' },
                  { provider: 'claude' as const, label: 'Claude', app: 'Claude', dot: '#d97706' },
                  { provider: 'codex' as const, label: 'ChatGPT', app: 'ChatGPT', dot: '#10b981' },
                  { provider: 'codex' as const, label: 'Terminal', app: 'Terminal', dot: '#71717a' },
                ] as const
              ).map((btn) => (
                <button
                  key={btn.label}
                  type="button"
                  onClick={() => handleOpenApp(btn.provider, undefined, btn.app)}
                  className="inline-flex items-center justify-between rounded-lg border px-2.5 py-1.5 text-[11px] font-medium transition hover:opacity-80 cursor-pointer"
                  style={{
                    backgroundColor: 'var(--surface)',
                    borderColor: 'var(--border)',
                    color: 'var(--ink-secondary)',
                  }}
                >
                  <span className="inline-flex items-center gap-1.5 truncate">
                    <span className="h-1.5 w-1.5 shrink-0 rounded-full" style={{ backgroundColor: btn.dot }} />
                    <span className="truncate">{btn.label}</span>
                  </span>
                  <ArrowUpRight className="h-3 w-3 shrink-0 opacity-50" />
                </button>
              ))}
            </div>
          </div>
        </aside>
      )}

      {/* Right Main ChatGPT-style Conversation Canvas */}
      <section className="relative flex min-w-0 flex-1 flex-col">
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
                onClick={() => handleOpenApp(selectedSummary.provider)}
                className="inline-flex items-center gap-1 rounded-full border px-3 py-1 text-xs font-medium transition hover:opacity-80 cursor-pointer"
                style={{
                  backgroundColor: 'var(--surface-subtle)',
                  borderColor: 'var(--border-strong)',
                  color: 'var(--ink)',
                }}
              >
                <span>
                  {ko
                    ? `${selectedSummary.provider_name}에서 열기`
                    : `Open ${selectedSummary.provider_name}`}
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
                          <MarkdownContent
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
                )}

                {detail.last_run_error && (
                  <div
                    className="rounded-xl border px-3.5 py-2 text-xs"
                    style={{
                      backgroundColor: 'var(--danger-bg)',
                      borderColor: 'var(--danger-border)',
                      color: 'var(--danger-ink)',
                    }}
                  >
                    {detail.last_run_error}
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
              onSubmit={(e) => {
                e.preventDefault();
                handleOpenApp(selectedSummary.provider, draftPrompt);
              }}
              className="mx-auto max-w-[740px]"
            >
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
                    if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
                      e.preventDefault();
                      handleOpenApp(selectedSummary.provider, draftPrompt);
                    }
                  }}
                  placeholder={
                    ko
                      ? `${selectedSummary.provider_name}에 이어서 보낼 프롬프트 입력...`
                      : `Message ${selectedSummary.provider_name} (copies & opens native app)...`
                  }
                  className="max-h-36 min-h-[28px] flex-1 resize-none bg-transparent py-1 text-[14px] leading-relaxed outline-none"
                  style={{ color: 'var(--ink)' }}
                />
                <button
                  type="submit"
                  disabled={launching}
                  title={draftPrompt.trim() ? 'Copy & Open App' : 'Open App'}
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
              </div>
              <div className="mt-1.5 flex items-center justify-between px-2 text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                <span>
                  {selectedSummary.provider === 'codex' || selectedSummary.provider === 'claude'
                    ? ko
                      ? `네이티브 ${selectedSummary.provider_name} CLI로 이 대화·프로젝트(${selectedSummary.project || '원본'})에 직접 전송됩니다`
                      : `Resumes this exact ${selectedSummary.provider_name} thread & project (${selectedSummary.project || 'original'}) directly via native CLI`
                    : autoSend
                      ? ko
                        ? `Enter 한 번으로 ${selectedSummary.provider_name}에 붙여넣기 + 즉시 전송`
                        : `Press Enter once to paste & send directly in ${selectedSummary.provider_name}`
                      : ko
                        ? `Enter로 ${selectedSummary.provider_name}에 붙여넣기만 실행 (확인 후 직접 전송)`
                        : `Press Enter to paste only in ${selectedSummary.provider_name} (review before sending)`}
                </span>
                <button
                  type="button"
                  onClick={() => setAutoSend((v) => !v)}
                  className="inline-flex shrink-0 items-center gap-1.5 rounded-full border px-2 py-0.5 text-[10px] font-semibold transition cursor-pointer"
                  style={
                    autoSend
                      ? { backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)', borderColor: 'transparent' }
                      : { backgroundColor: 'var(--surface)', color: 'var(--ink-muted)', borderColor: 'var(--border)' }
                  }
                >
                  <span
                    className="h-1.5 w-1.5 rounded-full"
                    style={{ backgroundColor: autoSend ? 'var(--ok-ink)' : 'var(--ink-muted)' }}
                  />
                  <span>{ko ? (autoSend ? '자동 전송 ON' : '붙여넣기만') : autoSend ? 'Auto-send ON' : 'Paste only'}</span>
                </button>
              </div>
            </form>
          </div>
        )}
      </section>
    </div>
  );
}
