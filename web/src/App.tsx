import { useCallback, useEffect, useMemo, useState } from 'react';
import { ArrowUpCircle, Bell, BellOff, Eye, EyeOff, Moon, Plus, Radar, RefreshCw, ShieldCheck, Sun } from 'lucide-react';
import { api } from './api';
import { TEXT, type Lang } from './i18n';
import type { DashboardResponse, ProviderKind, PublicAccount, SetupStatus, UpdateStatus } from './types';
import { AlertsStrip } from './components/AlertsStrip';
import { AdvisorHero } from './components/AdvisorHero';
import { TimelineStrip } from './components/TimelineStrip';
import { AccountCard } from './components/AccountCard';
import { NewsPanel } from './components/NewsPanel';
import { AddAccountModal } from './components/AddAccountModal';
import { EditAccountModal } from './components/EditAccountModal';
import { LogoMark } from './components/Logo';
import { SessionsView } from './components/SessionsView';
import { SetupGuideModal } from './components/SetupGuideModal';

export default function App() {
  const [view, setView] = useState<'quotas' | 'sessions'>(() =>
    localStorage.getItem('nocap-view') === 'sessions' ? 'sessions' : 'quotas',
  );
  const [dark, setDark] = useState<boolean>(() => localStorage.getItem('nocap-theme') === 'dark');
  const [lang, setLang] = useState<Lang>(() =>
    localStorage.getItem('nocap-lang') === 'ko' ? 'ko' : 'en',
  );
  const [privacy, setPrivacy] = useState<boolean>(
    () => localStorage.getItem('nocap-privacy') === '1',
  );
  const [data, setData] = useState<DashboardResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshingAll, setRefreshingAll] = useState(false);
  const [refreshingId, setRefreshingId] = useState<string | null>(null);
  const [refreshingNews, setRefreshingNews] = useState(false);
  const [discovering, setDiscovering] = useState(false);

  const [filter, setFilter] = useState<'all' | ProviderKind>(() => {
    const saved = localStorage.getItem('nocap-quotas-filter');
    return saved === 'codex' || saved === 'claude' || saved === 'antigravity' ? saved : 'all';
  });
  const [taskFilter, setTaskFilter] = useState<string>(
    () => localStorage.getItem('nocap-quotas-task') || 'all',
  );
  // Default to Burn Order so the 2x2 Bento Grid has zero dead whitespace and top priority is always top-left
  const [groupByProvider, setGroupByProvider] = useState<boolean>(
    () => localStorage.getItem('nocap-quotas-group') === '1',
  );
  const [addOpen, setAddOpen] = useState(false);
  const [setupOpen, setSetupOpen] = useState(false);
  const [setupStatus, setSetupStatus] = useState<SetupStatus | null>(null);
  const [updateStatus, setUpdateStatus] = useState<UpdateStatus | null>(null);
  const [editing, setEditing] = useState<PublicAccount | null>(null);
  const [toast, setToast] = useState<string | null>(null);

  const t = TEXT[lang];

  useEffect(() => {
    document.documentElement.classList.toggle('dark', dark);
    localStorage.setItem('nocap-theme', dark ? 'dark' : 'light');
  }, [dark]);

  useEffect(() => {
    localStorage.setItem('nocap-lang', lang);
  }, [lang]);

  useEffect(() => {
    localStorage.setItem('nocap-privacy', privacy ? '1' : '0');
  }, [privacy]);

  useEffect(() => {
    localStorage.setItem('nocap-view', view);
  }, [view]);

  useEffect(() => {
    localStorage.setItem('nocap-quotas-filter', filter);
  }, [filter]);

  useEffect(() => {
    localStorage.setItem('nocap-quotas-task', taskFilter);
  }, [taskFilter]);

  useEffect(() => {
    localStorage.setItem('nocap-quotas-group', groupByProvider ? '1' : '0');
  }, [groupByProvider]);

  const showToast = (msg: string) => {
    setToast(msg);
    setTimeout(() => setToast((prev) => (prev === msg ? null : prev)), 3200);
  };

  const loadDashboard = useCallback(async () => {
    try {
      const res = await api.getDashboard(lang);
      setData(res);
    } catch (e) {
      console.error(e);
    } finally {
      setLoading(false);
    }
  }, [lang]);

  useEffect(() => {
    loadDashboard();
    const interval = setInterval(loadDashboard, 30000);
    return () => clearInterval(interval);
  }, [loadDashboard]);

  // Check setup status once on mount; only auto-open onboarding when zero accounts are connected yet
  useEffect(() => {
    api
      .getSetupStatus()
      .then((s) => {
        setSetupStatus(s);
        if (s.accounts_count > 0) {
          localStorage.setItem('nocap-onboarding-done', '1');
        } else if (!localStorage.getItem('nocap-onboarding-done')) {
          setSetupOpen(true);
        }
      })
      .catch(() => {});
    const tmr = setTimeout(() => {
      api
        .checkUpdates(false)
        .then(setUpdateStatus)
        .catch(() => {});
    }, 1500);
    return () => clearTimeout(tmr);
  }, []);

  const handleRefreshAll = async () => {
    setRefreshingAll(true);
    try {
      const res = await api.refreshAll(lang);
      setData(res);
      showToast(lang === 'ko' ? '모든 계정과 피드를 갱신했습니다.' : 'All accounts & feeds refreshed.');
    } finally {
      setRefreshingAll(false);
    }
  };

  const handleDiscover = async () => {
    setDiscovering(true);
    try {
      const res = await api.discoverLocal(true, lang);
      setData(res.dashboard);
      showToast(
        lang === 'ko'
          ? `로컬 감지 완료 (신규 ${res.added}건 · 갱신 ${res.updated}건)`
          : `Local scan done (+${res.added}, updated ${res.updated})`,
      );
    } catch {
      showToast(lang === 'ko' ? '로컬 계정 감지 오류' : 'Local discovery error');
    } finally {
      setDiscovering(false);
    }
  };

  const handleRefreshOne = async (id: string) => {
    setRefreshingId(id);
    try {
      const res = await api.refreshOne(id, lang);
      setData(res);
    } finally {
      setRefreshingId(null);
    }
  };

  const handleDeleteAccount = async (acc: PublicAccount) => {
    const msg =
      lang === 'ko'
        ? `"${acc.label}" 계정을 삭제할까요?`
        : `Delete account "${acc.label}"?`;
    if (!window.confirm(msg)) return;
    await api.deleteAccount(acc.id);
    await loadDashboard();
    showToast(`"${acc.label}" deleted`);
  };

  const handleRefreshNews = async () => {
    setRefreshingNews(true);
    try {
      await api.refreshNews();
      await loadDashboard();
      showToast(lang === 'ko' ? '리셋 피드를 갱신했습니다.' : 'Feeds refreshed.');
    } finally {
      setRefreshingNews(false);
    }
  };

  const handleToggleNotifications = async () => {
    if (!data) return;
    const next = { ...data.notifications, enabled: !data.notifications.enabled };
    await api.updateNotifications(next);
    if (next.enabled) {
      await api.testNotification().catch(() => {});
    }
    await loadDashboard();
    showToast(
      next.enabled
        ? lang === 'ko'
          ? 'macOS 알림 켜짐'
          : 'macOS alerts enabled'
        : lang === 'ko'
          ? 'macOS 알림 꺼짐'
          : 'macOS alerts muted',
    );
  };

  const filteredAccounts = useMemo(() => {
    if (!data) return [];
    let list = data.accounts;
    if (filter !== 'all') list = list.filter((a) => a.provider === filter);
    if (taskFilter !== 'all') list = list.filter((a) => a.task_tags.includes(taskFilter));
    return list;
  }, [data, filter, taskFilter]);

  const groupedAccounts = useMemo(() => {
    const order: ProviderKind[] = ['codex', 'claude', 'antigravity'];
    return order
      .map((provider) => ({
        provider,
        title:
          provider === 'antigravity'
            ? 'Antigravity'
            : provider === 'codex'
              ? 'OpenAI Codex'
              : 'Claude',
        items: filteredAccounts.filter((a) => a.provider === provider),
      }))
      .filter((g) => g.items.length > 0);
  }, [filteredAccounts]);

  const counts = useMemo(() => {
    const all = data?.accounts ?? [];
    return {
      all: all.length,
      codex: all.filter((a) => a.provider === 'codex').length,
      claude: all.filter((a) => a.provider === 'claude').length,
      antigravity: all.filter((a) => a.provider === 'antigravity').length,
    };
  }, [data]);

  const notifEnabled = data?.notifications?.enabled ?? true;

  return (
    <div className={view === 'sessions' ? 'min-h-screen' : 'min-h-screen pb-12'}>
      {/* Frosted Minimal Topbar */}
      <header
        className="sticky top-0 z-30 border-b backdrop-blur-md"
        style={{ backgroundColor: 'var(--topbar-bg)', borderColor: 'var(--border)' }}
      >
        <div className="mx-auto flex h-13 max-w-[1320px] items-center justify-between gap-2 px-4 sm:px-6">
          <div className="flex items-center gap-3 min-w-0">
            <div className="flex items-center gap-2 min-w-0">
              <LogoMark size={24} className="shrink-0" />
              <span className="text-[15px] font-bold tracking-tight">nocap</span>
            </div>

            <nav
              className="flex items-center gap-0.5 rounded-lg p-0.5 text-xs"
              style={{ backgroundColor: 'var(--surface-subtle)', border: '1px solid var(--border)' }}
            >
              {(
                [
                  { id: 'quotas', label: lang === 'ko' ? '쿼터' : 'Quotas' },
                  { id: 'sessions', label: lang === 'ko' ? '통합 세션' : 'Sessions' },
                ] as const
              ).map((tab) => {
                const active = view === tab.id;
                return (
                  <button
                    key={tab.id}
                    type="button"
                    onClick={() => setView(tab.id)}
                    className="rounded-md px-2.5 py-1 text-[11px] font-semibold transition cursor-pointer"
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
                    {tab.label}
                  </button>
                );
              })}
            </nav>
          </div>

          <div className="flex items-center gap-1.5">
            {updateStatus?.update_available && (
              <button
                onClick={() => setSetupOpen(true)}
                title={
                  lang === 'ko'
                    ? '새 버전이 있습니다 — 클릭해서 바로 업데이트'
                    : 'New nocap update available — click to update'
                }
                className="inline-flex items-center gap-1 rounded-lg border px-2.5 py-1.5 text-xs font-semibold transition hover:opacity-85 cursor-pointer"
                style={{
                  backgroundColor: 'var(--ok-bg)',
                  borderColor: 'transparent',
                  color: 'var(--ok-ink)',
                }}
              >
                <ArrowUpCircle className="h-3.5 w-3.5" />
                <span>
                  {updateStatus.update_kind === 'release' && updateStatus.latest_version
                    ? `v${updateStatus.latest_version}`
                    : lang === 'ko'
                      ? '업데이트'
                      : 'Update'}
                </span>
              </button>
            )}

            <button
              onClick={() => setSetupOpen(true)}
              title={lang === 'ko' ? 'macOS 권한 및 초기 설정' : 'macOS Setup & Permissions'}
              className="relative inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer"
              style={{
                backgroundColor: 'var(--surface)',
                borderColor: 'var(--border)',
                color: 'var(--ink-secondary)',
              }}
            >
              <ShieldCheck className="h-3.5 w-3.5" />
              <span className="hidden md:inline">{lang === 'ko' ? '설정 안내' : 'Setup'}</span>
              {setupStatus && setupStatus.accounts_count === 0 && (
                <span
                  className="h-1.5 w-1.5 rounded-full"
                  style={{ backgroundColor: 'var(--warn-ink)' }}
                />
              )}
            </button>

            <button
              onClick={handleDiscover}
              disabled={discovering}
              title={t.discover}
              className="inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer disabled:opacity-40"
              style={{
                backgroundColor: 'var(--surface)',
                borderColor: 'var(--border)',
                color: 'var(--ink-secondary)',
              }}
            >
              <Radar className={`h-3.5 w-3.5 ${discovering ? 'animate-spin' : ''}`} />
              <span className="hidden md:inline">{t.discover}</span>
            </button>

            <button
              onClick={handleRefreshAll}
              disabled={refreshingAll}
              title={t.refresh}
              className="inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer disabled:opacity-40"
              style={{
                backgroundColor: 'var(--surface)',
                borderColor: 'var(--border)',
                color: 'var(--ink-secondary)',
              }}
            >
              <RefreshCw className={`h-3.5 w-3.5 ${refreshingAll ? 'animate-spin' : ''}`} />
              <span className="hidden md:inline">{t.refresh}</span>
            </button>

            <div
              className="flex items-center rounded-lg border p-0.5"
              style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}
            >
              <button
                onClick={handleToggleNotifications}
                title={
                  lang === 'ko'
                    ? notifEnabled
                      ? 'macOS 알림 ON'
                      : 'macOS 알림 OFF'
                    : notifEnabled
                      ? 'macOS Alerts ON'
                      : 'macOS Alerts OFF'
                }
                className="rounded-md p-1.5 transition hover:opacity-80 cursor-pointer"
                style={{ color: notifEnabled ? 'var(--ink)' : 'var(--ink-muted)' }}
              >
                {notifEnabled ? <Bell className="h-3.5 w-3.5" /> : <BellOff className="h-3.5 w-3.5" />}
              </button>

              <button
                onClick={() => setPrivacy((p) => !p)}
                title={privacy ? t.privacyOn : t.privacyOff}
                className="rounded-md p-1.5 transition hover:opacity-80 cursor-pointer"
                style={
                  privacy
                    ? { backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' }
                    : { color: 'var(--ink-secondary)' }
                }
              >
                {privacy ? <EyeOff className="h-3.5 w-3.5" /> : <Eye className="h-3.5 w-3.5" />}
              </button>

              <button
                onClick={() => setLang((l) => (l === 'ko' ? 'en' : 'ko'))}
                title="KO / EN"
                className="rounded-md px-2 py-1 font-mono-num text-[11px] font-semibold transition hover:opacity-80 cursor-pointer"
                style={{ color: 'var(--ink-secondary)' }}
              >
                {lang.toUpperCase()}
              </button>

              <button
                onClick={() => setDark((d) => !d)}
                title={dark ? 'Light' : 'Dark'}
                className="rounded-md p-1.5 transition hover:opacity-80 cursor-pointer"
                style={{ color: 'var(--ink-secondary)' }}
              >
                {dark ? <Sun className="h-3.5 w-3.5" /> : <Moon className="h-3.5 w-3.5" />}
              </button>
            </div>

            <button
              onClick={() => setAddOpen(true)}
              className="ml-0.5 inline-flex items-center gap-1 rounded-lg px-3 py-1.5 text-xs font-semibold transition hover:opacity-90 cursor-pointer"
              style={{
                backgroundColor: 'var(--btn-primary-bg)',
                color: 'var(--btn-primary-ink)',
              }}
            >
              <Plus className="h-3.5 w-3.5" />
              <span className="hidden sm:inline">{t.addAccount}</span>
            </button>
          </div>
        </div>
      </header>

      {/* Toast */}
      {toast && (
        <div
          className="fixed bottom-5 right-5 z-50 rounded-xl border px-3.5 py-2 text-xs font-medium shadow-lg"
          style={{
            backgroundColor: 'var(--btn-primary-bg)',
            color: 'var(--btn-primary-ink)',
            borderColor: 'var(--border)',
          }}
        >
          {toast}
        </div>
      )}

      {/* Main Workspace */}
      {view === 'sessions' ? (
        <SessionsView
          lang={lang}
          privacy={privacy}
          accounts={data?.accounts ?? []}
          onOpenSetup={() => setSetupOpen(true)}
          onToast={showToast}
        />
      ) : (
        <main className="mx-auto max-w-[1320px] space-y-4 px-4 pt-5 sm:px-6">
          {loading || !data ? (
          <div className="py-24 text-center text-xs" style={{ color: 'var(--ink-muted)' }}>
            {t.loading}
          </div>
        ) : (
          <>
            {/* Row 1: Cook First Spotlight (8 cols) + Portfolio Pulse 2x2 (4 cols) */}
            <div className="grid grid-cols-1 gap-4 lg:grid-cols-12">
              <div className="lg:col-span-8">
                <AdvisorHero
                  recommendations={data.recommendations}
                  taskFilter={taskFilter}
                  onTaskFilterChange={setTaskFilter}
                  lang={lang}
                  privacy={privacy}
                  onDiscover={handleDiscover}
                  onAddAccount={() => setAddOpen(true)}
                  onSelectAccount={(id) => {
                    const found = data.accounts.find((a) => a.id === id);
                    if (found) setEditing(found);
                  }}
                />
              </div>
              <div className="lg:col-span-4">
                <AlertsStrip summary={data.summary} lang={lang} />
              </div>
            </div>

            {/* Row 2: Accounts Bento Grid (8 cols) + Deadlines & Reset Radar Rail (4 cols) */}
            <div className="grid grid-cols-1 gap-4 lg:grid-cols-12">
              <section className="space-y-3 lg:col-span-8">
                {/* Clean Filter & Sort Bar */}
                <div className="flex flex-wrap items-center justify-between gap-2 px-0.5">
                  <div className="flex flex-wrap items-center gap-1">
                    {(
                      [
                        { id: 'all', label: t.all, count: counts.all },
                        { id: 'codex', label: 'Codex', count: counts.codex, dot: '#10b981' },
                        { id: 'claude', label: 'Claude', count: counts.claude, dot: '#d97706' },
                        { id: 'antigravity', label: 'Antigravity', count: counts.antigravity, dot: '#2563eb' },
                      ] as const
                    ).map((tab) => {
                      const active = filter === tab.id;
                      return (
                        <button
                          key={tab.id}
                          onClick={() => setFilter(tab.id)}
                          className="inline-flex items-center gap-1.5 rounded-full px-3 py-1 text-xs font-medium transition cursor-pointer"
                          style={
                            active
                              ? {
                                  backgroundColor: 'var(--btn-primary-bg)',
                                  color: 'var(--btn-primary-ink)',
                                }
                              : {
                                  backgroundColor: 'var(--surface)',
                                  color: 'var(--ink-secondary)',
                                  border: '1px solid var(--border)',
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
                          <span className="font-mono-num text-[11px] opacity-70">{tab.count}</span>
                        </button>
                      );
                    })}
                  </div>

                  <div
                    className="flex items-center gap-0.5 rounded-lg p-0.5 text-[11px]"
                    style={{ backgroundColor: 'var(--surface-subtle)', border: '1px solid var(--border)' }}
                  >
                    <button
                      onClick={() => setGroupByProvider(false)}
                      className="rounded-md px-2.5 py-1 font-medium transition cursor-pointer"
                      style={
                        !groupByProvider
                          ? {
                              backgroundColor: 'var(--surface)',
                              color: 'var(--ink)',
                              boxShadow: '0 1px 2px rgba(0,0,0,0.06)',
                            }
                          : { color: 'var(--ink-muted)' }
                      }
                    >
                      {t.byPriority}
                    </button>
                    <button
                      onClick={() => setGroupByProvider(true)}
                      className="rounded-md px-2.5 py-1 font-medium transition cursor-pointer"
                      style={
                        groupByProvider
                          ? {
                              backgroundColor: 'var(--surface)',
                              color: 'var(--ink)',
                              boxShadow: '0 1px 2px rgba(0,0,0,0.06)',
                            }
                          : { color: 'var(--ink-muted)' }
                      }
                    >
                      {t.byService}
                    </button>
                  </div>
                </div>

                {filteredAccounts.length === 0 ? (
                  <div
                    className="bento-card px-6 py-12 text-center text-xs"
                    style={{ color: 'var(--ink-muted)' }}
                  >
                    {t.noAccounts}
                  </div>
                ) : groupByProvider && filter === 'all' ? (
                  <div className="space-y-4">
                    {groupedAccounts.map((group) => (
                      <div key={group.provider} className="space-y-2.5">
                        <h3 className="px-0.5 text-xs font-semibold" style={{ color: 'var(--ink-secondary)' }}>
                          {group.title}{' '}
                          <span className="font-mono-num font-normal" style={{ color: 'var(--ink-muted)' }}>
                            ({group.items.length})
                          </span>
                        </h3>
                        <div className="grid grid-cols-1 gap-3.5 md:grid-cols-2">
                          {group.items.map((acc) => (
                            <AccountCard
                              key={acc.id}
                              account={acc}
                              lang={lang}
                              privacy={privacy}
                              refreshing={refreshingId === acc.id}
                              onRefresh={() => handleRefreshOne(acc.id)}
                              onEdit={() => setEditing(acc)}
                              onDelete={() => handleDeleteAccount(acc)}
                            />
                          ))}
                        </div>
                      </div>
                    ))}
                  </div>
                ) : (
                  <div className="grid grid-cols-1 gap-3.5 md:grid-cols-2">
                    {filteredAccounts.map((acc, idx) => (
                      <AccountCard
                        key={acc.id}
                        account={acc}
                        rank={idx + 1}
                        lang={lang}
                        privacy={privacy}
                        refreshing={refreshingId === acc.id}
                        onRefresh={() => handleRefreshOne(acc.id)}
                        onEdit={() => setEditing(acc)}
                        onDelete={() => handleDeleteAccount(acc)}
                      />
                    ))}
                  </div>
                )}
              </section>

              {/* Right Rail: Vertical Deadlines Agenda + Unified Reset Radar */}
              <aside className="space-y-4 lg:col-span-4">
                <TimelineStrip
                  events={data.timeline}
                  lang={lang}
                  privacy={privacy}
                  onSelectAccount={(id) => {
                    const found = data.accounts.find((a) => a.id === id);
                    if (found) setEditing(found);
                  }}
                />
                <NewsPanel
                  news={data.news}
                  promos={data.promo_events}
                  lang={lang}
                  refreshing={refreshingNews}
                  onRefreshNews={handleRefreshNews}
                  onAddPromo={async (payload) => {
                    await api.addPromo(payload);
                    await loadDashboard();
                    showToast(lang === 'ko' ? '프로모션 반영됨' : 'Promo saved');
                  }}
                  onDeletePromo={async (id) => {
                    await api.deletePromo(id);
                    await loadDashboard();
                  }}
                />
              </aside>
            </div>
          </>
          )}
        </main>
      )}

      <AddAccountModal
        open={addOpen}
        lang={lang}
        onClose={() => setAddOpen(false)}
        onSuccess={() => loadDashboard()}
      />

      <EditAccountModal
        account={editing}
        lang={lang}
        privacy={privacy}
        onClose={() => setEditing(null)}
        onSaved={() => {
          loadDashboard();
          showToast(lang === 'ko' ? '설정을 저장했습니다.' : 'Saved.');
        }}
      />

      <SetupGuideModal
        open={setupOpen}
        lang={lang}
        updateStatus={updateStatus}
        onUpdateStatusChange={setUpdateStatus}
        onClose={() => {
          localStorage.setItem('nocap-onboarding-done', '1');
          setSetupOpen(false);
        }}
        onDiscover={handleDiscover}
        onOpenAddAccount={() => setAddOpen(true)}
        onStatusUpdated={setSetupStatus}
        onToast={showToast}
      />
    </div>
  );
}
