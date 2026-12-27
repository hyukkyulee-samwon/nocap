import { memo, useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import {
  Archive,
  ArrowLeft,
  Brain,
  Check,
  Copy,
  Database,
  Download,
  FolderOpen,
  HardDrive,
  Loader2,
  RefreshCw,
  Search,
  ShieldCheck,
  Sparkles,
} from 'lucide-react';
import { CloseButton, ModalShell, modalBody, modalHeader, tr, useEscape } from './modalShared';
import { api } from '../api';
import { privateChatTitle } from '../utils';
import type { Lang } from '../i18n';
import type {
  ProviderKind,
  VaultSearchResponse,
  VaultSessionRecord,
  VaultStatusResponse,
  VaultSyncResult,
  VaultTurn,
} from '../types';

interface Props {
  open: boolean;
  onClose: () => void;
  onToast?: (msg: string) => void;
  lang: Lang;
  privacy: boolean;
}

type VaultTab = 'browse' | 'months';
type VaultProvider = 'all' | ProviderKind;
type VaultSearch = { q: string; provider: VaultProvider; limit: number; result?: VaultSearchResponse; error?: string };

export function recentVaultSessions<T extends { provider: string }>(sessions: T[], provider: VaultProvider) {
  return sessions.filter((s) => provider === 'all' || s.provider === provider).slice(0, 20);
}

export function vaultSearchRequest(query: string, provider: VaultProvider): VaultSearch | null {
  const q = query.trim();
  return q ? { q, provider, limit: 40 } : null;
}

export function finishVaultSearch(current: VaultSearch | null, request: VaultSearch, answer: VaultSearchResponse | string) {
  if (current !== request) return current;
  return typeof answer === 'string' ? { ...request, error: answer } : { ...request, result: answer };
}

// The modal unmounts on close, but the server keeps archiving.
let pendingSync: Promise<VaultSyncResult> | null = null;
export function syncVaultOnce(start = api.syncVault) {
  return pendingSync ??= start().finally(() => { pendingSync = null; });
}

export function shouldBootstrapVault(status: Pick<VaultStatusResponse, 'auto_sync' | 'total_sessions' | 'last_sync_at'>, following: boolean, bootstrapped: boolean) {
  return status.auto_sync && !following && !bootstrapped && status.total_sessions === 0 && !status.last_sync_at;
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  if (bytes >= 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${bytes} B`;
}

function providerLabel(p: string): string {
  if (p === 'claude') return 'Claude';
  if (p === 'codex') return 'Codex';
  if (p === 'antigravity') return 'Antigravity';
  return p;
}

export function vaultMarkdown(session: VaultSessionRecord) {
  return [
    `# ${providerLabel(session.provider)} Session (${session.started_at})`,
    session.project ? `Project: ${session.project}` : '',
    session.models.length ? `Models: ${session.models.join(', ')}` : '',
    '',
    ...session.turns.map((turn) =>
      `### ${turn.role === 'user' ? 'User' : `Assistant${turn.model ? ` (${turn.model})` : ''}`} · ${turn.ts}\n\n${turn.text}\n`,
    ),
  ].filter(Boolean).join('\n');
}

function providerColor(p: string): string {
  if (p === 'claude') return 'var(--provider-claude)';
  if (p === 'codex') return 'var(--provider-codex)';
  if (p === 'antigravity') return 'var(--provider-antigravity)';
  return 'var(--ink-muted)';
}

function formatShortTime(iso: string | null | undefined, ko: boolean): string {
  if (!iso) return ko ? '아직 동기화 안 됨' : 'Never synced';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

const SessionTurns = memo(function SessionTurns({ turns, provider, ko }: { turns: VaultTurn[]; provider: string; ko: boolean }) {
  return (
    <div className="space-y-2.5">
      {turns.map((turn, idx) => {
        const isUser = turn.role === 'user';
        return (
          <div
            key={`${turn.ts}-${idx}`}
            className="rounded-[7px] border px-3.5 py-3 text-xs leading-relaxed"
            style={{
              backgroundColor: isUser ? 'var(--surface-subtle)' : 'var(--surface)',
              borderColor: 'var(--border)',
            }}
          >
            <div className="mb-1.5 flex flex-wrap items-center justify-between gap-2 text-[10.5px]">
              <div className="flex items-center gap-1.5">
                <span
                  className="rounded px-1.5 py-0.5 font-bold"
                  style={
                    isUser
                      ? { backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' }
                      : { backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }
                  }
                >
                  {isUser ? (ko ? '나' : 'You') : turn.model || providerLabel(provider)}
                </span>
                {turn.tools && turn.tools.length > 0 && (
                  <span style={{ color: 'var(--ink-muted)' }}>
                    {ko ? '도구: ' : 'Tools: '}
                    {turn.tools.slice(0, 6).join(', ')}
                    {turn.tools.length > 6 ? ` +${turn.tools.length - 6}` : ''}
                  </span>
                )}
              </div>
              <span className="font-mono-num" style={{ color: 'var(--ink-muted)' }}>
                {formatShortTime(turn.ts, ko)}
              </span>
            </div>
            <pre className="whitespace-pre-wrap break-words font-sans text-[12px] leading-relaxed">
              {turn.text}
            </pre>
          </div>
        );
      })}
    </div>
  );
});

export default function VaultModal({ open, onClose, onToast, lang, privacy }: Props) {
  const ko = lang === 'ko';
  const t = tr(ko);
  const [status, setStatus] = useState<VaultStatusResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [syncing, setSyncing] = useState(!!pendingSync);
  const [savingSettings, setSavingSettings] = useState(false);
  const [exporting, setExporting] = useState<'sft_jsonl' | 'archive_jsonl' | null>(null);
  const [vaultError, setError] = useState<string | null>(null);
  const [failureToast, setFailureToast] = useState<{ text: string } | null>(null);

  const [tab, setTab] = useState<VaultTab>('browse');
  const [query, setQuery] = useState('');
  const [providerFilter, setProviderFilter] = useState<VaultProvider>('all');
  const [search, setSearch] = useState<VaultSearch | null>(null);
  const searching = !!search && !search.result && search.error === undefined;
  const searchRes = search?.result;

  const [selectedSession, setSelectedSession] = useState<VaultSessionRecord | null>(null);
  const [loadingSession, setLoadingSession] = useState(false);
  const [copiedSession, setCopiedSession] = useState(false);

  const autoBootstrappedRef = useRef(false);
  const statusSeq = useRef(0);
  const closeLocked = savingSettings || !!exporting;
  const settingsDisabled = savingSettings || syncing || loadingSession || !!exporting;

  const runSync = useCallback(async (silent = false) => {
    if (!silent && pendingSync) return;
    const seq = statusSeq.current;
    setSyncing(true);
    setError(null);
    let res: VaultSyncResult;
    try {
      res = await syncVaultOnce();
    } catch (e) {
      const message = t('볼트 동기화에 실패했습니다.', 'Vault sync failed.');
      if (seq === statusSeq.current) setError(e instanceof Error ? e.message : message);
      else if (!silent) onToast?.(message);
      return;
    } finally {
      if (seq === statusSeq.current) setSyncing(false);
    }
    if (seq === statusSeq.current) {
      ++statusSeq.current; // A status read started during sync may still return the older archive.
      setStatus(res.status);
      setLoading(false);
      setError(null);
    }
    if (!silent) {
      const msg = ko
        ? `볼트 동기화 완료: 신규 ${res.new_sessions} · 갱신 ${res.updated_sessions} · 총 ${res.status.total_sessions.toLocaleString()}세션 (${formatBytes(res.status.compressed_disk_bytes)} · ${res.sync_ms}ms)`
        : `Vault synced: +${res.new_sessions} new, ${res.updated_sessions} updated, ${res.status.total_sessions.toLocaleString()} sessions (${formatBytes(res.status.compressed_disk_bytes)} · ${res.sync_ms}ms)`;
      onToast?.(msg);
    }
  }, [ko, onToast]);

  const loadStatus = useCallback(async () => {
    const seq = ++statusSeq.current;
    const following = !!pendingSync;
    setLoading(true);
    setError(null);
    if (following) void runSync(true);
    else setSyncing(false);
    try {
      const st = await api.getVaultStatus();
      if (seq !== statusSeq.current) return;
      setStatus(st);
      if (shouldBootstrapVault(st, following, autoBootstrappedRef.current)) {
        autoBootstrappedRef.current = true;
        void runSync(true);
      }
    } catch (e) {
      if (seq === statusSeq.current) setError(e instanceof Error ? e.message : ko ? '볼트 상태 조회 실패' : 'Failed to load vault');
    } finally {
      if (seq === statusSeq.current) setLoading(false);
    }
  }, [ko, runSync]);

  useLayoutEffect(() => {
    if (!open) return;
    void loadStatus();
    return () => { ++statusSeq.current; };
  }, [open, loadStatus]);

  useEffect(() => {
    if (!failureToast) return;
    const timer = window.setTimeout(() => setFailureToast(null), 3200);
    return () => window.clearTimeout(timer);
  }, [failureToast]);

  useEscape(open, () => {
    if (selectedSession) setSelectedSession(null);
    else onClose();
  }, () => closeLocked);

  const handleToggleSetting = async (key: 'auto_sync' | 'redact_secrets', nextVal: boolean) => {
    if (!status || settingsDisabled) return;
    setSavingSettings(true);
    try {
      const updated = await api.updateVaultSettings({ [key]: nextVal });
      setStatus(updated);
      // Invalidate both displayed snippets and any outstanding unmasked search.
      if (key === 'redact_secrets') setSearch(null);
      onToast?.(
        key === 'auto_sync'
          ? ko
            ? `30분 자동 백업 ${nextVal ? '켜짐' : '꺼짐'}`
            : `Auto-archive ${nextVal ? 'enabled' : 'paused'}`
          : ko
            ? `비밀키 자동 마스킹 ${nextVal ? '켜짐' : '꺼짐'}`
            : `Secret redaction ${nextVal ? 'enabled' : 'disabled'}`,
      );
    } catch (e) {
      setError(e instanceof Error ? e.message : ko ? '설정 저장 실패' : 'Failed to save setting');
    } finally {
      setSavingSettings(false);
    }
  };

  const handleSearch = async (text: string, provider = providerFilter) => {
    const request = vaultSearchRequest(text, provider);
    setSearch(request);
    setError(null);
    if (!request) return;
    let answer: VaultSearchResponse | string;
    try {
      answer = await api.searchVault(request.q, request.provider, request.limit);
    } catch (err) {
      answer = err instanceof Error && err.message ? err.message : t('검색 실패', 'Search failed');
    }
    setSearch(current => finishVaultSearch(current, request, answer));
  };

  const handleProviderChange = (provider: VaultProvider) => {
    if (provider === providerFilter) return;
    setProviderFilter(provider);
    if (search) void handleSearch(search.q, provider);
  };

  const handleOpenSession = async (sessionKey: string) => {
    setLoadingSession(true);
    setError(null);
    try {
      const rec = await api.getVaultSession(sessionKey);
      setSelectedSession(rec);
      setCopiedSession(false);
    } catch (err) {
      setError(err instanceof Error ? err.message : ko ? '세션 열기 실패' : 'Failed to open session');
    } finally {
      setLoadingSession(false);
    }
  };

  const handleExport = async (format: 'sft_jsonl' | 'archive_jsonl') => {
    setExporting(format);
    setError(null);
    try {
      const res = await api.exportVault(format, true);
      onToast?.(
        ko
          ? `내보내기 완료: ${res.sessions_exported.toLocaleString()}세션 · ${res.turns_exported.toLocaleString()}턴 (${formatBytes(res.file_bytes)})`
          : `Exported ${res.sessions_exported.toLocaleString()} sessions · ${res.turns_exported.toLocaleString()} turns (${formatBytes(res.file_bytes)})`,
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : ko ? '내보내기 실패' : 'Export failed');
    } finally {
      setExporting(null);
    }
  };

  const handleOpenFolder = async () => {
    const result = await api.openVaultFolder().catch(() => null);
    if (!result?.ok) setFailureToast({ text: t('볼트 폴더를 열지 못했습니다.', 'Could not open the vault folder.') });
  };

  if (!open) return null;

  const error = vaultError || (!selectedSession && tab === 'browse' && search?.error);
  const filteredRecent = recentVaultSessions(status?.recent_sessions ?? [], providerFilter);
  const hiddenChat = (provider: string) => privateChatTitle(providerLabel(provider), ko);

  const handleCopySessionMarkdown = async () => {
    if (!selectedSession || privacy) return;
    try {
      await navigator.clipboard.writeText(vaultMarkdown(selectedSession));
      setCopiedSession(true);
      onToast?.(ko ? '대화 내용을 마크다운으로 복사했습니다.' : 'Copied conversation as Markdown.');
      setTimeout(() => setCopiedSession(false), 1800);
    } catch {
      setCopiedSession(false);
      setFailureToast({ text: t('대화 내용을 마크다운으로 복사하지 못했습니다.', 'Could not copy the conversation as Markdown.') });
    }
  };

  return (
    <ModalShell framed className="max-w-4xl" onClose={onClose} canClose={() => !closeLocked} label={ko ? '개인 AI 볼트' : 'Personal AI Vault'}>
        {/* The app toast is behind the portalled backdrop. */}
        {failureToast && (
          <div role="alert" className="pointer-events-none fixed bottom-5 right-5 z-10 max-w-[90vw] rounded-[7px] border border-(--border-strong) bg-(--btn-primary-bg) px-3.5 py-2 text-xs font-semibold text-(--btn-primary-ink) shadow-xl">
            {failureToast.text}
          </div>
        )}
        <header className={modalHeader + ' flex-wrap justify-between'}>
          <div className="flex items-center gap-2.5">
            <div
              className="flex h-8 w-8 items-center justify-center rounded-[7px] border"
              style={{ backgroundColor: 'var(--ok-bg)', borderColor: 'var(--ok-border)', color: 'var(--ok-ink)' }}
            >
              <Brain className="h-4.5 w-4.5" />
            </div>
            <div>
              <div className="flex items-center gap-2">
                <h2 className="text-sm font-bold tracking-tight">
                  {ko ? '개인 AI 볼트' : 'Personal AI Vault'}
                </h2>
                <span
                  className="inline-flex items-center gap-1 rounded-[4px] border px-1.5 py-0.5 font-mono text-[10px] font-semibold"
                  style={{ backgroundColor: 'var(--ok-bg)', borderColor: 'var(--ok-border)', color: 'var(--ok-ink)' }}
                >
                  <ShieldCheck className="h-2.5 w-2.5" />
                  {ko ? '100% 로컬 · Zstd 영구 보관' : '100% Local · Zstd Archive'}
                </span>
              </div>
              <p className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                {ko
                  ? '각 앱이 오래된 기록을 지우기 전에 질문·AI 답변만 정제 압축해 내 개인 AI 자산으로 보관합니다.'
                  : 'Automatically preserves clean user & AI turns in compressed local shards before apps rotate old logs.'}
              </p>
            </div>
          </div>

          <div className="flex items-center gap-1.5">
            <button
              type="button"
              disabled={loading || syncing || savingSettings}
              onClick={() => void runSync()}
              className="te-key-primary inline-flex items-center gap-1.5 rounded-[6px] px-3 py-1.5 text-xs font-semibold cursor-pointer disabled:opacity-50"
            >
              {syncing ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <RefreshCw className="h-3.5 w-3.5" />
              )}
              {syncing
                ? ko
                  ? '동기화 중...'
                  : 'Syncing...'
                : ko
                  ? '지금 동기화'
                  : 'Sync Now'}
            </button>
            <button
              type="button"
              onClick={handleOpenFolder}
              title={privacy ? undefined : status?.vault_dir}
              className="te-key inline-flex items-center gap-1 rounded-[6px] px-2.5 py-1.5 text-xs font-medium cursor-pointer"
            >
              <FolderOpen className="h-3.5 w-3.5" />
              <span className="hidden sm:inline">{ko ? '폴더' : 'Folder'}</span>
            </button>
            <CloseButton onClick={onClose} disabled={closeLocked} label={ko ? '닫기' : 'Close'} />
          </div>
        </header>

        <div className={modalBody + ' space-y-4'}>
          {error && (
            <div
              className="rounded-[7px] border px-3.5 py-2.5 text-xs font-medium"
              style={{
                backgroundColor: 'var(--danger-bg)',
                borderColor: 'var(--danger-border)',
                color: 'var(--danger-ink)',
              }}
            >
              {privacy ? t('볼트 작업을 완료하지 못했습니다.', 'Could not complete the vault operation.') : error}
            </div>
          )}

          {loading && !status ? (
            <div className="flex items-center justify-center py-12 text-xs" style={{ color: 'var(--ink-muted)' }}>
              <Loader2 className="mr-2 h-4 w-4 animate-spin" />
              {syncing ? t('볼트 동기화 중…', 'Syncing vault…') : t('볼트 상태 불러오는 중...', 'Loading vault status...')}
            </div>
          ) : selectedSession ? (
            /* Session Reader View */
            <div className="space-y-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <button
                  type="button"
                  onClick={() => setSelectedSession(null)}
                  className="inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1 text-xs font-semibold transition hover:opacity-80 cursor-pointer"
                  style={{
                    backgroundColor: 'var(--surface-subtle)',
                    borderColor: 'var(--border)',
                    color: 'var(--ink)',
                  }}
                >
                  <ArrowLeft className="h-3.5 w-3.5" />
                  {ko ? '목록으로' : 'Back'}
                </button>
                <div className="flex flex-wrap items-center gap-1.5 text-[11px]">
                  <span
                    className="inline-flex items-center gap-1.5 rounded-[4px] border px-2 py-0.5 font-mono text-[10.5px] font-semibold"
                    style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)', color: 'var(--ink)' }}
                  >
                    <span className="h-2 w-2 rounded-full" style={{ backgroundColor: providerColor(selectedSession.provider) }} />
                    {providerLabel(selectedSession.provider)}
                  </span>
                  {selectedSession.project && (
                    <span
                      className="rounded-md px-2 py-0.5 font-medium"
                      style={{ backgroundColor: 'var(--surface-subtle)', color: 'var(--ink-secondary)' }}
                    >
                      {privacy ? t('워크스페이스', 'workspace') : selectedSession.project}
                    </span>
                  )}
                  <span style={{ color: 'var(--ink-muted)' }}>
                    {formatShortTime(selectedSession.started_at, ko)} · {selectedSession.turns.length}
                    {ko ? '턴' : ' turns'}
                  </span>
                  {!privacy && <button
                    type="button"
                    onClick={() => void handleCopySessionMarkdown()}
                    className="inline-flex items-center gap-1 rounded-lg border px-2 py-1 text-[11px] font-medium transition hover:opacity-80 cursor-pointer"
                    style={{
                      backgroundColor: 'var(--surface-subtle)',
                      borderColor: 'var(--border)',
                      color: 'var(--ink-secondary)',
                    }}
                  >
                    {copiedSession ? <Check className="h-3 w-3" /> : <Copy className="h-3 w-3" />}
                    {copiedSession ? (ko ? '복사됨' : 'Copied') : 'Markdown'}
                  </button>}
                </div>
              </div>

              {privacy ? <p className="text-xs">{hiddenChat(selectedSession.provider)}</p>
                : <SessionTurns turns={selectedSession.turns} provider={selectedSession.provider} ko={ko} />}
            </div>
          ) : status ? (
            <>
              {/* Hero Stats Grid */}
              <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-4">
                <div className="te-well rounded-[8px] p-3">
                  <div className="flex items-center justify-between text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                    <span>{ko ? '영구 보관 세션' : 'Archived Sessions'}</span>
                    <Archive className="h-3.5 w-3.5 opacity-70" />
                  </div>
                  <div className="mt-1 font-mono-num text-xl font-bold tracking-tight">
                    {status.total_sessions.toLocaleString()}
                  </div>
                  <div className="mt-0.5 font-mono-num text-[10.5px]" style={{ color: 'var(--ink-secondary)' }}>
                    {ko
                      ? `질문 ${status.total_user_turns.toLocaleString()} · 답변 ${status.total_assistant_turns.toLocaleString()}`
                      : `${status.total_user_turns.toLocaleString()} user · ${status.total_assistant_turns.toLocaleString()} AI`}
                  </div>
                </div>

                <div className="te-well rounded-[8px] p-3">
                  <div className="flex items-center justify-between text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                    <span>{ko ? '실제 디스크 용량' : 'Disk Footprint'}</span>
                    <HardDrive className="h-3.5 w-3.5 opacity-70" />
                  </div>
                  <div className="mt-1 flex items-baseline gap-1.5">
                    <span className="font-mono-num text-xl font-bold tracking-tight" style={{ color: 'var(--ok-ink)' }}>
                      {formatBytes(status.compressed_disk_bytes)}
                    </span>
                    {status.compression_ratio > 1 && (
                      <span
                        className="rounded-[4px] border px-1.5 py-px font-mono-num text-[10px] font-bold"
                        style={{ backgroundColor: 'var(--ok-bg)', borderColor: 'var(--ok-border)', color: 'var(--ok-ink)' }}
                      >
                        {status.compression_ratio.toFixed(0)}×
                      </span>
                    )}
                  </div>
                  <div className="mt-0.5 text-[10.5px]" style={{ color: 'var(--ink-secondary)' }}>
                    {ko
                      ? `원본 ${formatBytes(status.raw_source_bytes)} 정제·압축`
                      : `From ${formatBytes(status.raw_source_bytes)} raw logs`}
                  </div>
                </div>

                <div className="te-well rounded-[8px] p-3">
                  <div className="flex items-center justify-between text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                    <span>{ko ? '보관 기간' : 'Archive Span'}</span>
                    <Database className="h-3.5 w-3.5 opacity-70" />
                  </div>
                  <div className="mt-1 font-mono-num text-sm font-bold leading-snug">
                    {status.since ? `${status.since}` : '—'}
                    <div className="text-[11px] font-medium" style={{ color: 'var(--ink-secondary)' }}>
                      ~ {status.until ?? '—'}
                    </div>
                  </div>
                  <div className="mt-0.5 text-[10.5px]" style={{ color: 'var(--ink-secondary)' }}>
                    {status.preserved_after_deletion > 0
                      ? ko
                        ? `원본 삭제 후 보존 ${status.preserved_after_deletion}건`
                        : `${status.preserved_after_deletion} survived deletion`
                      : ko
                        ? `월별 샤드 ${status.months.length}개`
                        : `${status.months.length} monthly shards`}
                  </div>
                </div>

                <div className="te-well rounded-[8px] p-3">
                  <div className="flex items-center justify-between text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                    <span>{ko ? '자동 백업 · 보안' : 'Auto & Safety'}</span>
                    <ShieldCheck className="h-3.5 w-3.5 opacity-70" />
                  </div>
                  <div className="mt-1 text-xs font-bold">
                    {status.auto_sync
                      ? ko
                        ? `${status.sync_interval_mins}분마다 자동 보관`
                        : `Every ${status.sync_interval_mins}m auto`
                      : ko
                        ? '수동 보관 모드'
                        : 'Manual mode'}
                  </div>
                  <div className="mt-1 text-[10.5px]" style={{ color: 'var(--ink-secondary)' }}>
                    {ko
                      ? `비밀키 ${status.total_redactions.toLocaleString()}건 자동 가림`
                      : `${status.total_redactions.toLocaleString()} secrets redacted`}
                  </div>
                </div>
              </div>

              {/* Provider pills + Settings toggles */}
              <div
                className="flex flex-wrap items-center justify-between gap-2.5 rounded-[8px] border px-3.5 py-2.5"
                style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
              >
                <div className="flex flex-wrap items-center gap-2 text-xs">
                  {status.providers.map((p) => (
                    <span
                      key={p.provider}
                      className="inline-flex items-center gap-1.5 rounded-[5px] border px-2 py-0.5 text-[11px] font-semibold"
                      style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}
                    >
                      <span
                        className="h-2 w-2 rounded-full"
                        style={{ backgroundColor: providerColor(p.provider) }}
                      />
                      <span>{providerLabel(p.provider)}</span>
                      <span className="font-mono-num" style={{ color: 'var(--ink-muted)' }}>
                        {p.sessions.toLocaleString()}
                      </span>
                    </span>
                  ))}
                  <span className="font-mono-num text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                    {ko ? '최근 동기화: ' : 'Last sync: '}
                    {formatShortTime(status.last_sync_at, ko)}
                  </span>
                </div>

                <div className="flex flex-wrap items-center gap-3 text-[11px]">
                  <label className="inline-flex items-center gap-1.5 cursor-pointer has-disabled:cursor-not-allowed select-none">
                    <input
                      type="checkbox"
                      disabled={settingsDisabled}
                      checked={status.auto_sync}
                      onChange={(e) => void handleToggleSetting('auto_sync', e.target.checked)}
                      className="h-3.5 w-3.5 accent-[var(--ink)] cursor-pointer disabled:cursor-not-allowed"
                    />
                    <span className="font-medium">
                      {ko ? '30분 자동 백업' : 'Auto-archive (30m)'}
                    </span>
                  </label>
                  <label className="inline-flex items-center gap-1.5 cursor-pointer has-disabled:cursor-not-allowed select-none">
                    <input
                      type="checkbox"
                      disabled={settingsDisabled}
                      checked={status.redact_secrets}
                      onChange={(e) => void handleToggleSetting('redact_secrets', e.target.checked)}
                      className="h-3.5 w-3.5 accent-[var(--ink)] cursor-pointer disabled:cursor-not-allowed"
                    />
                    <span className="font-medium">
                      {ko ? 'API 키·토큰 자동 가림' : 'Redact API keys'}
                    </span>
                  </label>
                </div>
              </div>

              {/* Export for My Personal AI */}
              <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                <button
                  type="button"
                  disabled={savingSettings || exporting !== null || status.total_sessions === 0}
                  onClick={() => void handleExport('sft_jsonl')}
                  className="te-key flex items-center justify-between gap-3 rounded-[8px] px-3.5 py-3 text-left cursor-pointer disabled:opacity-45"
                >
                  <div className="min-w-0">
                    <div className="flex items-center gap-1.5 text-xs font-bold">
                      <Sparkles className="h-3.5 w-3.5 shrink-0" style={{ color: 'var(--ok-ink)' }} />
                      <span>
                        {ko ? '나만의 AI 파인튜닝용 내보내기 (SFT)' : 'Export Fine-Tuning Dataset (SFT)'}
                      </span>
                    </div>
                    <p className="mt-0.5 break-keep text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                      {ko
                        ? 'OpenAI · MLX · Unsloth · Axolotl 호환 ChatML JSONL로 Downloads 저장'
                        : 'Standard ChatML messages JSONL for OpenAI, MLX, Unsloth & Axolotl'}
                    </p>
                  </div>
                  <div className="shrink-0">
                    {exporting === 'sft_jsonl' ? (
                      <Loader2 className="h-4 w-4 animate-spin" />
                    ) : (
                      <Download className="h-4 w-4 opacity-75" />
                    )}
                  </div>
                </button>

                <button
                  type="button"
                  disabled={savingSettings || exporting !== null || status.total_sessions === 0}
                  onClick={() => void handleExport('archive_jsonl')}
                  className="te-key flex items-center justify-between gap-3 rounded-[8px] px-3.5 py-3 text-left cursor-pointer disabled:opacity-45"
                >
                  <div className="min-w-0">
                    <div className="flex items-center gap-1.5 text-xs font-bold">
                      <Database className="h-3.5 w-3.5 shrink-0" style={{ color: 'var(--info-ink, var(--provider-antigravity, #2563eb))' }} />
                      <span>
                        {ko ? 'RAG · 개인 메모리 전체 아카이브 내보내기' : 'Export Full RAG / Memory Archive'}
                      </span>
                    </div>
                    <p className="mt-0.5 break-keep text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                      {ko
                        ? '타임스탬프·모델·프로젝트·사용 도구까지 모두 담긴 구조화 JSONL 저장'
                        : 'Full structured JSONL with timestamps, models, projects & tool names'}
                    </p>
                  </div>
                  <div className="shrink-0">
                    {exporting === 'archive_jsonl' ? (
                      <Loader2 className="h-4 w-4 animate-spin" />
                    ) : (
                      <Download className="h-4 w-4 opacity-75" />
                    )}
                  </div>
                </button>
              </div>

              {/* Explorer Tabs + Search */}
              <div className="space-y-2.5">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="te-well inline-flex items-center gap-0.5 rounded-[7px] p-0.5 text-xs">
                    <button
                      type="button"
                      onClick={() => setTab('browse')}
                      className={tab === 'browse' ? 'te-key-primary rounded-[5px] px-2.5 py-1 font-semibold cursor-pointer' : 'rounded-[5px] px-2.5 py-1 font-medium text-[var(--ink-muted)] transition-colors hover:text-[var(--ink)] cursor-pointer'}
                    >
                      {ko ? '대화 검색 · 열람' : 'Search & Browse'}
                    </button>
                    <button
                      type="button"
                      onClick={() => setTab('months')}
                      className={tab === 'months' ? 'te-key-primary rounded-[5px] px-2.5 py-1 font-semibold cursor-pointer' : 'rounded-[5px] px-2.5 py-1 font-medium text-[var(--ink-muted)] transition-colors hover:text-[var(--ink)] cursor-pointer'}
                    >
                      {ko ? `월별 압축 파일 (${status.months.length})` : `Monthly Shards (${status.months.length})`}
                    </button>
                  </div>

                  {tab === 'browse' && (
                    <div className="flex flex-wrap items-center gap-1.5">
                      {(['all', 'claude', 'codex', 'antigravity'] as const).map((p) => (
                        <button
                          key={p}
                          type="button"
                          onClick={() => handleProviderChange(p)}
                          className={providerFilter === p ? 'te-key-primary rounded-[5px] px-2 py-1 text-[11px] font-semibold cursor-pointer' : 'te-key rounded-[5px] px-2 py-1 text-[11px] font-medium cursor-pointer'}
                        >
                          {p === 'all' ? (ko ? '전체' : 'All') : providerLabel(p)}
                        </button>
                      ))}
                    </div>
                  )}
                </div>

                {tab === 'browse' ? (
                  <div className="space-y-2.5">
                    <form onSubmit={(e) => { e.preventDefault(); void handleSearch(query); }} className="flex gap-2">
                      <div className="relative flex-1">
                        <Search
                          className="pointer-events-none absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2"
                          style={{ color: 'var(--ink-muted)' }}
                        />
                        <input
                          type="text"
                          value={query}
                          onChange={(e) => {
                            setQuery(e.target.value);
                            if (!e.target.value.trim()) void handleSearch('');
                          }}
                          placeholder={
                            ko
                              ? '과거 Claude · Codex · Antigravity 대화 전체에서 키워드 검색 (원본 삭제된 대화 포함)...'
                              : 'Search across all archived Claude, Codex & Antigravity conversations...'
                          }
                          className="te-well w-full rounded-[7px] py-2 pl-8.5 pr-3 text-xs outline-none focus:border-[var(--border-strong)]"
                          style={{ color: 'var(--ink)' }}
                        />
                      </div>
                      <button
                        type="submit"
                        disabled={searching || !query.trim()}
                        className="te-key-primary inline-flex items-center gap-1.5 rounded-[7px] px-3.5 py-2 text-xs font-semibold cursor-pointer disabled:opacity-45"
                      >
                        {searching ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <Search className="h-3.5 w-3.5" />}
                        {ko ? '검색' : 'Search'}
                      </button>
                    </form>

                    {loadingSession && (
                      <div className="flex items-center gap-2 text-xs" style={{ color: 'var(--ink-muted)' }}>
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                        {ko ? '압축 샤드에서 대화 복원 중...' : 'Reading session from Zstd shard...'}
                      </div>
                    )}

                    {searching ? (
                      <div role="status" className="flex items-center gap-2 text-xs" style={{ color: 'var(--ink-muted)' }}>
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                        {t('검색 중...', 'Searching...')}
                      </div>
                    ) : searchRes ? (
                      <div className="space-y-1.5">
                        <div className="flex items-center justify-between text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                          <span>
                            {privacy ? t(`검색 결과 ${searchRes.total_hits}건`, `${searchRes.total_hits} hits`) : ko
                              ? `"${searchRes.query}" 검색 결과 ${searchRes.total_hits}건 (${searchRes.searched_months}개월 · ${searchRes.search_ms}ms)`
                              : `${searchRes.total_hits} hits for "${searchRes.query}" (${searchRes.searched_months} months · ${searchRes.search_ms}ms)`}
                          </span>
                          <button
                            type="button"
                            onClick={() => {
                              setQuery('');
                              void handleSearch('');
                            }}
                            className="underline cursor-pointer"
                          >
                            {ko ? '초기화' : 'Clear'}
                          </button>
                        </div>
                        {searchRes.hits.length === 0 ? (
                          <div
                            className="rounded-[7px] border px-4 py-6 text-center text-xs"
                            style={{ borderColor: 'var(--border)', color: 'var(--ink-muted)' }}
                          >
                            {ko ? '일치하는 보관 대화가 없습니다.' : 'No matching archived conversations found.'}
                          </div>
                        ) : (
                          searchRes.hits.map((h) => (
                            <button
                              key={`${h.session_key}-${h.turn_ts}`}
                              type="button"
                              disabled={savingSettings || loadingSession}
                              onClick={() => void handleOpenSession(h.session_key)}
                              className="w-full rounded-[8px] border px-3.5 py-2.5 text-left transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] cursor-pointer"
                              style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
                            >
                              <div className="flex flex-wrap items-center justify-between gap-2 text-[11px]">
                                <div className="flex items-center gap-1.5">
                                  <span
                                    className="h-2 w-2 rounded-full"
                                    style={{ backgroundColor: providerColor(h.provider) }}
                                  />
                                  <span className="font-bold">{providerLabel(h.provider)}</span>
                                  {h.project && (
                                    <span
                                      className="rounded px-1.5 py-0.5 text-[10px]"
                                      style={{ backgroundColor: 'var(--surface)', color: 'var(--ink-secondary)' }}
                                    >
                                      {privacy ? t('워크스페이스', 'workspace') : h.project}
                                    </span>
                                  )}
                                  {h.source_deleted && (
                                    <span
                                      className="rounded px-1.5 py-0.5 text-[10px] font-semibold"
                                      style={{ backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }}
                                    >
                                      {ko ? '원본 삭제 후 보존' : 'Preserved'}
                                    </span>
                                  )}
                                </div>
                                <span className="font-mono-num" style={{ color: 'var(--ink-muted)' }}>
                                  {formatShortTime(h.turn_ts, ko)} · {h.user_turns + h.assistant_turns}
                                  {ko ? '턴' : 't'}
                                </span>
                              </div>
                              <p className="mt-1 line-clamp-2 text-xs" style={{ color: 'var(--ink-secondary)' }}>
                                {privacy ? hiddenChat(h.provider) : h.snippet}
                              </p>
                            </button>
                          ))
                        )}
                      </div>
                    ) : (
                      <div className="space-y-1.5">
                        <div className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                          {ko ? '최근 보관된 대화 (클릭하면 전문 열람)' : 'Recently archived conversations (click to read)'}
                        </div>
                        {filteredRecent.length === 0 ? (
                          <div
                            className="rounded-[7px] border px-4 py-6 text-center text-xs"
                            style={{ borderColor: 'var(--border)', color: 'var(--ink-muted)' }}
                          >
                            {status.total_sessions > 0
                              ? t('이 AI의 보관된 대화가 없습니다.', 'No archived conversations from this AI.')
                              : syncing
                                ? t('첫 동기화를 진행하고 있습니다...', 'Running initial archive sync...')
                                : t('보관된 대화가 아직 없습니다. 상단 "지금 동기화"를 눌러 시작하세요.', 'No archived conversations yet. Click "Sync Now" to archive.')}
                          </div>
                        ) : (
                          filteredRecent.map((s) => (
                            <button
                              key={s.session_key}
                              type="button"
                              disabled={savingSettings || loadingSession}
                              onClick={() => void handleOpenSession(s.session_key)}
                              className="w-full rounded-[8px] border px-3.5 py-2.5 text-left transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] cursor-pointer"
                              style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
                            >
                              <div className="flex flex-wrap items-center justify-between gap-2 text-[11px]">
                                <div className="flex items-center gap-1.5">
                                  <span
                                    className="h-2 w-2 rounded-full"
                                    style={{ backgroundColor: providerColor(s.provider) }}
                                  />
                                  <span className="font-bold">{providerLabel(s.provider)}</span>
                                  {s.project && (
                                    <span
                                      className="rounded px-1.5 py-0.5 text-[10px]"
                                      style={{ backgroundColor: 'var(--surface)', color: 'var(--ink-secondary)' }}
                                    >
                                      {privacy ? t('워크스페이스', 'workspace') : s.project}
                                    </span>
                                  )}
                                  {s.source_deleted && (
                                    <span
                                      className="rounded px-1.5 py-0.5 text-[10px] font-semibold"
                                      style={{ backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }}
                                    >
                                      {ko ? '원본 삭제 후 보존' : 'Preserved'}
                                    </span>
                                  )}
                                </div>
                                <span className="font-mono-num" style={{ color: 'var(--ink-muted)' }}>
                                  {formatShortTime(s.ended_at, ko)} · {s.user_turns}Q/{s.assistant_turns}A
                                </span>
                              </div>
                              <p className="mt-1 truncate text-xs" style={{ color: 'var(--ink-secondary)' }}>
                                {privacy ? hiddenChat(s.provider) : s.first_prompt || s.session_key}
                              </p>
                            </button>
                          ))
                        )}
                      </div>
                    )}
                  </div>
                ) : (
                  /* Monthly Shards View */
                  <div className="space-y-1.5">
                    {status.months.map((m) => {
                      const ratio =
                        m.compressed_bytes > 0 ? (m.clean_bytes / m.compressed_bytes).toFixed(1) : '—';
                      return (
                        <div
                          key={m.month}
                          className="flex flex-wrap items-center justify-between gap-2 rounded-[8px] border px-3.5 py-2.5 text-xs"
                          style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
                        >
                          <div className="flex items-center gap-2">
                            <span className="font-mono-num font-bold">{m.month}.jsonl.zst</span>
                            <span className="text-[11px]" style={{ color: 'var(--ink-secondary)' }}>
                              {m.sessions.toLocaleString()}
                              {ko ? '세션' : ' sessions'} · {(m.user_turns + m.assistant_turns).toLocaleString()}
                              {ko ? '턴' : ' turns'}
                            </span>
                          </div>
                          <div className="flex items-center gap-2 font-mono-num text-[11px]">
                            <span style={{ color: 'var(--ink-muted)' }}>
                              {formatBytes(m.clean_bytes)} →
                            </span>
                            <span className="font-bold" style={{ color: 'var(--ok-ink)' }}>
                              {formatBytes(m.compressed_bytes)}
                            </span>
                            <span
                              className="rounded-[4px] border px-1.5 py-0.5 text-[10px]"
                              style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)', color: 'var(--ink-muted)' }}
                            >
                              {ratio}×
                            </span>
                          </div>
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>
            </>
          ) : null}
        </div>
    </ModalShell>
  );
}
