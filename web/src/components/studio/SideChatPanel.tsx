import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { ArrowDownLeft, ArrowUp, Columns2, Copy, GitFork, Link2, MessageSquareDashed, RotateCcw, Square, Wrench, X } from 'lucide-react';
import type { ChatItem, ProviderKind, SideExchange } from '../../types';
import { LazyMarkdownContent } from '../LazyMarkdownContent';
import { isComposerSendKey, SendKeyToggle, sideCommandFor, sidePromotion, useComposerGuard, useComposerSendKey } from './ComposerExtras';
import type { StudioSnapshot } from './useHarnessStream';
import { useComposerHeight } from './composerInput';
import { RightPanelResize } from './RightPanelResize';
import { followsLatest } from './paneScroll';

export interface SideChatSession { provider?: ProviderKind; threadId?: string; temporary?: boolean; exchanges: SideExchange[]; asking?: string; notice?: string; }
export const emptySideChat: SideChatSession = { exchanges: [] };
export const sideChatTitle = (p: ProviderKind, ko: boolean) => (p === 'codex' ? (ko ? '사이드 대화' : 'Side conversation') : (ko ? '사이드 질문' : 'Side question')) + ` (/${sideCommandFor(p)})`;

const voice: Record<ProviderKind, [string, string, string, string, string]> = {
  codex: ['Codex', 'Ephemeral fork · the main thread stays clean', '임시 분기 · 메인 스레드를 오염시키지 않습니다', 'Message the side conversation…', '사이드 대화에 메시지 보내기…'],
  claude: ['Claude', 'A quick question without tools · the main task keeps running', '도구 없이 빠르게 질문 · 메인 작업 중단 없음', 'Ask a side question…', '사이드 질문…'],
  antigravity: ['Antigravity', 'Ask without interrupting the current task', '현재 작업 중단 없이 질문', 'Ask a side question…', '사이드 질문…'],
};
const tool = 'inline-flex cursor-pointer items-center justify-center gap-1 rounded-[5px] px-2 py-1 text-xs text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:opacity-40';
const muted = 'text-xs text-[var(--ink-muted)]', speaker = 'mb-1 text-[11px] font-semibold text-[var(--ink-secondary)]';
const toolKinds = new Set<ChatItem['kind']>(['command', 'file_change', 'tool_call', 'subagent']);
const panelCls = 'ws-right-panel flex min-w-0 shrink-0 flex-col border-l border-[var(--border)] bg-[var(--surface)]';
const OVER_SEL = '[role="dialog"], [aria-modal="true"], dialog[open], [role="listbox"], [role="menu"], [data-controls-open]';
/** These use Escape themselves, or are not the panel's to answer for. */
const OWN_ESC_SEL = 'input, textarea, select, [contenteditable], [data-diff-panel], [role="search"]';
type Row = { kind: 'message'; item: ChatItem } | { kind: 'tools'; id: string; items: ChatItem[] };

function sideRows(items: ChatItem[]) {
  const rows: Row[] = [];
  for (const item of items) {
    if (item.id.startsWith('hist:')) continue;
    const last = rows[rows.length - 1];
    if (toolKinds.has(item.kind)) { if (last?.kind === 'tools') last.items.push(item); else rows.push({ kind: 'tools', id: item.id, items: [item] }); }
    else if (item.kind === 'message' && (item.role === 'user' || item.role === 'assistant') && item.text) rows.push({ kind: 'message', item });
  }
  return rows;
}
const Msg = memo(function Msg({ text, name, ko, user }: { text: string; name?: string; ko: boolean; user?: boolean }) {
  return <article className={user ? 'rounded-[8px] border border-[var(--border)] bg-[var(--surface-subtle)] px-3 py-2' : undefined}>
    <p className={speaker}>{user ? (ko ? '나' : 'You') : name}</p>
    {user ? <p className="select-text whitespace-pre-wrap break-words text-sm leading-relaxed">{text}</p> : <div className="chat-prose select-text break-words text-sm leading-relaxed"><LazyMarkdownContent text={text} ko={ko}/></div>}
  </article>;
});
const ToolGroup = memo(function ToolGroup({ items, provider, ko }: { items: ChatItem[]; provider: ProviderKind; ko: boolean }) {
  return <details className="rounded-lg border border-[var(--border)] px-2.5 py-1.5 text-xs text-[var(--ink-secondary)]">
    <summary className="flex cursor-pointer list-none items-center gap-1.5 [&::-webkit-details-marker]:hidden"><Wrench size={12} className="shrink-0"/>{ko ? `도구 ${items.length}회 호출` : `Called ${items.length} tool${items.length === 1 ? '' : 's'}`}</summary>
    <ul className="mt-1.5 space-y-1">{items.map(item => <li key={item.id} className="flex min-w-0 items-baseline gap-1.5">
      <span className="shrink-0 font-mono text-[var(--ink)]">{item.tool_name || item.kind}</span><span className="min-w-0 truncate text-[var(--ink-muted)]">{item.command || item.title}</span>
      {provider === 'antigravity' && item.status?.toLowerCase() === 'denied' && <span className="shrink-0 rounded bg-[var(--warn-bg,var(--surface-subtle))] px-1.5 text-[10px] text-[var(--warn-ink)]">{ko ? '자동 거부됨' : 'Auto-denied'}</span>}
    </li>)}</ul>
  </details>;
});

