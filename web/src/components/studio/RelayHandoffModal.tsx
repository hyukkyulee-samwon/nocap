import { useEffect, useRef, useState } from 'react';
import { ArrowRightLeft, GitBranch, LoaderCircle, ShieldCheck, Smartphone } from 'lucide-react';
import { api, type RelayPreviewRequest } from '../../api';
import type { ProviderKind, RelayPreview } from '../../types';
import { CloseButton, ModalShell, modalBody, modalHeader, modalWell, Notice, tr, useEscape } from '../modalShared';
import { ProviderMark, providerStyle } from './ProviderControlsBar';

const providers: ProviderKind[] = ['codex', 'claude', 'antigravity'];
const keyClass = 'te-key cursor-pointer rounded-[6px] px-3 py-1.5 font-medium disabled:opacity-45';

interface Props {
  source: RelayPreviewRequest;
  ko: boolean;
  privacy: boolean;
  onClose: () => void;
  onResult: (threadId: string | null, error?: string) => void;
}

interface RelayDraft {
  source: RelayPreviewRequest;
  preview: RelayPreview;
  target?: ProviderKind;
  included: string[];
  prompt: string;
  isolate: boolean;
}

export function relayDraftForSource(draft: RelayDraft | undefined, source: RelayPreviewRequest) {
  const old = draft?.source;
  return old && old.source_thread_id === source.source_thread_id && old.source_provider === source.source_provider
    && old.source_session_id === source.source_session_id ? draft : undefined;
}

export function mergeRelayDraft(previous: RelayDraft | undefined, source: RelayPreviewRequest, preview: RelayPreview): RelayDraft {
  const draft = relayDraftForSource(previous, source);
  const choices = new Map(draft?.preview.sections.map(s => [s.id, draft.included.includes(s.id)]));
  const candidates = preview.target_candidates, desired = source.target_provider ?? preview.recommended_target;
  return {
    source, preview,
    target: draft?.target && candidates.includes(draft.target) ? draft.target : candidates.includes(desired) ? desired : candidates[0],
    included: preview.sections.filter(s => choices.get(s.id) ?? s.included).map(s => s.id),
    prompt: draft?.prompt ?? preview.suggested_prompt,
    isolate: draft?.isolate ?? false,
  };
}

