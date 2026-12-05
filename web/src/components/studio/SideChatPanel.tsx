import { useLayoutEffect, useRef, useState } from 'react';
import { ArrowDownLeft, ArrowUp, Columns2, Copy, Link2, MessageSquareDashed, RotateCcw, X } from 'lucide-react';
import type { ProviderKind } from '../../types';
import type { StudioSnapshot } from './useHarnessStream';

export interface SideChatSession {
  provider: ProviderKind;
  threads: Partial<Record<ProviderKind, string>>;
}

const providers = { codex: 'Codex', claude: 'Claude', antigravity: 'AGY' } as const;
const tool = 'inline-flex items-center justify-center gap-1 rounded-md px-2 py-1 text-xs text-[var(--ink-secondary)] hover:bg-[var(--surface-hover)] disabled:opacity-40';
const muted = 'text-xs text-[var(--ink-muted)]';

interface Props {
  ko: boolean;
  privacy: boolean;
  mainTitle: string;
  provider: ProviderKind;
  threadId?: string;
  snapshot?: StudioSnapshot;
  error?: string;
  busy: boolean;
  ready: boolean;
  onProvider: (provider: ProviderKind) => void;
  onSend: (prompt: string) => Promise<void>;
  onError: (error: unknown) => void;
  onInsert: (text: string) => void;
  onPromote: () => void;
  onClear: () => void;
  onClose: () => void;
}