interface Props {
  ko: boolean; privacy: boolean; mainTitle: string; provider: ProviderKind; session: SideChatSession; snapshot?: StudioSnapshot; error?: string; busy: boolean; ready: boolean;
  draft: string; setDraft: (v: string) => void;
  onSend: (p: string) => Promise<void>; onStop?: () => void; onError: (e: unknown) => void; onInsert: (text: string) => void; onPromote: () => void; onClear: () => void; onClose: () => void;
}
export default function SideChatPanel({ ko, privacy, mainTitle, provider, session, draft, setDraft, snapshot, error, busy, ready, onSend, onStop, onError, onInsert, onPromote, onClear, onClose }: Props) {
  const [showEarlier, setShowEarlier] = useState(false);
  const viewport = useRef<HTMLDivElement>(null), field = useRef<HTMLTextAreaElement>(null), follow = useRef(true), guard = useComposerGuard(), [sendKey] = useComposerSendKey();
  const { threadId, exchanges, asking, notice } = session;
  useComposerHeight(field, draft, 112, !privacy);
  const lastTop = useRef(0);
  useLayoutEffect(() => { if (busy) follow.current = true; }, [busy]);
  useLayoutEffect(() => {
    const el = viewport.current; if (!follow.current || !el) return;
    el.scrollTop = el.scrollHeight; lastTop.current = el.scrollTop;
  }, [snapshot, exchanges, asking, showEarlier, busy]);
  useLayoutEffect(() => { const el = field.current; if (el) { el.focus(); el.setSelectionRange(el.value.length, el.value.length); } }, []);
  const panel = useRef<HTMLElement>(null), close = useRef(onClose);
  useLayoutEffect(() => { close.current = onClose; });
  // Escape with focus outside the panel. Decided on capture: a menu it closes is gone by the bubble phase.
  useEffect(() => {
    const seen = (el: Element) => el.getClientRects().length > 0;
    let mine: KeyboardEvent | null = null;
    const onCapture = (e: KeyboardEvent) => {
      const plain = e.key === 'Escape' && !e.repeat && !e.defaultPrevented && !e.isComposing && e.keyCode !== 229 && !(e.metaKey || e.ctrlKey || e.altKey || e.shiftKey);
      mine = plain && !!panel.current && seen(panel.current) && !(e.target instanceof Element && e.target.closest(OWN_ESC_SEL))
        && !Array.from(document.querySelectorAll(OVER_SEL)).some(seen) ? e : null;
    };
    const onEscape = (e: KeyboardEvent) => { if (e === mine && !e.defaultPrevented) { e.preventDefault(); close.current(); } };
    window.addEventListener('keydown', onCapture, true); window.addEventListener('keydown', onEscape);
    return () => { window.removeEventListener('keydown', onCapture, true); window.removeEventListener('keydown', onEscape); };
  }, []);
  const [target, hintEn, hintKo, phEn, phKo] = voice[provider], claude = provider === 'claude', title = sideChatTitle(provider, ko);
  const name = voice[session.provider ?? provider][0], child = snapshot?.thread.provider ?? session.provider ?? provider;
  const rows = useMemo(() => sideRows(snapshot?.items ?? []), [snapshot?.items]), status = snapshot?.thread.status;
  const active = !!snapshot?.thread.active_turn_id || status === 'running' || status === 'stopping' || status === 'needs_approval';
  const waiting = busy || active || (!!threadId && !snapshot && !error), canSend = !privacy && ready && !active && !busy && !!draft.trim();
  const current = asking ? undefined : exchanges[exchanges.length - 1], earlier = current ? exchanges.slice(0, -1) : exchanges;
  const answer = useMemo(() => {
    if (privacy) return '';
    for (let i = rows.length - 1; i >= 0; i--) { const r = rows[i]; if (r.kind === 'message' && r.item.role === 'assistant') return r.item.text; }
    return exchanges[exchanges.length - 1]?.response ?? '';
  }, [privacy, rows, exchanges]);
  async function send() { if (!canSend) return; try { await onSend(draft.trim()); } catch (e) { onError(e); } }
  const copyAnswer = async () => { try { await navigator.clipboard.writeText(answer); } catch (e) { onError(e); } };
  const t = (kr: string, en: string) => ko ? kr : en, promotion = sidePromotion(session, provider);
  const actions: [string, boolean, () => void, React.ReactNode, string?, string?][] = [
    ...(active && onStop ? [[ko ? '중단' : 'Stop', status === 'stopping', onStop, <Square key="s" size={10} fill="currentColor"/>] as [string, boolean, () => void, React.ReactNode]] : []),
    [ko ? '복사' : 'Copy', !answer, () => void copyAnswer(), <Copy key="c" size={12}/>],
    [claude ? (ko ? '메인 입력창 삽입' : 'Insert into main') : (ko ? '메인 입력창에 삽입' : 'Insert into main composer'), !answer, () => onInsert(answer), <ArrowDownLeft key="i" size={12}/>, undefined, t('메인에 삽입', 'Insert')],
    [claude ? t('분기', 'Fork') : t('2분할로 승격', 'Promote to Pane B'), busy || !promotion, onPromote, claude ? <GitFork key="p" size={12}/> : <Columns2 key="p" size={12}/>,
      !promotion && exchanges.length ? t('다른 CLI에서 받은 답변입니다. 원래 CLI로 전환해 주세요.', 'This answer came from another CLI. Switch back to promote it.') : undefined, claude ? t('분기', 'Fork') : t('분할', 'Split')],
    [ko ? '초기화' : 'Clear', waiting || !!asking, () => { setDraft(''); setShowEarlier(false); onClear(); }, <RotateCcw key="r" size={12}/>],
  ];
  const toolbar = <div className="side-composer-actions flex min-w-0 items-center gap-0.5">
    {actions.map(([lbl, dis, fn, icon, hint, short]) => <button key={lbl} type="button" className={tool} disabled={dis} aria-label={lbl} title={hint || lbl} onClick={fn}>{icon}{short && <span>{short}</span>}</button>)}
  </div>;
  return <aside ref={panel} data-drawer-open="" aria-label={title} data-provider-skin={provider} className={panelCls} onKeyDown={e => { if (e.key === 'Escape' && !e.repeat && !e.defaultPrevented && !guard.blocked()) { e.stopPropagation(); onClose(); } }}>
    <RightPanelResize panel="side" ko={ko}/>
    <header className="space-y-2 border-b border-dashed border-[var(--border)] px-4 py-3">
      <div className="flex items-center gap-2"><MessageSquareDashed size={16} className="text-[var(--chat-accent)]"/><h2 className="flex-1 text-sm font-semibold">{title}</h2><button type="button" className={tool} onClick={onClose} title={ko ? 'Esc 닫기' : 'Esc to close'} aria-label={ko ? '닫기' : 'Close'}><X size={15}/></button></div>
      <p className={muted}>{target} · {ko ? hintKo : hintEn}</p>
      <span title={privacy ? undefined : mainTitle} className="inline-flex max-w-full items-center gap-1 rounded-[4px] border border-[var(--border)] bg-[var(--surface-subtle)] px-2 py-0.5 font-mono text-[10px] text-[var(--ink-muted)]"><Link2 size={11} className="shrink-0"/><span className="truncate">{ko ? '메인 대화 맥락 참조 중' : 'Linked to main chat'}{!privacy && mainTitle && ' · ' + mainTitle}</span></span>
    </header>
    <div ref={viewport} className="min-h-0 flex-1 space-y-4 overflow-y-auto p-4" onScroll={e => {
      const el = e.currentTarget, top = el.scrollTop;
      follow.current = followsLatest(follow.current, true, el.scrollHeight - el.clientHeight - top, top, lastTop.current); lastTop.current = top;
    }}>
      {privacy ? <p className={muted}>{ko ? '프라이버시 모드에서 대화를 숨깁니다.' : 'Conversation hidden in privacy mode.'}</p> : <>
        {earlier.length > 0 && <button type="button" aria-expanded={showEarlier} onClick={() => { if (!showEarlier) follow.current = false; setShowEarlier(v => !v); }} className={tool + ' -mx-2 font-mono'}>{ko ? `(+이전 /btw ${earlier.length}개)` : `(+${earlier.length} earlier /btw)`}</button>}
        {showEarlier && earlier.map((ex, i) => <div key={i} className="space-y-3 opacity-75"><Msg user text={ex.question} ko={ko}/><Msg text={ex.response} name={name} ko={ko}/></div>)}
        {current && <><Msg user text={current.question} ko={ko}/><Msg text={current.response} name={name} ko={ko}/></>}
        {asking && !rows.length && <Msg user text={asking} ko={ko}/>}
        {notice && <p role="note" className={muted}>{notice}</p>}
        {rows.map(r => (r.kind === 'tools' ? <ToolGroup key={r.id} items={r.items} provider={child} ko={ko}/> : <Msg key={r.item.id} user={r.item.role === 'user'} text={r.item.text} name={voice[child][0]} ko={ko}/>))}
        {status === 'needs_approval' ? <p role="status" className={muted}>{ko ? '2분할로 승격해 승인 요청을 검토하세요.' : 'Promote to Pane B to review the approval request.'}</p>
          : waiting && <p role="status" className={muted}>{claude ? (ko ? '답변 중…' : 'Answering…') : (ko ? '응답 대기 중…' : 'Waiting for reply…')}</p>}
        {error && <p role="alert" className="break-words text-xs text-[var(--danger-ink)]">{error}</p>}
      </>}
    </div>
    <div className="side-composer mx-3 mb-3 mt-1 shrink-0">
      {privacy ? toolbar : <form className="rounded-[10px] border border-[var(--chat-composer-border)] bg-[var(--chat-composer-bg)] px-3 pb-2.5 pt-3 transition-colors focus-within:border-[var(--chat-composer-focus)]"
        style={{ boxShadow: 'var(--chat-composer-shadow)' }} {...guard.formEvents} onSubmit={e => guard.submit(e, () => void send())}>
        <textarea ref={field} rows={1} value={draft} onChange={e => setDraft(e.target.value)}
          onKeyDown={e => { if (!guard.blocked() && isComposerSendKey(e, sendKey)) { e.preventDefault(); e.currentTarget.form?.requestSubmit(); } }}
          aria-label={title} placeholder={ko ? phKo : phEn} className="block min-h-9 w-full resize-none bg-transparent px-1.5 py-1 text-[15px] leading-relaxed text-[var(--ink)] outline-none placeholder:text-[var(--ink-muted)]"/>
        <div className="mt-1.5 flex items-center gap-1.5">
          {toolbar}
          <SendKeyToggle ko={ko} compact className="ml-auto"/>
          <button type="submit" disabled={!canSend} aria-label={ko ? '전송' : 'Send'} className="inline-flex size-9 shrink-0 cursor-pointer items-center justify-center rounded-[7px] bg-[var(--chat-send-bg)] text-[var(--chat-send-ink)] enabled:hover:bg-[var(--chat-send-hover)] disabled:cursor-default disabled:opacity-35"><ArrowUp size={18}/></button>
        </div>
      </form>}
    </div>
  </aside>;
}
