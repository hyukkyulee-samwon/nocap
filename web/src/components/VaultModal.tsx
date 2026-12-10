import { useCallback, useEffect, useRef, useState } from 'react';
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
  X,
} from 'lucide-react';
import { api } from '../api';
import type { Lang } from '../i18n';
import type {
  VaultSearchResponse,
  VaultSessionRecord,
  VaultStatusResponse,
} from '../types';

interface Props {
  open: boolean;
  onClose: () => void;
  onToast?: (msg: string) => void;
  lang: Lang;
}

type VaultTab = 'browse' | 'months';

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

function providerColor(p: string): string {
  if (p === 'claude') return '#d97757';
  if (p === 'codex') return '#10a37f';
  if (p === 'antigravity') return '#3b82f6';
  return '#8b5cf6';
}

function formatShortTime(iso: string | null | undefined, ko: boolean): string {
  if (!iso) return ko ? '아직 동기화 안 됨' : 'Never synced';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export default function VaultModal({ open, onClose, onToast, lang }: Props) {
  const ko = lang === 'ko';
  const [status, setStatus] = useState<VaultStatusResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [syncing, setSyncing] = useState(false);
  const [savingSettings, setSavingSettings] = useState(false);
  const [exporting, setExporting] = useState<'sft_jsonl' | 'archive_jsonl' | null>(null);
  const [error, setError] = useState<string | null>(null);

  const [tab, setTab] = useState<VaultTab>('browse');
  const [query, setQuery] = useState('');
  const [providerFilter, setProviderFilter] = useState<'all' | 'claude' | 'codex' | 'antigravity'>('all');
  const [searching, setSearching] = useState(false);
  const [searchRes, setSearchRes] = useState<VaultSearchResponse | null>(null);

  const [selectedSession, setSelectedSession] = useState<VaultSessionRecord | null>(null);
  const [loadingSession, setLoadingSession] = useState(false);
  const [copiedSession, setCopiedSession] = useState(false);

  const autoBootstrappedRef = useRef(false);

  const runSync = useCallback(async (force = false, silent = false) => {
    setSyncing(true);
    setError(null);
    try {
      const res = await api.syncVault(force);
      setStatus(res.status);
      if (!silent) {
        const msg = ko
          ? `볼트 동기화 완료: 신규 ${res.new_sessions} · 갱신 ${res.updated_sessions} · 총 ${res.status.total_sessions.toLocaleString()}세션 (${formatBytes(res.status.compressed_disk_bytes)} · ${res.sync_ms}ms)`
          : `Vault synced: +${res.new_sessions} new, ${res.updated_sessions} updated, ${res.status.total_sessions.toLocaleString()} sessions (${formatBytes(res.status.compressed_disk_bytes)} · ${res.sync_ms}ms)`;
        onToast?.(msg);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : ko ? '동기화 실패' : 'Sync failed');
    } finally {
      setSyncing(false);
    }
  }, [ko, onToast]);

  const loadStatus = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const st = await api.getVaultStatus();
      setStatus(st);
      if (st.total_sessions === 0 && !st.last_sync_at && !autoBootstrappedRef.current) {
        autoBootstrappedRef.current = true;
        void runSync(false, true);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : ko ? '볼트 상태 조회 실패' : 'Failed to load vault');
    } finally {
      setLoading(false);
    }
  }, [ko, runSync]);

  useEffect(() => {
    if (!open) return;
    void loadStatus();
  }, [open, loadStatus]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (selectedSession) {
          setSelectedSession(null);
        } else {
          onClose();
        }
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, onClose, selectedSession]);

  const handleToggleSetting = async (key: 'auto_sync' | 'redact_secrets', nextVal: boolean) => {
    if (!status) return;
    setSavingSettings(true);
    try {
      const updated = await api.updateVaultSettings({ [key]: nextVal });
      setStatus(updated);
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

  const handleSearch = async (e?: React.FormEvent) => {
    if (e) e.preventDefault();
    const trimmed = query.trim();
    if (!trimmed) {
      setSearchRes(null);
      return;
    }
    setSearching(true);
    setError(null);
    try {
      const res = await api.searchVault(trimmed, providerFilter, 40);
      setSearchRes(res);
    } catch (err) {
      setError(err instanceof Error ? err.message : ko ? '검색 실패' : 'Search failed');
    } finally {
      setSearching(false);
    }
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
    try {
      await api.openVaultFolder();
    } catch {
      // ignore
    }
  };

  const handleCopySessionMarkdown = async () => {
    if (!selectedSession) return;
    const md = [
      `# ${providerLabel(selectedSession.provider)} Session (${selectedSession.started_at})`,
      selectedSession.project ? `Project: ${selectedSession.project}` : '',
      selectedSession.models.length ? `Models: ${selectedSession.models.join(', ')}` : '',
      '',
      ...selectedSession.turns.map((t) =>
        `### ${t.role === 'user' ? 'User' : `Assistant${t.model ? ` (${t.model})` : ''}`} · ${t.ts}\n\n${t.text}\n`,
      ),
    ]
      .filter(Boolean)
      .join('\n');
    try {
      await navigator.clipboard.writeText(md);
      setCopiedSession(true);
      onToast?.(ko ? '대화 내용을 마크다운으로 복사했습니다.' : 'Copied conversation as Markdown.');
      setTimeout(() => setCopiedSession(false), 1800);
    } catch {
      // ignore
    }
  };

  if (!open) return null;

  const filteredRecent = (status?.recent_sessions ?? []).filter(
    (s) => providerFilter === 'all' || s.provider === providerFilter,
  );

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/55 p-3 sm:p-5 backdrop-blur-xs"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        className="flex max-h-[90vh] w-full max-w-4xl flex-col overflow-hidden rounded-2xl border shadow-2xl"
        style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)', color: 'var(--ink)' }}
      >
        {/* Header */}
        <div
          className="flex flex-wrap items-center justify-between gap-3 border-b px-5 py-3.5"
          style={{ borderColor: 'var(--border)' }}
        >
          <div className="flex items-center gap-2.5">
            <div
              className="flex h-8 w-8 items-center justify-center rounded-xl text-white shadow-xs"
              style={{ background: 'linear-gradient(135deg, #10b981, #0d9488)' }}
            >
              <Brain className="h-4.5 w-4.5" />
            </div>
            <div>
              <div className="flex items-center gap-2">
                <h2 className="text-sm font-bold tracking-tight">
                  {ko ? '개인 AI 볼트' : 'Personal AI Vault'}
                </h2>
                <span
                  className="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-semibold"
                  style={{ backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }}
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
              disabled={syncing}
              onClick={() => void runSync(false)}
              className="inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-semibold transition hover:opacity-90 cursor-pointer disabled:opacity-50"
              style={{ backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' }}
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
              title={status?.vault_dir || ''}
              className="inline-flex items-center gap-1 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer"
              style={{
                backgroundColor: 'var(--surface-subtle)',
                borderColor: 'var(--border)',
                color: 'var(--ink-secondary)',
              }}
            >
              <FolderOpen className="h-3.5 w-3.5" />
              <span className="hidden sm:inline">{ko ? '폴더' : 'Folder'}</span>
            </button>
            <button
              type="button"
              onClick={onClose}
              aria-label="Close"
              className="rounded-lg p-1.5 transition hover:opacity-75 cursor-pointer"
              style={{ color: 'var(--ink-muted)' }}
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </div>

        {/* Body */}
        <div className="flex-1 overflow-y-auto px-5 py-4 space-y-4">
          {error && (
            <div
              className="rounded-xl border px-3.5 py-2.5 text-xs font-medium"
              style={{
                backgroundColor: 'var(--danger-bg)',
                borderColor: 'var(--danger-border)',
                color: 'var(--danger-ink)',
              }}
            >
              {error}
            </div>
          )}

          {loading && !status ? (
            <div className="flex items-center justify-center py-12 text-xs" style={{ color: 'var(--ink-muted)' }}>
              <Loader2 className="mr-2 h-4 w-4 animate-spin" />
              {ko ? '볼트 상태 불러오는 중...' : 'Loading vault status...'}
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
                    className="rounded-full px-2 py-0.5 font-semibold text-white"
                    style={{ backgroundColor: providerColor(selectedSession.provider) }}
                  >
                    {providerLabel(selectedSession.provider)}
                  </span>
                  {selectedSession.project && (
                    <span
                      className="rounded-md px-2 py-0.5 font-medium"
                      style={{ backgroundColor: 'var(--surface-subtle)', color: 'var(--ink-secondary)' }}
                    >
                      {selectedSession.project}
                    </span>
                  )}
                  <span style={{ color: 'var(--ink-muted)' }}>
                    {formatShortTime(selectedSession.started_at, ko)} · {selectedSession.turns.length}
                    {ko ? '턴' : ' turns'}
                  </span>
                  <button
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
                  </button>
                </div>
              </div>

              <div className="space-y-2.5">
                {selectedSession.turns.map((turn, idx) => {
                  const isUser = turn.role === 'user';
                  return (
                    <div
                      key={`${turn.ts}-${idx}`}
                      className="rounded-xl border px-3.5 py-3 text-xs leading-relaxed"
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
                            {isUser ? (ko ? '나' : 'You') : turn.model || providerLabel(selectedSession.provider)}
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
            </div>
          ) : status ? (
            <>
              {/* Hero Stats Grid */}
              <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-4">
                <div
                  className="rounded-xl border p-3"
                  style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
                >
                  <div className="flex items-center justify-between text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                    <span>{ko ? '영구 보관 세션' : 'Archived Sessions'}</span>
                    <Archive className="h-3.5 w-3.5 opacity-70" />
                  </div>
                  <div className="mt-1 font-mono-num text-xl font-black tracking-tight">
                    {status.total_sessions.toLocaleString()}
                  </div>
                  <div className="mt-0.5 text-[10.5px]" style={{ color: 'var(--ink-secondary)' }}>
                    {ko
                      ? `질문 ${status.total_user_turns.toLocaleString()} · 답변 ${status.total_assistant_turns.toLocaleString()}`
                      : `${status.total_user_turns.toLocaleString()} user · ${status.total_assistant_turns.toLocaleString()} AI`}
                  </div>
                </div>

                <div
                  className="rounded-xl border p-3"
                  style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
                >
                  <div className="flex items-center justify-between text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                    <span>{ko ? '실제 디스크 용량' : 'Disk Footprint'}</span>
                    <HardDrive className="h-3.5 w-3.5 opacity-70" />
                  </div>
                  <div className="mt-1 flex items-baseline gap-1.5">
                    <span className="font-mono-num text-xl font-black tracking-tight text-emerald-600 dark:text-emerald-400">
                      {formatBytes(status.compressed_disk_bytes)}
                    </span>
                    {status.compression_ratio > 1 && (
                      <span
                        className="rounded-full px-1.5 py-0.5 font-mono-num text-[10px] font-bold"
                        style={{ backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }}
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

                <div
                  className="rounded-xl border p-3"
                  style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
                >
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

                <div
                  className="rounded-xl border p-3"
                  style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
                >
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
                className="flex flex-wrap items-center justify-between gap-2.5 rounded-xl border px-3.5 py-2.5"
                style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
              >
                <div className="flex flex-wrap items-center gap-2 text-xs">
                  {status.providers.map((p) => (
                    <span
                      key={p.provider}
                      className="inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1 text-[11px] font-semibold"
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
                  <span className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                    {ko ? '최근 동기화: ' : 'Last sync: '}
                    {formatShortTime(status.last_sync_at, ko)}
                  </span>
                </div>

                <div className="flex flex-wrap items-center gap-3 text-[11px]">
                  <label className="inline-flex items-center gap-1.5 cursor-pointer select-none">
                    <input
                      type="checkbox"
                      disabled={savingSettings}
                      checked={status.auto_sync}
                      onChange={(e) => void handleToggleSetting('auto_sync', e.target.checked)}
                      className="h-3.5 w-3.5 accent-emerald-600 cursor-pointer"
                    />
                    <span className="font-medium">
                      {ko ? '30분 자동 백업' : 'Auto-archive (30m)'}
                    </span>
                  </label>
                  <label className="inline-flex items-center gap-1.5 cursor-pointer select-none">
                    <input
                      type="checkbox"
                      disabled={savingSettings}
                      checked={status.redact_secrets}
                      onChange={(e) => void handleToggleSetting('redact_secrets', e.target.checked)}
                      className="h-3.5 w-3.5 accent-emerald-600 cursor-pointer"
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
                  disabled={exporting !== null || status.total_sessions === 0}
                  onClick={() => void handleExport('sft_jsonl')}
                  className="flex items-center justify-between gap-3 rounded-xl border px-3.5 py-3 text-left transition hover:opacity-90 cursor-pointer disabled:opacity-45"
                  style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
                >
                  <div className="min-w-0">
                    <div className="flex items-center gap-1.5 text-xs font-bold">
                      <Sparkles className="h-3.5 w-3.5 text-emerald-500 shrink-0" />
                      <span>
                        {ko ? '나만의 AI 파인튜닝용 내보내기 (SFT)' : 'Export Fine-Tuning Dataset (SFT)'}
                      </span>
                    </div>
                    <p className="mt-0.5 text-[11px]" style={{ color: 'var(--ink-muted)' }}>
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
                  disabled={exporting !== null || status.total_sessions === 0}
                  onClick={() => void handleExport('archive_jsonl')}
                  className="flex items-center justify-between gap-3 rounded-xl border px-3.5 py-3 text-left transition hover:opacity-90 cursor-pointer disabled:opacity-45"
                  style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
                >
                  <div className="min-w-0">
                    <div className="flex items-center gap-1.5 text-xs font-bold">
                      <Database className="h-3.5 w-3.5 text-sky-500 shrink-0" />
                      <span>
                        {ko ? 'RAG · 개인 메모리 전체 아카이브 내보내기' : 'Export Full RAG / Memory Archive'}
                      </span>
                    </div>
                    <p className="mt-0.5 text-[11px]" style={{ color: 'var(--ink-muted)' }}>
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
                  <div
                    className="inline-flex rounded-lg border p-0.5 text-xs"
                    style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
                  >
                    <button
                      type="button"
                      onClick={() => setTab('browse')}
                      className="rounded-md px-2.5 py-1 font-semibold transition cursor-pointer"
                      style={
                        tab === 'browse'
                          ? { backgroundColor: 'var(--surface)', color: 'var(--ink)' }
                          : { color: 'var(--ink-muted)' }
                      }
                    >
                      {ko ? '대화 검색 · 열람' : 'Search & Browse'}
                    </button>
                    <button
                      type="button"
                      onClick={() => setTab('months')}
                      className="rounded-md px-2.5 py-1 font-semibold transition cursor-pointer"
                      style={
                        tab === 'months'
                          ? { backgroundColor: 'var(--surface)', color: 'var(--ink)' }
                          : { color: 'var(--ink-muted)' }
                      }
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
                          onClick={() => setProviderFilter(p)}
                          className="rounded-md border px-2 py-1 text-[11px] font-semibold transition cursor-pointer"
                          style={
                            providerFilter === p
                              ? {
                                  backgroundColor: 'var(--btn-primary-bg)',
                                  borderColor: 'var(--btn-primary-bg)',
                                  color: 'var(--btn-primary-ink)',
                                }
                              : {
                                  backgroundColor: 'var(--surface-subtle)',
                                  borderColor: 'var(--border)',
                                  color: 'var(--ink-secondary)',
                                }
                          }
                        >
                          {p === 'all' ? (ko ? '전체' : 'All') : providerLabel(p)}
                        </button>
                      ))}
                    </div>
                  )}
                </div>

                {tab === 'browse' ? (
                  <div className="space-y-2.5">
                    <form onSubmit={(e) => void handleSearch(e)} className="flex gap-2">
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
                            if (!e.target.value.trim()) setSearchRes(null);
                          }}
                          placeholder={
                            ko
                              ? '과거 Claude · Codex · Antigravity 대화 전체에서 키워드 검색 (원본 삭제된 대화 포함)...'
                              : 'Search across all archived Claude, Codex & Antigravity conversations...'
                          }
                          className="w-full rounded-xl border py-2 pl-8.5 pr-3 text-xs outline-none transition"
                          style={{
                            backgroundColor: 'var(--surface-subtle)',
                            borderColor: 'var(--border)',
                            color: 'var(--ink)',
                          }}
                        />
                      </div>
                      <button
                        type="submit"
                        disabled={searching || !query.trim()}
                        className="inline-flex items-center gap-1.5 rounded-xl px-3.5 py-2 text-xs font-semibold transition hover:opacity-90 cursor-pointer disabled:opacity-45"
                        style={{ backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' }}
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

                    {searchRes ? (
                      <div className="space-y-1.5">
                        <div className="flex items-center justify-between text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                          <span>
                            {ko
                              ? `"${searchRes.query}" 검색 결과 ${searchRes.total_hits}건 (${searchRes.searched_months}개월 · ${searchRes.search_ms}ms)`
                              : `${searchRes.total_hits} hits for "${searchRes.query}" (${searchRes.searched_months} months · ${searchRes.search_ms}ms)`}
                          </span>
                          <button
                            type="button"
                            onClick={() => {
                              setQuery('');
                              setSearchRes(null);
                            }}
                            className="underline cursor-pointer"
                          >
                            {ko ? '초기화' : 'Clear'}
                          </button>
                        </div>
                        {searchRes.hits.length === 0 ? (
                          <div
                            className="rounded-xl border px-4 py-6 text-center text-xs"
                            style={{ borderColor: 'var(--border)', color: 'var(--ink-muted)' }}
                          >
                            {ko ? '일치하는 보관 대화가 없습니다.' : 'No matching archived conversations found.'}
                          </div>
                        ) : (
                          searchRes.hits.map((h) => (
                            <button
                              key={`${h.session_key}-${h.turn_ts}`}
                              type="button"
                              onClick={() => void handleOpenSession(h.session_key)}
                              className="w-full rounded-xl border px-3.5 py-2.5 text-left transition hover:opacity-85 cursor-pointer"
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
                                      {h.project}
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
                                {h.snippet}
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
                            className="rounded-xl border px-4 py-6 text-center text-xs"
                            style={{ borderColor: 'var(--border)', color: 'var(--ink-muted)' }}
                          >
                            {syncing
                              ? ko
                                ? '첫 동기화를 진행하고 있습니다...'
                                : 'Running initial archive sync...'
                              : ko
                                ? '보관된 대화가 아직 없습니다. 상단 "지금 동기화"를 눌러 시작하세요.'
                                : 'No archived conversations yet. Click "Sync Now" to archive.'}
                          </div>
                        ) : (
                          filteredRecent.map((s) => (
                            <button
                              key={s.session_key}
                              type="button"
                              onClick={() => void handleOpenSession(s.session_key)}
                              className="w-full rounded-xl border px-3.5 py-2.5 text-left transition hover:opacity-85 cursor-pointer"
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
                                      {s.project}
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
                                {s.first_prompt || s.session_key}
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
                          className="flex flex-wrap items-center justify-between gap-2 rounded-xl border px-3.5 py-2.5 text-xs"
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
                            <span className="font-bold text-emerald-600 dark:text-emerald-400">
                              {formatBytes(m.compressed_bytes)}
                            </span>
                            <span
                              className="rounded px-1.5 py-0.5 text-[10px]"
                              style={{ backgroundColor: 'var(--surface)', color: 'var(--ink-muted)' }}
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
      </div>
    </div>
  );
}
