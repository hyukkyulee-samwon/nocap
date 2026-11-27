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
import { formatShortDate, formatTokens, providerMeta, quotaFillColor } from '../utils';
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

  const loadSessions = useCallback(async (showSpinner = false) => {
    if (showSpinner) setRefreshing(true);
    try {
      const list = await api.getSessions(50);
      setSessions(list);
      setSelectedKey((prev) => {
        if (prev && list.some((s) => `${s.provider}:${s.id}` === prev)) return prev;
        return list[0] ? `${list[0].provider}:${list[0].id}` : null;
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
    const id = setInterval(() => loadSessions(false), 15000);
    return () => clearInterval(id);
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
    const switchingThread = lastSessionIdRef.current !== `${selectedSummary.provider}:${selectedSummary.id}`;
    loadDetail(selectedSummary.provider, selectedSummary.id, switchingThread);
  }, [selectedSummary?.provider, selectedSummary?.id, selectedSummary?.updated_at, loadDetail]);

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
    const map = new Map<string, SessionSummary[]>();
    for (const s of filtered) {
      const bucket = groupBucket(s.updated_at, ko);
      const arr = map.get(bucket) ?? [];
      arr.push(s);
      map.set(bucket, arr);
    }
    return Array.from(map.entries());
  }, [filtered, ko]);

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
        for (const a of list) {
          if (a.token_estimate.remaining_weekly_tokens != null && a.token_estimate.weekly_capacity_tokens > 0) {
            remTok += a.token_estimate.remaining_weekly_tokens;
            capTok += a.token_estimate.weekly_capacity_tokens;
          }
          totalAvail += a.token_estimate.total_available_tokens ?? 0;
          banked += a.banked_resets.length;
        }
        const pct =
          capTok > 0
            ? Math.round((remTok / capTok) * 100)
            : (() => {
                const p = list[0].windows[0]?.remaining_percent;
                return p != null ? Math.round(p) : null;
              })();
        return { prov, meta: providerMeta(prov), pct, totalAvail, banked };
      })
      .filter((x): x is NonNullable<typeof x> => x !== null);
  }, [accounts]);

  const handleOpenApp = async (
    provider: ProviderKind,
    prompt?: string,
    appOverride?: string,
  ) => {
    setLaunching(true);
    try {
      const res = await api.openNativeApp({
        provider,
        prompt: prompt?.trim() || undefined,
        app_override: appOverride,
        auto_paste: true,
      });
      if (res.copied_prompt) {
        setDraftPrompt('');
        if (res.auto_pasted) {
          onToast(
            ko
              ? `${res.app_opened}에 자동 붙여넣기 완료 · Enter만 눌러 전송하세요`
              : `Auto-pasted into ${res.app_opened} — press Enter to send`,
          );
        } else {
          onToast(
            ko
              ? `복사 완료 · 자동 붙여넣기는 상단 [설정]에서 손쉬운 사용 권한을 켜주세요 (지금은 ⌘V)`
              : res.paste_hint || `Prompt copied — enable Accessibility in Setup for auto-paste (⌘V now)`,
          );
          if (res.paste_hint?.toLowerCase().includes('accessibility')) {
            onOpenSetup();
          }
        }
      } else {
        onToast(ko ? `${res.app_opened} 앱을 열었습니다.` : `Opened ${res.app_opened}`);
      }
    } catch (e) {
      onToast(e instanceof Error ? e.message : 'Failed to open app');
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
          </div>

          {/* Date-Grouped Chat List */}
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
              groupedSessions.map(([bucket, items]) => (
                <div key={bucket}>
                  <div
                    className="px-2.5 pb-1 text-[11px] font-semibold"
                    style={{ color: 'var(--ink-muted)' }}
                  >
                    {bucket}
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
              ))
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
                        {item.totalAvail > 0 ? `~${formatTokens(item.totalAvail)}` : ''}
                        {item.pct !== null ? ` · ${item.pct}%` : ''}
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
                    const wk =
                      acc.windows.find(
                        (w) =>
                          w.label.toLowerCase().includes('weekly') ||
                          w.label.toLowerCase().includes('7d'),
                      ) ?? acc.windows[0];
                    const pct = wk?.remaining_percent != null ? Math.round(wk.remaining_percent) : null;
                    return (
                      <div
                        key={acc.id}
                        className="inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 font-mono-num text-[11px]"
                        style={{
                          backgroundColor: 'var(--surface-subtle)',
                          borderColor: 'var(--border)',
                          color: 'var(--ink)',
                        }}
                        title={`${acc.token_estimate.tier_label} · ${wk?.label ?? ''}`}
                      >
                        <span
                          className="h-1.5 w-1.5 rounded-full"
                          style={{ backgroundColor: quotaFillColor(pct) }}
                        />
                        <span style={{ color: 'var(--ink-secondary)' }}>
                          {acc.token_estimate.tier_label.split('·')[0].trim()}
                        </span>
                        {pct !== null && <span className="font-bold">{pct}%</span>}
                        {acc.token_estimate.total_available_tokens != null && (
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
              <p
                className="mt-1.5 text-center text-[11px]"
                style={{ color: 'var(--ink-muted)' }}
              >
                {ko
                  ? `Enter로 ${selectedSummary.provider_name} 앱 자동 실행 + 자동 붙여넣기 (⌘V) · 확인 후 전송`
                  : `Press Enter to open ${selectedSummary.provider_name} & auto-paste (⌘V) into the native input`}
              </p>
            </form>
          </div>
        )}
      </section>
    </div>
  );
}
