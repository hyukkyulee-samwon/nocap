import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Check,
  Columns2,
  Copy,
  Download,
  ExternalLink,
  Globe,
  Image as ImageIcon,
  KeyRound,
  Loader2,
  MessageSquare,
  Radar,
  RefreshCw,
  RotateCcw,
  Send,
  ShieldCheck,
  Sparkles,
  Square,
  Terminal,
  Trash2,
  TriangleAlert,
  Zap,
} from 'lucide-react';
import { api } from '../api';
import type { Lang } from '../i18n';
import type {
  ApiCreditBalanceSyncPayload,
  ApiCreditPoolAccount,
  ApiCreditsStatusResponse,
  DashboardResponse,
  InstalledBrowser,
  ProviderKind,
  StudioMessage,
  StudioResultItem,
} from '../types';
import { formatRelativeTime, maskIdentity, providerMeta } from '../utils';
import MarkdownContent from './MarkdownContent';

type StudioMode = 'chat' | 'compare' | 'image';
type ProxySnippetTab = 'apps' | 'cli' | 'sdk' | 'curl';

interface ChatTurn {
  id: string;
  userPrompt: string;
  mode: StudioMode;
  results: StudioResultItem[];
}

const DEFAULT_MODELS: Record<ProviderKind, string[]> = {
  codex: ['gpt-5.4', 'gpt-5.2', 'gpt-5', 'gpt-4.1', 'o4-mini'],
  claude: ['claude-sonnet-4-6', 'claude-opus-4-6', 'claude-sonnet-4-5', 'claude-haiku-4-5'],
  antigravity: ['gemini-2.5-pro', 'gemini-2.5-flash', 'gemini-3-pro-preview'],
};

function fmtUsd(v: number, precise = false): string {
  const n = Object.is(v, -0) || Math.abs(v) < 1e-9 ? 0 : v;
  if (precise) {
    if (n > 0 && n < 0.001) return `$${n.toFixed(5)}`;
    if (n > 0 && n < 1) return `$${n.toFixed(4)}`;
    return `$${n.toFixed(2)}`;
  }
  return `$${n.toLocaleString('en-US', { maximumFractionDigits: n < 10 ? 2 : 0 })}`;
}

function fmtTokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}K`;
  return String(n);
}

export interface ApiStudioViewProps {
  active?: boolean;
  lang: Lang;
  privacy: boolean;
  browsers?: InstalledBrowser[];
  onToast: (message: string) => void;
  onDashboardUpdated: (dashboard: DashboardResponse) => void;
  onOpenSessions?: () => void;
  apiCreditPins?: Partial<Record<ProviderKind, string>>;
  apiPinBusyId?: string | null;
  apiCreditRevision?: number;
  onApiPinChange?: (accountId: string, pinned: boolean) => Promise<boolean>;
  apiKeySetupTarget?: { accountId: string; seq: number } | null;
  onApiKeySetupConsumed?: (seq: number) => void;
}

export default function ApiStudioView({
  active = true,
  lang,
  privacy,
  browsers,
  onToast,
  onDashboardUpdated,
  onOpenSessions,
  apiCreditPins,
  apiPinBusyId,
  apiCreditRevision,
  onApiPinChange,
  apiKeySetupTarget,
  onApiKeySetupConsumed,
}: ApiStudioViewProps) {
  const ko = lang === 'ko';
  const [status, setStatus] = useState<ApiCreditsStatusResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [loadedStatusSeq, setLoadedStatusSeq] = useState(0);
  const [fetchedBrowsers, setFetchedBrowsers] = useState<InstalledBrowser[]>([]);

  // Keychain vault inline form state (per-account isolated maps/sets so concurrent cards never collide)
  const [editingAccountId, setEditingAccountId] = useState<string | null>(null);
  const [keyInputs, setKeyInputs] = useState<Record<string, string>>({});
  const [browserOverrides, setBrowserOverrides] = useState<Record<string, string>>({});
  const [savingBrowserIds, setSavingBrowserIds] = useState<Set<string>>(() => new Set());
  const [verifyBeforeSave, setVerifyBeforeSave] = useState(true);
  const [savingKeyIds, setSavingKeyIds] = useState<Set<string>>(() => new Set());
  const [openingKeyId, setOpeningKeyId] = useState<string | null>(null);
  const [testingKeyId, setTestingKeyId] = useState<string | null>(null);
  const [deletingKeyId, setDeletingKeyId] = useState<string | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [resettingKeyId, setResettingKeyId] = useState<string | null>(null);
  const [discoveringKeys, setDiscoveringKeys] = useState(false);
  const [keyErrors, setKeyErrors] = useState<Record<string, string>>({});
  const [syncingBalanceIds, setSyncingBalanceIds] = useState<Set<string>>(() => new Set());
  const [syncingAllBalances, setSyncingAllBalances] = useState(false);
  const [adminKeyOpenId, setAdminKeyOpenId] = useState<string | null>(null);
  const [adminKeyInputs, setAdminKeyInputs] = useState<Record<string, string>>({});
  const [savingAdminKeyId, setSavingAdminKeyId] = useState<string | null>(null);
  const [deletingAdminKeyId, setDeletingAdminKeyId] = useState<string | null>(null);
  const [adminKeyErrors, setAdminKeyErrors] = useState<Record<string, string>>({});
  const [localPinBusyIds, setLocalPinBusyIds] = useState<Set<string>>(() => new Set());
  const accountCardRefs = useRef(new Map<string, HTMLDivElement>());
  const keyInputRefs = useRef(new Map<string, HTMLInputElement>());
  const consumedKeySetupSeq = useRef<number | null>(null);

  // Runner state
  const [mode, setMode] = useState<StudioMode>('chat');
  const [selectedRoute, setSelectedRoute] = useState<string>('auto');
  const [selectedModel, setSelectedModel] = useState<string>('');
  const [webSearch, setWebSearch] = useState(false);
  const [showSystem, setShowSystem] = useState(false);
  const [systemPrompt, setSystemPrompt] = useState('');
  const [compareProviders, setCompareProviders] = useState<ProviderKind[]>([
    'codex',
    'claude',
    'antigravity',
  ]);
  const [imageSize, setImageSize] = useState<'1024x1024' | '1536x1024' | '1024x1536'>('1024x1024');
  const [imageQuality, setImageQuality] = useState<'low' | 'medium' | 'high'>('medium');
  const [prompt, setPrompt] = useState('');
  const [running, setRunning] = useState(false);
  const [turns, setTurns] = useState<ChatTurn[]>([]);

  // Proxy snippets & copy feedback
  const [snippetTab, setSnippetTab] = useState<ProxySnippetTab>('apps');
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const copyTimer = useRef<number | null>(null);
  const confirmTimer = useRef<number | null>(null);
  const onToastRef = useRef(onToast);
  onToastRef.current = onToast;
  const privacyRef = useRef(privacy);
  privacyRef.current = privacy;
  const koRef = useRef(ko);
  koRef.current = ko;
  const statusSeqRef = useRef(0);
  const activationStatusSeqRef = useRef(0);
  const browserSeqRef = useRef<Map<string, number>>(new Map());
  const runningRef = useRef(false);
  const abortRef = useRef<AbortController | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const transcriptEndRef = useRef<HTMLDivElement | null>(null);

  const safeErr = useCallback(
    (e: unknown, fallbackKo: string, fallbackEn: string) => {
      if (!privacyRef.current && e instanceof Error && e.message) return e.message;
      return koRef.current ? fallbackKo : fallbackEn;
    },
    [],
  );

  const applyStatus = useCallback((next: ApiCreditsStatusResponse) => {
    statusSeqRef.current += 1;
    setStatus(next);
    setLoadError(null);
    setLoading(false);
    setRefreshing(false);
  }, []);

  const loadStatus = useCallback(async (quiet = false) => {
    const seq = ++statusSeqRef.current;
    if (!quiet) setLoading(true);
    else setRefreshing(true);
    try {
      const next = await api.getApiCreditsStatus();
      if (seq === statusSeqRef.current) {
        setStatus(next);
        setLoadedStatusSeq(seq);
        setLoadError(null);
      }
    } catch (e) {
      const msg = safeErr(
        e,
        'API 크레딧 상태를 불러오지 못했습니다.',
        'Failed to load API credit status.',
      );
      if (!quiet && seq === statusSeqRef.current) setLoadError(msg);
      onToastRef.current(msg);
    } finally {
      if (seq === statusSeqRef.current) {
        setLoading(false);
        setRefreshing(false);
      }
    }
  }, [safeErr]);

  useEffect(() => {
    void loadStatus(false);
  }, [loadStatus]);

  useEffect(() => () => {
    if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
    if (confirmTimer.current !== null) window.clearTimeout(confirmTimer.current);
    abortRef.current?.abort();
  }, []);

  // Refresh on pin/credit revisions and keep KPIs & the recent call ledger fresh while visible.
  useEffect(() => {
    if (!active) return;
    activationStatusSeqRef.current = statusSeqRef.current + 1;
    void loadStatus(true);
    const poll = window.setInterval(() => {
      if (!document.hidden) void loadStatus(true);
    }, 30_000);
    const onVis = () => {
      if (!document.hidden) void loadStatus(true);
    };
    document.addEventListener('visibilitychange', onVis);
    return () => {
      window.clearInterval(poll);
      document.removeEventListener('visibilitychange', onVis);
    };
  }, [active, apiCreditRevision, loadStatus]);

  // Listen for native WKWebView console balance sync completions
  useEffect(() => {
    const onWebBalanceSynced = (ev: Event) => {
      const detail = (ev as CustomEvent<ApiCreditBalanceSyncPayload>).detail;
      if (detail?.account_id) {
        setSyncingBalanceIds((prev) => {
          if (!prev.has(detail.account_id!)) return prev;
          const next = new Set(prev);
          next.delete(detail.account_id!);
          return next;
        });
      }
      if (detail?.status === 'matched') {
        void loadStatus(true);
        const rem = typeof detail.remaining_usd === 'number' ? fmtUsd(detail.remaining_usd, true) : '';
        onToastRef.current(
          koRef.current
            ? `실제 API 크레딧 잔액을 동기화했습니다${rem ? ` (${rem} 남음)` : ''}. 이후 30분마다 자동 갱신됩니다.`
            : `Synced live API credit balance${rem ? ` (${rem} left)` : ''}. Auto-refreshes every 30m.`,
        );
      } else if (detail?.status === 'email_mismatch') {
        onToastRef.current(
          koRef.current
            ? '다른 계정으로 로그인되어 잔액 동기화를 건너뛰었습니다.'
            : 'Logged into a different account — skipped balance sync.',
        );
      }
    };
    window.addEventListener('nocap-api-credit-balance-synced', onWebBalanceSynced);
    return () => window.removeEventListener('nocap-api-credit-balance-synced', onWebBalanceSynced);
  }, [loadStatus]);

  useEffect(() => {
    if (!active || !status || !apiKeySetupTarget) return;
    const { accountId, seq } = apiKeySetupTarget;
    if (consumedKeySetupSeq.current === seq) return;

    const card = accountCardRefs.current.get(accountId);
    if (!card && loadedStatusSeq < activationStatusSeqRef.current) return;

    consumedKeySetupSeq.current = seq;
    if (card) {
      card.scrollIntoView({ behavior: 'smooth', block: 'center' });
      keyInputRefs.current.get(accountId)?.focus({ preventScroll: true });
    }
    onApiKeySetupConsumed?.(seq);
  }, [active, status, loadedStatusSeq, apiKeySetupTarget, onApiKeySetupConsumed]);

  // Fallback fetch of installed browsers if parent did not supply them yet.
  useEffect(() => {
    if (browsers && browsers.length > 0) return;
    api
      .getBrowsers()
      .then(setFetchedBrowsers)
      .catch(() => {});
  }, [browsers]);

  const installedBrowsers = useMemo(() => {
    const list = browsers && browsers.length > 0 ? browsers : fetchedBrowsers;
    return list.filter((b) => b.installed);
  }, [browsers, fetchedBrowsers]);

  // Purge stale plaintext drafts, overrides, and errors for removed/disabled accounts.
  useEffect(() => {
    if (!status) return;
    const activeIds = new Set(status.accounts.map((a) => a.account_id));
    const keyedIds = new Set(status.accounts.filter((a) => a.has_key).map((a) => a.account_id));
    setKeyInputs((prev) => {
      let changed = false;
      const next: Record<string, string> = {};
      for (const [id, val] of Object.entries(prev)) {
        if (activeIds.has(id) && (!keyedIds.has(id) || editingAccountId === id)) {
          next[id] = val;
        } else {
          changed = true;
        }
      }
      return changed ? next : prev;
    });
    setBrowserOverrides((prev) => {
      let changed = false;
      const next: Record<string, string> = {};
      for (const [id, val] of Object.entries(prev)) {
        if (activeIds.has(id)) next[id] = val;
        else changed = true;
      }
      return changed ? next : prev;
    });
    setKeyErrors((prev) => {
      let changed = false;
      const next: Record<string, string> = {};
      for (const [id, val] of Object.entries(prev)) {
        if (activeIds.has(id)) next[id] = val;
        else changed = true;
      }
      return changed ? next : prev;
    });
  }, [status, editingAccountId]);

  // Scroll transcript to latest turn cleanly.
  useEffect(() => {
    if (turns.length > 0) {
      transcriptEndRef.current?.scrollIntoView({ behavior: 'smooth', block: 'end' });
    }
  }, [turns.length]);

  const copyText = async (id: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedId(id);
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
      copyTimer.current = window.setTimeout(() => setCopiedId(null), 1800);
    } catch {
      onToastRef.current(ko ? '클립보드 복사에 실패했습니다.' : 'Clipboard copy failed.');
    }
  };

  const accounts = status?.accounts ?? [];
  const readyAccounts = useMemo(
    () => accounts.filter((a) => a.has_key && !a.exhausted && !a.over_allowance && a.monthly_allowance_usd > 0),
    [accounts],
  );
  const hasCodexReady = useMemo(
    () => readyAccounts.some((a) => a.provider === 'codex'),
    [readyAccounts],
  );
  const activeCompareProviders = useMemo(
    () => compareProviders.filter((p) => readyAccounts.some((a) => a.provider === p)),
    [compareProviders, readyAccounts],
  );

  // Auto-reset stale selectedRoute whenever a chosen account or provider becomes unavailable.
  useEffect(() => {
    if (selectedRoute === 'auto') return;
    const valid = selectedRoute.startsWith('provider:')
      ? readyAccounts.some((a) => `provider:${a.provider}` === selectedRoute)
      : readyAccounts.some((a) => a.account_id === selectedRoute);
    if (!valid) {
      setSelectedRoute('auto');
      onToastRef.current(
        ko
          ? '선택했던 계정을 사용할 수 없어 자동 라우팅으로 전환했습니다.'
          : 'Selected route unavailable — switched back to Auto.',
      );
    }
  }, [readyAccounts, selectedRoute, ko]);

  // Derive active provider & available models for the chat dropdown
  const activeChatProvider: ProviderKind | null = useMemo(() => {
    if (selectedRoute === 'auto') return readyAccounts[0]?.provider ?? null;
    if (selectedRoute.startsWith('provider:')) {
      const p = selectedRoute.slice('provider:'.length);
      if (p === 'codex' || p === 'claude' || p === 'antigravity') return p;
      return null;
    }
    return readyAccounts.find((a) => a.account_id === selectedRoute)?.provider ?? null;
  }, [selectedRoute, readyAccounts]);

  const modelChoices = useMemo(() => {
    if (!activeChatProvider) return [];
    const verified = new Set<string>();
    for (const a of readyAccounts) {
      if (a.provider === activeChatProvider) {
        for (const m of a.verified_models) verified.add(m);
      }
    }
    const merged = [...verified];
    for (const d of DEFAULT_MODELS[activeChatProvider]) {
      if (!verified.has(d)) merged.push(d);
    }
    return merged.slice(0, 20);
  }, [activeChatProvider, readyAccounts]);

  // Keep selectedModel aligned when switching route/provider
  useEffect(() => {
    if (selectedModel && !modelChoices.includes(selectedModel)) {
      setSelectedModel('');
    }
  }, [modelChoices, selectedModel]);

  const clearKeyError = (accountId: string) => {
    setKeyErrors((prev) => {
      if (!(accountId in prev)) return prev;
      const copy = { ...prev };
      delete copy[accountId];
      return copy;
    });
  };

  const handleSaveKey = async (acc: ApiCreditPoolAccount, verify: boolean) => {
    if (savingKeyIds.has(acc.account_id)) return;
    const trimmed = (keyInputs[acc.account_id] ?? '').trim();
    if (!trimmed) {
      setKeyErrors((prev) => ({
        ...prev,
        [acc.account_id]: ko ? 'API 키를 붙여넣어 주세요.' : 'Please paste an API key.',
      }));
      return;
    }
    setSavingKeyIds((prev) => new Set(prev).add(acc.account_id));
    clearKeyError(acc.account_id);
    try {
      const res = await api.saveAccountApiKey(acc.account_id, trimmed, verify, lang);
      applyStatus(res.status);
      onDashboardUpdated(res.dashboard);
      setKeyInputs((prev) => {
        const next = { ...prev };
        delete next[acc.account_id];
        return next;
      });
      setEditingAccountId((cur) => (cur === acc.account_id ? null : cur));
      const hintPart = !privacyRef.current && res.key_hint ? ` (${res.key_hint})` : '';
      onToastRef.current(
        verify
          ? ko
            ? `macOS Keychain에 저장했습니다${hintPart} · 모델 ${res.verified_models.length}개 확인`
            : `Saved to macOS Keychain${hintPart} · ${res.verified_models.length} models verified`
          : ko
            ? `macOS Keychain에 저장했습니다${hintPart} (검증 생략)`
            : `Saved to macOS Keychain${hintPart} (unverified)`,
      );
    } catch (e) {
      setKeyErrors((prev) => ({
        ...prev,
        [acc.account_id]: safeErr(
          e,
          'API 키 저장/검증에 실패했습니다.',
          'Failed to save/verify API key.',
        ),
      }));
    } finally {
      setSavingKeyIds((prev) => {
        if (!prev.has(acc.account_id)) return prev;
        const copy = new Set(prev);
        copy.delete(acc.account_id);
        return copy;
      });
    }
  };

  const handleApiPinChange = async (accountId: string, pinned: boolean) => {
    if (!onApiPinChange) {
      setLocalPinBusyIds((prev) => new Set(prev).add(accountId));
    }
    try {
      if (onApiPinChange) {
        await onApiPinChange(accountId, pinned);
        return;
      }
      const res = await api.setApiCreditPin(accountId, pinned, lang);
      if (!res.ok) throw new Error();
      onDashboardUpdated(res.dashboard);
      await loadStatus(true);
    } catch (e) {
      onToastRef.current(safeErr(e, 'API 우선순위를 변경하지 못했습니다.', 'Failed to change API priority.'));
    } finally {
      if (!onApiPinChange) {
        setLocalPinBusyIds((prev) => {
          const next = new Set(prev);
          next.delete(accountId);
          return next;
        });
      }
    }
  };

  const handleTestKey = async (acc: ApiCreditPoolAccount) => {
    setTestingKeyId(acc.account_id);
    try {
      const res = await api.testAccountApiKey(acc.account_id, lang);
      applyStatus(res.status);
      onDashboardUpdated(res.dashboard);
      onToastRef.current(
        ko
          ? `연결 정상 · 사용 가능 모델 ${res.verified_models.length}개`
          : `Key verified · ${res.verified_models.length} models available`,
      );
    } catch (e) {
      onToastRef.current(safeErr(e, '키 검증에 실패했습니다.', 'Key verification failed.'));
      void loadStatus(true);
    } finally {
      setTestingKeyId(null);
    }
  };

  const handleDeleteKey = async (acc: ApiCreditPoolAccount) => {
    if (confirmDeleteId !== acc.account_id) {
      setConfirmDeleteId(acc.account_id);
      if (confirmTimer.current !== null) window.clearTimeout(confirmTimer.current);
      confirmTimer.current = window.setTimeout(() => setConfirmDeleteId(null), 3500);
      return;
    }
    setConfirmDeleteId(null);
    setDeletingKeyId(acc.account_id);
    try {
      const res = await api.deleteAccountApiKey(acc.account_id, lang);
      applyStatus(res.status);
      onDashboardUpdated(res.dashboard);
      onToastRef.current(
        ko ? 'macOS Keychain에서 API 키를 삭제했습니다.' : 'Removed API key from macOS Keychain.',
      );
    } catch (e) {
      onToastRef.current(safeErr(e, '키 삭제 실패', 'Delete failed'));
      void loadStatus(true);
    } finally {
      setDeletingKeyId(null);
    }
  };

  const handleResetExhausted = async (acc: ApiCreditPoolAccount) => {
    if (resettingKeyId === acc.account_id) return;
    setResettingKeyId(acc.account_id);
    try {
      const res = await api.resetAccountApiKeyExhausted(acc.account_id, lang);
      applyStatus(res.status);
      onDashboardUpdated(res.dashboard);
      onToastRef.current(ko ? '소진 상태를 해제했습니다.' : 'Cleared exhausted flag.');
    } catch (e) {
      onToastRef.current(safeErr(e, '초기화 실패', 'Reset failed'));
      void loadStatus(true);
    } finally {
      setResettingKeyId(null);
    }
  };

  const handleDiscoverLocalKeys = async () => {
    if (discoveringKeys) return;
    setDiscoveringKeys(true);
    try {
      const res = await api.discoverLocalApiKeys(lang);
      applyStatus(res.status);
      onDashboardUpdated(res.dashboard);
      if (res.imported > 0) {
        onToastRef.current(
          ko
            ? `로컬 환경에서 API 키 ${res.imported}개를 감지해 Keychain에 등록했습니다.`
            : `Imported ${res.imported} local API key(s) into Keychain.`,
        );
      } else if (res.skipped_ambiguous > 0) {
        onToastRef.current(
          ko
            ? '로컬 API 키를 찾았지만 같은 서비스 계정이 여러 개이거나 후보가 중복되어 자동 매칭을 건너뛰었습니다. 아래 해당 계정 카드에 직접 붙여넣어 주세요.'
            : 'Found local key(s), but multiple accounts or candidates exist — paste directly on the matching card below.',
        );
      } else if (res.scanned_candidates > 0) {
        onToastRef.current(
          ko
            ? `로컬에서 후보 키 ${res.scanned_candidates}개를 확인했지만 이미 등록되었거나 검증에 실패했습니다.`
            : `Checked ${res.scanned_candidates} local candidate key(s), but they are already linked or failed verification.`,
        );
      } else {
        onToastRef.current(
          ko
            ? '로컬 환경에 저장된 API 키가 없습니다 — 아래 카드에서 브라우저를 골라 발급 후 붙여넣어 주세요.'
            : 'No local API keys found — pick the account’s browser below, open, and paste.',
        );
      }
    } catch (e) {
      onToastRef.current(
        safeErr(e, '로컬 API 키 자동 감지에 실패했습니다.', 'Local API key discovery failed.'),
      );
    } finally {
      setDiscoveringKeys(false);
    }
  };

  const canNativeWebBalanceSync =
    typeof window !== 'undefined' &&
    Boolean(window.__nocapNativeApiCreditBalance && window.webkit?.messageHandlers?.nocapApiCreditBalance);

  const handleRefreshAllCredits = async () => {
    if (refreshing || syncingAllBalances) return;
    const hasAnyAdminKey = accounts.some((a) => a.has_admin_key);
    if (!hasAnyAdminKey) {
      void loadStatus(true);
      return;
    }
    setSyncingAllBalances(true);
    setRefreshing(true);
    try {
      const res = await api.syncAllApiCredits(lang);
      applyStatus(res.status);
      onDashboardUpdated(res.dashboard);
      onToastRef.current(
        ko
          ? `Admin API 실사용액 ${res.synced}개 동기화 완료${res.errors > 0 ? ` (실패 ${res.errors}개)` : ''}.`
          : `Synced ${res.synced} Admin API account(s)${res.errors > 0 ? ` (${res.errors} failed)` : ''}.`,
      );
    } catch (e) {
      onToastRef.current(safeErr(e, '잔액 새로고침 실패', 'Balance refresh failed'));
      void loadStatus(true);
    } finally {
      setSyncingAllBalances(false);
      setRefreshing(false);
    }
  };

  const handleSyncAccountAdminCosts = async (acc: ApiCreditPoolAccount) => {
    if (syncingBalanceIds.has(acc.account_id)) return;
    setSyncingBalanceIds((prev) => new Set(prev).add(acc.account_id));
    try {
      const res = await api.syncAccountApiCredits(acc.account_id, lang);
      applyStatus(res.status);
      onDashboardUpdated(res.dashboard);
      onToastRef.current(
        ko
          ? `공식 Costs API 동기화 완료 (이번 주기 실사용 ${fmtUsd(res.live_spent_usd, true)}).`
          : `Synced official Costs API (${fmtUsd(res.live_spent_usd, true)} spent this cycle).`,
      );
    } catch (e) {
      onToastRef.current(safeErr(e, 'Admin API 동기화 실패', 'Admin API sync failed'));
      void loadStatus(true);
    } finally {
      setSyncingBalanceIds((prev) => {
        const next = new Set(prev);
        next.delete(acc.account_id);
        return next;
      });
    }
  };

  const handleWebConsoleBalanceSync = (acc: ApiCreditPoolAccount) => {
    const handler = window.webkit?.messageHandlers?.nocapApiCreditBalance;
    if (canNativeWebBalanceSync && handler) {
      setSyncingBalanceIds((prev) => new Set(prev).add(acc.account_id));
      handler.postMessage({
        accountId: acc.account_id,
        provider: acc.provider,
        email: acc.email ?? null,
        interactive: true,
      });
      return;
    }
    if (acc.balance_url) {
      window.open(acc.balance_url, '_blank', 'noopener,noreferrer');
    }
  };

  const handleSaveAdminKey = async (acc: ApiCreditPoolAccount) => {
    const raw = (adminKeyInputs[acc.account_id] ?? '').trim();
    if (!raw || savingAdminKeyId === acc.account_id) return;
    setSavingAdminKeyId(acc.account_id);
    setAdminKeyErrors((prev) => {
      const next = { ...prev };
      delete next[acc.account_id];
      return next;
    });
    try {
      const res = await api.saveAccountAdminApiKey(acc.account_id, raw, lang);
      applyStatus(res.status);
      onDashboardUpdated(res.dashboard);
      setAdminKeyInputs((prev) => {
        const next = { ...prev };
        delete next[acc.account_id];
        return next;
      });
      setAdminKeyOpenId(null);
      onToastRef.current(
        ko
          ? `Admin 키를 Keychain에 저장하고 실사용액(${fmtUsd(res.live_spent_usd, true)})을 동기화했습니다. 앞으로 쿼터와 함께 자동 갱신됩니다.`
          : `Saved Admin key to Keychain & synced spend (${fmtUsd(res.live_spent_usd, true)}). Auto-refreshes with quotas.`,
      );
    } catch (e) {
      const msg = safeErr(e, 'Admin 키 검증/저장 실패', 'Failed to verify or save Admin key');
      setAdminKeyErrors((prev) => ({ ...prev, [acc.account_id]: msg }));
    } finally {
      setSavingAdminKeyId(null);
    }
  };

  const handleDeleteAdminKey = async (acc: ApiCreditPoolAccount) => {
    if (deletingAdminKeyId === acc.account_id) return;
    setDeletingAdminKeyId(acc.account_id);
    try {
      const res = await api.deleteAccountAdminApiKey(acc.account_id, lang);
      applyStatus(res.status);
      onDashboardUpdated(res.dashboard);
      onToastRef.current(ko ? 'Admin 키를 Keychain에서 삭제했습니다.' : 'Removed Admin key from Keychain.');
    } catch (e) {
      onToastRef.current(safeErr(e, 'Admin 키 삭제 실패', 'Failed to remove Admin key'));
    } finally {
      setDeletingAdminKeyId(null);
    }
  };

  const handleSelectBrowser = async (acc: ApiCreditPoolAccount, nextBrowser: string) => {
    const prevOverride = browserOverrides[acc.account_id];
    const seq = (browserSeqRef.current.get(acc.account_id) ?? 0) + 1;
    browserSeqRef.current.set(acc.account_id, seq);
    setBrowserOverrides((prev) => ({ ...prev, [acc.account_id]: nextBrowser }));
    setSavingBrowserIds((prev) => new Set(prev).add(acc.account_id));
    try {
      await api.patchAccount(acc.account_id, { preferred_browser: nextBrowser || 'default' });
    } catch (e) {
      if (browserSeqRef.current.get(acc.account_id) === seq) {
        setBrowserOverrides((prev) => {
          const copy = { ...prev };
          if (prevOverride === undefined) delete copy[acc.account_id];
          else copy[acc.account_id] = prevOverride;
          return copy;
        });
        setSavingBrowserIds((prev) => {
          if (!prev.has(acc.account_id)) return prev;
          const copy = new Set(prev);
          copy.delete(acc.account_id);
          return copy;
        });
      }
      onToastRef.current(
        safeErr(e, '브라우저 설정 저장에 실패했습니다.', 'Failed to save browser preference.'),
      );
      return;
    }
    try {
      const [nextStatus, dash] = await Promise.all([
        api.getApiCreditsStatus(),
        api.getDashboard(lang),
      ]);
      if (browserSeqRef.current.get(acc.account_id) === seq) {
        applyStatus(nextStatus);
        onDashboardUpdated(dash);
        setBrowserOverrides((prev) => {
          if (!(acc.account_id in prev)) return prev;
          const copy = { ...prev };
          delete copy[acc.account_id];
          return copy;
        });
      }
    } catch {
      // PATCH already persisted on the server; keep optimistic value until the next poll syncs.
    } finally {
      if (browserSeqRef.current.get(acc.account_id) === seq) {
        setSavingBrowserIds((prev) => {
          if (!prev.has(acc.account_id)) return prev;
          const copy = new Set(prev);
          copy.delete(acc.account_id);
          return copy;
        });
      }
    }
  };

  const handleOpenKeyPage = async (acc: ApiCreditPoolAccount) => {
    if (openingKeyId === acc.account_id) return;
    // Omit browser when there is no unsynced local override so server-side preferred_browser is authoritative.
    const browser = browserOverrides[acc.account_id];
    setOpeningKeyId(acc.account_id);
    try {
      const res = await api.openAccountApiKeysPage(acc.account_id, browser);
      onToastRef.current(
        ko
          ? `${res.browser}에서 발급 페이지를 열었습니다 — 생성한 키를 해당 카드에 붙여넣어 주세요.`
          : `Opened in ${res.browser} — copy the new key and paste it into this card.`,
      );
    } catch (e) {
      onToastRef.current(
        safeErr(e, '브라우저를 열지 못했습니다.', 'Failed to open browser.'),
      );
    } finally {
      setOpeningKeyId(null);
    }
  };

  // Safe image download that works inside WKWebView without navigating away from the app.
  const handleDownloadImage = async (src: string, turnId: string, idx: number) => {
    try {
      const resp = await fetch(src);
      const blob = await resp.blob();
      const ext = blob.type.includes('jpeg') ? 'jpg' : blob.type.includes('webp') ? 'webp' : 'png';
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = `nocap-${turnId.slice(0, 8)}-${idx + 1}.${ext}`;
      document.body.appendChild(a);
      a.click();
      a.remove();
      window.setTimeout(() => URL.revokeObjectURL(url), 5000);
    } catch {
      onToastRef.current(ko ? '이미지 다운로드에 실패했습니다.' : 'Image download failed.');
    }
  };

  const handleRun = async (overridePrompt?: string) => {
    const text = (overridePrompt ?? prompt).trim();
    if (!text || runningRef.current) return;
    if (mode === 'image' && !hasCodexReady) {
      onToastRef.current(
        ko ? '이미지 생성은 OpenAI API 키가 필요합니다.' : 'Image generation requires an OpenAI API key.',
      );
      return;
    }
    if (mode === 'compare' && activeCompareProviders.length === 0) {
      onToastRef.current(
        ko ? '비교할 서비스를 1개 이상 선택해 주세요.' : 'Select at least one ready provider to compare.',
      );
      return;
    }
    runningRef.current = true;
    setRunning(true);
    const controller = new AbortController();
    abortRef.current = controller;
    try {
      // Carry up to last 20 valid non-empty chat turns so context & Anthropic non-empty rules hold.
      const priorMessages: StudioMessage[] =
        mode === 'chat'
          ? turns
              .filter(
                (t) =>
                  t.mode === 'chat' &&
                  t.results[0] &&
                  !t.results[0].error &&
                  t.results[0].text.trim().length > 0,
              )
              .slice(-20)
              .flatMap((t) => [
                { role: 'user' as const, content: t.userPrompt },
                { role: 'assistant' as const, content: t.results[0].text },
              ])
          : [];
      const messages: StudioMessage[] = [...priorMessages, { role: 'user', content: text }];

      let provider: ProviderKind | undefined;
      let account_id: string | undefined;
      if (mode === 'chat') {
        if (selectedRoute.startsWith('provider:')) {
          const p = selectedRoute.slice('provider:'.length);
          if (p === 'codex' || p === 'claude' || p === 'antigravity') provider = p;
        } else if (selectedRoute !== 'auto') {
          account_id = selectedRoute;
        }
      } else if (mode === 'image') {
        provider = 'codex';
        if (selectedRoute !== 'auto' && !selectedRoute.startsWith('provider:')) {
          const picked = readyAccounts.find((a) => a.account_id === selectedRoute);
          if (picked?.provider === 'codex') account_id = picked.account_id;
        }
      }

      const targets =
        mode === 'compare' ? activeCompareProviders.map((p) => ({ provider: p })) : undefined;

      const res = await api.runApiStudio(
        {
          mode,
          provider,
          account_id,
          // Never leak a chat model selection into Compare or Image modes!
          model: mode === 'chat' ? selectedModel || undefined : undefined,
          system: showSystem && systemPrompt.trim() ? systemPrompt.trim() : undefined,
          messages,
          web_search: mode !== 'image' ? webSearch : undefined,
          image_size: mode === 'image' ? imageSize : undefined,
          image_quality: mode === 'image' ? imageQuality : undefined,
          targets,
        },
        controller.signal,
      );
      applyStatus(res.status);
      setTurns((prev) => [
        ...prev,
        { id: crypto.randomUUID?.() ?? String(Date.now()), userPrompt: text, mode, results: res.results },
      ]);
      if (!overridePrompt) setPrompt('');
    } catch (e) {
      if (controller.signal.aborted) {
        onToastRef.current(ko ? '실행을 중단했습니다.' : 'Request cancelled.');
      } else {
        onToastRef.current(safeErr(e, 'API 실행에 실패했습니다.', 'API request failed.'));
      }
    } finally {
      abortRef.current = null;
      runningRef.current = false;
      setRunning(false);
      window.setTimeout(() => textareaRef.current?.focus(), 0);
    }
  };

  const openaiProxyUrl = status?.proxy_openai_base_url ?? 'http://127.0.0.1:4747/v1';
  const anthropicProxyUrl = status?.proxy_anthropic_base_url ?? 'http://127.0.0.1:4747/v1/anthropic';
  const proxyTokenDisplay = privacy
    ? 'nocap_local_••••••••'
    : (status?.proxy_token ?? '<run: nocap api env>');
  const proxyTokenActual = status?.proxy_token ?? '';

  const proxySnippets: Record<ProxySnippetTab, { title: string; code: string; copyCode: string }> = (() => {
    const mk = (tok: string) => ({
      apps: {
        title: ko
          ? 'Cline/Roo · OpenClaw · n8n (로컬 OpenAI 호환 · Cursor는 원격 터널 필요)'
          : 'Cline/Roo · OpenClaw · n8n (local OpenAI-compatible · Cursor requires tunnel)',
        code: ko
          ? `Base URL: ${openaiProxyUrl}