export default function SideChatPanel({ ko, privacy, mainTitle, provider, threadId, snapshot, error, busy, ready,
  onProvider, onSend, onError, onInsert, onPromote, onClear, onClose }: Props) {
  const [draft, setDraft] = useState('');
  const viewport = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  const field = useRef<HTMLTextAreaElement>(null);
  const composing = useRef(false);
  useLayoutEffect(() => { if (follow.current && viewport.current) viewport.current.scrollTop = viewport.current.scrollHeight; }, [snapshot]);
  useLayoutEffect(() => { field.current?.focus(); }, []);
  const title = ko ? '사이드 챗 (/btw)' : 'Side Chat (/btw)';
  const promote = ko ? '2분할로 승격' : 'Promote to Pane B';
  const items = snapshot?.items.filter(i => !i.id.startsWith('hist:') && i.kind === 'message' && (i.role === 'user' || i.role === 'assistant'));
  const status = snapshot?.thread.status;
  const active = !!snapshot?.thread.active_turn_id || status === 'running' || status === 'stopping' || status === 'needs_approval';
  const canSend = !privacy && ready && !active && !busy && !!draft.trim();
  async function send() {
    if (!canSend || composing.current) return;
    try {
      await onSend(draft.trim());
      setDraft(value => value === draft ? '' : value);
    } catch (e) { onError(e); }
  }
  return <aside aria-label={title} data-provider-skin={provider}
    className="absolute inset-y-0 right-0 z-30 flex w-[clamp(300px,26vw,440px)] max-w-full shrink-0 flex-col border-l border-[var(--border)] bg-[var(--surface)] shadow-lg lg:static lg:z-auto lg:shadow-none">
    <header className="space-y-3 border-b border-[var(--border)] px-4 py-3">
      <div className="flex items-center gap-2">
        <MessageSquareDashed size={16}/>
        <h2 className="flex-1 text-sm font-semibold">{title}</h2>
        <button type="button" className={tool} onClick={onClose} aria-label={ko ? '닫기' : 'Close'}><X size={15}/></button>
      </div>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div role="group" aria-label={ko ? '제공자' : 'Provider'} className="inline-flex rounded-lg bg-[var(--surface-subtle)] p-0.5">
          {(Object.keys(providers) as ProviderKind[]).map(id => <button type="button" key={id} disabled={busy}
            aria-pressed={provider === id} onClick={() => onProvider(id)}
            className={tool + ' aria-pressed:bg-[var(--surface)] aria-pressed:font-semibold aria-pressed:shadow-sm'}>{providers[id]}</button>)}
        </div>
        <button type="button" disabled={busy} className={tool} onClick={() => { setDraft(''); onClear(); }}>
          <RotateCcw size={12}/>{ko ? '초기화' : 'Clear'}
        </button>
      </div>
      <div className="flex items-center gap-2">
        <span title={privacy ? undefined : mainTitle} className="inline-flex min-w-0 items-center gap-1 rounded-full border border-[var(--border)] px-2 py-0.5 text-[10px] text-[var(--ink-muted)]">
          <Link2 size={11} className="shrink-0"/><span className="truncate">{ko ? '메인 대화 맥락 참조 중' : 'Linked to main chat'}{!privacy && mainTitle && ' · ' + mainTitle}</span>
        </span>
        <button type="button" className={tool + ' ml-auto shrink-0'} onClick={onPromote} disabled={!threadId || busy}>
          <Columns2 size={13}/>{promote}
        </button>
      </div>
    </header>
    <div ref={viewport} className="min-h-0 flex-1 space-y-4 overflow-y-auto p-4"
      onScroll={e => { const el = e.currentTarget; follow.current = el.scrollHeight - el.clientHeight - el.scrollTop < 48; }}>
      {privacy ? <p className={muted}>{ko ? '프라이버시 모드에서 대화를 숨깁니다.' : 'Conversation hidden in privacy mode.'}</p> : <>
        {items?.map(item => <article key={item.id} className={item.role === 'user' ? 'rounded-xl bg-[var(--surface-subtle)] px-3 py-2' : ''}>
          <p className="mb-1 text-[11px] font-semibold text-[var(--ink-secondary)]">{item.role === 'user' ? (ko ? '나' : 'You') : providers[provider]}</p>
          <p className="select-text whitespace-pre-wrap break-words text-sm leading-relaxed">{item.text}</p>
          {item.role === 'assistant' && item.text && <div className="mt-1 flex flex-wrap gap-1">
            <button type="button" className={tool} onClick={() => onInsert(item.text)}><ArrowDownLeft size={12}/>{ko ? '메인 입력창에 삽입' : 'Insert into main composer'}</button>
            <button type="button" className={tool} onClick={async () => {
              try { await navigator.clipboard.writeText(item.text); } catch (e) { onError(e); }
            }}><Copy size={12}/>{ko ? '복사' : 'Copy'}</button>
          </div>}
        </article>)}
        {status === 'needs_approval' ? <p role="status" className={muted}>{ko ? '2분할로 승격해 승인 요청을 검토하세요.' : 'Promote to Pane B to review the approval request.'}</p>
          : (busy || active || (threadId && !snapshot && !error)) && <p role="status" className={muted}>{ko ? '응답 대기 중…' : 'Waiting for reply…'}</p>}
        {(error || snapshot?.thread.last_error) && <p role="alert" className="break-words text-xs text-[var(--danger-ink)]">{error || snapshot?.thread.last_error}</p>}
      </>}
    </div>
    {!privacy && <form className="m-3 flex items-end gap-2 rounded-xl border border-[var(--border-strong)] bg-[var(--surface-subtle)] p-2 focus-within:border-[var(--ink-muted)]"
      onSubmit={e => { e.preventDefault(); void send(); }}>
      <textarea ref={field} rows={2} value={draft} onChange={e => setDraft(e.target.value)}
        onCompositionStart={() => { composing.current = true; }} onCompositionEnd={() => { composing.current = false; }}
        onKeyDown={e => {
          if (e.key === 'Enter' && !e.shiftKey && !composing.current && !e.nativeEvent.isComposing && e.keyCode !== 229) {
            e.preventDefault(); e.currentTarget.form?.requestSubmit();
          }
        }} aria-label={title} placeholder={ko ? '사이드 질문…' : 'Ask a side question…'}
        className="min-w-0 flex-1 resize-none bg-transparent p-1 text-sm outline-none"/>
      <button type="submit" disabled={!canSend} aria-label={ko ? '전송' : 'Send'} className="rounded-full bg-[var(--btn-primary-bg)] p-2 text-[var(--btn-primary-ink)] disabled:opacity-35"><ArrowUp size={14}/></button>
    </form>}
  </aside>;
}