export default function RelayHandoffModal({ source, ko, privacy, onClose, onResult }: Props) {
  const t = tr(ko);
  const [draft, setDraft] = useState<RelayDraft>(), [ready, setReady] = useState(false);
  const preview = ready ? relayDraftForSource(draft, source)?.preview : null;
  const { target, included = [], prompt = '', isolate = false } = draft ?? {};
  const edit = (patch: Partial<RelayDraft>) => setDraft(d => d && { ...d, ...patch });
  const [error, setError] = useState('');
  const [attempt, setAttempt] = useState(0);
  const [busy, setBusy] = useState(false);
  const executing = useRef(false);
  useEscape(true, onClose, () => executing.current);

  useEffect(() => {
    setDraft(prev => relayDraftForSource(prev, source));
    setReady(false);
    if (privacy) return;
    let current = true;
    setError('');
    api.previewRelayHandoff(source).then(p => {
      if (!current) return;
      setDraft(prev => mergeRelayDraft(prev, source, p));
      setReady(true);
    }).catch(e => { if (current) setError(e instanceof Error ? e.message : String(e)); });
    return () => { current = false; };
  }, [source, attempt, privacy]);

  async function execute() {
    if (!preview || !target || privacy || executing.current || !preview.target_candidates.includes(target) || (!included.length && !prompt.trim())) return;
    executing.current = true;
    setBusy(true);
    setError('');
    try {
      const reply = await api.executeRelayHandoff({
        source_provider: preview.source_provider,
        source_thread_id: preview.source_thread_id ?? source.source_thread_id,
        source_session_id: preview.source_session_id ?? source.source_session_id,
        target_provider: target,
        cwd: preview.cwd,
        included_section_ids: preview.sections.filter(s => included.includes(s.id)).map(s => s.id),
        custom_prompt: prompt,
        create_worktree: isolate,
        preserve_remote_shared: preview.preserve_remote_shared,
        preview_id: preview.preview_id,
      });
      if (!reply.ok || !reply.thread_id) throw Error(reply.message || t('다음 대화를 열 수 없습니다.', 'No successor thread was returned.'));
      onResult(reply.thread_id);
    } catch (e) {
      executing.current = false;
      setBusy(false);
      const reportError = (message: string) => {
        setError(message);
        onResult(null, message);
      };
      const raw = e instanceof Error ? e.message : String(e);
      if (raw.includes('preview_expired')) {
        reportError(t('미리보기가 만료되었습니다. 최신 상태로 다시 불러온 뒤 계속해 주세요.', 'Preview expired. Refresh the handoff preview and confirm again.'));
      } else if (raw.includes('preview_required')) {
        reportError(t('인계 미리보기가 필요합니다. 최신 상태로 다시 불러온 뒤 계속해 주세요.', 'Handoff preview is required. Refresh the preview and confirm again.'));
      } else if (raw.includes('preview_mismatch')) {
        reportError(t('원본 대화 정보가 미리보기와 일치하지 않습니다. 다시 불러온 뒤 계속해 주세요.', 'Source session no longer matches this preview. Refresh and confirm again.'));
      } else if (raw.includes('target_protected_capacity')) {
        reportError(t('선택한 제공자의 보호된 용량(Protected Capacity) 한도에 도달했습니다. 다른 제공자를 선택하거나 보호 설정을 조정해 주세요.', 'Target provider is reserved by Protected Capacity. Choose another provider or adjust your reserve policy.'));
      } else if (raw.includes('target_banked_reset_required')) {
        reportError(t('선택한 제공자의 쿼터가 소진되어 Banked Reset 사용이 필요합니다. 먼저 리셋을 적용하거나 다른 제공자를 선택해 주세요.', 'Target provider quota is exhausted and requires a Banked Reset. Redeem a reset first or choose another provider.'));
      } else if (raw.includes('target_not_ready')) {
        reportError(t('선택한 제공자의 사용 가능한 쿼터가 없습니다. 다른 제공자를 선택하거나 쿼터 상태를 확인해 주세요.', 'Target provider has no launchable quota right now. Choose another provider or check quota status.'));
      } else if (raw.includes('same_provider')) {
        reportError(t('원본과 다른 AI 제공자를 선택해 주세요.', 'Choose a different target provider.'));
      } else if (raw.includes('not_a_git_repo')) {
        reportError(t('Git 저장소가 아니라 Worktree를 만들 수 없습니다. 옵션을 끄고 다시 시도하세요.', 'Workspace is not a Git repo. Uncheck isolated worktree and retry.'));
      } else if (raw.includes('relay_dispatch_failed')) {
        reportError(t('대상 에이전트를 시작하지 못했습니다. 잠시 후 다시 시도해 주세요.', 'Could not start the target agent. Try again.'));
      } else {
        reportError(raw);
      }
    }
  }

  const repo = preview?.cwd?.split(/[/\\]/).filter(Boolean).at(-1);
  const available = !!target && preview?.target_candidates.includes(target);
  const name = target && providerStyle[target].short;
  return <ModalShell framed className="max-w-xl text-xs" labelledBy="relay-title" onClose={onClose} canClose={() => !executing.current}>
    <header className={modalHeader}>
      <ArrowRightLeft size={16} className="text-[var(--signal)]"/>
      <h2 id="relay-title" className="flex-1 text-sm font-semibold">{t('릴레이 인계 검토', 'Review relay handoff')}</h2>
      <CloseButton onClick={onClose} disabled={busy} label={t('닫기', 'Close')}/>
    </header>
    {privacy ? <p className={modalBody}>{t('인계할 내용을 검토하려면 데모 및 프라이버시 모드를 꺼 주세요.', 'Turn off Demo and Privacy to review the handoff before sending.')}</p>
      : !preview ? <div className={modalBody}>
        {error ? <><Notice tone="danger" className="mb-3 break-words">{error}</Notice>
          <button type="button" className={keyClass} onClick={() => setAttempt(n => n + 1)}>{t('다시 시도', 'Retry preview')}</button></>
          : <p role="status">{t('인계 내용 준비 중…', 'Preparing handoff…')}</p>}
      </div> : <>
      <fieldset disabled={busy} className={modalBody + ' min-w-0 space-y-4'}>
        <div className={modalWell + ' space-y-2 p-3'}>
          <div className="flex items-center gap-2">
            <ProviderMark provider={preview.source_provider} size={16}/>
            <strong>{providerStyle[preview.source_provider].short}</strong>
            <span className="truncate font-mono text-[11px]" title={preview.cwd ?? preview.source_label}>
              · {repo || preview.source_label}{preview.git_branch && ' @ ' + preview.git_branch}{preview.git_revision && ` (${preview.git_revision.slice(0, 8)})`}
            </span>
          </div>
          <details>
            <summary className="cursor-pointer text-[var(--ink-secondary)]">{t(`변경 파일 ${preview.changed_files.length}개`, `Changed files (${preview.changed_files.length})`)}</summary>
            <ul className="mt-1 max-h-28 overflow-auto break-all font-mono text-[11px]">{preview.changed_files.map(file => <li key={file}>{file}</li>)}</ul>
          </details>
          <div className="flex flex-wrap gap-2 text-[11px]">
            <span className="flex items-center gap-1 rounded-[5px] bg-[var(--ok-bg)] px-2 py-1 text-[var(--ok-ink)]">
              <ShieldCheck size={12}/>Vault · {t(`비밀 정보 ${preview.total_redactions}개 제거`, `${preview.total_redactions} secret${preview.total_redactions === 1 ? '' : 's'} redacted`)}
            </span>
            <span className="flex items-center gap-1 text-[var(--ink-secondary)]"><Smartphone size={12}/>
              {preview.preserve_remote_shared ? t('페어링 기기 공유 유지', 'Keep sharing with paired devices') : t('원격 기기 비공개', 'Private on this device')}
            </span>
          </div>
        </div>
        <div role="group" aria-label={t('대상 제공자', 'Target provider')}>
          <div className="grid grid-cols-3 gap-1.5">{providers.map(id =>
            <button key={id} type="button" aria-pressed={target === id} disabled={!preview.target_candidates.includes(id)} onClick={() => edit({ target: id })}
              className="flex cursor-pointer flex-wrap items-center justify-center gap-1 rounded-[7px] border border-[var(--border-strong)] px-1 py-2 font-medium hover:bg-[var(--surface-hover)] aria-pressed:border-[var(--signal)] aria-pressed:bg-[var(--surface-subtle)] disabled:cursor-default disabled:opacity-40">
              <ProviderMark provider={id} size={14}/>{providerStyle[id].short}
            </button>)}</div>
          <p className="mt-1.5 break-words text-[11px] text-[var(--ink-muted)]">
            {t('추천', 'Recommended')} · {providerStyle[preview.recommended_target].short}{preview.reason && ' · ' + preview.reason}
          </p>
        </div>
        <div>
          <p className="mb-1.5 font-medium">{t('전달할 항목', 'Include in handoff')} · {included.length}/{preview.sections.length}</p>
          <div className={modalWell + ' divide-y divide-[var(--border)]'}>
            {preview.sections.map(section => <div key={section.id} className="flex min-w-0 items-start gap-2.5 px-3 py-2.5">
              <input type="checkbox" className="mt-0.5 accent-[var(--signal)]" aria-label={section.title || section.kind}
                checked={included.includes(section.id)} onChange={e => {
                  const checked = e.currentTarget.checked;
                  edit({ included: checked ? [...included, section.id] : included.filter(id => id !== section.id) });
                }}/>
              <details className="min-w-0 flex-1">
                <summary className="cursor-pointer break-words font-medium">{section.title || section.kind}
                  {!!section.redacted_count && <span className="ml-2 font-mono text-[10px] text-[var(--ok-ink)]">Vault −{section.redacted_count}</span>}
                </summary>
                <pre className="mt-2 max-h-52 overflow-auto whitespace-pre-wrap break-words rounded-[7px] bg-[var(--surface)] p-2 font-mono text-[11px] leading-relaxed">{section.content}</pre>
              </details>
            </div>)}
          </div>
        </div>
        <label className="block font-medium">{t('추가 지시문 · 항상 전달됨', 'Handoff prompt · Always included')}
          <textarea rows={4} value={prompt} onChange={e => edit({ prompt: e.target.value })} className={modalWell + ' mt-1.5 block w-full resize-y p-2.5 font-normal leading-relaxed'}/>
        </label>
        <label className="flex items-center gap-2">
          <input type="checkbox" className="accent-[var(--signal)]" checked={isolate} onChange={e => edit({ isolate: e.currentTarget.checked })}/>
          <GitBranch size={13}/>{t('격리된 Git Worktree 생성', 'Create isolated git worktree')}
        </label>
      </fieldset>
      <footer className="shrink-0 space-y-2 border-t border-dashed border-[var(--border)] px-5 py-3">
        {error && <div className="flex items-start gap-2">
          <Notice tone="danger" className="min-w-0 flex-1 max-h-20 overflow-auto break-words">{error}</Notice>
          <button type="button" className={keyClass + ' shrink-0'} disabled={busy} onClick={() => setAttempt(n => n + 1)}>{t('다시 불러오기', 'Refresh')}</button>
        </div>}
        <div className="flex flex-wrap justify-end gap-2">
          <button type="button" className={keyClass} disabled={busy} onClick={onClose}>{t('취소', 'Cancel')}</button>
          <button type="button" className="te-key-signal inline-flex cursor-pointer items-center gap-2 rounded-[6px] px-3 py-2 font-semibold disabled:opacity-45"
            disabled={busy || !available || (!included.length && !prompt.trim())} onClick={() => void execute()}>
            {busy && <LoaderCircle size={13} className="motion-safe:animate-spin"/>}
            {name ? t(`${name}에서 계속`, `Continue with ${name}`) : t('대상 없음', 'No available provider')}
          </button>
        </div>
      </footer>
    </>}
  </ModalShell>;
}