API Key:  ${tok}

# 모델 이름에 따라 자동 라우팅 + 한도 소진 시 다음 무료 크레딧 계정으로 무중단 페일오버:
#   gpt-5.4 / o4-mini     → OpenAI 무료 크레딧 (만료 임박 순)
#   gemini-2.5-pro        → Google Cloud 무료 크레딧
#   claude-sonnet-4-6     → Claude 무료 크레딧 (스트리밍 포함)`
          : `Base URL: ${openaiProxyUrl}
API Key:  ${tok}

# Auto-routes by model name + fails over to next soonest-expiring free credit account:
#   gpt-5.4 / o4-mini     -> OpenAI free credits (soonest expiry first)
#   gemini-2.5-pro        -> Google Cloud free credits
#   claude-sonnet-4-6     -> Claude free credits (streaming supported)`,
      },
      cli: {
        title: ko
          ? '터미널 1줄 연결 (실제 API 키를 셸 기록에 남기지 않음)'
          : 'One-line shell setup (keeps real keys out of shell history)',
        code: ko
          ? `eval "$(nocap api env)"
nocap api status

# 이후 실행하는 OpenAI / Anthropic SDK·스크립트가 로컬 토큰으로 nocap 프록시를 경유합니다.
# ※ ANTHROPIC_BASE_URL 설정 시 같은 셸의 claude CLI도 프록시를 경유합니다.`
          : `eval "$(nocap api env)"
nocap api status

# OpenAI & Anthropic SDKs/scripts in this shell now authenticate to nocap's local proxy.
# Note: ANTHROPIC_BASE_URL also routes standalone claude CLI calls in the same shell.`,
      },
      sdk: {
        title: 'Python / TypeScript SDK',
        code: ko
          ? `# Python (openai)
from openai import OpenAI

client = OpenAI(base_url="${openaiProxyUrl}", api_key="${tok}")
res = client.responses.create(model="gpt-5.4", input="오늘 작업 우선순위 정리해줘")
print(res.output_text)

# Node / TypeScript (openai)
import OpenAI from "openai";
const client = new OpenAI({ baseURL: "${openaiProxyUrl}", apiKey: "${tok}" });`
          : `# Python (openai)
from openai import OpenAI

client = OpenAI(base_url="${openaiProxyUrl}", api_key="${tok}")
res = client.responses.create(model="gpt-5.4", input="Prioritize my tasks today")
print(res.output_text)

# Node / TypeScript (openai)
import OpenAI from "openai";
const client = new OpenAI({ baseURL: "${openaiProxyUrl}", apiKey: "${tok}" });`,
      },
      curl: {
        title: 'curl (OpenAI Responses / Anthropic Messages)',
        code: ko
          ? `# OpenAI Responses API (만료 임박 Pro 크레딧 우선)
curl ${openaiProxyUrl}/responses \\
  -H "Authorization: Bearer ${tok}" \\
  -H "Content-Type: application/json" \\
  -d '{"model":"gpt-5.4","input":"hello"}'

# Claude Messages API (만료 임박 Max/Ultra 크레딧 우선)
curl ${anthropicProxyUrl}/v1/messages \\
  -H "x-api-key: ${tok}" \\
  -H "anthropic-version: 2023-06-01" \\
  -H "Content-Type: application/json" \\
  -d '{"model":"claude-sonnet-4-6","max_tokens":1024,"messages":[{"role":"user","content":"hello"}]}'`
          : `# OpenAI Responses API (soonest-expiring Pro credits first)
curl ${openaiProxyUrl}/responses \\
  -H "Authorization: Bearer ${tok}" \\
  -H "Content-Type: application/json" \\
  -d '{"model":"gpt-5.4","input":"hello"}'

# Claude Messages API (soonest-expiring Max/Ultra credits first)
curl ${anthropicProxyUrl}/v1/messages \\
  -H "x-api-key: ${tok}" \\
  -H "anthropic-version: 2023-06-01" \\
  -H "Content-Type: application/json" \\
  -d '{"model":"claude-sonnet-4-6","max_tokens":1024,"messages":[{"role":"user","content":"hello"}]}'`,
      },
    });
    const shown = mk(proxyTokenDisplay);
    const actual = mk(proxyTokenActual || proxyTokenDisplay);
    return {
      apps: { ...shown.apps, copyCode: actual.apps.code },
      cli: { ...shown.cli, copyCode: actual.cli.code },
      sdk: { ...shown.sdk, copyCode: actual.sdk.code },
      curl: { ...shown.curl, copyCode: actual.curl.code },
    };
  })();

  const quickPrompts = useMemo(
    () =>
      mode === 'image'
        ? [
            ko
              ? '다크 모드 macOS 메뉴바 앱을 위한 미니멀한 아이소메트릭 에너지 크리스탈 아이콘'
              : 'Minimal isometric energy crystal icon for a dark-mode macOS app',
            ko
              ? '서울 야경을 배경으로 한 깔끔한 미래형 개발자 데스크 셋업 일러스트'
              : 'Clean futuristic developer desk setup overlooking Seoul night skyline',
          ]
        : [
            ko
              ? '지금 바로 실무에서 쓰기 좋은 AI 에이전트 자동화 아이디어 3가지를 ROI 순으로 정리해줘'
              : 'Rank 3 high-ROI AI agent automations I can ship this week',
            ko
              ? 'OpenAI Responses API, Claude Agent SDK, Gemini API의 강점과 최적 조합 아키텍처를 비교해줘'
              : 'Compare strengths of OpenAI Responses API, Claude Agent SDK, and Gemini API',
          ],
    [mode, ko],
  );

  const okPill = {
    backgroundColor: 'var(--ok-bg)',
    borderColor: 'var(--ok-border)',
    color: 'var(--ok-ink)',
  };
  const warnPill = {
    backgroundColor: 'var(--warn-bg)',
    borderColor: 'var(--warn-border)',
    color: 'var(--warn-ink)',
  };

  return (
    <main className="mx-auto max-w-[1320px] space-y-5 px-4 pb-16 pt-5 sm:px-6">
      {/* ── Top Summary Banner ─────────────────────────────────────── */}
      <section className="bento-card p-4 sm:p-5">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div>
            <div className="flex items-center gap-2">
              <Sparkles className="h-4 w-4" style={{ color: 'var(--ink)' }} aria-hidden />
              <h1 className="text-base font-semibold tracking-tight">
                {ko ? 'API 크레딧 스튜디오 · 로컬 자동 로테이션' : 'API Credit Studio · Local Auto-Router'}
              </h1>
              <span
                className="inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[10.5px] font-semibold"
                style={okPill}
              >
                <ShieldCheck className="h-3 w-3" aria-hidden />
                macOS Keychain
              </span>
            </div>
            <p className="mt-1 text-xs" style={{ color: 'var(--ink-secondary)' }}>
              {ko
                ? '만료 임박한 무료 API 크레딧부터 우선 소진하고 한도 도달 시 자동 제외·전환합니다. 사용액은 추정치이며 결제 카드가 등록된 조직은 초과분 과금에 주의하세요.'
                : 'Burns soonest-expiring monthly API credits first and pauses accounts at allowance/exhaustion. Spend is estimated — check provider billing if a card is on file.'}
            </p>
          </div>
          <div className="flex flex-wrap items-center gap-1.5">
            <button
              type="button"
              onClick={() => void handleDiscoverLocalKeys()}
              disabled={discoveringKeys}
              className="inline-flex cursor-pointer items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition hover:opacity-85 disabled:opacity-50"
              style={{
                backgroundColor: 'var(--surface-subtle)',
                borderColor: 'var(--border-strong)',
                color: 'var(--ink)',
              }}
              title={
                ko
                  ? '환경변수 및 셸 설정(~/.zshrc 등)의 API 키를 자동 감지해 macOS Keychain에 등록합니다'
                  : 'Scan env vars & shell profiles (~/.zshrc, etc.) and auto-import valid API keys into Keychain'
              }
            >
              {discoveringKeys ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden />
              ) : (
                <Radar className="h-3.5 w-3.5" aria-hidden />
              )}
              {ko ? '로컬 키 자동 감지' : 'Auto-detect local keys'}
            </button>
            {onOpenSessions && (
              <button
                type="button"
                onClick={onOpenSessions}
                className="inline-flex cursor-pointer items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition hover:opacity-85"
                style={{
                  backgroundColor: 'var(--surface-subtle)',
                  borderColor: 'var(--border-strong)',
                  color: 'var(--ink)',
                }}
              >
                <Terminal className="h-3.5 w-3.5" aria-hidden />
                {ko ? 'Claude 통합 세션 API 모드 →' : 'Claude Sessions API mode →'}
              </button>
            )}
            <button
              type="button"
              onClick={() => void handleRefreshAllCredits()}
              disabled={refreshing || syncingAllBalances}
              className="inline-flex cursor-pointer items-center gap-1 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition hover:opacity-85 disabled:opacity-50"
              style={{ borderColor: 'var(--border-strong)', color: 'var(--ink-secondary)' }}
            >
              <RefreshCw className={`h-3.5 w-3.5 ${refreshing || syncingAllBalances ? 'animate-spin' : ''}`} aria-hidden />
              {ko ? '잔액 새로고침' : 'Refresh'}
            </button>
          </div>
        </div>

        {/* 4 KPI Strip */}
        <div className="mt-4 grid grid-cols-2 gap-2.5 sm:grid-cols-4">
          <div
            className="rounded-xl border px-3 py-2.5"
            style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
          >
            <div className="text-[10.5px] font-medium" style={{ color: 'var(--ink-muted)' }}>
              {ko ? '월간 크레딧 풀' : 'Monthly credit pool'}
            </div>
            <div className="mt-0.5 font-mono-num text-lg font-semibold">
              {status ? `${fmtUsd(status.total_monthly_allowance_usd)}/${ko ? '월' : 'mo'}` : '—'}
            </div>
            <div className="text-[10.5px]" style={{ color: 'var(--ink-muted)' }}>
              {ko
                ? `총 ${accounts.length}개 대상 계정`
                : `${accounts.length} eligible accounts`}
            </div>
          </div>

          <div
            className="rounded-xl border px-3 py-2.5"
            style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
          >
            <div className="text-[10.5px] font-medium" style={{ color: 'var(--ink-muted)' }}>
              {ko ? '바로 사용 가능 (Keychain)' : 'Ready to spend'}
            </div>
            <div
              className="mt-0.5 font-mono-num text-lg font-semibold"
              style={{ color: (status?.ready_key_count ?? 0) > 0 ? 'var(--ok-ink)' : 'var(--ink)' }}
            >
              {status ? fmtUsd(status.total_remaining_ready_usd) : '—'}
            </div>
            <div className="text-[10.5px]" style={{ color: 'var(--ink-muted)' }}>
              {ko
                ? `활성 키 ${status?.ready_key_count ?? 0}개`
                : `${status?.ready_key_count ?? 0} active key(s)`}
            </div>
          </div>

          <div
            className="rounded-xl border px-3 py-2.5"
            style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
          >
            <div className="text-[10.5px] font-medium" style={{ color: 'var(--ink-muted)' }}>
              {accounts.some((a) => a.balance_source === 'web_console' || a.balance_source === 'admin_api')
                ? ko ? '이번 주기 소진 (실제+추정)' : 'Burned this cycle (live+est.)'
                : ko ? '이번 주기 추정 소진' : 'Est. burned this cycle'}
            </div>
            <div className="mt-0.5 font-mono-num text-lg font-semibold">
              {status ? fmtUsd(status.total_spent_usd, true) : '—'}
            </div>
            <div className="text-[10.5px]" style={{ color: 'var(--ink-muted)' }}>
              {(() => {
                const liveCount = accounts.filter(
                  (a) => a.balance_source === 'web_console' || a.balance_source === 'admin_api',
                ).length;
                const callCount = accounts.reduce((s, a) => s + a.request_count, 0);
                if (liveCount > 0) {
                  return ko
                    ? `실제 동기화 ${liveCount}개 · 로컬 ${callCount}건`
                    : `${liveCount} live synced · ${callCount} local calls`;
                }
                return ko ? `호출 ${callCount}건 집계` : `${callCount} tracked calls`;
              })()}
            </div>
          </div>

          <div
            className="rounded-xl border px-3 py-2.5"
            style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
          >
            <div className="text-[10.5px] font-medium" style={{ color: 'var(--ink-muted)' }}>
              {ko ? '로컬 통합 프록시' : 'Local proxy URL'}
            </div>
            <div className="mt-1 flex items-center justify-between gap-1.5">
              <code className="truncate font-mono text-[11px] font-semibold">
                {openaiProxyUrl.replace(/^https?:\/\//, '')}
              </code>
              <button
                type="button"
                onClick={() => void copyText('proxy-url', openaiProxyUrl)}
                className="inline-flex shrink-0 cursor-pointer items-center gap-0.5 rounded-md border px-1.5 py-0.5 text-[10px] font-semibold transition hover:opacity-80"
                style={{ borderColor: 'var(--border-strong)', color: copiedId === 'proxy-url' ? 'var(--ok-ink)' : 'var(--ink-secondary)' }}
              >
                {copiedId === 'proxy-url' ? <Check className="h-2.5 w-2.5" /> : <Copy className="h-2.5 w-2.5" />}
                {copiedId === 'proxy-url' ? (ko ? '복사됨' : 'Copied') : ko ? '복사' : 'Copy'}
              </button>
            </div>
            <div className="mt-0.5 text-[10.5px]" style={{ color: 'var(--ink-muted)' }}>
              {ko ? '토큰 인증 · 자동 페일오버' : 'Token-authenticated · failover'}
            </div>
          </div>
        </div>

        {/* Expiry-Ordered Account Pool */}
        <div className="mt-4">
          <div className="mb-2 flex items-center justify-between">
            <h2 className="text-xs font-semibold" style={{ color: 'var(--ink-secondary)' }}>
              {ko
                ? '계정별 API 키 금고 · 소진 우선순위 (만료 임박 순)'
                : 'Account API Key Vault · Burn Priority (Soonest Expiry First)'}
            </h2>
            {loading && (
              <Loader2
                role="status"
                aria-label={ko ? '불러오는 중' : 'Loading'}
                className="h-3.5 w-3.5 animate-spin"
                style={{ color: 'var(--ink-muted)' }}
              />
            )}
          </div>
          {loadError && !status ? (
            <div
              className="flex flex-wrap items-center justify-between gap-2 rounded-xl border px-3.5 py-3 text-xs"
              style={warnPill}
            >
              <span>{loadError}</span>
              <button
                type="button"
                onClick={() => void loadStatus(false)}
                className="cursor-pointer rounded-lg border px-2.5 py-1 text-[11px] font-semibold"
                style={{ borderColor: 'currentColor' }}
              >
                {ko ? '다시 시도' : 'Retry'}
              </button>
            </div>
          ) : null}
          <div className="grid grid-cols-1 gap-2.5 md:grid-cols-2 lg:grid-cols-3">
            {accounts.map((acc) => {
              const meta = providerMeta(acc.provider);
              const pct =
                acc.monthly_allowance_usd > 0
                  ? Math.min(100, (acc.spent_usd / acc.monthly_allowance_usd) * 100)
                  : 0;
              const isEditing = editingAccountId === acc.account_id;
              const isPinned = apiCreditPins !== undefined
                ? apiCreditPins[acc.provider] === acc.account_id
                : status?.active_api_accounts?.[acc.provider] === acc.account_id || Boolean(acc.is_active_api_credit);
              const pinBusy = apiPinBusyId === acc.account_id || localPinBusyIds.has(acc.account_id);
              const expiryDays = acc.days_until_expiry;
              const expired = (expiryDays ?? 0) < 0;
              const pinButton = (isPinned || acc.monthly_allowance_usd > 0) && (
                <button
                  type="button"
                  aria-pressed={isPinned}
                  disabled={pinBusy || (!isPinned && (acc.exhausted || acc.over_allowance))}
                  onClick={() => void handleApiPinChange(acc.account_id, !isPinned)}
                  className="inline-flex cursor-pointer items-center gap-1 rounded-md border px-1.5 py-0.5 text-[10px] font-medium hover:opacity-80 disabled:opacity-50"
                  style={isPinned ? okPill : { borderColor: 'var(--border-strong)', color: 'var(--ink-secondary)' }}
                >
                  {pinBusy && <Loader2 className="h-2.5 w-2.5 animate-spin" aria-hidden />}
                  {isPinned ? (ko ? '고정 해제' : 'Unpin') : (ko ? '우선 고정' : 'Pin priority')}
                </button>
              );
              const setKeyInputRef = (node: HTMLInputElement | null) => {
                if (node) keyInputRefs.current.set(acc.account_id, node);
                else keyInputRefs.current.delete(acc.account_id);
              };
              const saving = savingKeyIds.has(acc.account_id);
              const savingBrowser = savingBrowserIds.has(acc.account_id);
              const testing = testingKeyId === acc.account_id;
              const deleting = deletingKeyId === acc.account_id;
              const cardKeyError = keyErrors[acc.account_id] ?? null;
              const chosenBrowser =
                browserOverrides[acc.account_id] ?? acc.preferred_browser ?? 'default';
              const opening = openingKeyId === acc.account_id;
              const urlCopyId = `key-url:${acc.account_id}`;
              const urlCopied = copiedId === urlCopyId;
              const browserRow = (
                <div className="flex items-center gap-1.5">
                  <select
                    aria-label={ko ? '발급 페이지를 열 브라우저 선택' : 'Select browser to open key page'}
                    value={chosenBrowser}
                    disabled={savingBrowser}
                    onChange={(e) => void handleSelectBrowser(acc, e.target.value)}
                    className="min-w-0 flex-1 cursor-pointer rounded-lg border px-2 py-1 text-[11px] font-medium outline-none disabled:opacity-60"
                    style={{
                      backgroundColor: 'var(--surface-subtle)',
                      borderColor: 'var(--border-strong)',
                      color: 'var(--ink)',
                    }}
                  >
                    <option value="default">
                      {ko ? '시스템 기본 브라우저' : 'System default'}
                    </option>
                    {installedBrowsers.map((b) => (
                      <option key={b.id} value={b.id}>
                        {b.name}
                      </option>
                    ))}
                    {chosenBrowser !== 'default' &&
                      !installedBrowsers.some((b) => b.id === chosenBrowser) && (
                        <option value={chosenBrowser}>{chosenBrowser}</option>
                      )}
                  </select>
                  <button
                    type="button"
                    onClick={() => void handleOpenKeyPage(acc)}
                    disabled={opening || savingBrowser}
                    className="inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-lg border px-2 py-1 text-[11px] font-semibold transition hover:opacity-85 disabled:opacity-50"
                    style={{
                      backgroundColor: 'var(--surface-subtle)',
                      borderColor: 'var(--border-strong)',
                      color: 'var(--ink)',
                    }}
                    title={
                      ko
                        ? '선택한 브라우저에서 이 서비스의 API 키 발급 페이지 열기'
                        : 'Open API keys page in the selected browser'
                    }
                  >
                    {opening ? (
                      <Loader2 className="h-3 w-3 animate-spin" aria-hidden />
                    ) : (
                      <ExternalLink className="h-3 w-3" aria-hidden />
                    )}
                    {ko ? '발급 열기' : 'Open'}
                  </button>
                  <button
                    type="button"
                    onClick={() => void copyText(urlCopyId, acc.keys_url)}
                    className="inline-flex shrink-0 cursor-pointer items-center gap-0.5 rounded-lg border px-1.5 py-1 text-[10.5px] font-medium transition hover:opacity-80"
                    style={{
                      borderColor: 'var(--border)',
                      color: urlCopied ? 'var(--ok-ink)' : 'var(--ink-muted)',
                    }}
                    title={
                      ko
                        ? '발급 페이지 URL 복사 (특정 브라우저 프로필에 직접 열 때)'
                        : 'Copy API keys URL (for pasting into a specific browser profile)'
                    }
                  >
                    {urlCopied ? (
                      <Check className="h-3 w-3" aria-hidden />
                    ) : (
                      <Copy className="h-3 w-3" aria-hidden />
                    )}
                    {urlCopied ? (ko ? '복사됨' : 'Copied') : 'URL'}
                  </button>
                </div>
              );
              return (
                <div
                  key={acc.account_id}
                  ref={(node) => {
                    if (node) accountCardRefs.current.set(acc.account_id, node);
                    else accountCardRefs.current.delete(acc.account_id);
                  }}
                  className="flex flex-col justify-between rounded-xl border p-3"
                  style={{
                    backgroundColor: 'var(--surface)',
                    borderColor:
                      acc.has_key && !acc.exhausted
                        ? 'var(--ok-border)'
                        : acc.exhausted
                          ? 'var(--warn-border)'
                          : 'var(--border)',
                  }}
                >
                  <div>
                    <div className="flex items-start justify-between gap-2">
                      <div className="min-w-0">
                        <div className="flex flex-wrap items-center gap-1.5">
                          {acc.cook_rank && (
                            <span
                              className="rounded-full px-1.5 py-0.5 font-mono-num text-[10px] font-bold"
                              style={{ backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' }}
                            >
                              #{acc.cook_rank}
                            </span>
                          )}
                          <span
                            className="h-2 w-2 shrink-0 rounded-full"
                            style={{ backgroundColor: meta.dotColor }}
                          />
                          <span className="text-xs font-semibold">{acc.provider_name}</span>
                          <span className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                            {acc.tier_label}
                          </span>
                          {acc.claimed && (
                            <span
                              className="inline-flex items-center gap-0.5 rounded-full border px-1.5 py-0.2 text-[9.5px] font-semibold"
                              style={okPill}
                            >
                              <Check className="h-2.5 w-2.5" />
                              {ko ? '연동됨' : 'Linked'}
                            </span>
                          )}
                          {isPinned && (
                            <span className="rounded-full border px-1.5 text-[9.5px] font-semibold" style={okPill}>
                              {ko ? 'API 우선' : 'API priority'}
                            </span>
                          )}
                        </div>
                        <div className="mt-0.5 truncate text-[11px]" style={{ color: 'var(--ink-secondary)' }}>
                          {maskIdentity(acc.label, privacy)}
                        </div>
                      </div>
                      <div className="shrink-0 text-right">
                        <div className="font-mono-num text-xs font-semibold">
                          {fmtUsd(acc.monthly_allowance_usd)}
                          <span className="text-[10px] font-normal" style={{ color: 'var(--ink-muted)' }}>
                            /{ko ? '월' : 'mo'}
                          </span>
                        </div>
                        {expiryDays != null && (acc.resets_monthly || expired) ? (
                          <span
                            className="inline-block rounded-full border px-1.5 py-0.2 font-mono-num text-[10px] font-semibold"
                            style={expiryDays <= 7 ? warnPill : { borderColor: 'var(--border)', color: 'var(--ink-muted)' }}
                          >
                            {expired ? (ko ? '구독 만료' : 'Expired') : `D-${expiryDays} ${ko ? '소멸' : 'exp'}`}
                          </span>
                        ) : acc.resets_monthly ? (
                          <span className="text-[10px]" style={{ color: 'var(--ink-muted)' }}>
                            {ko ? '매달 소멸' : 'Resets monthly'}
                          </span>
                        ) : (
                          <span className="text-[10px]" style={{ color: 'var(--ok-ink)' }}>
                            {ko ? '12개월 누적' : '12mo rollover'}
                          </span>
                        )}
                      </div>
                    </div>

                    {/* Spend bar */}
                    <div className="mt-2.5 space-y-1.5">
                      <div className="flex flex-wrap items-center justify-between gap-1 text-[10.5px]">
                        <span className="inline-flex items-center gap-1" style={{ color: 'var(--ink-muted)' }}>
                          {acc.balance_source === 'web_console'
                            ? ko ? '실제 소진' : 'Actual spent'
                            : acc.balance_source === 'admin_api'
                              ? ko ? 'API 실사용' : 'API spend'
                              : ko ? '추정 소진' : 'Est. spent'}
                          :{' '}
                          <span className="font-mono-num font-semibold" style={{ color: 'var(--ink)' }}>
                            {fmtUsd(acc.spent_usd, true)}
                          </span>
                          {(acc.balance_source === 'web_console' || acc.balance_source === 'admin_api') && (
                            <span
                              className="rounded-full border px-1.5 py-0 text-[9px] font-semibold"
                              style={okPill}
                              title={
                                acc.live_synced_at
                                  ? `${ko ? '마지막 동기화' : 'Last synced'}: ${formatRelativeTime(acc.live_synced_at, lang)}`
                                  : undefined
                              }
                            >
                              {acc.balance_source === 'web_console'
                                ? ko ? '웹 잔액' : 'Live web'
                                : 'Admin API'}
                              {acc.live_synced_at ? ` · ${formatRelativeTime(acc.live_synced_at, lang)}` : ''}
                            </span>
                          )}
                        </span>
                        <span className="font-mono-num font-semibold" style={{ color: 'var(--ink-secondary)' }}>
                          {fmtUsd(acc.remaining_usd, acc.remaining_usd % 1 !== 0)} {ko ? '남음' : 'left'}
                        </span>
                      </div>
                      <div
                        className="h-1.5 w-full overflow-hidden rounded-full"
                        style={{ backgroundColor: 'var(--surface-subtle)' }}
                      >
                        <div
                          className="h-full rounded-full transition-all"
                          style={{
                            width: `${Math.max(pct, acc.spent_usd > 0 ? 3 : 0)}%`,
                            backgroundColor: acc.exhausted ? 'var(--warn-ink)' : meta.dotColor,
                          }}
                        />
                      </div>

                      {/* Live balance sync bar (Web Console 30m auto-sync + optional OpenAI/Claude Admin Key 10m auto-sync) */}
                      <div className="flex flex-wrap items-center gap-1 pt-0.5 text-[10px]">
                        <button
                          type="button"
                          disabled={syncingBalanceIds.has(acc.account_id)}
                          onClick={() => handleWebConsoleBalanceSync(acc)}
                          title={
                            canNativeWebBalanceSync
                              ? ko
                                ? '콘솔에 1회 로그인하면 실제 남은 크레딧 잔액을 바로 읽어오고 이후 30분마다 백그라운드 자동 갱신합니다'
                                : 'Sign in once to read actual credit balance; auto-refreshes silently every 30m afterwards'
                              : ko
                                ? '결제 콘솔에서 실제 잔액 확인'
                                : 'Open billing console to check actual balance'
                          }
                          className="inline-flex cursor-pointer items-center gap-1 rounded-md border px-1.5 py-0.5 font-medium transition hover:opacity-80 disabled:opacity-50"
                          style={{ borderColor: 'var(--border)', color: 'var(--ink-secondary)', backgroundColor: 'var(--surface-subtle)' }}
                        >
                          <RefreshCw
                            className={`h-2.5 w-2.5 ${syncingBalanceIds.has(acc.account_id) ? 'animate-spin' : ''}`}
                            aria-hidden
                          />
                          {canNativeWebBalanceSync
                            ? ko ? '실제 잔액 동기화' : 'Sync live balance'
                            : ko ? '콘솔 잔액 보기' : 'View balance'}
                        </button>

                        {acc.has_admin_key ? (
                          <>
                            <button
                              type="button"
                              disabled={syncingBalanceIds.has(acc.account_id)}
                              onClick={() => void handleSyncAccountAdminCosts(acc)}
                              title={ko ? '공식 Costs API로 이번 주기 실사용액 즉시 동기화 (평소엔 10분마다 자동 갱신)' : 'Sync cycle spend via official Costs API (auto-refreshes every 10m)'}
                              className="inline-flex cursor-pointer items-center gap-1 rounded-md border px-1.5 py-0.5 font-mono font-medium transition hover:opacity-80 disabled:opacity-50"
                              style={okPill}
                            >
                              <RefreshCw
                                className={`h-2.5 w-2.5 ${syncingBalanceIds.has(acc.account_id) ? 'animate-spin' : ''}`}
                                aria-hidden
                              />
                              {privacy ? 'Admin ✓' : (acc.admin_key_hint ?? 'Admin API')}
                            </button>
                            <button
                              type="button"
                              disabled={deletingAdminKeyId === acc.account_id}
                              onClick={() => void handleDeleteAdminKey(acc)}
                              title={ko ? 'Admin 키 삭제' : 'Remove Admin key'}
                              aria-label={ko ? 'Admin 키 삭제' : 'Remove Admin key'}
                              className="inline-flex cursor-pointer items-center rounded-md border px-1 py-0.5 hover:opacity-80 disabled:opacity-50"
                              style={{ borderColor: 'var(--border)', color: 'var(--ink-muted)' }}
                            >
                              {deletingAdminKeyId === acc.account_id ? (
                                <Loader2 className="h-2.5 w-2.5 animate-spin" />
                              ) : (
                                <Trash2 className="h-2.5 w-2.5" />
                              )}
                            </button>
                          </>
                        ) : (
                          (acc.provider === 'codex' || acc.provider === 'claude') && (
                            <button
                              type="button"
                              onClick={() =>
                                setAdminKeyOpenId((cur) => (cur === acc.account_id ? null : acc.account_id))
                              }
                              title={
                                ko
                                  ? '조직 Admin 키를 등록하면 웹 로그인 없이 공식 Costs API로 10분마다 자동 갱신합니다'
                                  : 'Add an org Admin key to auto-refresh actual API spend every 10m without browser cookies'
                              }
                              className="inline-flex cursor-pointer items-center gap-1 rounded-md border px-1.5 py-0.5 font-medium transition hover:opacity-80"
                              style={{ borderColor: 'var(--border)', color: 'var(--ink-muted)' }}
                            >
                              <ShieldCheck className="h-2.5 w-2.5" aria-hidden />
                              {ko ? 'Admin 키 자동' : 'Admin key'}
                            </button>
                          )
                        )}
                      </div>

                      {adminKeyOpenId === acc.account_id && !acc.has_admin_key && (
                        <div
                          className="mt-1.5 space-y-1.5 rounded-lg border p-2"
                          style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
                        >
                          <div className="flex items-center justify-between gap-2 text-[10px]">
                            <span style={{ color: 'var(--ink-secondary)' }}>
                              {ko
                                ? '공식 Costs API 자동 동기화 (Keychain 보관 · 일반 키와 별도)'
                                : 'Official Costs API auto-sync (Keychain · separate from inference key)'}
                            </span>
                            {acc.admin_keys_url && (
                              <a
                                href={acc.admin_keys_url}
                                target="_blank"
                                rel="noreferrer"
                                className="inline-flex shrink-0 items-center gap-0.5 font-semibold underline hover:opacity-80"
                                style={{ color: 'var(--ink)' }}
                              >
                                {ko ? '발급' : 'Create'}
                                <ExternalLink className="h-2.5 w-2.5" />
                              </a>
                            )}
                          </div>
                          <div className="flex items-center gap-1.5">
                            <input
                              type="password"
                              autoComplete="off"
                              spellCheck={false}
                              value={adminKeyInputs[acc.account_id] ?? ''}
                              onChange={(e) => {
                                const v = e.target.value;
                                setAdminKeyInputs((prev) => ({ ...prev, [acc.account_id]: v }));
                              }}
                              onKeyDown={(e) => {
                                if (e.key === 'Enter') void handleSaveAdminKey(acc);
                                if (e.key === 'Escape') setAdminKeyOpenId(null);
                              }}
                              placeholder={acc.provider === 'codex' ? 'sk-admin-...' : 'sk-ant-admin...'}
                              className="min-w-0 flex-1 rounded-md border px-2 py-1 font-mono text-[10.5px] outline-none"
                              style={{
                                backgroundColor: 'var(--surface)',
                                borderColor: 'var(--border-strong)',
                                color: 'var(--ink)',
                              }}
                            />
                            <button
                              type="button"
                              disabled={
                                savingAdminKeyId === acc.account_id ||
                                !(adminKeyInputs[acc.account_id] ?? '').trim()
                              }
                              onClick={() => void handleSaveAdminKey(acc)}
                              className="inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-md px-2 py-1 text-[10.5px] font-semibold disabled:opacity-45"
                              style={{ backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' }}
                            >
                              {savingAdminKeyId === acc.account_id && <Loader2 className="h-2.5 w-2.5 animate-spin" />}
                              {ko ? '연동' : 'Link'}
                            </button>
                          </div>
                          {adminKeyErrors[acc.account_id] && (
                            <p className="rounded-md px-1.5 py-1 text-[10px]" style={warnPill}>
                              {adminKeyErrors[acc.account_id]}
                            </p>
                          )}
                        </div>
                      )}

                      {acc.live_sync_error && (
                        <p className="rounded-md px-2 py-1 text-[10px]" style={warnPill}>
                          {ko ? '자동 잔액 동기화 오류: ' : 'Balance sync error: '}
                          {privacy ? (ko ? '프라이버시 모드 해제 시 확인' : 'disable privacy mode for details') : acc.live_sync_error}
                        </p>
                      )}
                    </div>

                    {acc.last_error && (
                      <p
                        className="mt-2 flex items-start gap-1 rounded-lg px-2 py-1 text-[10.5px]"
                        style={warnPill}
                      >
                        <TriangleAlert className="mt-0.5 h-3 w-3 shrink-0" />
                        <span className="line-clamp-2">
                          {privacy
                            ? ko
                              ? '최근 호출 오류 (프라이버시 모드 해제 시 상세 확인)'
                              : 'Recent call error (disable privacy mode for details)'
                            : acc.last_error}
                        </span>
                      </p>
                    )}
                  </div>

                  {/* Keychain controls */}
                  <div className="mt-3 border-t pt-2.5" style={{ borderColor: 'var(--border)' }}>
                    {acc.has_key && !isEditing ? (
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span
                          className="inline-flex items-center gap-1 rounded-md border px-1.5 py-0.5 font-mono text-[10px] font-semibold"
                          style={acc.exhausted || pct >= 80 ? warnPill : okPill}
                        >
                          <KeyRound className="h-2.5 w-2.5" />
                          {acc.over_allowance
                            ? ko ? '한도 도달 (자동 제외)' : 'At allowance'
                            : acc.exhausted
                              ? ko ? '한도 소진' : 'Exhausted'
                              : privacy
                                ? 'Keychain ✓'
                                : (acc.key_hint ?? 'Keychain')}
                        </span>
                        <div className="ml-auto flex flex-wrap items-center justify-end gap-1">
                          {pinButton}
                          {acc.exhausted && !acc.over_allowance && !expired && (
                            <button
                              type="button"
                              disabled={resettingKeyId === acc.account_id}
                              onClick={() => void handleResetExhausted(acc)}
                              className="inline-flex cursor-pointer items-center gap-1 rounded-md border px-1.5 py-0.5 text-[10px] font-medium hover:opacity-80 disabled:opacity-50"
                              style={{ borderColor: 'var(--border-strong)', color: 'var(--ink)' }}
                            >
                              {resettingKeyId === acc.account_id && <Loader2 className="h-2.5 w-2.5 animate-spin" />}
                              {ko ? '재활성화' : 'Reset'}
                            </button>
                          )}
                          <button
                            type="button"
                            onClick={() => void handleTestKey(acc)}
                            disabled={testing}
                            className="inline-flex cursor-pointer items-center gap-1 rounded-md border px-1.5 py-0.5 text-[10px] font-medium hover:opacity-80 disabled:opacity-50"
                            style={{ borderColor: 'var(--border-strong)', color: 'var(--ink-secondary)' }}
                          >
                            {testing && <Loader2 className="h-2.5 w-2.5 animate-spin" />}
                            {ko ? '테스트' : 'Test'}
                          </button>
                          <button
                            type="button"
                            onClick={() => {
                              setEditingAccountId(acc.account_id);
                              setKeyInputs((prev) => ({ ...prev, [acc.account_id]: '' }));
                              clearKeyError(acc.account_id);
                              setConfirmDeleteId(null);
                            }}
                            className="cursor-pointer rounded-md border px-1.5 py-0.5 text-[10px] font-medium hover:opacity-80"
                            style={{ borderColor: 'var(--border-strong)', color: 'var(--ink-secondary)' }}
                          >
                            {ko ? '교체' : 'Replace'}
                          </button>
                          <button
                            type="button"
                            onClick={() => void handleDeleteKey(acc)}
                            disabled={deleting}
                            aria-label={ko ? '키 삭제' : 'Delete key'}
                            className="inline-flex cursor-pointer items-center gap-1 rounded-md border px-1.5 py-0.5 text-[10px] font-medium hover:opacity-80 disabled:opacity-50"
                            style={
                              confirmDeleteId === acc.account_id
                                ? warnPill
                                : { borderColor: 'var(--border)', color: 'var(--ink-muted)' }
                            }
                          >
                            {deleting ? <Loader2 className="h-2.5 w-2.5 animate-spin" /> : <Trash2 className="h-2.5 w-2.5" />}
                            {confirmDeleteId === acc.account_id && (ko ? '삭제 확인' : 'Confirm')}
                          </button>
                        </div>
                      </div>
                    ) : isEditing ? (
                      <div className="space-y-2">
                        {browserRow}
                        <input
                          ref={setKeyInputRef}
                          type="password"
                          autoFocus
                          aria-label={ko ? 'API 키 입력' : 'API key input'}
                          value={keyInputs[acc.account_id] ?? ''}
                          onChange={(e) => {
                            const v = e.target.value;
                            setKeyInputs((prev) => ({ ...prev, [acc.account_id]: v }));
                            clearKeyError(acc.account_id);
                          }}
                          onKeyDown={(e) => {
                            if (e.key === 'Enter' && !saving) void handleSaveKey(acc, verifyBeforeSave);
                            if (e.key === 'Escape') {
                              setEditingAccountId(null);
                              setKeyInputs((prev) => {
                                const next = { ...prev };
                                delete next[acc.account_id];
                                return next;
                              });
                              clearKeyError(acc.account_id);
                            }
                          }}
                          autoComplete="off"
                          spellCheck={false}
                          placeholder={
                            acc.provider === 'codex'
                              ? 'sk-proj-...'
                              : acc.provider === 'claude'
                                ? 'sk-ant-...'
                                : 'AIza...'
                          }
                          className="w-full rounded-lg border px-2.5 py-1.5 font-mono text-[11px] outline-none"
                          style={{
                            backgroundColor: 'var(--surface-subtle)',
                            borderColor: 'var(--border-strong)',
                            color: 'var(--ink)',
                          }}
                        />
                        <div className="flex items-center justify-between gap-2 text-[10.5px]">
                          <label className="inline-flex cursor-pointer items-center gap-1" style={{ color: 'var(--ink-secondary)' }}>
                            <input
                              type="checkbox"
                              checked={verifyBeforeSave}
                              onChange={(e) => setVerifyBeforeSave(e.target.checked)}
                            />
                            {ko ? '저장 전 연결 검증' : 'Verify before saving'}
                          </label>
                          <div className="flex items-center gap-1">
                            <button
                              type="button"
                              onClick={() => {
                                setEditingAccountId(null);
                                setKeyInputs((prev) => {
                                  const next = { ...prev };
                                  delete next[acc.account_id];
                                  return next;
                                });
                                clearKeyError(acc.account_id);
                              }}
                              className="cursor-pointer rounded-md border px-2 py-1 text-[10.5px] font-medium"
                              style={{ borderColor: 'var(--border)', color: 'var(--ink-muted)' }}
                            >
                              {ko ? '취소' : 'Cancel'}
                            </button>
                            <button
                              type="button"
                              onClick={() => void handleSaveKey(acc, verifyBeforeSave)}
                              disabled={saving}
                              className="inline-flex cursor-pointer items-center gap-1 rounded-md px-2.5 py-1 text-[10.5px] font-semibold disabled:opacity-50"
                              style={{ backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' }}
                            >
                              {saving && <Loader2 className="h-3 w-3 animate-spin" />}
                              {ko ? 'Keychain 저장' : 'Save'}
                            </button>
                          </div>
                        </div>
                        {cardKeyError && (
                          <p className="rounded-lg px-2 py-1 text-[10.5px]" style={warnPill}>
                            {cardKeyError}
                          </p>
                        )}
                      </div>
                    ) : (() => {
                      const draftVal = keyInputs[acc.account_id] ?? '';
                      return (
                        <div className="space-y-1.5">
                          {/* Row 1: Account-specific browser selector + Open + Copy URL */}
                          {browserRow}

                          {/* Row 2: Direct inline paste input + Save to Keychain (always verifies) */}
                          <div className="flex items-center gap-1.5">
                            <input
                              ref={setKeyInputRef}
                              type="password"
                              aria-label={ko ? 'API 키 붙여넣기' : 'Paste API key'}
                              value={draftVal}
                              onChange={(e) => {
                                const v = e.target.value;
                                setKeyInputs((prev) => ({ ...prev, [acc.account_id]: v }));
                                clearKeyError(acc.account_id);
                              }}
                              onKeyDown={(e) => {
                                if (e.key === 'Enter' && draftVal.trim() && !saving) {
                                  e.preventDefault();
                                  void handleSaveKey(acc, true);
                                }
                              }}
                              autoComplete="off"
                              spellCheck={false}
                              placeholder={
                                acc.provider === 'codex'
                                  ? ko
                                    ? 'sk-proj-... 키 붙여넣기'
                                    : 'Paste sk-proj-... key'
                                  : acc.provider === 'claude'
                                    ? ko
                                      ? 'sk-ant-... 키 붙여넣기'
                                      : 'Paste sk-ant-... key'
                                    : ko
                                      ? 'AIza... 키 붙여넣기'
                                      : 'Paste AIza... key'
                              }
                              className="min-w-0 flex-1 rounded-lg border px-2 py-1 font-mono text-[11px] outline-none"
                              style={{
                                backgroundColor: 'var(--surface-subtle)',
                                borderColor: 'var(--border-strong)',
                                color: 'var(--ink)',
                              }}
                            />
                            <button
                              type="button"
                              onClick={() => void handleSaveKey(acc, true)}
                              disabled={saving || !draftVal.trim()}
                              className="inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-semibold transition hover:opacity-90 disabled:cursor-default disabled:opacity-45"
                              style={{
                                backgroundColor: 'var(--btn-primary-bg)',
                                color: 'var(--btn-primary-ink)',
                              }}
                            >
                              {saving ? (
                                <Loader2 className="h-3 w-3 animate-spin" aria-hidden />
                              ) : (
                                <KeyRound className="h-3 w-3" aria-hidden />
                              )}
                              {ko ? '저장' : 'Save'}
                            </button>
                          </div>

                          {cardKeyError && (
                            <p className="rounded-lg px-2 py-1 text-[10.5px]" style={warnPill}>
                              {cardKeyError}
                            </p>
                          )}
                        </div>
                      );
                    })()}
                    {isPinned && (!acc.has_key || isEditing) && (
                      <div className="mt-1.5 flex justify-end">{pinButton}</div>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      </section>

      {/* ── Interactive API Runner ─────────────────────────────────── */}
      <section className="bento-card p-4 sm:p-5">
        {/* Mode Switcher + Controls */}
        <div className="flex flex-wrap items-center justify-between gap-2.5 border-b pb-3.5" style={{ borderColor: 'var(--border)' }}>
          <div
            className="inline-flex items-center gap-0.5 rounded-xl border p-0.5 text-xs"
            style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
          >
            {(
              [
                { id: 'chat', icon: MessageSquare, label: ko ? '채팅 · Responses' : 'Chat · Responses', disabled: false },
                { id: 'compare', icon: Columns2, label: ko ? '멀티 비교 (병렬)' : 'Multi-Compare', disabled: false },
                { id: 'image', icon: ImageIcon, label: ko ? '이미지 생성 (OpenAI)' : 'Image Gen', disabled: readyAccounts.length > 0 && !hasCodexReady },
              ] as const
            ).map((m) => {
              const Icon = m.icon;
              const activeMode = mode === m.id;
              return (
                <button
                  key={m.id}
                  type="button"
                  disabled={m.disabled}
                  aria-pressed={activeMode}
                  title={m.disabled ? (ko ? 'OpenAI API 키 등록 필요' : 'Requires an OpenAI API key') : undefined}
                  onClick={() => setMode(m.id)}
                  className="inline-flex cursor-pointer items-center gap-1.5 rounded-lg px-2.5 py-1.5 text-xs font-semibold transition disabled:cursor-not-allowed disabled:opacity-40"
                  style={
                    activeMode
                      ? { backgroundColor: 'var(--surface)', color: 'var(--ink)', boxShadow: '0 1px 2px rgba(0,0,0,0.08)' }
                      : { color: 'var(--ink-muted)' }
                  }
                >
                  <Icon className="h-3.5 w-3.5" />
                  {m.label}
                </button>
              );
            })}
          </div>

          {/* Mode-specific controls */}
          <div className="flex flex-wrap items-center gap-2 text-xs">
            {mode === 'chat' && (
              <>
                <select
                  aria-label={ko ? '라우팅 계정' : 'Routing account'}
                  value={selectedRoute}
                  onChange={(e) => setSelectedRoute(e.target.value)}
                  className="rounded-lg border px-2.5 py-1.5 text-xs font-medium"
                  style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border-strong)', color: 'var(--ink)' }}
                >
                  <option value="auto">
                    {ko ? '⚡ 자동 (고정 우선 · 만료 임박 순)' : '⚡ Auto (pinned first · soonest expiry)'}
                  </option>
                  {(['codex', 'claude', 'antigravity'] as ProviderKind[]).map((p) => {
                    const count = readyAccounts.filter((a) => a.provider === p).length;
                    if (count === 0) return null;
                    return (
                      <option key={`provider:${p}`} value={`provider:${p}`}>
                        {providerMeta(p).name} ({ko ? `자동 · ${count}계정` : `auto · ${count}`})
                      </option>
                    );
                  })}
                  {readyAccounts.map((a) => (
                    <option key={a.account_id} value={a.account_id}>
                      {a.provider_name} · {a.tier_label} ({maskIdentity(a.label, privacy)})
                    </option>
                  ))}
                </select>

                <select
                  aria-label={ko ? '모델 선택' : 'Model'}
                  value={selectedModel}
                  onChange={(e) => setSelectedModel(e.target.value)}
                  className="rounded-lg border px-2.5 py-1.5 font-mono text-[11.5px]"
                  style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border-strong)', color: 'var(--ink)' }}
                >
                  <option value="">{ko ? '기본 권장 모델' : 'Default model'}</option>
                  {modelChoices.map((m) => (
                    <option key={m} value={m}>
                      {m}
                    </option>
                  ))}
                </select>

                <button
                  type="button"
                  onClick={() => setWebSearch((v) => !v)}
                  aria-pressed={webSearch}
                  className="inline-flex cursor-pointer items-center gap-1 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition"
                  style={
                    webSearch
                      ? okPill
                      : { backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border-strong)', color: 'var(--ink-secondary)' }
                  }
                  title={ko ? 'OpenAI Responses 웹 검색 / Google Search Grounding 활성화' : 'Enable OpenAI Web Search / Google Grounding'}
                >
                  <Globe className="h-3.5 w-3.5" />
                  {ko ? '웹 검색' : 'Web search'}
                </button>
              </>
            )}

            {mode === 'compare' && (
              <div className="flex items-center gap-1.5">
                {(['codex', 'claude', 'antigravity'] as ProviderKind[]).map((p) => {
                  const hasKey = readyAccounts.some((a) => a.provider === p);
                  const active = compareProviders.includes(p) && hasKey;
                  const meta = providerMeta(p);
                  return (
                    <button
                      key={p}
                      type="button"
                      disabled={!hasKey}
                      onClick={() =>
                        setCompareProviders((prev) =>
                          prev.includes(p) ? prev.filter((x) => x !== p) : [...prev, p],
                        )
                      }
                      className="inline-flex cursor-pointer items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition disabled:cursor-not-allowed disabled:opacity-40"
                      style={
                        active
                          ? { backgroundColor: 'var(--surface)', borderColor: 'var(--ink)', color: 'var(--ink)' }
                          : { backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)', color: 'var(--ink-muted)' }
                      }
                    >
                      <span className="h-2 w-2 rounded-full" style={{ backgroundColor: meta.dotColor }} />
                      {meta.short}
                    </button>
                  );
                })}
                <button
                  type="button"
                  onClick={() => setWebSearch((v) => !v)}
                  aria-pressed={webSearch}
                  className="inline-flex cursor-pointer items-center gap-1 rounded-lg border px-2 py-1.5 text-xs font-medium"
                  style={
                    webSearch
                      ? okPill
                      : { backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border-strong)', color: 'var(--ink-secondary)' }
                  }
                >
                  <Globe className="h-3.5 w-3.5" />
                  {ko ? '웹 검색' : 'Web'}
                </button>
              </div>
            )}

            {mode === 'image' && (
              <>
                <select
                  aria-label="Image size"
                  value={imageSize}
                  onChange={(e) => setImageSize(e.target.value as typeof imageSize)}
                  className="rounded-lg border px-2.5 py-1.5 font-mono text-xs"
                  style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border-strong)', color: 'var(--ink)' }}
                >
                  <option value="1024x1024">1024×1024</option>
                  <option value="1536x1024">1536×1024 (16:10)</option>
                  <option value="1024x1536">1024×1536 (Portrait)</option>
                </select>
                <select
                  aria-label="Image quality"
                  value={imageQuality}
                  onChange={(e) => setImageQuality(e.target.value as typeof imageQuality)}
                  className="rounded-lg border px-2.5 py-1.5 text-xs"
                  style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border-strong)', color: 'var(--ink)' }}
                >
                  <option value="low">{ko ? '저비용 (~$0.01)' : 'Low (~$0.01)'}</option>
                  <option value="medium">{ko ? '표준 (~$0.04)' : 'Medium (~$0.04)'}</option>
                  <option value="high">{ko ? '고화질 (~$0.17)' : 'High (~$0.17)'}</option>
                </select>
              </>
            )}

            {mode !== 'image' && (
              <button
                type="button"
                aria-pressed={showSystem}
                onClick={() => setShowSystem((v) => !v)}
                className="cursor-pointer rounded-lg border px-2 py-1.5 text-[11px] font-medium"
                style={
                  showSystem || systemPrompt.trim()
                    ? okPill
                    : { borderColor: 'var(--border)', color: 'var(--ink-muted)' }
                }
              >
                {ko ? '시스템 지시' : 'System'}
                {systemPrompt.trim() ? ' •' : ''}
              </button>
            )}

            {turns.length > 0 && (
              <button
                type="button"
                onClick={() => setTurns([])}
                className="inline-flex cursor-pointer items-center gap-1 rounded-lg border px-2 py-1.5 text-[11px] font-medium"
                style={{ borderColor: 'var(--border)', color: 'var(--ink-muted)' }}
              >
                <RotateCcw className="h-3 w-3" />
                {ko ? '비우기' : 'Clear'}
              </button>
            )}
          </div>
        </div>

        {showSystem && mode !== 'image' && (
          <div className="mt-3">
            <input
              type="text"
              value={systemPrompt}
              onChange={(e) => setSystemPrompt(e.target.value)}
              placeholder={ko ? '시스템 프롬프트 (선택 사항)' : 'Optional system instructions'}
              className="w-full rounded-xl border px-3 py-2 text-xs outline-none"
              style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border-strong)', color: 'var(--ink)' }}
            />
          </div>
        )}

        {/* Transcript / Empty State */}
        <div className="mt-4 space-y-4">
          {turns.length === 0 ? (
            <div
              className="rounded-xl border border-dashed px-4 py-8 text-center"
              style={{ borderColor: 'var(--border-strong)', backgroundColor: 'var(--surface-subtle)' }}
            >
              {readyAccounts.length === 0 ? (
                <div className="mx-auto max-w-md space-y-2">
                  <KeyRound className="mx-auto h-6 w-6" style={{ color: 'var(--ink-muted)' }} />
                  <p className="text-sm font-semibold">
                    {ko
                      ? '위 카드에서 계정에 맞는 브라우저를 골라 [발급 열기] 후 API 키를 붙여넣으세요'
                      : 'Pick each account’s browser above, click Open, and paste its API key'}
                  </p>
                  <p className="text-xs" style={{ color: 'var(--ink-secondary)' }}>
                    {ko
                      ? '계정마다 사용하는 브라우저(Firefox·Comet·Chrome·Safari·Brave 등)를 선택해 열고 키를 붙여넣으면 자동 검증 후 macOS Keychain에 저장됩니다.'
                      : 'Choose the browser signed into each account (Firefox, Comet, Chrome, Safari, Brave, etc.), open the key page, or copy its URL, then paste directly into the matching card.'}
                  </p>
                </div>
              ) : (
                <div className="space-y-3">
                  <p className="text-xs font-medium" style={{ color: 'var(--ink-secondary)' }}>
                    {ko
                      ? `지금 바로 무료 크레딧(${fmtUsd(status?.total_remaining_ready_usd ?? 0)} 남음)으로 실행해 보세요`
                      : `Ready to run with ${fmtUsd(status?.total_remaining_ready_usd ?? 0)} in free API credits`}
                  </p>
                  <div className="flex flex-wrap justify-center gap-2">
                    {quickPrompts.map((q, i) => (
                      <button
                        key={i}
                        type="button"
                        onClick={() => void handleRun(q)}
                        disabled={running}
                        className="cursor-pointer rounded-full border px-3 py-1.5 text-xs transition hover:opacity-85 disabled:opacity-50"
                        style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border-strong)', color: 'var(--ink)' }}
                      >
                        {q}
                      </button>
                    ))}
                  </div>
                </div>
              )}
            </div>
          ) : (
            <div className="max-h-[540px] space-y-4 overflow-y-auto pr-1">
              {turns.map((turn) => (
                <div key={turn.id} className="space-y-2.5">
                  <div className="flex justify-end">
                    <div
                      className="max-w-[85%] rounded-2xl px-3.5 py-2 text-xs leading-relaxed"
                      style={{ backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' }}
                    >
                      {turn.userPrompt}
                    </div>
                  </div>
                  <div
                    className={`grid gap-3 ${
                      turn.results.length > 1
                        ? turn.results.length === 2
                          ? 'grid-cols-1 md:grid-cols-2'
                          : 'grid-cols-1 lg:grid-cols-3'
                        : 'grid-cols-1'
                    }`}
                  >
                    {turn.results.map((r, ri) => {
                      const meta = providerMeta(r.provider);
                      const copyKey = `${turn.id}-${ri}`;
                      return (
                        <div
                          key={ri}
                          className="rounded-xl border p-3.5"
                          style={{
                            backgroundColor: 'var(--surface-subtle)',
                            borderColor: r.error ? 'var(--warn-border)' : 'var(--border)',
                          }}
                        >
                          <div className="mb-2 flex flex-wrap items-center justify-between gap-2 border-b pb-2 text-[11px]" style={{ borderColor: 'var(--border)' }}>
                            <div className="flex flex-wrap items-center gap-1.5">
                              <span className="h-2 w-2 rounded-full" style={{ backgroundColor: meta.dotColor }} />
                              <span className="font-semibold">{maskIdentity(r.account_label, privacy)}</span>
                              {r.model && (
                                <code className="rounded px-1.5 py-0.5 font-mono text-[10px]" style={{ backgroundColor: 'var(--surface)', color: 'var(--ink-secondary)' }}>
                                  {r.model}
                                </code>
                              )}
                              {r.failovers > 0 && (
                                <span className="rounded-full border px-1.5 py-0.5 text-[10px] font-semibold" style={warnPill}>
                                  <Zap className="mr-0.5 inline h-2.5 w-2.5" />
                                  {ko ? `자동 전환 ${r.failovers}회` : `${r.failovers} failover`}
                                </span>
                              )}
                            </div>
                            <div className="flex items-center gap-2 font-mono-num text-[10.5px]" style={{ color: 'var(--ink-muted)' }}>
                              {!r.error && (
                                <>
                                  <span>{fmtTokens(r.input_tokens + r.output_tokens)} tok</span>
                                  <span className="font-semibold" style={{ color: 'var(--ok-ink)' }}>
                                    {fmtUsd(r.est_cost_usd, true)}
                                  </span>
                                  <span>{(r.latency_ms / 1000).toFixed(1)}s</span>
                                </>
                              )}
                              {r.text && (
                                <button
                                  type="button"
                                  onClick={() => void copyText(copyKey, r.text)}
                                  className="inline-flex cursor-pointer items-center gap-0.5 rounded px-1 py-0.5 hover:opacity-80"
                                  style={{ color: copiedId === copyKey ? 'var(--ok-ink)' : 'var(--ink-secondary)' }}
                                >
                                  {copiedId === copyKey ? <Check className="h-3 w-3" /> : <Copy className="h-3 w-3" />}
                                </button>
                              )}
                            </div>
                          </div>

                          {r.error ? (
                            <p className="text-xs" style={{ color: 'var(--warn-ink)' }}>
                              {privacy
                                ? ko
                                  ? '요청이 실패했습니다 (프라이버시 모드 해제 시 상세 확인)'
                                  : 'Request failed (disable privacy mode for details)'
                                : r.error}
                            </p>
                          ) : (
                            <>
                              {r.images.length > 0 && (
                                <div className="mb-2.5 space-y-2">
                                  {r.images.map((src, ii) => (
                                    <div key={ii} className="space-y-1.5">
                                      <img
                                        src={src}
                                        alt={r.text || 'Generated image'}
                                        className="max-h-[420px] rounded-xl border object-contain"
                                        style={{ borderColor: 'var(--border)' }}
                                      />
                                      <button
                                        type="button"
                                        onClick={() => void handleDownloadImage(src, turn.id, ii)}
                                        className="inline-flex cursor-pointer items-center gap-1 rounded-lg border px-2.5 py-1 text-[11px] font-semibold transition hover:opacity-85"
                                        style={{ borderColor: 'var(--border-strong)', color: 'var(--ink)' }}
                                      >
                                        <Download className="h-3 w-3" />
                                        {ko ? '이미지 다운로드' : 'Download image'}
                                      </button>
                                    </div>
                                  ))}
                                </div>
                              )}
                              {r.text && (
                                <div className="text-xs leading-relaxed">
                                  <MarkdownContent text={r.text} ko={ko} compact />
                                </div>
                              )}
                              {r.citations.length > 0 && (
                                <div className="mt-2.5 flex flex-wrap gap-1.5 border-t pt-2" style={{ borderColor: 'var(--border)' }}>
                                  {r.citations
                                    .filter((c) => /^https?:\/\//i.test(c.url))
                                    .map((c, ci) => (
                                      <a
                                        key={ci}
                                        href={c.url}
                                        target="_blank"
                                        rel="noreferrer"
                                        className="inline-flex max-w-[16rem] items-center gap-1 truncate rounded-full border px-2 py-0.5 text-[10.5px] hover:underline"
                                        style={{ borderColor: 'var(--border-strong)', color: 'var(--ink-secondary)' }}
                                      >
                                        <Globe className="h-2.5 w-2.5 shrink-0" />
                                        <span className="truncate">{c.title}</span>
                                      </a>
                                    ))}
                                </div>
                              )}
                            </>
                          )}
                        </div>
                      );
                    })}
                  </div>
                </div>
              ))}
              <div ref={transcriptEndRef} />
            </div>
          )}

          {/* Prompt Composer */}
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void handleRun();
            }}
            className="flex items-end gap-2 rounded-2xl border p-2.5"
            style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border-strong)' }}
          >
            <textarea
              ref={textareaRef}
              rows={2}
              value={prompt}
              onChange={(e) => setPrompt(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
                  e.preventDefault();
                  void handleRun();
                }
              }}
              readOnly={running}
              disabled={readyAccounts.length === 0 || (mode === 'image' && !hasCodexReady)}
              placeholder={
                readyAccounts.length === 0
                  ? ko
                    ? '위에서 Keychain API 키를 등록하면 바로 입력할 수 있습니다...'
                    : 'Register a Keychain API key above to start...'
                  : mode === 'image'
                    ? !hasCodexReady
                      ? ko
                        ? '이미지 생성을 위해 OpenAI API 키를 먼저 등록해 주세요...'
                        : 'Register an OpenAI API key to generate images...'
                      : ko
                        ? '생성할 이미지를 설명하세요 (OpenAI gpt-image-1 · 무료 크레딧 자동 차감)...'
                        : 'Describe an image to generate with OpenAI gpt-image-1...'
                    : mode === 'compare'
                      ? ko
                        ? 'OpenAI · Claude · Gemini에 동시에 보낼 프롬프트를 입력하세요 (Enter 전송)...'
                        : 'Prompt to run side-by-side across OpenAI, Claude, and Gemini...'
                      : ko
                        ? '프롬프트를 입력하세요 (Enter 전송 · Shift+Enter 줄바꿈)...'
                        : 'Enter prompt (Enter to send, Shift+Enter for newline)...'
              }
              className="min-h-[44px] flex-1 resize-none bg-transparent px-1.5 py-1 text-xs leading-relaxed outline-none disabled:opacity-50"
              style={{ color: 'var(--ink)' }}
            />
            {running ? (
              <button
                type="button"
                onClick={() => abortRef.current?.abort()}
                className="inline-flex h-9 shrink-0 cursor-pointer items-center gap-1.5 rounded-xl border px-3.5 text-xs font-semibold transition hover:opacity-85"
                style={warnPill}
              >
                <Square className="h-3 w-3 fill-current" />
                {ko ? '중단' : 'Stop'}
              </button>
            ) : (
              <button
                type="submit"
                disabled={
                  !prompt.trim() ||
                  readyAccounts.length === 0 ||
                  (mode === 'image' && !hasCodexReady) ||
                  (mode === 'compare' && activeCompareProviders.length === 0)
                }
                className="inline-flex h-9 shrink-0 cursor-pointer items-center gap-1.5 rounded-xl px-3.5 text-xs font-semibold transition hover:opacity-90 disabled:cursor-default disabled:opacity-45"
                style={{ backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' }}
              >
                <Send className="h-3.5 w-3.5" />
                {ko ? '실행' : 'Run'}
              </button>
            )}
          </form>
        </div>
      </section>

      {/* ── Local Auto-Rotating Proxy & Live Call Ledger ────────────── */}
      <section className="grid grid-cols-1 gap-4 lg:grid-cols-5">
        {/* Local Proxy Snippets */}
        <div className="bento-card p-4 lg:col-span-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div>
              <h2 className="flex items-center gap-1.5 text-xs font-semibold">
                <Terminal className="h-3.5 w-3.5" />
                {ko ? '로컬 통합 프록시 · 외부 앱/에이전트 연결' : 'Local Auto-Rotating Proxy · External Tools'}
              </h2>
              <p className="mt-0.5 text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                {ko
                  ? '127.0.0.1 로컬 전용 · 실제 API 키 대신 nocap이 만료 임박 순으로 자동 로테이션 및 429 페일오버합니다.'
                  : 'Localhost-only · nocap injects Keychain keys in expiry-first order with automatic 429 failover.'}
              </p>
            </div>
            <div
              className="inline-flex items-center gap-0.5 rounded-lg border p-0.5 text-[11px]"
              style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
            >
              {(
                [
                  { id: 'apps', label: ko ? '외부 앱' : 'Apps' },
                  { id: 'cli', label: 'CLI' },
                  { id: 'sdk', label: 'SDK' },
                  { id: 'curl', label: 'curl' },
                ] as const
              ).map((tab) => (
                <button
                  key={tab.id}
                  type="button"
                  aria-pressed={snippetTab === tab.id}
                  onClick={() => setSnippetTab(tab.id)}
                  className="cursor-pointer rounded-md px-2 py-1 font-semibold transition"
                  style={
                    snippetTab === tab.id
                      ? { backgroundColor: 'var(--surface)', color: 'var(--ink)' }
                      : { color: 'var(--ink-muted)' }
                  }
                >
                  {tab.label}
                </button>
              ))}
            </div>
          </div>

          <div
            className="mt-3 overflow-hidden rounded-xl border"
            style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
          >
            <div
              className="flex items-center justify-between border-b px-3 py-1.5 text-[10.5px]"
              style={{ borderColor: 'var(--border)', color: 'var(--ink-muted)' }}
            >
              <span className="truncate">{proxySnippets[snippetTab].title}</span>
              <button
                type="button"
                onClick={() => void copyText(`snip-${snippetTab}`, proxySnippets[snippetTab].copyCode)}
                className="inline-flex shrink-0 cursor-pointer items-center gap-1 font-semibold"
                style={{ color: copiedId === `snip-${snippetTab}` ? 'var(--ok-ink)' : 'var(--ink-secondary)' }}
              >
                {copiedId === `snip-${snippetTab}` ? <Check className="h-3 w-3" /> : <Copy className="h-3 w-3" />}
                {copiedId === `snip-${snippetTab}` ? (ko ? '복사됨' : 'Copied') : ko ? '복사' : 'Copy'}
              </button>
            </div>
            <pre className="overflow-x-auto p-3 font-mono text-[11px] leading-relaxed" style={{ color: 'var(--ink)' }}>
              <code>{proxySnippets[snippetTab].code}</code>
            </pre>
          </div>
        </div>

        {/* Recent Calls Ledger */}
        <div className="bento-card p-4 lg:col-span-2">
          <h2 className="text-xs font-semibold">
            {ko ? '최근 API 크레딧 호출 로그' : 'Recent API Credit Calls'}
          </h2>
          <p className="mt-0.5 text-[11px]" style={{ color: 'var(--ink-muted)' }}>
            {ko
              ? '스튜디오 · 로컬 프록시 · Claude 세션 API 모드 호출 집계 (프롬프트 미저장)'
              : 'Tracked across Studio, Local Proxy, and Claude API mode (no prompts saved)'}
          </p>
          <div className="mt-3 max-h-56 space-y-1.5 overflow-y-auto pr-0.5">
            {(status?.recent_calls ?? []).length === 0 ? (
              <p
                className="rounded-xl border border-dashed px-3 py-6 text-center text-[11px]"
                style={{ borderColor: 'var(--border)', color: 'var(--ink-muted)' }}
              >
                {ko ? '아직 기록된 API 호출이 없습니다.' : 'No API credit calls recorded yet.'}
              </p>
            ) : (
              (status?.recent_calls ?? []).map((call) => {
                const meta = providerMeta(call.provider);
                const srcLabel =
                  call.source === 'claude_harness'
                    ? ko ? 'Claude 세션' : 'Session'
                    : call.source === 'proxy'
                      ? ko ? '프록시' : 'Proxy'
                      : ko ? '스튜디오' : 'Studio';
                return (
                  <div
                    key={call.id}
                    className="flex items-center justify-between gap-2 rounded-lg border px-2.5 py-1.5 text-[11px]"
                    style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
                  >
                    <div className="min-w-0">
                      <div className="flex items-center gap-1.5">
                        <span className="h-1.5 w-1.5 shrink-0 rounded-full" style={{ backgroundColor: meta.dotColor }} />
                        <span className="truncate font-mono text-[10.5px] font-semibold">
                          {call.model || maskIdentity(call.account_label, privacy)}
                        </span>
                        <span
                          className="rounded px-1 py-0.5 text-[9.5px]"
                          style={{ backgroundColor: 'var(--surface)', color: 'var(--ink-muted)' }}
                        >
                          {srcLabel}
                        </span>
                        {call.failovers > 0 && (
                          <span
                            className="rounded px-1 py-0.5 text-[9.5px] font-semibold"
                            style={warnPill}
                          >
                            ⚡{call.failovers}
                          </span>
                        )}
                      </div>
                      <div className="truncate text-[10px]" style={{ color: 'var(--ink-muted)' }}>
                        {maskIdentity(call.account_label, privacy)} · {fmtTokens(call.input_tokens + call.output_tokens)} tok
                      </div>
                    </div>
                    <div className="shrink-0 text-right font-mono-num">
                      <div
                        className="text-[11px] font-semibold"
                        style={{ color: call.status >= 400 ? 'var(--warn-ink)' : 'var(--ok-ink)' }}
                      >
                        {call.status >= 400 ? `HTTP ${call.status}` : fmtUsd(call.est_cost_usd, true)}
                      </div>
                      <div className="text-[9.5px]" style={{ color: 'var(--ink-muted)' }}>
                        {call.latency_ms > 0 ? `${(call.latency_ms / 1000).toFixed(1)}s` : call.status >= 400 ? 'ERR' : 'OK'}
                      </div>
                    </div>
                  </div>
                );
              })
            )}
          </div>
        </div>
      </section>
    </main>
  );
}
