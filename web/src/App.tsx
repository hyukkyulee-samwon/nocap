import { useCallback, useEffect, useMemo, useState } from 'react';
import { Bell, BellOff, Eye, EyeOff, Moon, Plus, Radar, RefreshCw, Sun } from 'lucide-react';
import { api } from './api';
import { TEXT, type Lang } from './i18n';
import type { DashboardResponse, ProviderKind, PublicAccount } from './types';
import { AlertsStrip } from './components/AlertsStrip';
import { AdvisorHero } from './components/AdvisorHero';
import { TimelineStrip } from './components/TimelineStrip';
import { AccountCard } from './components/AccountCard';
import { NewsPanel } from './components/NewsPanel';
import { AddAccountModal } from './components/AddAccountModal';
import { EditAccountModal } from './components/EditAccountModal';
import { LogoMark } from './components/Logo';

export default function App() {
  const [dark, setDark] = useState<boolean>(() => localStorage.getItem('tokenradar-theme') === 'dark');
  const [lang, setLang] = useState<Lang>(() =>
    localStorage.getItem('tokenradar-lang') === 'ko' ? 'ko' : 'en',
  );
  const [privacy, setPrivacy] = useState<boolean>(
    () => localStorage.getItem('tokenradar-privacy') === '1',
  );
  const [data, setData] = useState<DashboardResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshingAll, setRefreshingAll] = useState(false);
  const [refreshingId, setRefreshingId] = useState<string | null>(null);
  const [refreshingNews, setRefreshingNews] = useState(false);
  const [discovering, setDiscovering] = useState(false);

  const [filter, setFilter] = useState<'all' | ProviderKind>('all');
  const [taskFilter, setTaskFilter] = useState<string>('all');
  const [groupByProvider, setGroupByProvider] = useState(true);
  const [addOpen, setAddOpen] = useState(false);
  const [editing, setEditing] = useState<PublicAccount | null>(null);
  const [toast, setToast] = useState<string | null>(null);

  const t = TEXT[lang];

  useEffect(() => {
    document.documentElement.classList.toggle('dark', dark);
    localStorage.setItem('tokenradar-theme', dark ? 'dark' : 'light');
  }, [dark]);

  useEffect(() => {
    localStorage.setItem('tokenradar-lang', lang);
  }, [lang]);

  useEffect(() => {
    localStorage.setItem('tokenradar-privacy', privacy ? '1' : '0');
  }, [privacy]);

  const showToast = (msg: string) => {
    setToast(msg);
    setTimeout(() => setToast((prev) => (prev === msg ? null : prev)), 3200);
  };

  const loadDashboard = useCallback(async () => {
    try {
      const res = await api.getDashboard();
      setData(res);
    } catch (e) {
      console.error(e);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    loadDashboard();
    const interval = setInterval(loadDashboard, 30000);
    return () => clearInterval(interval);
  }, [loadDashboard]);

  const handleRefreshAll = async () => {
    setRefreshingAll(true);
    try {
      const res = await api.refreshAll();
      setData(res);
      showToast(lang === 'ko' ? '모든 계정과 뉴스를 갱신했습니다.' : 'All accounts & feeds refreshed.');
    } finally {
      setRefreshingAll(false);
    }
  };

  const handleDiscover = async () => {
    setDiscovering(true);
    try {
      const res = await api.discoverLocal(true);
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
      const res = await api.refreshOne(id);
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
      showToast(lang === 'ko' ? '3사 리셋 뉴스 피드를 갱신했습니다.' : 'Feeds refreshed.');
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
          ? 'macOS 알림 켜짐 (테스트 알림 전송됨)'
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
    const order: ProviderKind[] = ['antigravity', 'codex', 'claude'];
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
      antigravity: all.filter((a) => a.provider === 'antigravity').length,
      codex: all.filter((a) => a.provider === 'codex').length,
      claude: all.filter((a) => a.provider === 'claude').length,
    };
  }, [data]);

  const notifEnabled = data?.notifications?.enabled ?? true;

  return (
    <div className="min-h-screen pb-16">
      {/* Minimal Hairline Topbar */}
      <header
        className="sticky top-0 z-30 border-b"
        style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}
      >
        <div className="mx-auto flex h-13 max-w-6xl items-center justify-between gap-2 px-4 sm:px-6">
          <div className="flex items-center gap-2.5 min-w-0">
            <LogoMark size={22} className="shrink-0" />
            <span className="text-sm font-semibold tracking-tight">nocap</span>
            <span className="hidden truncate text-xs md:inline" style={{ color: 'var(--ink-muted)' }}>
              / {t.subtitle}
            </span>
          </div>

          <div className="flex items-center gap-1.5">
            <button
              onClick={handleDiscover}
              disabled={discovering}
              className="inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer disabled:opacity-40"
              style={{
                backgroundColor: 'var(--surface)',
                borderColor: 'var(--border)',
                color: 'var(--ink-secondary)',
              }}
            >
              <Radar className={`h-3.5 w-3.5 ${discovering ? 'animate-spin' : ''}`} />
              <span className="hidden sm:inline">{t.discover}</span>
            </button>

            <button
              onClick={handleRefreshAll}
              disabled={refreshingAll}
              className="inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer disabled:opacity-40"
              style={{
                backgroundColor: 'var(--surface)',
                borderColor: 'var(--border)',
                color: 'var(--ink-secondary)',
              }}
            >
              <RefreshCw className={`h-3.5 w-3.5 ${refreshingAll ? 'animate-spin' : ''}`} />
              <span className="hidden sm:inline">{t.refresh}</span>
            </button>

            <button
              onClick={handleToggleNotifications}
              title={
                lang === 'ko'
                  ? notifEnabled
                    ? 'macOS 알림 ON (클릭해 끄기)'
                    : 'macOS 알림 OFF (클릭해 켜기)'
                  : notifEnabled
                    ? 'macOS Alerts ON (click to mute)'
                    : 'macOS Alerts OFF (click to enable)'
              }
              className="rounded-lg border p-1.5 transition hover:opacity-80 cursor-pointer"
              style={{
                backgroundColor: 'var(--surface)',
                borderColor: 'var(--border)',
                color: notifEnabled ? 'var(--ink)' : 'var(--ink-muted)',
              }}
            >
              {notifEnabled ? <Bell className="h-3.5 w-3.5" /> : <BellOff className="h-3.5 w-3.5" />}
            </button>

            <button
              onClick={() => setPrivacy((p) => !p)}
              title={privacy ? t.privacyOn : t.privacyOff}
              className="rounded-lg border p-1.5 transition hover:opacity-80 cursor-pointer"
              style={{
                backgroundColor: privacy ? 'var(--btn-primary-bg)' : 'var(--surface)',
                borderColor: privacy ? 'var(--btn-primary-bg)' : 'var(--border)',
                color: privacy ? 'var(--btn-primary-ink)' : 'var(--ink-secondary)',
              }}
            >
              {privacy ? <EyeOff className="h-3.5 w-3.5" /> : <Eye className="h-3.5 w-3.5" />}
            </button>

            <button
              onClick={() => setLang((l) => (l === 'ko' ? 'en' : 'ko'))}
              title="KO / EN"
              className="rounded-lg border px-2 py-1.5 font-mono-num text-[11px] font-medium transition hover:opacity-80 cursor-pointer"
              style={{
                backgroundColor: 'var(--surface)',
                borderColor: 'var(--border)',
                color: 'var(--ink-secondary)',
              }}
            >
              {lang.toUpperCase()}
            </button>

            <button
              onClick={() => setDark((d) => !d)}
              title={dark ? 'Light' : 'Dark'}
              className="rounded-lg border p-1.5 transition hover:opacity-80 cursor-pointer"
              style={{
                backgroundColor: 'var(--surface)',
                borderColor: 'var(--border)',
                color: 'var(--ink-secondary)',
              }}
            >
              {dark ? <Sun className="h-3.5 w-3.5" /> : <Moon className="h-3.5 w-3.5" />}
            </button>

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
          className="fixed bottom-5 right-5 z-50 rounded-lg border px-3.5 py-2 text-xs font-medium shadow-lg"
          style={{
            backgroundColor: 'var(--btn-primary-bg)',
            color: 'var(--btn-primary-ink)',
            borderColor: 'var(--border)',
          }}
        >
          {toast}
        </div>
      )}

      {/* Main */}
      <main className="mx-auto max-w-6xl space-y-5 px-4 pt-6 sm:px-6">
        {loading || !data ? (
          <div className="flex h-56 items-center justify-center text-xs" style={{ color: 'var(--ink-muted)' }}>
            {t.loading}
          </div>
        ) : (
          <>
            <AlertsStrip summary={data.summary} lang={lang} />

            <AdvisorHero
              recommendations={data.recommendations}
              taskFilter={taskFilter}
              onTaskFilterChange={setTaskFilter}
              lang={lang}
              privacy={privacy}
              onDiscover={handleDiscover}
              onAddAccount={() => setAddOpen(true)}
              onSelectAccount={(id) => {
                const acc = data.accounts.find((a) => a.id === id);
                if (acc) setEditing(acc);
              }}
            />

            <TimelineStrip
              events={data.timeline}
              lang={lang}
              privacy={privacy}
              onSelectAccount={(id) => {
                const acc = data.accounts.find((a) => a.id === id);
                if (acc) setEditing(acc);
              }}
            />

            <div className="grid grid-cols-1 gap-6 lg:grid-cols-12">
              <section className="space-y-4 lg:col-span-8">
                <div
                  className="flex flex-wrap items-center justify-between gap-2 border-b"
                  style={{ borderColor: 'var(--border)' }}
                >
                  <div className="flex items-center gap-4">
                    {(
                      [
                        { id: 'all', label: t.all, count: counts.all },
                        { id: 'antigravity', label: 'Antigravity', count: counts.antigravity },
                        { id: 'codex', label: 'Codex', count: counts.codex },
                        { id: 'claude', label: 'Claude', count: counts.claude },
                      ] as const
                    ).map((tab) => {
                      const active = filter === tab.id;
                      return (
                        <button
                          key={tab.id}
                          onClick={() => setFilter(tab.id)}
                          className="relative pb-2.5 text-xs font-medium transition cursor-pointer"
                          style={{
                            color: active ? 'var(--ink)' : 'var(--ink-muted)',
                            borderBottom: active ? '2px solid var(--ink)' : '2px solid transparent',
                            marginBottom: '-1px',
                          }}
                        >
                          {tab.label}
                          <span className="ml-1 font-mono-num text-[11px] opacity-70">
                            {tab.count}
                          </span>
                        </button>
                      );
                    })}
                  </div>

                  <div className="flex items-center gap-3 pb-2 text-[11px]">
                    <button
                      onClick={() => setGroupByProvider(true)}
                      className="cursor-pointer transition"
                      style={{
                        color: groupByProvider ? 'var(--ink)' : 'var(--ink-muted)',
                        fontWeight: groupByProvider ? 600 : 400,
                      }}
                    >
                      {t.byService}
                    </button>
                    <button
                      onClick={() => setGroupByProvider(false)}
                      className="cursor-pointer transition"
                      style={{
                        color: !groupByProvider ? 'var(--ink)' : 'var(--ink-muted)',
                        fontWeight: !groupByProvider ? 600 : 400,
                      }}
                    >
                      {t.byPriority}
                    </button>
                  </div>
                </div>

                {filteredAccounts.length === 0 ? (
                  <div
                    className="rounded-xl border border-dashed px-6 py-10 text-center text-xs"
                    style={{ borderColor: 'var(--border-strong)', color: 'var(--ink-muted)' }}
                  >
                    {t.noAccounts}
                  </div>
                ) : groupByProvider && filter === 'all' ? (
                  <div className="space-y-5">
                    {groupedAccounts.map((group) => (
                      <div key={group.provider} className="space-y-2.5">
                        <h3 className="text-xs font-semibold" style={{ color: 'var(--ink-secondary)' }}>
                          {group.title}{' '}
                          <span className="font-mono-num font-normal" style={{ color: 'var(--ink-muted)' }}>
                            ({group.items.length})
                          </span>
                        </h3>
                        <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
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
                  <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
                    {filteredAccounts.map((acc) => (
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
                )}
              </section>

              <div className="lg:col-span-4">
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
              </div>
            </div>
          </>
        )}
      </main>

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
    </div>
  );
}
