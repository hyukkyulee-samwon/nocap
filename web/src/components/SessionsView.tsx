import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowUpRight,
  Folder,
  MessageSquare,
  RefreshCw,
  Search,
  Send,
} from 'lucide-react';
import { api } from '../api';
import type { Lang } from '../i18n';
import type { ProviderKind, SessionDetail, SessionSummary } from '../types';
import { formatRelativeTime, formatShortDate, providerMeta } from '../utils';

interface Props {
  lang: Lang;
  privacy: boolean;
  onToast: (msg: string) => void;
}

export function SessionsView({ lang, privacy, onToast }: Props) {
  const ko = lang === 'ko';
  const [sessions, setSessions] = useState<SessionSummary[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [providerFilter, setProviderFilter] = useState<'all' | ProviderKind>('all');
  const [query, setQuery] = useState('');

  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [detail, setDetail] = useState<SessionDetail | null>(null);
  const [loadingDetail, setLoadingDetail] = useState(false);
  const [draftPrompt, setDraftPrompt] = useState('');
  const [launching, setLaunching] = useState(false);
  const threadEndRef = useRef<HTMLDivElement | null>(null);

  const loadSessions = useCallback(async (showSpinner = false) => {
    if (showSpinner) setRefreshing(true);
    try {
      const list = await api.getSessions(45);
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

  useEffect(() => {
    if (!selectedSummary) {
      setDetail(null);
      return;
    }
    let cancelled = false;
    setLoadingDetail(true);
    api
      .getSessionDetail(selectedSummary.provider, selectedSummary.id)
      .then((res) => {
        if (!cancelled) setDetail(res);
      })
      .catch(() => {
        if (!cancelled) setDetail(null);
      })
      .finally(() => {
        if (!cancelled) setLoadingDetail(false);
      });
    return () => {
      cancelled = true;
    };
  }, [selectedSummary?.provider, selectedSummary?.id, selectedSummary?.updated_at]);

  useEffect(() => {
    if (detail && threadEndRef.current) {
      threadEndRef.current.scrollIntoView({ behavior: 'auto', block: 'end' });
    }
  }, [detail?.summary.id, detail?.messages.length]);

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

  const counts = useMemo(
    () => ({
      all: sessions.length,
      codex: sessions.filter((s) => s.provider === 'codex').length,
      claude: sessions.filter((s) => s.provider === 'claude').length,
      antigravity: sessions.filter((s) => s.provider === 'antigravity').length,
    }),
    [sessions],
  );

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
      });
      if (res.copied_prompt) {
        setDraftPrompt('');
        onToast(
          ko
            ? `프롬프트 복사 완료 · ${res.app_opened}에서 ⌘V로 바로 붙여넣으세요`
            : `Prompt copied — press ⌘V in ${res.app_opened}`,
        );
      } else {
        onToast(ko ? `${res.app_opened} 앱으로 전환했습니다.` : `Opened ${res.app_opened}`);
      }
    } catch (e) {
      onToast(e instanceof Error ? e.message : 'Failed to open app');
    } finally {
      setLaunching(false);
    }
  };

  const maskText = (txt: string, fallback: string) => (privacy ? fallback : txt);

  return (
    <div className="space-y-4">
      {/* Top Action Strip: Quick App Launchers + Read-Only Notice */}
      <div className="bento-card flex flex-wrap items-center justify-between gap-3 px-4 py-3 sm:px-5">
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-xs font-semibold">
            {ko ? '3사 통합 세션 관제 (읽기 전용)' : 'Unified Sessions Feed (Read-Only)'}
          </span>
          <span className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
            {ko
              ? '· 실행과 저장은 각 네이티브 앱에서 유지되고, 여기선 한눈에 보고 바로 점프합니다.'
              : '· Each native app keeps its own harness & history; monitor here and jump in 1 click.'}
          </span>
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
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
              className="inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1 text-[11px] font-medium transition hover:opacity-80 cursor-pointer"
              style={{
                backgroundColor: 'var(--surface-subtle)',
                borderColor: 'var(--border)',
                color: 'var(--ink)',
              }}
            >
              <span className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: btn.dot }} />
              <span>{btn.label}</span>
              <ArrowUpRight className="h-3 w-3 opacity-60" />
            </button>
          ))}
        </div>
      </div>

      {/* Main Split View: Unified Chronological Feed (5 cols) + Thread Reader & Handoff Composer (7 cols) */}
      <div className="grid grid-cols-1 gap-4 lg:grid-cols-12">
        {/* Left: Unified Session List */}
        <section className="bento-card flex h-[calc(100vh-205px)] min-h-[540px] flex-col overflow-hidden lg:col-span-5">
          <div className="space-y-2.5 p-3.5" style={{ borderBottom: '1px solid var(--border)' }}>
            <div className="flex items-center gap-2">
              <div
                className="flex flex-1 items-center gap-2 rounded-lg border px-2.5 py-1.5"
                style={{
                  backgroundColor: 'var(--surface-subtle)',
                  borderColor: 'var(--border)',
                }}
              >
                <Search className="h-3.5 w-3.5 shrink-0" style={{ color: 'var(--ink-muted)' }} />
                <input
                  type="text"
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  placeholder={ko ? '대화·프로젝트 검색...' : 'Search sessions & projects...'}
                  className="w-full bg-transparent text-xs outline-none"
                  style={{ color: 'var(--ink)' }}
                />
              </div>
              <button
                type="button"
                onClick={() => loadSessions(true)}
                disabled={refreshing}
                title={ko ? '세션 새로고침' : 'Refresh sessions'}
                className="rounded-lg border p-2 transition hover:opacity-80 cursor-pointer"
                style={{
                  backgroundColor: 'var(--surface)',
                  borderColor: 'var(--border)',
                  color: 'var(--ink-secondary)',
                }}
              >
                <RefreshCw className={`h-3.5 w-3.5 ${refreshing ? 'animate-spin' : ''}`} />
              </button>
            </div>

            <div className="flex flex-wrap items-center gap-1">
              {(
                [
                  { id: 'all', label: ko ? '전체' : 'All', count: counts.all },
                  { id: 'codex', label: 'Codex', count: counts.codex, dot: '#10b981' },
                  { id: 'claude', label: 'Claude', count: counts.claude, dot: '#d97706' },
                  { id: 'antigravity', label: 'Antigravity', count: counts.antigravity, dot: '#2563eb' },
                ] as const
              ).map((tab) => {
                const active = providerFilter === tab.id;
                return (
                  <button
                    key={tab.id}
                    type="button"
                    onClick={() => setProviderFilter(tab.id)}
                    className="inline-flex items-center gap-1.5 rounded-full px-2.5 py-1 text-[11px] font-medium transition cursor-pointer"
                    style={
                      active
                        ? {
                            backgroundColor: 'var(--btn-primary-bg)',
                            color: 'var(--btn-primary-ink)',
                          }
                        : {
                            backgroundColor: 'var(--surface-subtle)',
                            color: 'var(--ink-secondary)',
                          }
                    }
                  >
                    {'dot' in tab && (
                      <span
                        className="h-1.5 w-1.5 rounded-full"
                        style={{ backgroundColor: tab.dot }}
                      />
                    )}
                    <span>{tab.label}</span>
                    <span className="font-mono-num text-[10px] opacity-70">{tab.count}</span>
                  </button>
                );
              })}
            </div>
          </div>

          <div className="flex-1 divide-y overflow-y-auto" style={{ borderColor: 'var(--border)' }}>
            {loading ? (
              <div className="p-8 text-center text-xs" style={{ color: 'var(--ink-muted)' }}>
                {ko ? '로컬 세션을 불러오는 중...' : 'Scanning local sessions...'}
              </div>
            ) : filtered.length === 0 ? (
              <div className="p-8 text-center text-xs" style={{ color: 'var(--ink-muted)' }}>
                {ko ? '표시할 세션이 없습니다.' : 'No matching sessions found.'}
              </div>
            ) : (
              filtered.map((s) => {
                const key = `${s.provider}:${s.id}`;
                const isSelected = key === selectedKey;
                const meta = providerMeta(s.provider);
                const preview = s.last_assistant_message || s.last_user_message || '';

                return (
                  <div
                    key={key}
                    onClick={() => setSelectedKey(key)}
                    className="group cursor-pointer px-4 py-3 transition"
                    style={{
                      borderColor: 'var(--border)',
                      backgroundColor: isSelected ? 'var(--surface-subtle)' : 'transparent',
                    }}
                  >
                    <div className="flex items-center justify-between gap-2 text-[11px]">
                      <div className="flex min-w-0 items-center gap-1.5">
                        <span
                          className="h-2 w-2 shrink-0 rounded-full"
                          style={{ backgroundColor: meta.dotColor }}
                        />
                        <span className="font-semibold">{meta.name}</span>
                        {s.status === 'active' && (
                          <span
                            className="inline-flex items-center gap-1 rounded-full px-1.5 py-0.2 text-[10px] font-semibold"
                            style={{ backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }}
                          >
                            <span
                              className="h-1.5 w-1.5 animate-pulse rounded-full"
                              style={{ backgroundColor: 'var(--ok-ink)' }}
                            />
                            Live
                          </span>
                        )}
                        {s.project && (
                          <span
                            className="inline-flex max-w-[130px] items-center gap-1 truncate rounded px-1.5 py-0.2 font-mono-num text-[10px]"
                            style={{
                              backgroundColor: 'var(--surface)',
                              color: 'var(--ink-muted)',
                              border: '1px solid var(--border)',
                            }}
                          >
                            <Folder className="h-2.5 w-2.5 shrink-0" />
                            <span className="truncate">{maskText(s.project, 'workspace')}</span>
                          </span>
                        )}
                      </div>

                      <div className="flex shrink-0 items-center gap-1.5">
                        <span
                          className="font-mono-num text-[10px]"
                          style={{ color: 'var(--ink-muted)' }}
                        >
                          {formatRelativeTime(s.updated_at, lang)}
                        </span>
                        <button
                          type="button"
                          onClick={(e) => {
                            e.stopPropagation();
                            handleOpenApp(s.provider);
                          }}
                          title={`Open ${meta.name}`}
                          className="rounded p-0.5 opacity-0 transition group-hover:opacity-100 hover:bg-black/5 cursor-pointer"
                          style={{ color: 'var(--ink-secondary)' }}
                        >
                          <ArrowUpRight className="h-3.5 w-3.5" />
                        </button>
                      </div>
                    </div>

                    <div className="mt-1 truncate text-xs font-semibold">
                      {maskText(s.title, `${meta.name} Session`)}
                    </div>
                    {preview && (
                      <p
                        className="mt-0.5 line-clamp-2 text-[11px] leading-relaxed"
                        style={{ color: 'var(--ink-secondary)' }}
                      >
                        {maskText(preview, 'Conversation preview hidden in privacy mode.')}
                      </p>
                    )}
                  </div>
                );
              })
            )}
          </div>
        </section>

        {/* Right: Read-Only Thread Reader + Quick Handoff Composer */}
        <section className="bento-card flex h-[calc(100vh-205px)] min-h-[540px] flex-col overflow-hidden lg:col-span-7">
          {!selectedSummary ? (
            <div
              className="flex flex-1 flex-col items-center justify-center gap-2 p-8 text-center text-xs"
              style={{ color: 'var(--ink-muted)' }}
            >
              <MessageSquare className="h-6 w-6 opacity-40" />
              <span>
                {ko ? '좌측에서 대화를 선택하면 여기서 바로 볼 수 있습니다.' : 'Select a session to read its thread.'}
              </span>
            </div>
          ) : (
            <>
              {/* Thread Header */}
              <div
                className="flex flex-wrap items-center justify-between gap-3 px-5 py-3.5"
                style={{ borderBottom: '1px solid var(--border)' }}
              >
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <span
                      className="h-2.5 w-2.5 shrink-0 rounded-full"
                      style={{ backgroundColor: providerMeta(selectedSummary.provider).dotColor }}
                    />
                    <h2 className="truncate text-sm font-bold tracking-tight">
                      {maskText(selectedSummary.title, `${selectedSummary.provider_name} Session`)}
                    </h2>
                  </div>
                  <div
                    className="mt-1 flex flex-wrap items-center gap-2 font-mono-num text-[11px]"
                    style={{ color: 'var(--ink-muted)' }}
                  >
                    <span>{selectedSummary.provider_name}</span>
                    {selectedSummary.project && (
                      <>
                        <span>·</span>
                        <span>{maskText(selectedSummary.project, 'workspace')}</span>
                      </>
                    )}
                    {selectedSummary.model && (
                      <>
                        <span>·</span>
                        <span>{selectedSummary.model}</span>
                      </>
                    )}
                    <span>·</span>
                    <span>{formatShortDate(selectedSummary.updated_at, lang, true)}</span>
                  </div>
                </div>

                <div className="flex shrink-0 items-center gap-1.5">
                  <button
                    type="button"
                    disabled={launching}
                    onClick={() => handleOpenApp(selectedSummary.provider)}
                    className="inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-semibold transition hover:opacity-90 cursor-pointer disabled:opacity-50"
                    style={{
                      backgroundColor: 'var(--btn-primary-bg)',
                      color: 'var(--btn-primary-ink)',
                    }}
                  >
                    <span>
                      {ko
                        ? `${selectedSummary.provider_name} 열기`
                        : `Open ${selectedSummary.provider_name}`}
                    </span>
                    <ArrowUpRight className="h-3.5 w-3.5" />
                  </button>
                </div>
              </div>

              {/* Messages Body */}
              <div className="flex-1 space-y-3 overflow-y-auto px-5 py-4">
                {loadingDetail ? (
                  <div className="py-12 text-center text-xs" style={{ color: 'var(--ink-muted)' }}>
                    {ko ? '대화 내용을 불러오는 중...' : 'Loading messages...'}
                  </div>
                ) : !detail || detail.messages.length === 0 ? (
                  <div className="py-12 text-center text-xs" style={{ color: 'var(--ink-muted)' }}>
                    {ko ? '표시할 메시지가 없습니다.' : 'No text messages in this session.'}
                  </div>
                ) : (
                  detail.messages.map((msg, i) => {
                    const isUser = msg.role === 'user';
                    return (
                      <div
                        key={i}
                        className={`flex flex-col ${isUser ? 'items-end' : 'items-start'}`}
                      >
                        <div
                          className="mb-1 flex items-center gap-1.5 px-1 text-[10px] font-medium"
                          style={{ color: 'var(--ink-muted)' }}
                        >
                          <span>{isUser ? (ko ? '나' : 'You') : selectedSummary.provider_name}</span>
                          {msg.timestamp && (
                            <span className="font-mono-num">
                              · {formatShortDate(msg.timestamp, lang)}
                            </span>
                          )}
                        </div>
                        <div
                          className="max-w-[88%] whitespace-pre-wrap break-words rounded-2xl px-3.5 py-2.5 text-xs leading-relaxed"
                          style={
                            isUser
                              ? {
                                  backgroundColor: 'var(--btn-primary-bg)',
                                  color: 'var(--btn-primary-ink)',
                                }
                              : {
                                  backgroundColor: 'var(--surface-subtle)',
                                  color: 'var(--ink)',
                                  border: '1px solid var(--border)',
                                }
                          }
                        >
                          {maskText(
                            msg.text.length > 2400 ? `${msg.text.slice(0, 2400)}\n…` : msg.text,
                            isUser
                              ? '[Prompt hidden in privacy mode]'
                              : '[Assistant response hidden in privacy mode]',
                          )}
                        </div>
                      </div>
                    );
                  })
                )}
                <div ref={threadEndRef} />
              </div>

              {/* Quick Handoff Composer: Draft here -> Copy & Focus Native App */}
              <form
                onSubmit={(e) => {
                  e.preventDefault();
                  handleOpenApp(selectedSummary.provider, draftPrompt);
                }}
                className="p-3.5"
                style={{
                  borderTop: '1px solid var(--border)',
                  backgroundColor: 'var(--surface-subtle)',
                }}
              >
                <div
                  className="flex items-end gap-2 rounded-xl border p-2"
                  style={{
                    backgroundColor: 'var(--surface)',
                    borderColor: 'var(--border-strong)',
                  }}
                >
                  <textarea
                    rows={2}
                    value={draftPrompt}
                    onChange={(e) => setDraftPrompt(e.target.value)}
                    onKeyDown={(e) => {
                      if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') {
                        e.preventDefault();
                        handleOpenApp(selectedSummary.provider, draftPrompt);
                      }
                    }}
                    placeholder={
                      ko
                        ? `여기서 이어서 쓸 프롬프트를 입력하면 복사 후 바로 ${selectedSummary.provider_name} 앱을 띄워줍니다 (⌘Enter)...`
                        : `Draft a follow-up prompt — copies & jumps straight to ${selectedSummary.provider_name} (⌘Enter)...`
                    }
                    className="max-h-28 flex-1 resize-none bg-transparent px-1.5 py-1 text-xs leading-relaxed outline-none"
                    style={{ color: 'var(--ink)' }}
                  />
                  <button
                    type="submit"
                    disabled={launching}
                    className="inline-flex shrink-0 items-center gap-1.5 rounded-lg px-3 py-2 text-xs font-semibold transition hover:opacity-90 cursor-pointer disabled:opacity-50"
                    style={{
                      backgroundColor: 'var(--btn-primary-bg)',
                      color: 'var(--btn-primary-ink)',
                    }}
                  >
                    <Send className="h-3.5 w-3.5" />
                    <span>
                      {draftPrompt.trim()
                        ? ko
                          ? '복사 & 앱 열기'
                          : 'Copy & Open'
                        : ko
                          ? '앱 열기'
                          : 'Open App'}
                    </span>
                  </button>
                </div>
              </form>
            </>
          )}
        </section>
      </div>
    </div>
  );
}
