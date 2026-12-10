import { Component, lazy, Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { AlertTriangle, ArrowUpCircle, Bell, BellOff, Eye, EyeOff, KeyRound, Loader2, Moon, Plus, Radar, RefreshCw, Settings, Smartphone, Sun } from 'lucide-react';
import { api } from './api';
import { hasAccountWeeklyRoom, is5hSessionWindow, maskIdentity, providerAccent, resolveSession5hMode } from './utils';
import type { SessionsNavigation } from './components/SessionsView';
import { TEXT, type Lang } from './i18n';
import { countryLabel, type PerkActionTarget } from './perksMeta';
import type { AnalyticsRange, ApiCreditAccountSummary, ApiCreditBalanceSyncPayload, AutoRedeemBankedSettings, AutoStart5hSettings, BillingSyncPayload, DashboardResponse, InstalledBrowser, MenuBarMode, NotificationSettings, ProviderKind, PublicAccount, SetupStatus, UpdateStatus, UsageAnalytics } from './types';
import { AlertsStrip } from './components/AlertsStrip';
import { AdvisorHero } from './components/AdvisorHero';
import { TimelineStrip } from './components/TimelineStrip';
import { AccountCard } from './components/AccountCard';
import { NewsPanel } from './components/NewsPanel';
import { LogoMark } from './components/Logo';
import type { SettingsTab } from './components/SetupGuideModal';

const RemotePairingModal = lazy(() => import('./components/studio/RemotePairingModal'));
const SessionsView = lazy(() => import('./components/SessionsView'));
const ApiStudioView = lazy(() => import('./components/ApiStudioView'));
const SetupGuideModal = lazy(() => import('./components/SetupGuideModal'));
const EditAccountModal = lazy(() => import('./components/EditAccountModal'));
const AddAccountModal = lazy(() => import('./components/AddAccountModal'));
const AnalyticsPanel = lazy(() => import('./components/AnalyticsPanel'));
const PerksModal = lazy(() => import('./components/PerksModal'));

/** Pending perk keys are `${accountId}:${perkId}` so a spinner never leaks onto another account's card. */
function perkKey(accountId: string, perkId: string): string {
  return `${accountId}:${perkId}`;
}

/** Bare perk id for `accountId` (what PerksModal / AccountPerksStrip compare against), else null. */
function scopedPerkId(key: string | null, accountId: string): string | null {
  const prefix = `${accountId}:`;
  return key && key.startsWith(prefix) ? key.slice(prefix.length) : null;
}

class LazyChunkBoundary extends Component<
  { children: ReactNode; lang: Lang },
  { failed: boolean }
> {
  state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  render() {
    if (this.state.failed) {
      return (
        <div className="bento-card mx-auto my-6 max-w-md px-5 py-4 text-center text-xs space-y-2">
          <p className="font-semibold">
            {this.props.lang === 'ko'
              ? '앱 업데이트로 화면 모듈이 갱신되었습니다.'
              : 'UI module updated after app upgrade.'}
          </p>
          <button
            type="button"
            onClick={() => window.location.reload()}
            className="rounded-lg px-3 py-1.5 font-semibold cursor-pointer"
            style={{ backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' }}
          >
            {this.props.lang === 'ko' ? '새로고침' : 'Reload'}
          </button>
        </div>
      );
    }
    return this.props.children;
  }
}

declare global {
  interface Window {
    __nocapNativeGoogleBilling?: boolean;
    __nocapNativeClaudeBilling?: boolean;
    __nocapNativeApiCreditBalance?: boolean;
    __nocapOpenSettings?: (tab?: SettingsTab, checkUpdate?: boolean) => void;
    __nocapOpenView?: (view: 'quotas' | 'sessions' | 'api') => void;
    __nocapOpenThread?: (threadId: string) => void;
    __nocapNewChat?: () => void;
    __nocapOpenPairing?: () => void;
    __nocapOnGoogleBillingSynced?: (payload: BillingSyncPayload) => void;
    __nocapOnClaudeBillingSynced?: (payload: BillingSyncPayload) => void;
    __nocapOnApiCreditBalanceSynced?: (payload: ApiCreditBalanceSyncPayload) => void;
    webkit?: {
      messageHandlers?: {
        nocapSync?: { postMessage: (msg: string) => void };
        nocapGoogleBilling?: {
          postMessage: (msg: {
            accountId: string;
            email?: string | null;
            interactive?: boolean;
          }) => void;
        };
        nocapClaudeBilling?: {
          postMessage: (msg: {
            accountId: string;
            email?: string | null;
            interactive?: boolean;
            expectedOrgUuid?: string | null;
          }) => void;
        };
        nocapApiCreditBalance?: {
          postMessage: (msg: {
            accountId: string;
            provider: ProviderKind;
            email?: string | null;
            interactive?: boolean;
          }) => void;
        };
      };
    };
  }
}

// Poll responses contain fresh JSON objects even when a panel's data is identical.
function reuseIfUnchanged<T>(previous: T, next: T): T {
  return JSON.stringify(previous) === JSON.stringify(next) ? previous : next;
}

function start5hWindowKey(accountId: string, windowId: string): string {
  return JSON.stringify([accountId, windowId]);
}

export default function App() {
  const [view, setView] = useState<'quotas' | 'sessions' | 'api'>(() => {
    const saved = localStorage.getItem('nocap-view');
    return saved === 'sessions' || saved === 'api' ? saved : 'quotas';
  });
  // Keep ApiStudioView mounted after first visit so tab switches never wipe turns or generated images.
  const [apiStudioVisited, setApiStudioVisited] = useState<boolean>(() => localStorage.getItem('nocap-view') === 'api');
  useEffect(() => {
    if (view === 'api') setApiStudioVisited(true);
  }, [view]);
  const [dark, setDark] = useState<boolean>(() => localStorage.getItem('nocap-theme') === 'dark');
  const [lang, setLang] = useState<Lang>(() =>
    localStorage.getItem('nocap-lang') === 'ko' ? 'ko' : 'en',
  );
  const [privacy, setPrivacy] = useState<boolean>(
    () => localStorage.getItem('nocap-privacy') === '1',
  );
  const [data, setData] = useState<DashboardResponse | null>(null);
  const [analytics, setAnalytics] = useState<UsageAnalytics | null>(null);
  const [analyticsRange, setAnalyticsRange] = useState<AnalyticsRange>(() => {
    const saved = localStorage.getItem('nocap-analytics-range');
    return saved === '90d' || saved === '365d' || saved === 'all' ? saved : '30d';
  });
  const analyticsSeqRef = useRef(0);
  const analyticsRangeRef = useRef(analyticsRange);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [refreshingAll, setRefreshingAll] = useState(false);
  const [refreshingIds, setRefreshingIds] = useState<Set<string>>(() => new Set());
  const [togglingNotif, setTogglingNotif] = useState(false);
  const [togglingAutoRenewId, setTogglingAutoRenewId] = useState<string | null>(null);
  const [activatingId, setActivatingId] = useState<string | null>(null);
  // Synchronous global switch lock shared by TimelineStrip + AccountCard so two
  // switches can never overwrite activatingId or race on Keychain / auth.json.
  const activatingRef = useRef(false);
  const [probingId, setProbingId] = useState<string | null>(null);
  const [installedBrowsers, setInstalledBrowsers] = useState<InstalledBrowser[]>([]);
  const [redeemingCreditId, setRedeemingCreditId] = useState<string | null>(null);
  const [starting5h, setStarting5h] = useState<Set<string>>(() => new Set());
  const starting5hRef = useRef(new Set<string>());
  const [refreshingNews, setRefreshingNews] = useState(false);
  const [discovering, setDiscovering] = useState(false);
  const dashboardSeqRef = useRef(0);
  const toastTimerRef = useRef<number | null>(null);
  const autoStartFollowupRef = useRef<number | null>(null);

  const [filter, setFilter] = useState<'all' | ProviderKind>(() => {
    const saved = localStorage.getItem('nocap-quotas-filter');
    return saved === 'codex' || saved === 'claude' || saved === 'antigravity' ? saved : 'all';
  });
  // Default to Burn Order so the 2x2 Bento Grid has zero dead whitespace and top priority is always top-left
  const [groupByProvider, setGroupByProvider] = useState<boolean>(
    () => localStorage.getItem('nocap-quotas-group') === '1',
  );
  const [pairingOpen, setPairingOpen] = useState(false);
  const [sessionsNavigation, setSessionsNavigation] = useState<SessionsNavigation | null>(null);
  const onSessionsNavigated = useCallback((request: SessionsNavigation) =>
    setSessionsNavigation(current => current === request ? null : current), []);
  const nativeNavigation = useRef(false);
  const privacyRef = useRef(privacy);
  useLayoutEffect(() => { privacyRef.current = privacy; }, [privacy]);
  // Drives the dot on the mobile button; null until the gateway has answered.
  const [remoteBadge, setRemoteBadge] = useState<'online' | 'waiting' | 'off' | null>(null);
  const [addOpen, setAddOpen] = useState(false);
  // Keep Settings mounted after its first open so pending operations survive dismissal.
  const [setupOpen, setSetupOpen] = useState<boolean | null>(null);
  const [settingsTab, setSettingsTab] = useState<SettingsTab>('general');
  const [autoCheckUpdateSeq, setAutoCheckUpdateSeq] = useState(0);
  const [setupStatus, setSetupStatus] = useState<SetupStatus | null>(null);
  const [updateStatus, setUpdateStatus] = useState<UpdateStatus | null>(null);
  const [editing, setEditing] = useState<PublicAccount | null>(null);
  const [perksAccountId, setPerksAccountId] = useState<string | null>(null);
  const [claimingPerkId, setClaimingPerkId] = useState<string | null>(null);
  const [openingPerkId, setOpeningPerkId] = useState<string | null>(null);
  const [apiPinBusyId, setApiPinBusyId] = useState<string | null>(null);
  const [apiCreditRevision, setApiCreditRevision] = useState(0);
  const [pendingApiSessionLaunch, setPendingApiSessionLaunch] = useState<{
    provider: ProviderKind;
    accountId: string;
    seq: number;
    commandId: string;
  } | null>(null);
  const [apiKeySetupTarget, setApiKeySetupTarget] = useState<{
    accountId: string;
    seq: number;
  } | null>(null);
  const apiPinLockRef = useRef(false);
  const handoffSeqRef = useRef(0);
  const perksAccount = useMemo(
    () => (perksAccountId ? data?.accounts.find((a) => a.id === perksAccountId) ?? null : null),
    [perksAccountId, data?.accounts],
  );
  // Account vanished (deleted / disabled) while its perks modal was open → close it cleanly.
  useEffect(() => {
    if (perksAccountId && data && !perksAccount) setPerksAccountId(null);
  }, [perksAccountId, data, perksAccount]);
  const accountsRef = useRef(data?.accounts);
  useLayoutEffect(() => {
    accountsRef.current = data?.accounts;
  }, [data?.accounts]);

  const selectAccount = useCallback((id: string) => {
    const account = accountsRef.current?.find((item) => item.id === id);
    if (account) setEditing(account);
  }, []);
  const openAddAccount = useCallback(() => setAddOpen(true), []);
  const jumpToAnalytics = useCallback(() => {
    document
      .getElementById('nocap-analytics-anchor')
      ?.scrollIntoView({ behavior: 'smooth', block: 'start' });
  }, []);

  const [toast, setToast] = useState<string | null>(null);
  const [confirmDialog, setConfirmDialog] = useState<{
    title: string;
    body: string;
    confirmLabel: string;
    danger?: boolean;
    onConfirm: () => Promise<void>;
  } | null>(null);
  const [confirmBusy, setConfirmBusy] = useState(false);

  const openSettings = useCallback(
    (tab?: SettingsTab, checkUpdate = false) => {
      const accCount = data?.accounts.length ?? setupStatus?.accounts_count ?? 1;
      const targetTab: SettingsTab = tab ?? (accCount === 0 ? 'setup' : 'general');
      setSettingsTab(targetTab);
      if (checkUpdate) {
        setAutoCheckUpdateSeq((n) => n + 1);
      }
      setSetupOpen(true);
    },
    [data?.accounts.length, setupStatus?.accounts_count],
  );

  const t = TEXT[lang];
  const mobileState = remoteBadge && {
    online: ['bg-emerald-500', '휴대전화 연결됨', 'phone connected'],
    waiting: ['bg-amber-500', '원격 접속 켜짐 · 최근 접속한 휴대전화 없음', 'remote access on · no phone active recently'],
    off: ['bg-[var(--border-strong)]', '원격 접속 꺼짐', 'remote access off'],
  }[remoteBadge];
  const mobileLabel = (lang === 'ko' ? '모바일 페어링' : 'Mobile pairing')
    + (mobileState ? ' · ' + mobileState[lang === 'ko' ? 1 : 2] : '');

  useEffect(() => {
    const root = document.documentElement;
    root.classList.add('no-theme-transition');
    root.classList.toggle('dark', dark);
    // Reading layout applies the new colours while transitions are still off.
    void root.offsetHeight;
    const frame = requestAnimationFrame(() => root.classList.remove('no-theme-transition'));
    localStorage.setItem('nocap-theme', dark ? 'dark' : 'light');
    return () => cancelAnimationFrame(frame);
  }, [dark]);

  useEffect(() => {
    document.documentElement.lang = lang;
    localStorage.setItem('nocap-lang', lang);
  }, [lang]);

  useEffect(() => {
    // The pairing modal polls for itself while open; closing it re-runs this at once.
    if (pairingOpen) return;
    let cancelled = false;
    const check = async () => {
      if (document.hidden) return;
      try {
        const remote = await api.getRemoteStatus();
        const online = remote.devices.some(d => typeof d.connected === 'boolean'
          ? d.connected
          : (!!d.last_seen_at && Date.now() - Date.parse(d.last_seen_at) < 60_000));
        if (!cancelled) setRemoteBadge(!remote.listening ? 'off' : online ? 'online' : 'waiting');
      } catch {
        if (!cancelled) setRemoteBadge(null);
      }
    };
    void check();
    const timer = window.setInterval(check, 30_000);
    document.addEventListener('visibilitychange', check);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
      document.removeEventListener('visibilitychange', check);
    };
  }, [pairingOpen]);

  useEffect(() => {
    return () => {
      if (toastTimerRef.current !== null) window.clearTimeout(toastTimerRef.current);
      if (autoStartFollowupRef.current !== null) window.clearTimeout(autoStartFollowupRef.current);
    };
  }, []);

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
    localStorage.setItem('nocap-quotas-group', groupByProvider ? '1' : '0');
  }, [groupByProvider]);

  useEffect(() => {
    if (!confirmDialog) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !confirmBusy) {
        setConfirmDialog(null);
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [confirmDialog, confirmBusy]);

  const showToast = useCallback((msg: string) => {
    setToast(msg);
    if (toastTimerRef.current !== null) {
      window.clearTimeout(toastTimerRef.current);
    }
    toastTimerRef.current = window.setTimeout(() => {
      setToast(null);
      toastTimerRef.current = null;
    }, 3200);
  }, []);

  const refreshAnalytics = useCallback(() => {
    const seq = ++analyticsSeqRef.current;
    api.getAnalytics(analyticsRangeRef.current).then((next) => {
      if (seq === analyticsSeqRef.current) setAnalytics(next);
    }).catch(() => {});
  }, []);

  const handleChangeAnalyticsRange = useCallback((next: AnalyticsRange) => {
    analyticsRangeRef.current = next;
    setAnalyticsRange(next);
    localStorage.setItem('nocap-analytics-range', next);
    refreshAnalytics();
  }, [refreshAnalytics]);

  const applyDashboard = useCallback((next: DashboardResponse) => {
    ++dashboardSeqRef.current;
    setData(next);
    setLoading(false);
    setLoadError(null);
  }, []);

  const loadDashboard = useCallback(async () => {
    const seq = ++dashboardSeqRef.current;
    try {
      const res = await api.getDashboard(lang);
      if (seq !== dashboardSeqRef.current) return;
      setData((previous) => {
        if (!previous) return res;
        return {
          ...res,
          summary: reuseIfUnchanged(previous.summary, res.summary),
          recommendations: reuseIfUnchanged(previous.recommendations, res.recommendations),
          timeline: reuseIfUnchanged(previous.timeline, res.timeline),
        };
      });
      setLoadError(null);
    } catch (e) {
      if (seq !== dashboardSeqRef.current) return;
      console.error(e);
      setLoadError(e instanceof Error ? e.message : 'Failed to connect to nocap server');
    } finally {
      if (seq === dashboardSeqRef.current) {
        setLoading(false);
      }
    }
  }, [lang]);

  const handleToggleAutoRenew = useCallback(async (acc: PublicAccount) => {
    const autoRenew = !acc.billing.auto_renew;
    setTogglingAutoRenewId(acc.id);
    try {
      await api.patchAccount(acc.id, { auto_renew: autoRenew });
      await loadDashboard();
      const label = maskIdentity(acc.label, privacyRef.current);
      showToast(
        lang === 'ko'
          ? `"${label}" 구독을 ${autoRenew ? '자동 갱신 중' : '해지 예정(자동 갱신 꺼짐)'}으로 전환했습니다.`
          : `Auto-renew ${autoRenew ? 'enabled' : 'disabled'} for "${label}".`,
      );
    } catch {
      showToast(lang === 'ko' ? '자동 갱신 설정을 변경하지 못했습니다.' : 'Failed to change auto-renew.');
    } finally {
      setTogglingAutoRenewId(null);
    }
  }, [lang, loadDashboard, showToast]);

  useEffect(() => {
    loadDashboard();
    const interval = setInterval(loadDashboard, 30000);
    return () => clearInterval(interval);
  }, [loadDashboard]);

  useEffect(() => {
    refreshAnalytics();
  }, [refreshAnalytics]);

  // Fast 6s UI poll while any enabled account has an expired/idle 5h window awaiting auto-start
  useEffect(() => {
    const auto5h = data?.auto_start_5h;
    if (!data || !auto5h?.enabled) return;
    const nowMs = Date.now();
    const hasPendingIdle5h = data.accounts.some((acc) => {
      if (!acc.enabled || !auto5h[acc.provider]) return false;
      if (resolveSession5hMode(acc) === 'weekly_only') return false;
      if (!acc.has_credentials && acc.provider !== 'antigravity') return false;
      return acc.windows.some((w) => {
        if (w.id === 'manual-session' || !is5hSessionWindow(w)) return false;
        const stopped = !w.resets_at || new Date(w.resets_at).getTime() <= nowMs;
        return stopped && w.remaining_percent !== null && w.remaining_percent >= 99 && hasAccountWeeklyRoom(acc, w);
      });
    });
    if (!hasPendingIdle5h) return;
    const fast = setInterval(loadDashboard, 6000);
    return () => clearInterval(fast);
  }, [data, loadDashboard]);

  // Check setup status & installed browsers once on mount; only auto-open onboarding when zero accounts are connected yet
  useEffect(() => {
    api
      .getBrowsers()
      .then(setInstalledBrowsers)
      .catch(() => {});
    api
      .getSetupStatus()
      .then((s) => {
        setSetupStatus(s);
        if (s.accounts_count > 0) {
          localStorage.setItem('nocap-onboarding-done', '1');
        } else if (!nativeNavigation.current && !localStorage.getItem('nocap-onboarding-done')) {
          setSettingsTab('setup');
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

  // Global Cmd+, shortcut + native macOS menu bridge
  useEffect(() => {
    window.__nocapOpenSettings = (tab?: SettingsTab, checkUpdate?: boolean) => {
      openSettings(tab ?? 'general', Boolean(checkUpdate));
    };
    window.__nocapOpenView = (v: 'quotas' | 'sessions' | 'api') => {
      setView(v);
    };
    const navigate = (request: SessionsNavigation) => {
      nativeNavigation.current = true;
      setSetupOpen(open => open === null ? null : false);
      setAddOpen(false);
      setEditing(null);
      setConfirmDialog(null);
      setPairingOpen(request.kind === 'pairing');
      if (request.kind !== 'pairing') setView('sessions');
      setSessionsNavigation(request);
    };
    window.__nocapNewChat = () => navigate({ kind: 'new' });
    window.__nocapOpenPairing = () => navigate({ kind: 'pairing' });
    window.__nocapOpenThread = threadId => {
      if (threadId) navigate({ kind: 'thread', threadId });
    };
    window.__nocapOnGoogleBillingSynced = (payload) => {
      window.dispatchEvent(new CustomEvent('nocap-google-billing-synced', { detail: payload }));
      if (payload?.status === 'matched') {
        loadDashboard();
      }
    };
    window.__nocapOnClaudeBillingSynced = (payload) => {
      window.dispatchEvent(new CustomEvent('nocap-claude-billing-synced', { detail: payload }));
      if (payload?.status === 'matched') {
        loadDashboard();
      }
    };
    window.__nocapOnApiCreditBalanceSynced = (payload) => {
      window.dispatchEvent(new CustomEvent('nocap-api-credit-balance-synced', { detail: payload }));
      if (payload?.status === 'matched') {
        loadDashboard();
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key === ',') {
        e.preventDefault();
        openSettings('general', false);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => {
      delete window.__nocapOpenSettings;
      delete window.__nocapOpenView;
      delete window.__nocapOpenThread;
      delete window.__nocapNewChat;
      delete window.__nocapOpenPairing;
      delete window.__nocapOnGoogleBillingSynced;
      delete window.__nocapOnClaudeBillingSynced;
      delete window.__nocapOnApiCreditBalanceSynced;
      window.removeEventListener('keydown', onKeyDown);
    };
  }, [openSettings, loadDashboard]);

  const handleRefreshAll = async () => {
    setRefreshingAll(true);
    try {
      const res = await api.refreshAll(lang);
      applyDashboard(res);
      refreshAnalytics();
      showToast(lang === 'ko' ? '모든 계정과 피드를 갱신했습니다.' : 'All accounts & feeds refreshed.');
    } catch (e) {
      showToast(e instanceof Error ? e.message : lang === 'ko' ? '갱신 실패' : 'Refresh failed');
    } finally {
      setRefreshingAll(false);
    }
  };

  const handleDiscover = useCallback(async () => {
    setDiscovering(true);
    try {
      const res = await api.discoverLocal(true, lang);
      applyDashboard(res.dashboard);
      refreshAnalytics();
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
  }, [lang, applyDashboard, refreshAnalytics, showToast]);

  const handleRefreshOne = async (id: string) => {
    setRefreshingIds((prev) => {
      const next = new Set(prev);
      next.add(id);
      return next;
    });
    try {
      const res = await api.refreshOne(id, lang);
      applyDashboard(res);
      refreshAnalytics();
    } catch (e) {
      showToast(e instanceof Error ? e.message : lang === 'ko' ? '계정 갱신 실패' : 'Refresh failed');
    } finally {
      setRefreshingIds((prev) => {
        const next = new Set(prev);
        next.delete(id);
        return next;
      });
    }
  };

  const handleActivateCodex = (acc: PublicAccount) => {
    if (activatingRef.current) return;
    const label = maskIdentity(acc.label, privacy);
    setConfirmDialog({
      title: lang === 'ko' ? 'Codex CLI 계정 전환' : 'Switch Codex CLI Account',
      body:
        lang === 'ko'
          ? `Codex CLI 인증(~/.codex/auth.json)을 "${label}"으로 전환할까요?\n• 로컬 Codex 백그라운드 서버(daemon)도 함께 재시작되어 새 CLI 세션에 즉시 반영됩니다.\n• Codex 데스크톱 앱은 앱 재시작 시 반영됩니다.`
          : `Switch Codex CLI auth (~/.codex/auth.json) to "${label}"?\n• Also restarts the local Codex background daemon so new CLI sessions pick up the account immediately.\n• Restart Codex Desktop App separately if open.`,
      confirmLabel: lang === 'ko' ? '지금 전환' : 'Switch Now',
      onConfirm: async () => {
        if (activatingRef.current) return;
        activatingRef.current = true;
        setActivatingId(acc.id);
        try {
          const res = await api.activateCodexAccount(acc.id, lang);
          if (!res.ok) throw new Error(res.daemon_note || (lang === 'ko' ? 'Codex CLI 계정 전환 실패' : 'Failed to switch Codex CLI account'));
          applyDashboard(res.dashboard);
          const activatedLabel = maskIdentity(res.activated_label, privacyRef.current);
          const suffix = res.daemon_restarted
            ? lang === 'ko'
              ? ' (백그라운드 서버 재시작 완료 · 새 CLI 세션 즉시 적용)'
              : ' (local daemon restarted · applies immediately)'
            : res.daemon_note && !privacyRef.current
              ? ` (${res.daemon_note})`
              : '';
          showToast(
            lang === 'ko'
              ? `Codex CLI 계정이 "${activatedLabel}"으로 전환되었습니다${suffix}.`
              : `Codex CLI switched to "${activatedLabel}"${suffix}.`,
          );
        } catch (e) {
          showToast(!privacyRef.current && e instanceof Error ? e.message : 'Switch failed');
        } finally {
          activatingRef.current = false;
          setActivatingId(null);
        }
      },
    });
  };

  const handleActivateClaude = (acc: PublicAccount) => {
    if (activatingRef.current) return;
    const ko = lang === 'ko';
    const label = maskIdentity(acc.label, privacy);
    setConfirmDialog({
      title: ko ? 'Claude Code CLI 계정 전환' : 'Switch Claude Code CLI Account',
      body: ko
        ? `Claude Code CLI 인증(macOS Keychain & ~/.claude.json)을 "${label}"으로 전환할까요?\n• 기존 활성 계정의 최신 토큰은 nocap에 안전하게 백업되어 언제든 다시 돌아올 수 있습니다.\n• 새로 여는 Claude Code CLI 세션에 즉시 적용됩니다.\n• Claude 데스크톱 앱(Claude.app)은 별도 웹 쿠키 세션이라 CLI에만 적용됩니다. 앱은 카드의 "앱 열기" 버튼으로 계정별 독립 창을 열 수 있습니다.`
        : `Switch Claude Code CLI authentication (macOS Keychain & ~/.claude.json) to "${label}"?\n• nocap securely backs up the active account’s latest token so you can switch back anytime.\n• New Claude Code CLI sessions use this account immediately.\n• This switch applies only to the CLI. Claude Desktop (Claude.app) uses separate web cookies. Use "Open App" on the account card to open its dedicated window.`,
      confirmLabel: ko ? '지금 전환' : 'Switch Now',
      onConfirm: async () => {
        if (activatingRef.current) return;
        activatingRef.current = true;
        setActivatingId(acc.id);
        const failure = ko ? 'Claude CLI 계정 전환 실패' : 'Failed to switch Claude CLI account';
        try {
          const res = await api.activateClaudeAccount(acc.id, lang);
          if (!res.ok) throw new Error(res.daemon_note || failure);
          applyDashboard(res.dashboard);
          const activatedLabel = maskIdentity(res.activated_label, privacyRef.current);
          showToast(
            ko
              ? `Claude CLI 계정이 "${activatedLabel}"으로 전환되었습니다.`
              : `Claude CLI switched to "${activatedLabel}".`,
          );
        } catch (e) {
          showToast(!privacyRef.current && e instanceof Error ? e.message : failure);
        } finally {
          activatingRef.current = false;
          setActivatingId(null);
        }
      },
    });
  };

  const handleActivateAntigravity = (acc: PublicAccount) => {
    if (activatingRef.current) return;
    const ko = lang === 'ko';
    const label = maskIdentity(acc.label, privacy);
    setConfirmDialog({
      title: ko ? 'Antigravity 계정 전환' : 'Switch Antigravity Account',
      body: ko
        ? `Antigravity 인증(macOS Keychain)을 "${label}"으로 전환할까요?\n• 기존 활성 계정의 최신 토큰은 nocap에 안전하게 백업되어 언제든 다시 돌아갈 수 있습니다.\n• Antigravity 앱/CLI를 재시작하면 새 계정이 즉시 적용됩니다.`
        : `Switch Antigravity authentication in macOS Keychain to "${label}"?\n• nocap securely backs up the current account’s latest token so you can switch back anytime.\n• Restart the Antigravity app or CLI to use the new account.`,
      confirmLabel: ko ? '지금 전환' : 'Switch Now',
      onConfirm: async () => {
        if (activatingRef.current) return;
        activatingRef.current = true;
        setActivatingId(acc.id);
        const failure = ko ? 'Antigravity 계정 전환 실패' : 'Failed to switch Antigravity account';
        try {
          const res = await api.activateAntigravityAccount(acc.id, lang);
          if (!res.ok) throw new Error(res.daemon_note || failure);
          applyDashboard(res.dashboard);
          const activatedLabel = maskIdentity(res.activated_label, privacyRef.current);
          showToast(
            ko
              ? `Antigravity 계정을 "${activatedLabel}"으로 전환했습니다. 앱/CLI를 재시작해 주세요.`
              : `Antigravity switched to "${activatedLabel}". Restart the app or CLI to apply.`,
          );
        } catch (e) {
          showToast(!privacyRef.current && e instanceof Error ? e.message : failure);
        } finally {
          activatingRef.current = false;
          setActivatingId(null);
        }
      },
    });
  };

  // Latest-ref pattern: a stable callback keeps TimelineStrip's memo() effective
  // while the ref always dispatches to handlers closed over current privacy/lang.
  const activateAccountRef = useRef<(acc: PublicAccount) => void>(() => {});
  useLayoutEffect(() => {
    activateAccountRef.current = (acc) => {
      const activate = {
        codex: handleActivateCodex,
        claude: handleActivateClaude,
        antigravity: handleActivateAntigravity,
      }[acc.provider];
      activate?.(acc);
    };
  });
  const handleActivateAccount = useCallback((acc: PublicAccount) => activateAccountRef.current(acc), []);

  const handleOpenClaudeApp = async (acc: PublicAccount) => {
    const ko = lang === 'ko';
    const failure = ko ? 'Claude 앱을 열지 못했습니다.' : 'Could not open Claude.app.';
    try {
      const res = await api.openClaudeApp(acc.id);
      const safeLabel = privacy ? (ko ? '전용 프로필' : 'Isolated profile') : res.label;
      if (!res.ok) {
        showToast(failure);
      } else if (res.already_running) {
        showToast(ko
          ? `"${safeLabel}" 전용 Claude 앱 창을 앞으로 가져왔습니다.`
          : `Focused dedicated Claude.app window for "${safeLabel}".`);
      } else if (res.first_launch) {
        showToast(ko
          ? `"${safeLabel}" 전용 Claude 앱을 새로 열었습니다. 최초 1회만 이 계정으로 로그인하면 다음부터 자동 유지됩니다.`
          : `Opened dedicated Claude.app profile for "${safeLabel}". Sign in once and it stays logged in separately.`);
      } else {
        showToast(ko
          ? `"${safeLabel}" 전용 Claude 앱을 열었습니다.`
          : `Opened dedicated Claude.app for "${safeLabel}".`);
      }
    } catch (e) {
      showToast(privacy ? failure : (e instanceof Error ? e.message : failure));
    }
  };

  const handleOpenUsage = async (acc: PublicAccount) => {
    try {
      const res = await api.openAccountUsage(acc.id);
      const label = maskIdentity(acc.label, privacyRef.current);
      showToast(
        lang === 'ko'
          ? `${res.browser}에서 "${label}" Usage 페이지를 열었습니다.`
          : `Opened "${label}" Usage page in ${res.browser}.`,
      );
    } catch (e) {
      showToast(e instanceof Error ? e.message : lang === 'ko' ? '브라우저 열기 실패' : 'Failed to open browser');
    }
  };

  // ── Subscription perks ────────────────────────────────────────────────
  // Handlers toast (privacy-safe) and then rethrow so PerksModal can also show
  // its inline error state; card call sites swallow the rejection.

  const safeErrorMessage = useCallback(
    (e: unknown, fallback: string) =>
      !privacyRef.current && e instanceof Error && e.message ? e.message : fallback,
    [],
  );

  const handleTogglePerkClaim = async (accountId: string, perkId: string, claimed: boolean) => {
    const ko = lang === 'ko';
    setClaimingPerkId(perkKey(accountId, perkId));
    try {
      const res = await api.setPerkClaimed(accountId, perkId, claimed, lang);
      applyDashboard(res.dashboard);
      const acc = accountsRef.current?.find((a) => a.id === accountId);
      const label = maskIdentity(acc?.label ?? '', privacyRef.current);
      const title = acc?.perks?.items.find((p) => p.id === perkId)?.title;
      const what = title ? `"${title}"` : ko ? '혜택' : 'Perk';
      showToast(
        ko
          ? `${label ? `"${label}" ` : ''}${what}: ${res.claimed ? '연동 완료로 표시했습니다.' : '미연동으로 되돌렸습니다.'}`
          : `${what} marked as ${res.claimed ? 'linked' : 'not linked'}${label ? ` for "${label}"` : ''}.`,
      );
    } catch (e) {
      showToast(safeErrorMessage(e, ko ? '혜택 연동 상태를 바꾸지 못했습니다.' : 'Failed to update perk status.'));
      throw e;
    } finally {
      setClaimingPerkId((cur) => (cur === perkKey(accountId, perkId) ? null : cur));
    }
  };

  const handleOpenPerk = async (
    accountId: string,
    perkId: string,
    target?: PerkActionTarget,
    browser?: string,
  ) => {
    const ko = lang === 'ko';
    const key = perkKey(accountId, target && target !== 'claim' ? `${perkId}:${target}` : perkId);
    setOpeningPerkId(key);
    try {
      const res = await api.openPerkAction(accountId, perkId, target, browser);
      showToast(ko ? `${res.browser}에서 열었습니다` : `Opened in ${res.browser}`);
    } catch (e) {
      showToast(safeErrorMessage(e, ko ? '혜택 페이지를 열지 못했습니다.' : 'Failed to open perk page.'));
      throw e;
    } finally {
      setOpeningPerkId((cur) => (cur === key ? null : cur));
    }
  };

  const handleChangeAccountBrowser = async (accountId: string, browser: string) => {
    const ko = lang === 'ko';
    try {
      await api.patchAccount(accountId, { preferred_browser: browser || 'default' });
      await loadDashboard();
    } catch (e) {
      showToast(
        safeErrorMessage(e, ko ? '브라우저 설정을 저장하지 못했습니다.' : 'Failed to save browser preference.'),
      );
      throw e;
    }
  };

  const handleChangeAccountCountry = async (accountId: string, country: string | null) => {
    const ko = lang === 'ko';
    const acc = accountsRef.current?.find((a) => a.id === accountId);
    if (!acc) throw new Error('Account not found');
    try {
      await api.patchAccount(accountId, { billing: { ...acc.billing, country } });
      await loadDashboard();
      const label = maskIdentity(acc.label, privacyRef.current);
      const where = country
        ? countryLabel(country, lang)
        : ko ? '자동 (전역 기본값)' : 'Auto (global default)';
      showToast(ko ? `"${label}" 결제 국가: ${where}` : `Billing country for "${label}": ${where}`);
    } catch (e) {
      showToast(safeErrorMessage(e, ko ? '결제 국가를 저장하지 못했습니다.' : 'Failed to save billing country.'));
      throw e;
    }
  };

  const handleChangeDefaultCountry = async (country: string | null) => {
    const ko = lang === 'ko';
    try {
      const res = await api.updateRegion(country, lang);
      applyDashboard(res.dashboard);
      const where = countryLabel(res.resolved_default_country, lang);
      showToast(
        country
          ? ko ? `기본 지역을 ${where}(으)로 설정했습니다.` : `Default region set to ${where}.`
          : ko ? `기본 지역을 자동 감지로 되돌렸습니다 (${where}).` : `Default region reset to auto (${where}).`,
      );
    } catch (e) {
      showToast(safeErrorMessage(e, ko ? '기본 지역을 저장하지 못했습니다.' : 'Failed to save default region.'));
      throw e;
    }
  };

  const handleFetchPreviewPerks = async (accountId: string, country: string) => {
    const res = await api.getPerks(country, lang);
    return res.accounts.find((a) => a.account_id === accountId)?.perks ?? null;
  };

  const applyDashboardFromChild = useCallback((next: DashboardResponse) => {
    ++dashboardSeqRef.current;
    setData((prev) => (prev ? reuseIfUnchanged(prev, next) : next));
    setLoading(false);
    setLoadError(null);
  }, []);

  const handleSaveAccountApiKey = async (accountId: string, apiKey: string) => {
    const ko = lang === 'ko';
    const res = await api.saveAccountApiKey(accountId, apiKey, true, lang);
    applyDashboard(res.dashboard);
    const hintSuffix = !privacyRef.current && res.key_hint ? ` (${res.key_hint})` : '';
    showToast(
      res.verified_models.length > 0
        ? ko
          ? `macOS Keychain에 API 키를 저장하고 검증했습니다${hintSuffix}.`
          : `API key verified and saved to macOS Keychain${hintSuffix}.`
        : ko
          ? `macOS Keychain에 API 키를 저장했습니다${hintSuffix}.`
          : `API key saved to macOS Keychain${hintSuffix}.`,
    );
  };

  const handleDeleteAccountApiKey = async (accountId: string) => {
    const ko = lang === 'ko';
    const res = await api.deleteAccountApiKey(accountId, lang);
    applyDashboard(res.dashboard);
    setApiCreditRevision((r) => r + 1);
    showToast(ko ? 'Keychain에서 API 키를 삭제했습니다.' : 'API key removed from Keychain.');
  };

  const apiCreditById = useMemo(() => {
    const m = new Map<string, ApiCreditAccountSummary>();
    for (const s of data?.api_credit_summaries ?? []) {
      m.set(s.account_id, s);
    }
    return m;
  }, [data?.api_credit_summaries]);

  const apiCreditPins = data?.active_api_accounts;

  const urgentExpiringApiCredits = useMemo(() => {
    if (!data) return [];
    const accById = new Map(data.accounts.map((a) => [a.id, a]));
    return (data.api_credit_summaries ?? [])
      .filter((s) => {
        const acc = accById.get(s.account_id);
        return (
          acc?.enabled &&
          s.monthly_allowance_usd > 0 &&
          s.has_key &&
          s.resets_monthly &&
          !s.exhausted &&
          !s.over_allowance &&
          s.remaining_usd > 0 &&
          s.days_until_expiry != null &&
          s.days_until_expiry >= 0 &&
          s.days_until_expiry <= 7
        );
      })
      .sort((a, b) => {
        const da = a.days_until_expiry ?? 999;
        const db = b.days_until_expiry ?? 999;
        if (da !== db) return da - db;
        if (b.remaining_usd !== a.remaining_usd) return b.remaining_usd - a.remaining_usd;
        return a.account_id.localeCompare(b.account_id);
      })
      .slice(0, 3)
      .map((summary) => ({ summary, account: accById.get(summary.account_id)! }));
  }, [data]);

  const handleApiPinChange = useCallback(
    async (accountId: string, pinned: boolean): Promise<boolean> => {
      const ko = lang === 'ko';
      if (apiPinLockRef.current) {
        showToast(ko ? '다른 API 우선순위 변경이 진행 중입니다.' : 'Another API priority update is in progress.');
        return false;
      }
      apiPinLockRef.current = true;
      setApiPinBusyId(accountId);
      try {
        const res = await api.setApiCreditPin(accountId, pinned, lang);
        if (!res.ok) {
          throw new Error('error' in res && typeof res.error === 'string' ? res.error.trim() : '');
        }
        applyDashboardFromChild(res.dashboard);
        setApiCreditRevision((r) => r + 1);
        return true;
      } catch (e) {
        showToast(
          safeErrorMessage(
            e,
            pinned
              ? ko ? 'API 우선 계정 고정에 실패했습니다.' : 'Failed to pin API credit account.'
              : ko ? 'API 우선 고정 해제에 실패했습니다.' : 'Failed to unpin API credit account.',
          ),
        );
        return false;
      } finally {
        apiPinLockRef.current = false;
        setApiPinBusyId(null);
      }
    },
    [lang, applyDashboardFromChild, safeErrorMessage, showToast],
  );

  const handleLaunchApiSession = useCallback(
    async (acc: PublicAccount) => {
      if (apiCreditPins?.[acc.provider] !== acc.id && !(await handleApiPinChange(acc.id, true))) return;
      const seq = ++handoffSeqRef.current;
      const commandId =
        typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
          ? crypto.randomUUID()
          : `api-launch-${Date.now()}-${seq}`;
      setSessionsNavigation(null);
      setPendingApiSessionLaunch({
        provider: acc.provider,
        accountId: acc.id,
        seq,
        commandId,
      });
      setView('sessions');
    },
    [apiCreditPins, handleApiPinChange],
  );

  const handleOpenApiKeySetup = useCallback((accountId: string) => {
    const seq = ++handoffSeqRef.current;
    setApiKeySetupTarget({ accountId, seq });
    setView('api');
  }, []);

  const handleApiSessionLaunchConsumed = useCallback((seq: number) => {
    setPendingApiSessionLaunch((cur) => (cur && cur.seq === seq ? null : cur));
  }, []);

  const handleApiKeySetupConsumed = useCallback((seq: number) => {
    setApiKeySetupTarget((cur) => (cur && cur.seq === seq ? null : cur));
  }, []);

  useEffect(() => {
    if (
      view !== 'quotas' ||
      addOpen ||
      setupOpen ||
      pairingOpen ||
      editing ||
      Boolean(perksAccountId) ||
      confirmDialog ||
      activatingId
    ) return;
    const onKey = (e: KeyboardEvent) => {
      if (!(e.metaKey || e.ctrlKey) || e.key !== 'Enter') return;
      const target = e.target as HTMLElement | null;
      const tag = target?.tagName;
      if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || target?.isContentEditable) return;
      if (!data || data.recommendations.length === 0) return;
      const top = data.recommendations[0];
      const topAcc = data.accounts.find((a) => a.id === top.account_id);
      if (!topAcc || topAcc.is_active_local || !topAcc.has_credentials) return;
      const activate = {
        codex: handleActivateCodex,
        claude: handleActivateClaude,
        antigravity: handleActivateAntigravity,
      }[topAcc.provider];
      e.preventDefault();
      activate(topAcc);
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  });

  const handleProbeReset = (acc: PublicAccount) => {
    const label = maskIdentity(acc.label, privacyRef.current);
    const hasCredits = (acc.extra_credits_balance ?? 0) > 0;
    const creditsWarnKo = hasCredits
      ? `• 아직 OpenAI 측 리셋이 미반영 상태라면 Extra Credits(${Math.round(acc.extra_credits_balance!).toLocaleString()} cr)에서 소량(수 cr)이 차감될 수 있습니다.\n`
      : '';
    const creditsWarnEn = hasCredits
      ? `• If OpenAI has not applied the reset yet, a tiny amount of Extra Credits (${Math.round(acc.extra_credits_balance!).toLocaleString()} cr) may be deducted.\n`
      : '';
    setConfirmDialog({
      title: lang === 'ko' ? '1토큰 리셋 확인 핑 (CLI 미전환)' : 'Probe Codex Reset (CLI Untouched)',
      body:
        lang === 'ko'
          ? `"${label}" 계정 토큰으로만 1토큰(store: false) 확인 요청을 보낼까요?\n• 현재 활성 Codex CLI 계정과 실행 중인 작업은 전혀 건드리지 않습니다.\n${creditsWarnKo}• 지연(Lazy) 리셋 상태라면 즉시 0% → 100%로 반영됩니다.`
          : `Send a 1-token (store: false) probe using only "${label}"'s OAuth token?\n• Your active Codex CLI account and running tasks will NOT be touched.\n${creditsWarnEn}• If a lazy global reset is pending, quota will immediately flip to 100%.`,
      confirmLabel: lang === 'ko' ? '확인 핑 보내기' : 'Send Probe',
      onConfirm: async () => {
        setProbingId(acc.id);
        try {
          const res = await api.probeAccountReset(acc.id, lang);
          applyDashboard(res.dashboard);
          showToast(privacyRef.current
            ? res.message.replace(` ${res.label} `, ` ${maskIdentity(res.label, true)} `)
            : res.message);
        } catch (e) {
          showToast(e instanceof Error ? e.message : lang === 'ko' ? '리셋 확인 실패' : 'Reset probe failed');
        } finally {
          setProbingId(null);
        }
      },
    });
  };

  const handleUseBankedReset = (acc: PublicAccount, creditId: string) => {
    const label = maskIdentity(acc.label, privacyRef.current);
    setConfirmDialog({
      title: lang === 'ko' ? 'Banked Reset 사용' : 'Redeem Banked Reset',
      body:
        lang === 'ko'
          ? `"${label}" 계정의 Banked Reset 크레딧 1개를 지금 즉시 사용할까요?\n(사용 시 취소할 수 없으며 현재 한도가 초기화됩니다)`
          : `Redeem 1 Banked Reset credit on "${label}" right now?\n(This cannot be undone and will reset your current quota.)`,
      confirmLabel: lang === 'ko' ? '지금 사용' : 'Redeem Now',
      danger: true,
      onConfirm: async () => {
        setRedeemingCreditId(creditId);
        try {
          const res = await api.useBankedReset(acc.id, creditId, lang);
          applyDashboard(res.dashboard);
          showToast(
            lang === 'ko'
              ? 'Banked Reset 크레딧이 적용되어 한도가 초기화되었습니다!'
              : 'Banked Reset redeemed — quota reset!',
          );
        } catch (e) {
          showToast(e instanceof Error ? e.message : 'Redeem failed');
        } finally {
          setRedeemingCreditId(null);
        }
      },
    });
  };

  const handleChangeMenuBarMode = async (mode: MenuBarMode) => {
    ++dashboardSeqRef.current;
    try {
      const res = await api.setMenuBarMode(mode);
      setData((prev) => (prev ? { ...prev, menu_bar_mode: res.menu_bar_mode } : prev));
      window.webkit?.messageHandlers?.nocapSync?.postMessage('refresh');
      showToast(
        lang === 'ko'
          ? '메뉴바 표시 형식이 즉시 반영되었습니다.'
          : 'Menu bar display format updated.',
      );
    } catch {
      showToast(lang === 'ko' ? '설정 저장 실패' : 'Failed to save menu bar mode');
    }
  };

  const handleChangeSyncInterval = async (mins: number) => {
    ++dashboardSeqRef.current;
    try {
      const res = await api.setSyncIntervalMins(mins);
      setData((prev) => (prev ? { ...prev, sync_interval_mins: res.sync_interval_mins } : prev));
      showToast(
        lang === 'ko'
          ? `자동 동기화 주기가 ${res.sync_interval_mins}분으로 설정되었습니다.`
          : `Background sync interval set to every ${res.sync_interval_mins}m.`,
      );
    } catch {
      showToast(lang === 'ko' ? '설정 저장 실패' : 'Failed to save sync interval');
    }
  };

  const handleToggleAutoFailoverCodex = async (enabled: boolean) => {
    ++dashboardSeqRef.current;
    try {
      const res = await api.setAutoFailoverCodex(enabled);
      setData((prev) =>
        prev ? { ...prev, auto_failover_codex: res.auto_failover_codex } : prev,
      );
      showToast(
        lang === 'ko'
          ? res.auto_failover_codex
            ? 'Codex 0% 자동 페일오버가 켜졌습니다.'
            : 'Codex 0% 자동 페일오버가 꺼졌습니다.'
          : res.auto_failover_codex
            ? 'Codex 0% auto-failover enabled.'
            : 'Codex 0% auto-failover disabled.',
      );
    } catch {
      showToast(lang === 'ko' ? '설정 저장 실패' : 'Failed to save auto-failover setting');
    }
  };

  const handleDeleteAccount = (acc: PublicAccount) => {
    const label = maskIdentity(acc.label, privacyRef.current);
    setConfirmDialog({
      title: lang === 'ko' ? '계정 삭제' : 'Delete Account',
      body:
        lang === 'ko'
          ? `"${label}" 계정을 nocap에서 삭제할까요?`
          : `Delete account "${label}" from nocap?`,
      confirmLabel: lang === 'ko' ? '삭제' : 'Delete',
      danger: true,
      onConfirm: async () => {
        await api.deleteAccount(acc.id);
        await loadDashboard();
        refreshAnalytics();
        const deletedLabel = maskIdentity(acc.label, privacyRef.current);
        showToast(lang === 'ko' ? `"${deletedLabel}" 계정을 삭제했습니다.` : `"${deletedLabel}" deleted`);
      },
    });
  };

  const handleRefreshNews = async () => {
    setRefreshingNews(true);
    try {
      await api.refreshNews();
      await loadDashboard();
      showToast(lang === 'ko' ? '리셋 피드를 갱신했습니다.' : 'Feeds refreshed.');
    } catch (e) {
      showToast(e instanceof Error ? e.message : lang === 'ko' ? '피드 갱신 실패' : 'Feed refresh failed');
    } finally {
      setRefreshingNews(false);
    }
  };

  const handleUpdateNotifications = async (next: NotificationSettings) => {
    ++dashboardSeqRef.current;
    try {
      const saved = await api.updateNotifications(next);
      setData((prev) => (prev ? { ...prev, notifications: saved } : prev));
      showToast(lang === 'ko' ? '알림 설정을 저장했습니다.' : 'Notification preferences saved.');
    } catch (e) {
      showToast(e instanceof Error ? e.message : lang === 'ko' ? '알림 설정 저장 실패' : 'Failed to save notifications');
    }
  };

  const handleUpdateAutoStart5h = async (next: AutoStart5hSettings) => {
    ++dashboardSeqRef.current;
    try {
      const saved = await api.updateAutoStart5h(next);
      setData((prev) => (prev ? { ...prev, auto_start_5h: saved } : prev));
      showToast(
        lang === 'ko'
          ? saved.enabled
            ? '5시간 세션 타이머 자동 시동 설정을 저장했습니다.'
            : '5시간 타이머 자동 시동을 껐습니다 (카드에서 수동 시동은 언제든 가능).'
          : saved.enabled
            ? '5h timer auto-start settings saved.'
            : '5h timer auto-start paused (manual button still available).',
      );
      if (saved.enabled) {
        if (autoStartFollowupRef.current !== null) {
          window.clearTimeout(autoStartFollowupRef.current);
        }
        autoStartFollowupRef.current = window.setTimeout(() => {
          loadDashboard();
          autoStartFollowupRef.current = null;
        }, 3500);
      }
    } catch (e) {
      showToast(e instanceof Error ? e.message : lang === 'ko' ? '설정 저장 실패' : 'Failed to save 5h auto-start');
    }
  };

  const handleUpdateAutoRedeemBanked = async (next: AutoRedeemBankedSettings) => {
    ++dashboardSeqRef.current;
    try {
      const saved = await api.updateAutoRedeemBanked(next);
      setData((prev) => (prev ? { ...prev, auto_redeem_banked: saved } : prev));
      showToast(
        lang === 'ko'
          ? saved.enabled
            ? `만료 ${saved.lead_minutes}분 전 리셋권 자동 사용 설정을 저장했습니다.`
            : '만료 직전 리셋권 자동 사용을 껐습니다 (수동 사용은 언제든 가능).'
          : saved.enabled
            ? `Auto-redeem set to ${saved.lead_minutes}m before expiry.`
            : 'Auto-redeem disabled (manual redeem still available).',
      );
    } catch (e) {
      showToast(
        e instanceof Error
          ? e.message
          : lang === 'ko'
            ? '리셋권 자동 사용 설정 저장 실패'
            : 'Failed to save auto-redeem settings',
      );
    }
  };

  const handleStart5hWindow = async (acc: PublicAccount, windowId: string) => {
    const key = start5hWindowKey(acc.id, windowId);
    const inFlight = starting5hRef.current;
    if (inFlight.has(key)) return;
    inFlight.add(key);
    setStarting5h(new Set(inFlight));
    try {
      const res = await api.start5hWindow(acc.id, windowId, lang);
      applyDashboard(res.dashboard);
      const label = maskIdentity(acc.label, privacyRef.current);
      showToast(
        lang === 'ko'
          ? `⏱️ ${label} (${res.window_label}) 5시간 타이머를 시작했습니다 (${res.via}).`
          : `⏱️ Started 5h timer on ${label} (${res.window_label} via ${res.via}).`,
      );
    } catch (e) {
      showToast(e instanceof Error ? e.message : '5h timer start failed');
    } finally {
      inFlight.delete(key);
      setStarting5h(new Set(inFlight));
    }
  };

  const handleToggleNotifications = async () => {
    if (!data || togglingNotif) return;
    setTogglingNotif(true);
    ++dashboardSeqRef.current;
    try {
      const next = { ...data.notifications, enabled: !data.notifications.enabled };
      const saved = await api.updateNotifications(next);
      setData((prev) => (prev ? { ...prev, notifications: saved } : prev));
      if (next.enabled) {
        await api.testNotification().catch(() => {});
      }
      showToast(
        next.enabled
          ? lang === 'ko'
            ? 'macOS 알림 켜짐'
            : 'macOS alerts enabled'
          : lang === 'ko'
            ? 'macOS 알림 꺼짐'
            : 'macOS alerts muted',
      );
    } catch (e) {
      showToast(e instanceof Error ? e.message : lang === 'ko' ? '알림 변경 실패' : 'Failed to toggle alerts');
    } finally {
      setTogglingNotif(false);
    }
  };

  const rankByAccountId = useMemo(() => {
    const map = new Map<string, number>();
    if (!data) return map;
    data.recommendations.forEach((rec, i) => map.set(rec.account_id, i + 1));
    return map;
  }, [data]);

  const filteredAccounts = useMemo(() => {
    if (!data) return [];
    let list = data.accounts;
    if (filter !== 'all') list = list.filter((a) => a.provider === filter);
    return list;
  }, [data, filter]);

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

  const apiNavBadge = useMemo(() => {
    const all = (data?.accounts ?? []).filter((a) => a.enabled);
    const keyed = all.filter((a) => a.api_credit_vault?.has_key && !a.api_credit_vault?.exhausted).length;
    if (keyed > 0) return `🔑${keyed}`;
    const totalUsd = all.reduce((sum, a) => sum + (a.perks?.monthly_api_credit_usd ?? 0), 0);
    return totalUsd > 0 ? `$${Math.round(totalUsd).toLocaleString('en-US')}` : null;
  }, [data]);

  const notifEnabled = data?.notifications?.enabled ?? true;
  const activeIncidents = useMemo(
    () =>
      (data?.service_status ?? []).filter(
        (s) => s.indicator !== 'none' && s.indicator !== 'unknown',
      ),
    [data?.service_status],
  );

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
              className="flex items-center gap-0.5 rounded-xl p-1 text-xs"
              style={{ backgroundColor: 'var(--surface-subtle)', border: '1px solid var(--border)' }}
            >
              {(
                [
                  { id: 'quotas', label: lang === 'ko' ? '쿼터' : 'Quotas', badge: counts.all > 0 ? String(counts.all) : null },
                  { id: 'sessions', label: lang === 'ko' ? '통합 세션' : 'Sessions', badge: null },
                  { id: 'api', label: lang === 'ko' ? 'API 스튜디오' : 'API Studio', badge: apiNavBadge },
                ] as const
              ).map((tab) => {
                const active = view === tab.id;
                return (
                  <button
                    key={tab.id}
                    type="button"
                    onClick={() => setView(tab.id)}
                    className="inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-xs font-semibold transition cursor-pointer"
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
                    <span>{tab.label}</span>
                    {tab.badge && (
                      <span
                        className="font-mono-num rounded px-1.5 py-0.2 text-[10px]"
                        style={{
                          backgroundColor: active ? 'var(--surface-subtle)' : 'transparent',
                          color: active ? 'var(--ink-secondary)' : 'var(--ink-muted)',
                        }}
                      >
                        {tab.badge}
                      </span>
                    )}
                  </button>
                );
              })}
            </nav>
          </div>

          <div className="flex items-center gap-1.5">
            {activeIncidents.length > 0 && (
              <a
                href={activeIncidents[0].url}
                target="_blank"
                rel="noreferrer"
                title={activeIncidents.map((i) => `${i.name}: ${i.description}`).join('\n')}
                className="inline-flex items-center gap-1 rounded-lg border px-2.5 py-1.5 text-xs font-semibold transition hover:opacity-85"
                style={{
                  backgroundColor: 'var(--warn-bg)',
                  borderColor: 'var(--warn-border)',
                  color: 'var(--warn-ink)',
                }}
              >
                <AlertTriangle className="h-3.5 w-3.5" />
                <span className="hidden lg:inline">
                  {activeIncidents.map((i) => i.name.split('/')[0].trim()).join(' · ')}{' '}
                  {lang === 'ko' ? '장애' : 'Incident'}
                </span>
              </a>
            )}

            {updateStatus?.update_available && (
              <button
                onClick={() => openSettings('general', false)}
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

            <button type="button" onClick={() => setPairingOpen(true)} title={mobileLabel} aria-label={mobileLabel}
              className="relative cursor-pointer rounded-lg border border-[var(--border)] p-2 text-[var(--ink-secondary)] transition hover:opacity-80">
              <Smartphone size={14}/>
              {mobileState && <span aria-hidden="true"
                className={'absolute -right-1 -top-1 size-2.5 rounded-full border-2 border-[var(--bg)] ' + mobileState[0]}/>}
            </button>
            <button
              onClick={() => openSettings()}
              title={lang === 'ko' ? '설정 (⌘,)' : 'Settings (⌘,)'}
              className="relative inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer"
              style={{
                backgroundColor: 'var(--surface)',
                borderColor: 'var(--border)',
                color: 'var(--ink-secondary)',
              }}
            >
              <Settings className="h-3.5 w-3.5" />
              <span className="hidden md:inline">{lang === 'ko' ? '설정' : 'Settings'}</span>
              {updateStatus?.update_available ? (
                <span
                  className="h-1.5 w-1.5 rounded-full"
                  style={{ backgroundColor: 'var(--ok-ink)' }}
                />
              ) : (
                setupStatus &&
                setupStatus.accounts_count === 0 && (
                  <span
                    className="h-1.5 w-1.5 rounded-full"
                    style={{ backgroundColor: 'var(--warn-ink)' }}
                  />
                )
              )}
            </button>

            {counts.all === 0 && (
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
            )}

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
              onClick={openAddAccount}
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

      {/* Toast: below the top bar, clear of the composer's Send button. */}
      {toast && (
        <div
          className="fixed top-14 right-5 z-50 rounded-xl border px-3.5 py-2 text-xs font-medium shadow-lg"
          style={{
            backgroundColor: 'var(--btn-primary-bg)',
            color: 'var(--btn-primary-ink)',
            borderColor: 'var(--border)',
          }}
        >
          {toast}
        </div>
      )}

      {pairingOpen && <LazyChunkBoundary lang={lang}><Suspense fallback={null}>
        <RemotePairingModal lang={lang} privacy={privacy} onClose={() => setPairingOpen(false)}/>
      </Suspense></LazyChunkBoundary>}

      {/* Main Workspace */}
      {apiStudioVisited && (
        <div className={view === 'api' ? '' : 'hidden'}>
          <LazyChunkBoundary lang={lang}>
            <Suspense fallback={<div role="status" className="py-24 text-center text-xs">{t.loading}</div>}>
              <ApiStudioView
                active={view === 'api'}
                lang={lang}
                privacy={privacy}
                browsers={installedBrowsers}
                onToast={showToast}
                onDashboardUpdated={applyDashboardFromChild}
                onOpenSessions={() => setView('sessions')}
                apiCreditPins={apiCreditPins}
                apiPinBusyId={apiPinBusyId}
                apiCreditRevision={apiCreditRevision}
                onApiPinChange={handleApiPinChange}
                apiKeySetupTarget={apiKeySetupTarget}
                onApiKeySetupConsumed={handleApiKeySetupConsumed}
              />
            </Suspense>
          </LazyChunkBoundary>
        </div>
      )}
      {view === 'sessions' ? (
        <LazyChunkBoundary lang={lang}>
          <Suspense fallback={<div role="status" className="py-24 text-center text-xs">{t.loading}</div>}>
            <SessionsView
              lang={lang}
              privacy={privacy}
              accounts={data?.accounts ?? []}
              recommendations={data?.recommendations ?? []}
              apiCreditSummaries={data?.api_credit_summaries}
              apiCreditPins={apiCreditPins}
              pendingApiSessionLaunch={pendingApiSessionLaunch}
              onApiSessionLaunchConsumed={handleApiSessionLaunchConsumed}
              onActivateCodex={handleActivateCodex}
              onActivateClaude={handleActivateClaude}
              onActivateAntigravity={handleActivateAntigravity}
              navigation={sessionsNavigation}
              onNavigated={onSessionsNavigated}
              privacyRef={privacyRef}
              onOpenPairing={() => setPairingOpen(true)}
              onToast={showToast}
            />
          </Suspense>
        </LazyChunkBoundary>
      ) : view === 'quotas' ? (
        <main className="mx-auto max-w-[1320px] space-y-4 px-4 pt-5 sm:px-6">
          {loading ? (
          <div className="py-24 text-center text-xs" style={{ color: 'var(--ink-muted)' }}>
            {t.loading}
          </div>
        ) : !data ? (
          <div className="bento-card mx-auto my-16 max-w-md px-6 py-10 text-center space-y-3">
            <p className="text-sm font-semibold">
              {lang === 'ko' ? 'nocap 로컬 서버에 연결하지 못했습니다' : 'Could not connect to nocap server'}
            </p>
            {loadError && (
              <p className="text-xs font-mono-num" style={{ color: 'var(--ink-muted)' }}>
                {loadError}
              </p>
            )}
            <button
              type="button"
              onClick={() => {
                setLoading(true);
                loadDashboard();
              }}
              className="inline-flex items-center gap-1.5 rounded-lg px-3.5 py-1.5 text-xs font-semibold transition cursor-pointer hover:opacity-90"
              style={{ backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' }}
            >
              <RefreshCw className="h-3.5 w-3.5" />
              {lang === 'ko' ? '다시 시도' : 'Retry'}
            </button>
          </div>
        ) : (
          <>
            {/* Row 1: Cook First Spotlight (8 cols) + Portfolio Pulse 2x2 (4 cols) */}
            <div className="grid grid-cols-1 gap-4 lg:grid-cols-12">
              <div className="flex flex-col gap-3 lg:col-span-8">
                <AdvisorHero
                  recommendations={data.recommendations}
                  accounts={data.accounts}
                  lang={lang}
                  privacy={privacy}
                  activatingId={activatingId}
                  onDiscover={handleDiscover}
                  onAddAccount={openAddAccount}
                  onSelectAccount={selectAccount}
                  onActivateCodex={handleActivateCodex}
                  onActivateClaude={handleActivateClaude}
                  onOpenClaudeApp={handleOpenClaudeApp}
                  onActivateAntigravity={handleActivateAntigravity}
                  onOpenUsage={handleOpenUsage}
                  onJumpToValue={analytics ? jumpToAnalytics : undefined}
                />
                {urgentExpiringApiCredits.length > 0 && (
                  <div
                    className="bento-card flex flex-wrap items-center justify-between gap-2 px-3.5 py-2.5 text-xs"
                    style={{ borderColor: 'var(--warn-border)', backgroundColor: 'var(--warn-bg)' }}
                  >
                    <div className="flex items-center gap-1.5 font-semibold" style={{ color: 'var(--warn-ink)' }}>
                      <KeyRound className="h-3.5 w-3.5 shrink-0" aria-hidden />
                      <span>
                        {lang === 'ko'
                          ? '만료 임박 무료 API 크레딧'
                          : 'Expiring monthly API credits'}
                      </span>
                    </div>
                    <div className="flex flex-wrap items-center gap-1.5">
                      {urgentExpiringApiCredits.map(({ summary, account }) => {
                        const busy = apiPinBusyId === account.id;
                        const remLabel = `$${Math.round(summary.remaining_usd).toLocaleString('en-US')}`;
                        return (
                          <button
                            key={account.id}
                            type="button"
                            disabled={busy || apiPinBusyId !== null}
                            onClick={() => void handleLaunchApiSession(account)}
                            className="inline-flex cursor-pointer items-center gap-1.5 rounded-lg border px-2.5 py-1 text-[11px] font-semibold transition hover:opacity-90 disabled:opacity-50"
                            style={{
                              backgroundColor: 'var(--surface)',
                              borderColor: 'var(--warn-border)',
                              color: 'var(--ink)',
                            }}
                            title={
                              lang === 'ko'
                                ? `${maskIdentity(account.label, privacy)} 계정을 API 1순위로 고정하고 통합 세션 열기`
                                : `Pin ${maskIdentity(account.label, privacy)} as #1 API account and open Unified Sessions`
                            }
                          >
                            {busy ? (
                              <Loader2 className="h-3 w-3 animate-spin" aria-hidden />
                            ) : (
                              <span
                                className="rounded px-1 py-0.2 font-mono-num text-[10px] font-bold"
                                style={{ backgroundColor: 'var(--warn-bg)', color: 'var(--warn-ink)' }}
                              >
                                D-{summary.days_until_expiry}
                              </span>
                            )}
                            <span>{account.provider_name}</span>
                            <span className="font-mono-num font-bold" style={{ color: 'var(--ok-ink)' }}>
                              {remLabel}
                            </span>
                            <span className="text-[10.5px]" style={{ color: 'var(--ink-secondary)' }}>
                              {lang === 'ko' ? '세션 열기 →' : 'Open →'}
                            </span>
                          </button>
                        );
                      })}
                    </div>
                  </div>
                )}
              </div>
              <div className="lg:col-span-4">
                <AlertsStrip
                  summary={data.summary}
                  analytics={analytics}
                  lang={lang}
                  onJumpToValue={analytics ? jumpToAnalytics : undefined}
                />
              </div>
            </div>

            {/* Row 2: Full-Width Interactive Swimlane Deadlines Timeline */}
            <TimelineStrip
              events={data.timeline}
              accounts={data.accounts}
              lang={lang}
              privacy={privacy}
              onSelectAccount={selectAccount}
              onToggleAutoRenew={handleToggleAutoRenew}
              activatingId={activatingId}
              onActivateAccount={handleActivateAccount}
            />

            {/* Row 3: Accounts Bento Grid (8 cols) + News & Reset Radar Rail (4 cols) */}
            <div className="grid grid-cols-1 gap-4 lg:grid-cols-12">
              <section className="space-y-3 lg:col-span-8">
                {/* Clean Filter & Sort Bar */}
                <div className="flex flex-wrap items-center justify-between gap-2 px-0.5">
                  <div className="flex flex-wrap items-center gap-1">
                    {(
                      [
                        { id: 'all', label: t.all, count: counts.all },
                        { id: 'codex', label: 'Codex', count: counts.codex },
                        { id: 'claude', label: 'Claude', count: counts.claude },
                        { id: 'antigravity', label: 'Antigravity', count: counts.antigravity },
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
                          {tab.id !== 'all' && (
                            <span
                              className="h-1.5 w-1.5 rounded-full"
                              style={{ backgroundColor: providerAccent[tab.id] }}
                            />
                          )}
                          <span>{tab.label}</span>
                          <span className="font-mono-num text-[11px] opacity-70">{tab.count}</span>
                        </button>
                      );
                    })}
                  </div>

                  <div className="flex items-center gap-2.5">
                    <div className="group relative inline-flex">
                      <button
                        type="button"
                        className="inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-[11px] font-medium transition hover:opacity-85 cursor-pointer"
                        style={{
                          backgroundColor: 'var(--surface)',
                          borderColor: 'var(--border)',
                          color: 'var(--ink-secondary)',
                        }}
                      >
                        <span className="text-[9px] leading-none" style={{ color: 'var(--ink)' }}>▼</span>
                        <span>{lang === 'ko' ? '남은 시간 기준선 ?' : 'Time-left marker ?'}</span>
                      </button>

                      <div
                        className="pointer-events-none invisible absolute right-0 top-8 z-30 w-72 rounded-2xl border p-3.5 text-xs opacity-0 shadow-xl transition group-hover:pointer-events-auto group-hover:visible group-hover:opacity-100 group-focus-within:pointer-events-auto group-focus-within:visible group-focus-within:opacity-100"
                        style={{
                          backgroundColor: 'var(--surface)',
                          borderColor: 'var(--border-strong)',
                          color: 'var(--ink)',
                        }}
                      >
                        <div className="font-bold">
                          {lang === 'ko'
                            ? '▼ 남은 시간 기준선 vs 7일 평균 속도'
                            : '▼ Time-Left Marker vs 7d Average'}
                        </div>
                        <p className="mt-1 text-[11px] leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
                          {lang === 'ko'
                            ? '막대 위 ▼ 핀은 이번 주 리셋까지 남은 시간 비율(%)입니다. (예: 7일 중 3.5일 남았으면 50% 지점)'
                            : 'The ▼ pin marks the % of the current 7-day cycle remaining (e.g. 50% with 3.5 days left).'}
                        </p>
                        <div className="mt-2.5 space-y-1.5 text-[11px]">
                          <div className="flex items-start gap-2">
                            <span
                              className="shrink-0 rounded px-1.5 py-0.2 font-semibold"
                              style={{ backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }}
                            >
                              {lang === 'ko' ? '▼ 오른쪽' : 'Right of ▼'}
                            </span>
                            <span style={{ color: 'var(--ink-secondary)' }}>
                              {lang === 'ko'
                                ? '이번 주 남은 시간보다 쿼터가 많이 남음 → 리셋 전 더 써도 됩니다.'
                                : 'More quota left than time left — burn freely before reset.'}
                            </span>
                          </div>
                          <div className="flex items-start gap-2">
                            <span
                              className="shrink-0 rounded px-1.5 py-0.2 font-semibold"
                              style={{ backgroundColor: 'var(--warn-bg)', color: 'var(--warn-ink)' }}
                            >
                              {lang === 'ko' ? '▼ 왼쪽' : 'Left of ▼'}
                            </span>
                            <span style={{ color: 'var(--ink-secondary)' }}>
                              {lang === 'ko'
                                ? '이번 주 시작 후 시간보다 쿼터를 먼저 사용한 상태입니다.'
                                : 'Burning ahead of elapsed time in this current cycle.'}
                            </span>
                          </div>
                          <div
                            className="mt-2 border-t pt-2 text-[10.5px] leading-relaxed"
                            style={{ borderColor: 'var(--border)', color: 'var(--ink-muted)' }}
                          >
                            {lang === 'ko'
                              ? '※ 카드 위 "7일 평균 · 권장"은 최근 7일 실측 평균 속도이고, 막대 위 ▼는 이번 주 현재 시점의 남은 시간 기준이라 오늘 몰아 쓰면 둘이 다를 수 있습니다.'
                              : 'Note: "7d avg vs target" reflects your past 7-day average, while ▼ tracks elapsed time in the current cycle.'}
                          </div>
                        </div>
                      </div>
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
                </div>

                {filteredAccounts.length === 0 ? (
                  <div
                    className="bento-card px-6 py-12 text-center text-xs space-y-2.5"
                    style={{ color: 'var(--ink-muted)' }}
                  >
                    <p>
                      {data.accounts.length === 0
                        ? t.noAccounts
                        : lang === 'ko'
                          ? '선택한 필터 조건에 맞는 계정이 없습니다.'
                          : 'No accounts match the active filters.'}
                    </p>
                    {data.accounts.length > 0 && (
                      <button
                        type="button"
                        onClick={() => {
                          setFilter('all');
                        }}
                        className="rounded-lg border px-3 py-1 text-xs font-medium transition hover:opacity-80 cursor-pointer"
                        style={{
                          backgroundColor: 'var(--surface)',
                          borderColor: 'var(--border-strong)',
                          color: 'var(--ink-secondary)',
                        }}
                      >
                        {lang === 'ko' ? '필터 초기화' : 'Reset filters'}
                      </button>
                    )}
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
                              rank={rankByAccountId.get(acc.id)}
                              lang={lang}
                              privacy={privacy}
                              refreshing={refreshingIds.has(acc.id)}
                              togglingAutoRenew={togglingAutoRenewId === acc.id}
                              activating={activatingId === acc.id}
                              activatingAny={Boolean(activatingId)}
                              probingReset={probingId === acc.id}
                              redeemingCreditId={redeemingCreditId}
                              isStarting5hWindow={(wid) => starting5h.has(start5hWindowKey(acc.id, wid))}
                              autoStart5hEnabled={Boolean(
                                data.auto_start_5h?.enabled && data.auto_start_5h[acc.provider],
                              )}
                              autoRedeemLeadMins={
                                data.auto_redeem_banked?.enabled &&
                                ((acc.provider === 'claude' && data.auto_redeem_banked.claude) ||
                                  (acc.provider === 'codex' && data.auto_redeem_banked.codex))
                                  ? data.auto_redeem_banked.lead_minutes
                                  : null
                              }
                              onRefresh={() => handleRefreshOne(acc.id)}
                              onToggleAutoRenew={() => handleToggleAutoRenew(acc)}
                              onEdit={() => setEditing(acc)}
                              onDelete={() => handleDeleteAccount(acc)}
                              onActivateCodex={() => handleActivateCodex(acc)}
                              onActivateClaude={() => handleActivateClaude(acc)}
                              onOpenClaudeApp={() => handleOpenClaudeApp(acc)}
                              onActivateAntigravity={() => handleActivateAntigravity(acc)}
                              onProbeReset={() => handleProbeReset(acc)}
                              onOpenUsage={() => handleOpenUsage(acc)}
                              onUseBankedReset={(cid) => handleUseBankedReset(acc, cid)}
                              onStart5hWindow={(wid) => handleStart5hWindow(acc, wid)}
                              claimingPerkId={scopedPerkId(claimingPerkId, acc.id)}
                              openingPerkId={scopedPerkId(openingPerkId, acc.id)}
                              onOpenPerks={() => setPerksAccountId(acc.id)}
                              onOpenPerkUrl={(perkId) => void handleOpenPerk(acc.id, perkId).catch(() => undefined)}
                              apiCredit={apiCreditById.get(acc.id) ?? null}
                              apiPinned={apiCreditPins?.[acc.provider] === acc.id || Boolean(acc.is_active_api_credit)}
                              apiBusy={apiPinBusyId === acc.id}
                              onLaunchApiSession={() => void handleLaunchApiSession(acc)}
                              onSetupApiKey={() => handleOpenApiKeySetup(acc.id)}
                            />
                          ))}
                        </div>
                      </div>
                    ))}
                  </div>
                ) : (
                  <div className="grid grid-cols-1 gap-3.5 md:grid-cols-2">
                    {filteredAccounts.map((acc) => (
                      <AccountCard
                        key={acc.id}
                        account={acc}
                        rank={rankByAccountId.get(acc.id)}
                        lang={lang}
                        privacy={privacy}
                        refreshing={refreshingIds.has(acc.id)}
                        togglingAutoRenew={togglingAutoRenewId === acc.id}
                        activating={activatingId === acc.id}
                        activatingAny={Boolean(activatingId)}
                        probingReset={probingId === acc.id}
                        redeemingCreditId={redeemingCreditId}
                        isStarting5hWindow={(wid) => starting5h.has(start5hWindowKey(acc.id, wid))}
                        autoStart5hEnabled={Boolean(
                          data.auto_start_5h?.enabled && data.auto_start_5h[acc.provider],
                        )}
                        autoRedeemLeadMins={
                          data.auto_redeem_banked?.enabled &&
                          ((acc.provider === 'claude' && data.auto_redeem_banked.claude) ||
                            (acc.provider === 'codex' && data.auto_redeem_banked.codex))
                            ? data.auto_redeem_banked.lead_minutes
                            : null
                        }
                        onRefresh={() => handleRefreshOne(acc.id)}
                        onToggleAutoRenew={() => handleToggleAutoRenew(acc)}
                        onEdit={() => setEditing(acc)}
                        onDelete={() => handleDeleteAccount(acc)}
                        onActivateCodex={() => handleActivateCodex(acc)}
                        onActivateClaude={() => handleActivateClaude(acc)}
                        onOpenClaudeApp={() => handleOpenClaudeApp(acc)}
                        onActivateAntigravity={() => handleActivateAntigravity(acc)}
                        onProbeReset={() => handleProbeReset(acc)}
                        onOpenUsage={() => handleOpenUsage(acc)}
                        onUseBankedReset={(cid) => handleUseBankedReset(acc, cid)}
                        onStart5hWindow={(wid) => handleStart5hWindow(acc, wid)}
                        claimingPerkId={scopedPerkId(claimingPerkId, acc.id)}
                        openingPerkId={scopedPerkId(openingPerkId, acc.id)}
                        onOpenPerks={() => setPerksAccountId(acc.id)}
                        onOpenPerkUrl={(perkId) => void handleOpenPerk(acc.id, perkId).catch(() => undefined)}
                        apiCredit={apiCreditById.get(acc.id) ?? null}
                        apiPinned={apiCreditPins?.[acc.provider] === acc.id || Boolean(acc.is_active_api_credit)}
                        apiBusy={apiPinBusyId === acc.id}
                        onLaunchApiSession={() => void handleLaunchApiSession(acc)}
                        onSetupApiKey={() => handleOpenApiKeySetup(acc.id)}
                      />
                    ))}
                  </div>
                )}

                {analytics && (
                  <div id="nocap-analytics-anchor" className="scroll-mt-16">
                    <LazyChunkBoundary lang={lang}>
                      <Suspense fallback={null}>
                        <AnalyticsPanel
                          analytics={analytics}
                          range={analyticsRange}
                          onChangeRange={handleChangeAnalyticsRange}
                          onToast={showToast}
                          lang={lang}
                          privacy={privacy}
                        />
                      </Suspense>
                    </LazyChunkBoundary>
                  </div>
                )}
              </section>

              {/* Right Rail: News & Reset Radar */}
              <aside className="space-y-4 lg:col-span-4">
                <NewsPanel
                  news={data.news}
                  promos={data.promo_events}
                  lang={lang}
                  refreshing={refreshingNews}
                  onRefreshNews={handleRefreshNews}
                  onAddPromo={async (payload) => {
                    try {
                      await api.addPromo(payload);
                      await loadDashboard();
                      showToast(lang === 'ko' ? '프로모션 반영됨' : 'Promo saved');
                    } catch (e) {
                      showToast(e instanceof Error ? e.message : lang === 'ko' ? '저장 실패' : 'Save failed');
                    }
                  }}
                  onDeletePromo={async (id) => {
                    try {
                      await api.deletePromo(id);
                      await loadDashboard();
                    } catch (e) {
                      showToast(e instanceof Error ? e.message : lang === 'ko' ? '삭제 실패' : 'Delete failed');
                    }
                  }}
                />
              </aside>
            </div>
          </>
          )}
        </main>
      ) : null}

      {addOpen && (
        <LazyChunkBoundary lang={lang}>
          <Suspense fallback={null}>
            <AddAccountModal
              open={addOpen}
              browsers={installedBrowsers}
              lang={lang}
              onClose={() => setAddOpen(false)}
              onSuccess={() => {
                loadDashboard();
                refreshAnalytics();
              }}
            />
          </Suspense>
        </LazyChunkBoundary>
      )}

      {editing && (
        <LazyChunkBoundary lang={lang}>
          <Suspense fallback={null}>
            <EditAccountModal
              account={editing}
              browsers={installedBrowsers}
              lang={lang}
              privacy={privacy}
              resolvedDefaultCountry={data?.resolved_default_country}
              onClose={() => setEditing(null)}
              onSaved={() => {
                loadDashboard();
                refreshAnalytics();
                showToast(lang === 'ko' ? '설정을 저장했습니다.' : 'Saved.');
              }}
            />
          </Suspense>
        </LazyChunkBoundary>
      )}

      {perksAccount && (
        <LazyChunkBoundary lang={lang}>
          <Suspense fallback={null}>
            <PerksModal
              account={perksAccount}
              lang={lang}
              privacy={privacy}
              browsers={installedBrowsers}
              resolvedDefaultCountry={data?.resolved_default_country}
              claimingPerkId={scopedPerkId(claimingPerkId, perksAccount.id)}
              openingPerkId={scopedPerkId(openingPerkId, perksAccount.id)}
              onClose={() => setPerksAccountId(null)}
              onToggleClaim={handleTogglePerkClaim}
              onOpenPerk={handleOpenPerk}
              onChangeAccountCountry={handleChangeAccountCountry}
              onChangeAccountBrowser={handleChangeAccountBrowser}
              onFetchPreviewPerks={handleFetchPreviewPerks}
              onOpenApiStudio={() => {
                const targetId = perksAccount.id;
                setPerksAccountId(null);
                handleOpenApiKeySetup(targetId);
              }}
              onSaveApiKey={handleSaveAccountApiKey}
              onDeleteApiKey={handleDeleteAccountApiKey}
            />
          </Suspense>
        </LazyChunkBoundary>
      )}

      {setupOpen !== null && (
        <LazyChunkBoundary lang={lang}>
          <Suspense fallback={null}>
            <SetupGuideModal
            open={setupOpen}
            initialTab={settingsTab}
            autoCheckUpdateSeq={autoCheckUpdateSeq}
            lang={lang}
            dark={dark}
            privacy={privacy}
            menuBarMode={data?.menu_bar_mode ?? 'overall'}
            syncIntervalMins={data?.sync_interval_mins ?? 10}
            serviceStatus={data?.service_status ?? []}
            notifications={data?.notifications ?? null}
            autoStart5h={data?.auto_start_5h ?? null}
            autoRedeemBanked={data?.auto_redeem_banked ?? null}
            autoFailoverCodex={data?.auto_failover_codex ?? true}
            updateStatus={updateStatus}
            onUpdateStatusChange={setUpdateStatus}
            onChangeLang={setLang}
            onToggleDark={setDark}
            onTogglePrivacy={setPrivacy}
            onChangeMenuBarMode={handleChangeMenuBarMode}
            onChangeSyncInterval={handleChangeSyncInterval}
            onUpdateNotifications={handleUpdateNotifications}
            onUpdateAutoStart5h={handleUpdateAutoStart5h}
            onUpdateAutoRedeemBanked={handleUpdateAutoRedeemBanked}
            onToggleAutoFailoverCodex={handleToggleAutoFailoverCodex}
            defaultCountry={data?.default_country ?? null}
            resolvedDefaultCountry={data?.resolved_default_country}
            onChangeDefaultCountry={handleChangeDefaultCountry}
            onClose={() => {
              localStorage.setItem('nocap-onboarding-done', '1');
              setSetupOpen(false);
            }}
            onDiscover={handleDiscover}
            onOpenAddAccount={openAddAccount}
              onStatusUpdated={setSetupStatus}
              onToast={showToast}
            />
          </Suspense>
        </LazyChunkBoundary>
      )}

      {confirmDialog && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/45 p-4 backdrop-blur-[2px]"
          onClick={() => !confirmBusy && setConfirmDialog(null)}
        >
          <div
            role="dialog"
            aria-modal="true"
            className="w-full max-w-md rounded-2xl border p-5 shadow-2xl"
            style={{
              backgroundColor: 'var(--surface)',
              borderColor: 'var(--border-strong)',
              color: 'var(--ink)',
            }}
            onClick={(e) => e.stopPropagation()}
          >
            <h3 className="text-sm font-bold">{confirmDialog.title}</h3>
            <p
              className="mt-2 whitespace-pre-line text-xs leading-relaxed"
              style={{ color: 'var(--ink-secondary)' }}
            >
              {confirmDialog.body}
            </p>
            <div className="mt-5 flex items-center justify-end gap-2">
              <button
                type="button"
                disabled={confirmBusy}
                onClick={() => setConfirmDialog(null)}
                className="rounded-lg border px-3 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer disabled:opacity-45"
                style={{
                  backgroundColor: 'var(--surface)',
                  borderColor: 'var(--border-strong)',
                  color: 'var(--ink-secondary)',
                }}
              >
                {lang === 'ko' ? '취소' : 'Cancel'}
              </button>
              <button
                type="button"
                autoFocus
                disabled={confirmBusy}
                onClick={async () => {
                  const action = confirmDialog.onConfirm;
                  setConfirmBusy(true);
                  try {
                    await action();
                    setConfirmDialog(null);
                  } catch (e) {
                    showToast(e instanceof Error ? e.message : lang === 'ko' ? '작업 실패' : 'Action failed');
                  } finally {
                    setConfirmBusy(false);
                  }
                }}
                className="rounded-lg px-3.5 py-1.5 text-xs font-semibold transition hover:opacity-90 cursor-pointer disabled:opacity-50"
                style={
                  confirmDialog.danger
                    ? { backgroundColor: '#dc2626', color: '#ffffff' }
                    : {
                        backgroundColor: 'var(--btn-primary-bg)',
                        color: 'var(--btn-primary-ink)',
                      }
                }
              >
                {confirmBusy
                  ? lang === 'ko'
                    ? '처리 중...'
                    : 'Working...'
                  : confirmDialog.confirmLabel}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
