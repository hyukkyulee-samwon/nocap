import { useLayoutEffect, useMemo, useRef, useState } from 'react';
import { ArrowDownLeft, ArrowUp, Columns2, Copy, GitFork, Link2, MessageSquareDashed, RotateCcw, Square, Wrench, X } from 'lucide-react';
import type { ChatItem, ProviderKind, SideExchange } from '../../types';
import { LazyMarkdownContent } from '../LazyMarkdownContent';
import { sideCommandFor } from './ComposerExtras';
import type { StudioSnapshot } from './useHarnessStream';

/** One pane's side chat. It belongs to that pane's provider and is never part of the main conversation. */
export interface SideChatSession {
  /** Codex's ephemeral fork, agy's context-seeded thread, or Claude's stand-in where no live turn can be asked. */
  threadId?: string;
  /** Claude's `/btw` stack, newest last. */
  exchanges: SideExchange[];
  /** The `/btw` question being answered. */
  asking?: string;
  /** The daemon's note when an answer came another way than asked. */
  notice?: string;
}

export const emptySideChat: SideChatSession = { exchanges: [] };

/** The side chat under the name its own app gives it: `Side conversation (/side)` in Codex, `Side question (/btw)` elsewhere. */
export const sideChatTitle = (provider: ProviderKind, ko: boolean) =>
  (provider === 'codex' ? (ko ? '사이드 대화' : 'Side conversation') : (ko ? '사이드 질문' : 'Side question')) +
  ' (/' + sideCommandFor(provider) + ')';

// [English, Korean]: what each app promises about its side chat, and how its field invites a message.
const voice: Record<ProviderKind, { name: string; hint: [string, string]; placeholder: [string, string] }> = {
  codex: {
    name: 'Codex',
    hint: ['Ephemeral fork · the main thread stays clean', '임시 분기 · 메인 스레드를 오염시키지 않습니다'],
    placeholder: ['Message the side conversation…', '사이드 대화에 메시지 보내기…'],
  },
  claude: {
    name: 'Claude',
    hint: ['A quick question without tools · the main task keeps running', '도구 없이 빠르게 질문 · 메인 작업 중단 없음'],
    placeholder: ['Ask a side question…', '사이드 질문…'],
  },
  antigravity: {
    name: 'Antigravity',
    hint: ['Ask without interrupting the current task', '현재 작업 중단 없이 질문'],
    placeholder: ['Ask a side question…', '사이드 질문…'],
  },
};
const tool = 'inline-flex items-center justify-center gap-1 rounded-md px-2 py-1 text-xs text-[var(--ink-secondary)] hover:bg-[var(--surface-hover)] disabled:opacity-40';
const muted = 'text-xs text-[var(--ink-muted)]';
const speaker = 'mb-1 text-[11px] font-semibold text-[var(--ink-secondary)]';
const bubble = 'rounded-xl bg-[var(--surface-subtle)] px-3 py-2';
const prose = 'chat-prose select-text break-words text-sm leading-relaxed';

type Row = { kind: 'message'; item: ChatItem } | { kind: 'tools'; id: string; items: ChatItem[] };
const toolKinds = new Set<ChatItem['kind']>(['command', 'file_change', 'tool_call', 'subagent']);

/** The side thread as the drawer shows it: what was said, with each run of tool calls folded into one row. */
function sideRows(items: ChatItem[]) {
  const rows: Row[] = [];
  for (const item of items) {
    // `hist:` items are the main conversation the thread was seeded with.
    if (item.id.startsWith('hist:')) continue;
    const last = rows[rows.length - 1];
    if (toolKinds.has(item.kind)) {
      if (last?.kind === 'tools') last.items.push(item);
      else rows.push({ kind: 'tools', id: item.id, items: [item] });
    } else if (item.kind === 'message' && (item.role === 'user' || item.role === 'assistant') && item.text) {
      rows.push({ kind: 'message', item });
    }
  }
  return rows;
}

function Question({ text, ko }: { text: string; ko: boolean }) {
  return <article className={bubble}>
    <p className={speaker}>{ko ? '나' : 'You'}</p>
    <p className="select-text whitespace-pre-wrap break-words text-sm leading-relaxed">{text}</p>
  </article>;
}

function Answer({ text, name, ko }: { text: string; name: string; ko: boolean }) {
  return <article>
    <p className={speaker}>{name}</p>
    <div className={prose}><LazyMarkdownContent text={text} ko={ko}/></div>
  </article>;
}

interface Props {
  ko: boolean;
  privacy: boolean;
  mainTitle: string;
  /** The main pane's provider. The side chat is that app's own, so there is nothing to switch. */
  provider: ProviderKind;
  session: SideChatSession;
  snapshot?: StudioSnapshot;
  error?: string;
  busy: boolean;
  ready: boolean;
  onSend: (prompt: string) => Promise<void>;
  /** Left out where the side thread cannot be interrupted. */
  onStop?: () => void;
  onError: (error: unknown) => void;
  onInsert: (text: string) => void;
  onPromote: () => void;
  onClear: () => void;
  onClose: () => void;
}

