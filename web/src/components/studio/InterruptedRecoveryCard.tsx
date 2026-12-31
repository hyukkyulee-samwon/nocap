import { memo, useCallback, useEffect, useId, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from 'react';
import {
  AlertTriangle, ChevronDown, ChevronRight, EyeOff, GitBranch, Loader2,
  Play, RefreshCw, RotateCcw, ShieldCheck, X,
} from 'lucide-react';
import { api, HttpError } from '../../api';
import type { HarnessThreadSummary, ThreadRecoveryReply } from '../../types';
import { useLatest } from '../modalShared';
import { HardwareLed, ToneChip } from '../InstrumentPrimitives';
import { ProviderMark } from './ProviderControlsBar';

export interface InterruptedRecoveryCardProps {
  thread: HarnessThreadSummary;
  ko: boolean;
  privacy: boolean;
  disabled?: boolean;
  onRecovered: (turnId?: string) => void;
  onDismissed: () => void;
  onToast: (msg: string) => void;
}

const DEFAULT_RESUME_PROMPT =
  'Previous turn was interrupted. Inspect current workspace/git state first, keep valid edits, and continue from where we stopped.';

const L = (ko: boolean, en: string, kr: string) => (ko ? kr : en);

const blockRepeatActivation = (e: ReactKeyboardEvent<HTMLButtonElement>) => {
  if (e.repeat && (e.key === 'Enter' || e.key === ' ')) e.preventDefault();
};

function freshCommandUuid(): string {
  if (typeof globalThis.crypto?.randomUUID === 'function') {
    return globalThis.crypto.randomUUID();
  }
  if (typeof globalThis.crypto?.getRandomValues === 'function') {
    const bytes = new Uint8Array(16);
    globalThis.crypto.getRandomValues(bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    const hex = Array.from(bytes, b => b.toString(16).padStart(2, '0')).join('');
    return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
  }
  return `recover-${Date.now()}-${Math.random().toString(16).slice(2, 10)}`;
}

const RECOVERY_ERRORS: Record<string, [string, string]> = {
  not_interrupted: ['Session is no longer interrupted.', '이미 복구되었거나 중단 상태가 아닙니다.'],
  turn_active: ['A turn is already running in this session.', '이미 실행 중인 턴이 있습니다.'],
  turn_in_progress: ['A turn is already running in this session.', '이미 실행 중인 턴이 있습니다.'],
  permission_denied: ['Write permission required to recover this session.', '이 기기에는 세션 복구 쓰기 권한이 없습니다.'],
  thread_not_found: ['Live session is no longer open.', '라이브 세션이 종료되었습니다.'],
  cli_missing: ['Provider CLI is not installed.', '제공자 CLI가 설치되어 있지 않습니다.'],
  subscription_limit: ['Limit reached. Check your account or continue with another service.', '한도에 도달했습니다. 계정을 확인하거나 다른 서비스로 이어가세요.'],
  monthly_limit: ['Monthly limit reached.', '월간 한도에 도달했습니다.'],
  rate_limit: ['Rate limited. Try again shortly.', '요청 한도에 걸렸습니다. 잠시 후 다시 시도해 주세요.'],
  request_timeout: ['Recovery request timed out.', '복구 요청 시간이 초과되었습니다.'],
};

function formatRecoveryError(err: unknown, ko: boolean, privacy: boolean): string {
  const raw = err instanceof Error ? err.message : String(err);
  const code = Object.keys(RECOVERY_ERRORS).find(k => raw.includes(k));
  if (code) return RECOVERY_ERRORS[code][ko ? 1 : 0];
  if (err instanceof HttpError && err.status === 403) return RECOVERY_ERRORS.permission_denied[ko ? 1 : 0];
  if (err instanceof HttpError && err.status === 404) return RECOVERY_ERRORS.thread_not_found[ko ? 1 : 0];
  return privacy ? L(ko, 'Recovery request failed.', '복구 요청에 실패했습니다.') : raw;
}

function reasonMeta(reason: string, ko: boolean): { chip: string; headline: string; detail: string } {
  if (reason === 'interrupted_by_restart') {
    return {
      chip: L(ko, 'RESTART', '재시작 중단'),
      headline: L(ko, 'Turn interrupted by app restart', '앱 재시작으로 이전 턴이 중단됨'),
      detail: L(
        ko,
        'nocap restarted during this task. If it stays paused, check the workspace below and resume here.',
        'nocap이 재시작되었습니다. 작업이 계속 멈춰 있다면 아래에서 작업 상태를 확인하고 이어서 실행하세요.',
      ),
    };
  }
  if (reason === 'transport_closed') {
    return {
      chip: L(ko, 'STREAM CLOSED', '연결 종료'),
      headline: L(ko, 'Turn interrupted by closed CLI transport', 'CLI 스트림 종료로 이전 턴이 중단됨'),
      detail: L(
        ko,
        'The provider stream closed before completing the turn. Nothing was auto-resent.',
        '턴이 완료되기 전에 CLI 연결이 닫혔습니다. 메시지는 자동 재전송되지 않았습니다.',
      ),
    };
  }
  return {
    chip: L(ko, 'INTERRUPTED', '턴 중단됨'),
    headline: L(ko, 'Previous turn was interrupted', '이전 턴이 중단되었습니다'),
    detail: L(
      ko,
      'Review workspace state below and click Resume when ready.',
      '아래 작업공간 상태를 확인한 뒤 준비되면 이어서 실행하세요.',
    ),
  };
}

function formatTime(iso: string | undefined, ko: boolean): string | null {
  if (!iso) return null;
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return null;
  return new Date(ms).toLocaleTimeString(ko ? 'ko-KR' : 'en-US', { hour: '2-digit', minute: '2-digit', second: '2-digit' });
}

export const InterruptedRecoveryCard = memo(function InterruptedRecoveryCard({
  thread,
  ko,
  privacy,
  disabled = false,
  onRecovered,
  onDismissed,
  onToast,
}: InterruptedRecoveryCardProps) {
  const privacyRef = useLatest(privacy);
  const promptFieldId = useId();
  const gitRegionId = useId();
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => { mountedRef.current = false; };
  }, []);

  const [context, setContext] = useState<ThreadRecoveryReply | null>(null);
  const [loading, setLoading] = useState(true);
  const [rawLoadError, setRawLoadError] = useState<unknown>(null);
  const [reloadSeq, setReloadSeq] = useState(0);
  const [gitOpen, setGitOpen] = useState(false);
  const [prompt, setPrompt] = useState(DEFAULT_RESUME_PROMPT);
  const [promptEdited, setPromptEdited] = useState(false);
  const [promptFocused, setPromptFocused] = useState(false);
  const promptEditedRef = useRef(false);
  const [actionBusy, setActionBusy] = useState<'recover' | 'dismiss' | null>(null);
  const [actionError, setActionError] = useState<unknown>(null);
  const actionLockRef = useRef(false);

  // Reset per-thread local edits when switching threads.
  const prevThreadIdRef = useRef(thread.thread_id);
  if (prevThreadIdRef.current !== thread.thread_id) {
    prevThreadIdRef.current = thread.thread_id;
    promptEditedRef.current = false;
    setContext(null);
    setLoading(true);
    setRawLoadError(null);
    setGitOpen(false);
    setPrompt(DEFAULT_RESUME_PROMPT);
    setPromptEdited(false);
    setActionError(null);
  }

  // Read-only fetch of recovery snapshot & bounded git workspace inspection.
  // HARD SAFETY RULE: NEVER auto-call recoverThread on mount or reconnect.
  useEffect(() => {
    const ctrl = new AbortController();
    setLoading(true);
    setRawLoadError(null);
    api.getThreadRecovery(thread.thread_id, ctrl.signal)
      .then(res => {
        if (ctrl.signal.aborted || !mountedRef.current) return;
        setContext(res);
        setLoading(false);
        if (!promptEditedRef.current) {
          setPrompt(res.suggested_resume_prompt?.trim() || DEFAULT_RESUME_PROMPT);
        }
      })
      .catch(err => {
        if (ctrl.signal.aborted || !mountedRef.current) return;
        setLoading(false);
        setRawLoadError(err);
      });
    return () => ctrl.abort();
  }, [thread.thread_id, thread.interrupted_reason, thread.last_error, reloadSeq]);

  const loadError = rawLoadError !== null ? formatRecoveryError(rawLoadError, ko, privacy) : null;

  const suggestedPrompt = context?.suggested_resume_prompt?.trim() || DEFAULT_RESUME_PROMPT;
  const effectiveReason = context?.reason || thread.interrupted_reason || thread.last_error || 'interrupted_by_restart';
  const meta = reasonMeta(effectiveReason, ko);
  const interruptedClock = formatTime(context?.interrupted_at || thread.updated_at, ko);
  const canResumeNative = context?.can_resume_native ?? Boolean(thread.native_resume_id);
  const apiCreditMode = Boolean(thread.settings.api_credit_account_id);
  const locked = disabled || actionBusy !== null;
  const hiddenEdit = privacy && promptEdited && !promptFocused;

  const workspace = !privacy ? context?.workspace ?? null : null;
  const statusLines = workspace?.git_status_short ?? [];
  const diffStat = workspace?.git_diff_stat?.trim() || '';
  const dirtyCount = workspace ? (workspace.dirty_files ?? statusLines.length) : 0;

  const handleResume = useCallback(async () => {
    if (locked || actionLockRef.current) return;
    actionLockRef.current = true;
    setActionBusy('recover');
    setActionError(null);
    try {
      const commandId = freshCommandUuid();
      const trimmed = prompt.trim();
      const reply = await api.recoverThread(thread.thread_id, {
        prompt: trimmed || suggestedPrompt,
        command_id: commandId,
      });
      if (!reply.ok) {
        throw new Error(reply.message || L(ko, 'Could not resume interrupted session.', '중단된 세션을 이어서 실행하지 못했습니다.'));
      }
      onToast(L(ko, 'Resuming interrupted session…', '중단된 세션을 이어서 실행합니다…'));
      onRecovered(reply.turn_id ?? undefined);
    } catch (err) {
      const msg = formatRecoveryError(err, ko, privacyRef.current);
      if (mountedRef.current) setActionError(err);
      onToast(msg);
    } finally {
      actionLockRef.current = false;
      if (mountedRef.current) setActionBusy(null);
    }
  }, [locked, prompt, suggestedPrompt, thread.thread_id, ko, privacyRef, onToast, onRecovered]);

  const handleDismiss = useCallback(async () => {
    if (locked || actionLockRef.current) return;
    actionLockRef.current = true;
    setActionBusy('dismiss');
    setActionError(null);
    try {
      await api.dismissThreadRecovery(thread.thread_id);
      onToast(L(ko, 'Dismissed interrupted session notice.', '중단 복구 안내를 닫았습니다.'));
      onDismissed();
    } catch (err) {
      const msg = formatRecoveryError(err, ko, privacyRef.current);
      if (mountedRef.current) setActionError(err);
      onToast(msg);
    } finally {
      actionLockRef.current = false;
      if (mountedRef.current) setActionBusy(null);
    }
  }, [locked, thread.thread_id, ko, privacyRef, onToast, onDismissed]);

  return (
    <section
      aria-label={L(ko, 'Interrupted session recovery', '중단된 세션 수동 복구')}
      data-recovery-card={thread.thread_id}
      style={{ boxShadow: 'var(--chat-composer-shadow)' }}
      className="rounded-[10px] border border-[var(--chat-composer-border)] bg-[var(--chat-composer-bg)] text-[12.5px] text-[var(--ink)]"
    >
      <header className="flex flex-wrap items-center justify-between gap-2 border-b border-dashed border-[var(--border)] px-3.5 py-2.5">
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          <HardwareLed tone="warn" size="sm" />
          <ProviderMark provider={thread.provider} size={14} className="text-[var(--ink)]" />
          <span className="te-label">{L(ko, 'SESSION RECOVERY', '세션 수동 복구')}</span>
          <ToneChip tone="warn">{meta.chip}</ToneChip>
          {canResumeNative ? (
            <ToneChip tone="ok">{L(ko, 'SAME SESSION', '동일 세션 유지')}</ToneChip>
          ) : apiCreditMode ? (
            <ToneChip tone="info">{L(ko, 'API CONTEXT', 'API 컨텍스트')}</ToneChip>
          ) : null}
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          {interruptedClock && (
            <span className="font-mono-num text-[11px] text-[var(--ink-muted)]">{interruptedClock}</span>
          )}
          <button
            type="button"
            disabled={loading || actionBusy !== null}
            onClick={() => setReloadSeq(n => n + 1)}
            title={L(ko, 'Refresh workspace state', '작업공간 상태 새로고침')}
            aria-label={L(ko, 'Refresh workspace state', '작업공간 상태 새로고침')}
            className="te-key inline-flex size-6 cursor-pointer items-center justify-center rounded-[5px] text-[var(--ink-secondary)] disabled:cursor-default disabled:opacity-45"
          >
            <RefreshCw size={12} className={loading ? 'animate-spin' : ''} aria-hidden="true" />
          </button>
        </div>
      </header>

      <div className="space-y-3 p-3.5">
        <div className="space-y-1">
          <h3 className="text-[13.5px] font-semibold tracking-[-0.01em] text-[var(--ink)]">{meta.headline}</h3>
          <p className="text-xs leading-relaxed text-[var(--ink-secondary)]">{meta.detail}</p>
        </div>

        <div className="te-well flex items-start gap-2 px-3 py-2 text-[11.5px] leading-relaxed text-[var(--ink-secondary)]">
          <ShieldCheck size={14} className="mt-0.5 shrink-0 text-[var(--ok-ink)]" aria-hidden="true" />
          <span>
            {context?.stale_approvals_cleared
              ? L(
                  ko,
                  'Stale tool approvals from the interrupted turn were cleared. Resuming continues the same session safely.',
                  '중단된 턴의 이전 승인 요청은 모두 초기화되었습니다. 이어서 실행하면 동일 세션에서 안전하게 계속합니다.',
                )
              : L(
                  ko,
                  'Stale approvals are never restored and turns never auto-replay. Resumes only when you click Resume session.',
                  '이전 승인 상태는 복원되지 않으며 자동 재실행하지 않습니다. 직접 버튼을 누를 때만 동일 세션을 이어갑니다.',
                )}
          </span>
        </div>

        {privacy ? (
          <div className="te-well flex items-center gap-2 px-3 py-2 text-[11.5px] text-[var(--ink-muted)]">
            <EyeOff size={13} className="shrink-0" aria-hidden="true" />
            <span>
              {L(
                ko,
                'Last prompt preview and Git workspace details are hidden in privacy mode.',
                '프라이버시 모드에서는 마지막 프롬프트 미리보기와 Git 변경 내역을 숨깁니다.',
              )}
            </span>
          </div>
        ) : (
          <>
            {context?.last_prompt_preview && (
              <div className="te-well space-y-1 px-3 py-2">
                <div className="te-label">{L(ko, 'LAST USER PROMPT', '마지막 사용자 프롬프트')}</div>
                <p className="max-h-24 overflow-y-auto whitespace-pre-wrap break-words text-xs leading-relaxed text-[var(--ink-secondary)]">
                  {context.last_prompt_preview}
                </p>
              </div>
            )}

            {workspace && (
              <div className="te-well overflow-hidden">
                <button
                  type="button"
                  aria-expanded={gitOpen}
                  aria-controls={gitRegionId}
                  onClick={() => setGitOpen(o => !o)}
                  className="flex w-full cursor-pointer items-center justify-between gap-2 px-3 py-2 text-left transition-colors hover:bg-[var(--surface-hover)]"
                >
                  <span className="flex min-w-0 flex-wrap items-center gap-2">
                    {gitOpen ? (
                      <ChevronDown size={13} className="shrink-0 text-[var(--ink-muted)]" aria-hidden="true" />
                    ) : (
                      <ChevronRight size={13} className="shrink-0 text-[var(--ink-muted)]" aria-hidden="true" />
                    )}
                    <GitBranch size={13} className="shrink-0 text-[var(--ink-secondary)]" aria-hidden="true" />
                    <span className="truncate font-mono-num text-xs font-semibold text-[var(--ink)]">
                      {workspace.git_branch || L(ko, 'detached HEAD', '분리된 HEAD')}
                    </span>
                    {workspace.git_revision && (
                      <span className="font-mono-num text-[11px] text-[var(--ink-muted)]">
                        @{workspace.git_revision.slice(0, 7)}
                      </span>
                    )}
                  </span>
                  <span className="flex shrink-0 items-center gap-1.5">
                    <ToneChip tone={dirtyCount > 0 ? 'warn' : 'ok'}>
                      {dirtyCount > 0
                        ? L(ko, `±${dirtyCount} uncommitted`, `변경 ${dirtyCount}개`)
                        : L(ko, 'Clean tree', '변경 없음')}
                    </ToneChip>
                  </span>
                </button>

                {gitOpen && (
                  <div id={gitRegionId} className="space-y-2 border-t border-dashed border-[var(--border)] px-3 py-2.5">
                    {statusLines.length > 0 ? (
                      <div className="space-y-1">
                        <div className="te-label">GIT STATUS --SHORT</div>
                        <pre className="max-h-40 overflow-auto rounded-[6px] border border-[var(--chat-term-border)] bg-[var(--chat-term-bg)] px-2.5 py-2 font-mono-num text-[11px] leading-relaxed text-[var(--chat-term-ink)]">
                          {statusLines.join('\n')}
                        </pre>
                      </div>
                    ) : (
                      <p className="font-mono-num text-[11px] text-[var(--ink-muted)]">
                        {L(ko, 'Working tree clean — no uncommitted files.', '커밋되지 않은 변경 파일이 없습니다.')}
                      </p>
                    )}
                    {diffStat && (
                      <div className="space-y-1">
                        <div className="te-label">GIT DIFF --STAT</div>
                        <pre className="max-h-36 overflow-auto rounded-[6px] border border-[var(--chat-term-border)] bg-[var(--chat-term-bg)] px-2.5 py-2 font-mono-num text-[11px] leading-relaxed text-[var(--chat-term-ink)]">
                          {diffStat}
                        </pre>
                      </div>
                    )}
                  </div>
                )}
              </div>
            )}
          </>
        )}

        {loadError && !context && (
          <p role="status" className="flex items-center gap-1.5 text-[11.5px] text-[var(--warn-ink)]">
            <AlertTriangle size={13} className="shrink-0" aria-hidden="true" />
            <span>{loadError}</span>
          </p>
        )}

        <div className="space-y-1.5">
          <div className="flex items-center justify-between gap-2">
            <label htmlFor={promptFieldId} className="te-label">
              {L(ko, 'RESUME PROMPT (EDITABLE)', '이어하기 프롬프트 (수정 가능)')}
            </label>
            {promptEdited && prompt.trim() !== suggestedPrompt && (
              <button
                type="button"
                disabled={locked}
                onClick={() => {
                  promptEditedRef.current = false;
                  setPrompt(suggestedPrompt);
                  setPromptEdited(false);
                }}
                className="inline-flex cursor-pointer items-center gap-1 rounded-[4px] px-1.5 py-0.5 text-[11px] font-medium text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:cursor-default disabled:opacity-45"
              >
                <RotateCcw size={11} aria-hidden="true" />
                {L(ko, 'Reset', '초기화')}
              </button>
            )}
          </div>
          <textarea
            id={promptFieldId}
            rows={2}
            disabled={locked}
            value={hiddenEdit ? '••••••' : prompt}
            onFocus={() => setPromptFocused(true)}
            onBlur={() => setPromptFocused(false)}
            onChange={e => {
              if (hiddenEdit) return;
              promptEditedRef.current = true;
              setPrompt(e.target.value);
              setPromptEdited(true);
            }}
            placeholder={suggestedPrompt}
            className="block w-full resize-y rounded-[7px] border border-[var(--border-strong)] bg-[var(--surface-subtle)] px-3 py-2 text-xs leading-relaxed text-[var(--ink)] outline-none transition-colors focus:border-[var(--chat-composer-focus)] disabled:opacity-55"
          />
        </div>

        {actionError !== null && (
          <p role="alert" className="flex items-center gap-1.5 rounded-[6px] border border-[var(--danger-border)] bg-[var(--danger-bg)] px-2.5 py-1.5 text-xs text-[var(--danger-ink)]">
            <AlertTriangle size={13} className="shrink-0" aria-hidden="true" />
            <span>{formatRecoveryError(actionError, ko, privacy)}</span>
          </p>
        )}
      </div>

      <footer className="flex flex-wrap items-center justify-between gap-2 border-t border-dashed border-[var(--border)] px-3.5 py-2.5">
        <button
          type="button"
          disabled={locked}
          onKeyDown={blockRepeatActivation}
          onClick={() => void handleDismiss()}
          className="te-key inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-3 py-1.5 text-xs font-medium disabled:cursor-not-allowed disabled:opacity-45"
        >
          {actionBusy === 'dismiss' ? (
            <Loader2 size={13} className="animate-spin" aria-hidden="true" />
          ) : (
            <X size={13} aria-hidden="true" />
          )}
          {actionBusy === 'dismiss' ? L(ko, 'Dismissing…', '닫는 중…') : L(ko, 'Dismiss', '닫기')}
        </button>

        <button
          type="button"
          disabled={locked}
          onKeyDown={blockRepeatActivation}
          onClick={() => void handleResume()}
          data-recovery-resume
          className="te-key-signal inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-3.5 py-1.5 text-xs font-semibold disabled:cursor-not-allowed disabled:opacity-45"
        >
          {actionBusy === 'recover' ? (
            <Loader2 size={13} className="animate-spin" aria-hidden="true" />
          ) : (
            <Play size={13} fill="currentColor" aria-hidden="true" />
          )}
          {actionBusy === 'recover'
            ? L(ko, 'Resuming…', '세션 재개 중…')
            : L(ko, 'Resume session', '세션 이어서 실행')}
        </button>
      </footer>
    </section>
  );
});

export default InterruptedRecoveryCard;