export default function SideChatPanel({ ko, privacy, mainTitle, provider, session, snapshot, error, busy, ready,
  onSend, onStop, onError, onInsert, onPromote, onClear, onClose }: Props) {
  const [draft, setDraft] = useState('');
  const [showEarlier, setShowEarlier] = useState(false);
  const viewport = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  const field = useRef<HTMLTextAreaElement>(null);
  const composing = useRef(false);
  const { threadId, exchanges, asking, notice } = session;
  useLayoutEffect(() => {
    if (follow.current && viewport.current) viewport.current.scrollTop = viewport.current.scrollHeight;
  }, [snapshot, exchanges, asking, showEarlier]);
  useLayoutEffect(() => { field.current?.focus(); }, []);
  const lang = ko ? 1 : 0;
  const { name, hint, placeholder } = voice[provider];
  const claude = provider === 'claude';
  const title = sideChatTitle(provider, ko);
  const rows = useMemo(() => sideRows(snapshot?.items ?? []), [snapshot?.items]);
  const status = snapshot?.thread.status;
  const active = !!snapshot?.thread.active_turn_id || status === 'running' || status === 'stopping' || status === 'needs_approval';
  const waiting = busy || active || (!!threadId && !snapshot && !error);
  const canSend = !privacy && ready && !active && !busy && !!draft.trim();
  // While a question is out, every answered exchange is an earlier one.
  const current = asking ? undefined : exchanges[exchanges.length - 1];
  const earlier = current ? exchanges.slice(0, -1) : exchanges;
  const replies = rows.flatMap(row => row.kind === 'message' && row.item.role === 'assistant' ? [row.item.text] : []);
  const answer = privacy ? '' : replies[replies.length - 1] ?? exchanges[exchanges.length - 1]?.response ?? '';
  const promote = claude ? (ko ? '분기' : 'Fork') : (ko ? '2분할로 승격' : 'Promote to Pane B');
  const insert = claude ? (ko ? '메인 입력창 삽입' : 'Insert into main') : (ko ? '메인 입력창에 삽입' : 'Insert into main composer');
  async function send() {
    if (!canSend || composing.current) return;
    try {
      await onSend(draft.trim());
      setDraft(value => value === draft ? '' : value);
    } catch (e) { onError(e); }
  }
  return <aside aria-label={title} data-provider-skin={provider}
    onKeyDown={e => {
      if (e.key !== 'Escape' || e.defaultPrevented || composing.current || e.nativeEvent.isComposing) return;
      e.stopPropagation();
      onClose();
    }}
    className="absolute inset-y-0 right-0 z-30 flex w-[clamp(300px,26vw,440px)] max-w-full shrink-0 flex-col border-l border-[var(--border)] bg-[var(--surface)] shadow-lg lg:static lg:z-auto lg:shadow-none">
    <header className="space-y-2 border-b border-[var(--border)] px-4 py-3">
      <div className="flex items-center gap-2">
        <MessageSquareDashed size={16} className="text-[var(--chat-accent)]"/>
        <h2 className="flex-1 text-sm font-semibold">{title}</h2>
        <button type="button" className={tool} onClick={onClose} aria-label={ko ? '닫기' : 'Close'}><X size={15}/></button>
      </div>
      <p className={muted}>{hint[lang]}</p>
      <span title={privacy ? undefined : mainTitle} className="inline-flex max-w-full items-center gap-1 rounded-full border border-[var(--border)] px-2 py-0.5 text-[10px] text-[var(--ink-muted)]">
        <Link2 size={11} className="shrink-0"/><span className="truncate">{ko ? '메인 대화 맥락 참조 중' : 'Linked to main chat'}{!privacy && mainTitle && ' · ' + mainTitle}</span>
      </span>
    </header>
    <div ref={viewport} className="min-h-0 flex-1 space-y-4 overflow-y-auto p-4"
      onScroll={e => { const el = e.currentTarget; follow.current = el.scrollHeight - el.clientHeight - el.scrollTop < 48; }}>
      {privacy ? <p className={muted}>{ko ? '프라이버시 모드에서 대화를 숨깁니다.' : 'Conversation hidden in privacy mode.'}</p> : <>
        {earlier.length > 0 && <button type="button" aria-expanded={showEarlier} onClick={() => setShowEarlier(open => !open)}
          className={tool + ' -mx-2 font-mono'}>{ko ? `(+이전 /btw ${earlier.length}개)` : `(+${earlier.length} earlier /btw)`}</button>}
        {showEarlier && earlier.map((exchange, i) => <div key={i} className="space-y-3 opacity-75">
          <Question text={exchange.question} ko={ko}/>
          <Answer text={exchange.response} name={name} ko={ko}/>
        </div>)}
        {current && <>
          <Question text={current.question} ko={ko}/>
          <Answer text={current.response} name={name} ko={ko}/>
        </>}
        {asking && <Question text={asking} ko={ko}/>}
        {notice && <p role="note" className={muted}>{notice}</p>}
        {rows.map(row => row.kind === 'tools'
          // Tool work is context for the answer, not the answer: one quiet row, open on request.
          ? <details key={row.id} className="rounded-lg border border-[var(--border)] px-2.5 py-1.5 text-xs text-[var(--ink-secondary)]">
            <summary className="flex cursor-pointer list-none items-center gap-1.5 [&::-webkit-details-marker]:hidden">
              <Wrench size={12} className="shrink-0"/>{ko ? `도구 ${row.items.length}회 호출` : `Called ${row.items.length} tool${row.items.length === 1 ? '' : 's'}`}
            </summary>
            <ul className="mt-1.5 space-y-1">
              {row.items.map(item => <li key={item.id} className="flex min-w-0 items-baseline gap-1.5">
                <span className="shrink-0 font-mono text-[var(--ink)]">{item.tool_name || item.kind}</span>
                <span className="min-w-0 truncate text-[var(--ink-muted)]">{item.command || item.title}</span>
                {provider === 'antigravity' && item.status?.toLowerCase() === 'denied' &&
                  <span className="shrink-0 rounded bg-amber-500/10 px-1.5 text-[10px] text-[var(--warn-ink)]">{ko ? '자동 거부됨' : 'Auto-denied'}</span>}
              </li>)}
            </ul>
          </details>
          : row.item.role === 'user' ? <Question key={row.item.id} text={row.item.text} ko={ko}/>
          : <Answer key={row.item.id} text={row.item.text} name={name} ko={ko}/>)}
        {status === 'needs_approval' ? <p role="status" className={muted}>{ko ? '2분할로 승격해 승인 요청을 검토하세요.' : 'Promote to Pane B to review the approval request.'}</p>
          : waiting && <p role="status" className={muted}>{claude ? (ko ? '답변 중…' : 'Answering…') : (ko ? '응답 대기 중…' : 'Waiting for reply…')}</p>}
        {(error || snapshot?.thread.last_error) && <p role="alert" className="break-words text-xs text-[var(--danger-ink)]">{error || snapshot?.thread.last_error}</p>}
      </>}
    </div>
    <div className="flex flex-wrap items-center gap-x-0.5 gap-y-1 border-t border-[var(--border)] px-2 py-1.5">
      {active && onStop && <button type="button" className={tool} disabled={status === 'stopping'} onClick={onStop}>
        <Square size={10} fill="currentColor"/>{ko ? '중단' : 'Stop'}
      </button>}
      <button type="button" className={tool} disabled={!answer} onClick={async () => {
        try { await navigator.clipboard.writeText(answer); } catch (e) { onError(e); }
      }}><Copy size={12}/>{ko ? '복사' : 'Copy'}</button>
      <button type="button" className={tool} disabled={!answer} onClick={() => onInsert(answer)}><ArrowDownLeft size={12}/>{insert}</button>
      <button type="button" className={tool} onClick={onPromote} disabled={busy || (!threadId && !exchanges.length)}>
        {claude ? <GitFork size={12}/> : <Columns2 size={12}/>}{promote}
      </button>
      <button type="button" className={tool} disabled={waiting || !!asking} onClick={() => { setDraft(''); setShowEarlier(false); onClear(); }}>
        <RotateCcw size={12}/>{ko ? '초기화' : 'Clear'}
      </button>
      <button type="button" className={tool + ' ml-auto'} onClick={onClose}>{ko ? 'Esc 닫기' : 'Esc to close'}</button>
    </div>
    {!privacy && <form className="mx-3 mb-3 mt-1 flex items-end gap-2 rounded-xl border border-[var(--border-strong)] bg-[var(--surface-subtle)] p-2 focus-within:border-[var(--ink-muted)]"
      onSubmit={e => { e.preventDefault(); void send(); }}>
      <textarea ref={field} rows={2} value={draft} onChange={e => setDraft(e.target.value)}
        onCompositionStart={() => { composing.current = true; }} onCompositionEnd={() => { composing.current = false; }}
        onKeyDown={e => {
          if (e.key === 'Enter' && !e.shiftKey && !composing.current && !e.nativeEvent.isComposing && e.keyCode !== 229) {
            e.preventDefault(); e.currentTarget.form?.requestSubmit();
          }
        }} aria-label={title} placeholder={placeholder[lang]}
        className="min-w-0 flex-1 resize-none bg-transparent p-1 text-sm outline-none"/>
      <button type="submit" disabled={!canSend} aria-label={ko ? '전송' : 'Send'} className="rounded-full bg-[var(--btn-primary-bg)] p-2 text-[var(--btn-primary-ink)] disabled:opacity-35"><ArrowUp size={14}/></button>
    </form>}
  </aside>;
}
