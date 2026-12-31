import { Children, createContext, memo, useContext, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { AudioLines, Bot, Brain, Check, ChevronRight, Circle, CircleSlash, CircleX, Copy, Download, FileText, Film, Globe, Image as ImageIcon, ListChecks, Paperclip, Pencil, Search, Terminal, TriangleAlert, Wrench, type LucideIcon } from 'lucide-react';
import { attachmentUrl } from '../../api';
import type { AttachmentKind, ChatAttachmentMeta, ChatItem, JsonValue, PlanStep, ProviderKind, SessionMessage } from '../../types';
import { formatShortDate } from '../../utils';
import { BrokenImage, ImageLightbox, type LightboxItem } from '../ImageLightbox';
import { LazyMarkdownContent } from '../LazyMarkdownContent';
import { attachmentKindLabel, formatAttachmentSize, inferAttachmentKind } from './ComposerExtras';
import { DiffStat, UnifiedDiff } from './DiffDrawer';
import { isChangePhase, phaseOf, type Phase } from './itemPhase';
import { AnonymousTimeline, TapeAnchor, type TapeSelection } from './PunchedTapeStrip';

const L = (ko: boolean, en: string, kr: string) => (ko ? kr : en);
export const subscriptionLimitMessage: [string, string] = ['Usage limit reached. Check your account before sending another message.', '사용 한도에 도달했습니다. 다음 메시지를 보내기 전에 계정을 확인하세요.'];
const card = 'min-w-0 rounded-lg border border-[var(--chat-card-border)] bg-[var(--chat-card-bg)]';
export const pulse = 'animate-pulse motion-reduce:animate-none';
const providerNames: Record<ProviderKind, string> = { codex: 'Codex', claude: 'Claude', antigravity: 'Antigravity' };
const WINDOW_STEP = 80;
export const ConversationSearchContext = createContext(false);
/** Whether the pane follows the newest row, and how to add rows above without moving the text. */
export const ReadingPlaceContext = createContext<{ following: () => boolean; keep: (update: () => void) => void } | null>(null);
const stepPhase = (s: string) => { const p = phaseOf(s); return p === 'done' || p === 'active' || p === 'skipped' || p === 'failed' || p === 'stopped' ? p : 'pending'; };
export const isActivePhase = (p?: Phase) => p === 'active' || p === 'pending';

const stepLooks: Record<ReturnType<typeof stepPhase>, [LucideIcon | undefined, string, string, string, string]> = {
  done: [Check, 'text-[var(--ok-ink)]', 'text-[var(--ink-muted)]', 'Done', '완료'],
  active: [undefined, '', 'font-medium text-[var(--ink)]', 'In progress', '진행 중'],
  skipped: [CircleSlash, 'text-[var(--ink-muted)]', 'text-[var(--ink-muted)] line-through', 'Skipped', '건너뜀'],
  stopped: [CircleSlash, 'text-[var(--ink-muted)]', 'text-[var(--ink-muted)]', 'Stopped', '중단됨'],
  failed: [CircleX, 'text-[var(--danger-ink)]', 'text-[var(--danger-ink)]', 'Failed', '실패'],
  pending: [Circle, 'text-[var(--ink-muted)]', '', 'Pending', '대기'],
};

export const PlanCard = memo(function PlanCard({ steps, text, ko, streaming = true }: { steps: PlanStep[]; text?: string; ko: boolean; streaming?: boolean }) {
  const [all, setAll] = useState(false);
  const states = steps.map(s => stepPhase(s.status)), count = (st: typeof states[number]) => states.filter(s => s === st).length;
  const skipped = count('skipped'), stopped = count('stopped'), failed = count('failed'), hidden = Math.max(0, steps.length - 7);
  const cur = states.includes('active') ? states.indexOf('active') : states.indexOf('pending');
  const first = all ? 0 : Math.min(Math.max(cur - 3, 0), hidden), rows = all ? steps : steps.slice(first, first + 7);
  return <section className={card + ' space-y-2 px-3.5 py-3 text-[13px]'}>
    <header className="flex flex-wrap items-baseline gap-x-2 border-b border-dashed border-[var(--border)] pb-2 text-[11px] font-medium text-[var(--ink-muted)]">
      <h3 className="te-label">{L(ko, 'Plan', '계획')}</h3>
      {steps.length > 0 && <span className="font-mono-num text-[var(--ink-secondary)]">{L(ko, `${count('done')}/${steps.length} steps`, `${count('done')}/${steps.length} 단계`)}</span>}
      {skipped > 0 && <span>· {L(ko, `${skipped} skipped`, `건너뜀 ${skipped}`)}</span>}
      {stopped > 0 && <span>· {L(ko, `${stopped} stopped`, `중단 ${stopped}개`)}</span>}
      {failed > 0 && <span className="text-[var(--danger-ink)]">· {L(ko, `${failed} failed`, `실패 ${failed}`)}</span>}
    </header>
    {text && <p className="whitespace-pre-wrap leading-[1.55] [word-break:keep-all] [overflow-wrap:anywhere]">{text}</p>}
    <ol className="space-y-1.5">{rows.map((s, i) => {
      const [Icon, tone, style, en, kr] = stepLooks[!streaming && states[first + i] === 'active' ? 'pending' : states[first + i]];
      return <li key={first + i} className="flex items-start gap-2">
        {Icon ? <Icon role="img" aria-label={L(ko, en, kr)} size={14} className={'mt-0.5 shrink-0 ' + tone}/>
          : <span role="img" aria-label={L(ko, en, kr)} className="mt-0.5 grid size-3.5 shrink-0 place-items-center"><span className={`size-2 rounded-full bg-[var(--chat-accent)] ${pulse}`}/></span>}
        <span className={'min-w-0 leading-[1.55] [word-break:keep-all] [overflow-wrap:anywhere] ' + style}>{s.step}</span>
      </li>;
    })}</ol>
    {hidden > 0 && <button type="button" aria-expanded={all} onClick={() => setAll(v => !v)} className="rounded-md text-[11.5px] font-medium text-[var(--ink-secondary)] underline-offset-2 hover:text-[var(--ink)] hover:underline">
      {all ? L(ko, 'Show less', '접기') : L(ko, `Show all (+${hidden})`, `더 보기 (+${hidden})`)}
    </button>}
  </section>;
});

const msgAction = 'inline-flex min-h-7 items-center gap-1 rounded-md px-1.5 enabled:cursor-pointer enabled:hover:bg-[var(--surface-hover)] enabled:hover:text-[var(--ink)] focus-visible:outline focus-visible:outline-1 disabled:opacity-50';

function CopyButton({ text, ko }: { text: string; ko: boolean }) {
  const [fb, setFb] = useState<{ copied: boolean }>();
  useEffect(() => { if (!fb) return; const t = window.setTimeout(() => setFb(undefined), 1500); return () => clearTimeout(t); }, [fb]);
  const Icon = fb?.copied ? Check : fb ? TriangleAlert : Copy;
  return <button type="button" className={msgAction} onClick={async () => { try { await navigator.clipboard.writeText(text); setFb({ copied: true }); } catch { setFb({ copied: false }); } }}>
    <Icon size={12} aria-hidden="true"/><span aria-live="polite">{fb?.copied ? L(ko, 'Copied', '복사됨') : fb ? L(ko, 'Copy failed', '복사 실패') : L(ko, 'Copy', '복사')}</span>
  </button>;
}

const AssistantRow = memo(function AssistantRow({ provider, lead, streaming, className = '', children }: {
  provider: ProviderKind; lead?: boolean; streaming?: boolean; className?: string; children: ReactNode;
}) {
  return <div className={'min-w-0 ' + className}>
    {lead && <header className="mb-2 flex items-center gap-2 text-[12px] font-semibold tracking-[-0.01em] text-[var(--ink-secondary)]">
      <span aria-hidden="true" className={'size-1.5 shrink-0 rounded-full bg-[var(--chat-accent)] ' + (streaming ? pulse : '')}/>{providerNames[provider]}
    </header>}{children}
  </div>;
});

const ATTACHMENT_KINDS = new Set<AttachmentKind>(['image', 'audio', 'video', 'document', 'file']);

export function parseAttachments(metadata?: JsonValue): ChatAttachmentMeta[] {
  const raw = rec(metadata)?.attachments;
  if (!Array.isArray(raw)) return [];
  const out: ChatAttachmentMeta[] = [];
  for (const entry of raw) {
    const o = rec(entry);
    if (!o) continue;
    const id = str(o.id), path = str(o.path), name = str(o.name), mime = str(o.mime), size = amount(o.size);
    if (!id && !path && !name) continue;
    const rawKind = str(o.kind) as AttachmentKind | undefined;
    const kind = rawKind && ATTACHMENT_KINDS.has(rawKind) ? rawKind : inferAttachmentKind(mime, name ?? path);
    out.push({ id, path, name, mime, size, kind });
  }
  return out;
}

const attachmentIcon = (kind: AttachmentKind): LucideIcon =>
  kind === 'image' ? ImageIcon : kind === 'video' ? Film : kind === 'audio' ? AudioLines : kind === 'document' ? FileText : Paperclip;

function attachmentDisplayName(a: ChatAttachmentMeta, ko: boolean) {
  return a.name || a.path?.split(/[/\\]/).filter(Boolean).pop() || attachmentKindLabel(a.kind ?? 'file', ko);
}

export { ImageLightbox };

const downloadBtnCls = 'inline-flex h-7 shrink-0 items-center gap-1 rounded-[5px] border border-[var(--border)] bg-[var(--surface)] px-2 text-[11px] font-medium text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]';

type PreviewErrors = ReadonlyMap<string, 'no-preview' | 'failed'>;
export function attachmentImageView(kind: AttachmentKind, url: string | undefined, state: PreviewErrors) {
  if (kind !== 'image' || !url) return 'file';
  const error = state.get(url);
  return error === 'failed' ? 'broken' : error === 'no-preview' ? 'file' : 'image';
}

export const MessageAttachments = memo(function MessageAttachments({ attachments, ko, redacted, alignEnd }: {
  attachments: ChatAttachmentMeta[]; ko: boolean; redacted?: boolean; alignEnd?: boolean;
}) {
  const [lightbox, setLightbox] = useState<{ items: LightboxItem[]; initialIndex: number } | null>(null), [errors, setErrors] = useState<PreviewErrors>(() => new Map());
  const checkImage = async (url: string) => {
    const available = await fetch(url, { method: 'HEAD' }).then(r => r.ok, () => false);
    setErrors(prev => new Map(prev).set(url, available ? 'no-preview' : 'failed'));
  };
  const gallery = useMemo(() => attachments.flatMap(a => {
    const src = a.id ? attachmentUrl(a.id) : undefined;
    return src && attachmentImageView(a.kind ?? inferAttachmentKind(a.mime, a.name ?? a.path), src, errors) === 'image' ? [{ src, name: attachmentDisplayName(a, ko) }] : [];
  }), [attachments, errors, ko]);
  if (!attachments.length) return null;
  const wrap = 'flex min-w-0 flex-wrap gap-2 ' + (alignEnd ? 'justify-end' : 'justify-start');
  if (redacted) {
    return <ul className={wrap}>{attachments.map((a, idx) => {
      const kind = a.kind ?? inferAttachmentKind(a.mime, a.name ?? a.path), Icon = attachmentIcon(kind);
      const sizeText = formatAttachmentSize(a.size), label = attachmentKindLabel(kind, ko);
      return <li key={a.id ?? a.path ?? idx} className="inline-flex items-center gap-1.5 rounded-[7px] border border-[var(--border)] bg-[var(--surface-subtle)] px-2.5 py-1.5 text-[11.5px] text-[var(--ink-secondary)]">
        <Icon size={13} aria-hidden="true" className="shrink-0"/>
        <span>{label}</span>
        {sizeText && <span className="font-mono-num text-[10.5px] text-[var(--ink-muted)]">· {sizeText}</span>}
      </li>;
    })}</ul>;
  }
  return <>
    <div className={wrap}>{attachments.map((a, idx) => {
      const kind = a.kind ?? inferAttachmentKind(a.mime, a.name ?? a.path);
      const Icon = attachmentIcon(kind), name = attachmentDisplayName(a, ko), sizeText = formatAttachmentSize(a.size);
      const url = a.id ? attachmentUrl(a.id) : undefined, key = a.id ?? a.path ?? `${kind}-${idx}`;
      const view = attachmentImageView(kind, url, errors);
      if (view === 'broken') return <BrokenImage key={key} name={name} ko={ko}/>;
      if (view === 'image' && url) {
        return <figure key={key} className="group/att relative max-w-[260px] overflow-hidden rounded-lg border border-[var(--chat-card-border)] bg-[var(--chat-card-bg)]">
          <button type="button" onClick={() => setLightbox({ items: gallery, initialIndex: gallery.findIndex(g => g.src === url) })} title={L(ko, 'Click to expand', '클릭하여 확대')}
            className="block cursor-zoom-in focus-visible:outline focus-visible:outline-1">
            <img src={url} alt={name} loading="lazy" onError={() => void checkImage(url)} className="max-h-56 max-w-[260px] object-cover"/>
          </button>
          <figcaption className="flex items-center gap-1.5 px-2 py-1 text-[11px] text-[var(--ink-secondary)]">
            <span className="min-w-0 flex-1 truncate">{name}</span>
            {sizeText && <span className="shrink-0 font-mono-num text-[10px] text-[var(--ink-muted)]">{sizeText}</span>}
            <a href={url} download={name} aria-label={L(ko, `Download ${name}`, `${name} 다운로드`)} title={L(ko, 'Download', '다운로드')}
              className="shrink-0 rounded p-0.5 text-[var(--ink-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]">
              <Download size={12} aria-hidden="true"/>
            </a>
          </figcaption>
        </figure>;
      }
      if (kind === 'video' && url) {
        return <div key={key} className={card + ' w-full max-w-md overflow-hidden'}>
          <video src={url} controls playsInline preload="metadata" className="max-h-80 w-full bg-black/90"/>
          <div className="flex items-center gap-2 px-2.5 py-1.5 text-[11.5px] text-[var(--ink-secondary)]">
            <Film size={13} aria-hidden="true" className="shrink-0"/>
            <span className="min-w-0 flex-1 truncate" title={name}>{name}</span>
            {sizeText && <span className="shrink-0 font-mono-num text-[10.5px] text-[var(--ink-muted)]">{sizeText}</span>}
            <a href={url} download={name} className={downloadBtnCls}><Download size={12} aria-hidden="true"/>{L(ko, 'Download', '다운로드')}</a>
          </div>
        </div>;
      }
      if (kind === 'audio' && url) {
        return <div key={key} className={card + ' w-full max-w-sm space-y-1.5 px-2.5 py-2'}>
          <div className="flex items-center gap-2 text-[11.5px] text-[var(--ink-secondary)]">
            <AudioLines size={13} aria-hidden="true" className="shrink-0"/>
            <span className="min-w-0 flex-1 truncate" title={name}>{name}</span>
            {sizeText && <span className="shrink-0 font-mono-num text-[10.5px] text-[var(--ink-muted)]">{sizeText}</span>}
            <a href={url} download={name} aria-label={L(ko, `Download ${name}`, `${name} 다운로드`)} className={downloadBtnCls}>
              <Download size={12} aria-hidden="true"/>{L(ko, 'Download', '다운로드')}
            </a>
          </div>
          <audio src={url} controls preload="metadata" className="h-8 w-full"/>
        </div>;
      }
      return <div key={key} className={card + ' flex max-w-sm items-center gap-2.5 px-3 py-2 text-xs'}>
        <Icon size={16} aria-hidden="true" className="shrink-0 text-[var(--ink-secondary)]"/>
        <div className="min-w-0 flex-1">
          <p className="truncate font-medium text-[var(--ink)]" title={name}>{name}</p>
          {(sizeText || a.mime) && <p className="truncate font-mono-num text-[10.5px] text-[var(--ink-muted)]">{[sizeText, a.mime].filter(Boolean).join(' · ')}</p>}
        </div>
        {url && <a href={url} download={name} className={downloadBtnCls}><Download size={12} aria-hidden="true"/>{L(ko, 'Download', '다운로드')}</a>}
      </div>;
    })}</div>
    {lightbox && <ImageLightbox {...lightbox} ko={ko} onClose={() => setLightbox(null)}/>}
  </>;
});

export const ChatMessage = memo(function ChatMessage({ role, text, attachments, provider, timestamp, ko, redacted, lead = true, streaming, incomplete, bare, agentId }: {
  /** The helper agent that wrote this, when it was not the main one. */
  agentId?: string;
  messageId?: string; archived?: boolean; incomplete?: boolean; completed?: boolean; role: ChatItem['role']; text: string;
  attachments?: ChatAttachmentMeta[]; provider: ProviderKind; timestamp?: string | null; ko: boolean; redacted?: boolean; lead?: boolean; streaming?: boolean; bare?: boolean;
}) {
  const [full, setFull] = useState(false), searching = useContext(ConversationSearchContext), user = role === 'user', limit = user ? 4000 : 16000;
  const long = text.length > limit, clipped = long && !full && !searching;
  useLayoutEffect(() => { if (searching && long) setFull(true); }, [searching, long]);
  const shown = clipped ? text.slice(0, limit) + (user ? '\n…' : '\n\n…') : text, time = timestamp ? formatShortDate(timestamp, ko ? 'ko' : 'en') : '';
  const hasAttachments = !!attachments?.length, hasText = !!text.trim();
  const quiet = 'opacity-0 group-hover:opacity-100 group-focus-within:opacity-100 [@media(hover:none)]:opacity-75 transition-opacity motion-reduce:transition-none';
  const footer = <footer className="flex min-h-4 flex-wrap items-center gap-1 text-[11px] text-[var(--ink-muted)]">
    {clipped && !redacted && <button type="button" onClick={() => setFull(true)} className="opacity-100 rounded-md px-1.5 py-0.5 text-[11px] font-medium text-[var(--ink-secondary)] underline-offset-2 hover:underline">
      {L(ko, `Show all (${text.length.toLocaleString()} chars)`, `전체 보기 (${text.length.toLocaleString()}자)`)}
    </button>}
    {time && <span className={'font-mono-num px-1 ' + quiet}>{time}</span>}
    {!redacted && !incomplete && hasText && <div className={'inline-flex items-center gap-0.5 ' + quiet}>
      <CopyButton text={text} ko={ko}/>
    </div>}
  </footer>;
  if (user) {
    const showBubble = hasText || !hasAttachments;
    return <article className="group flex flex-col items-end gap-1.5">
      {hasAttachments && <div className="flex max-w-[82%] sm:max-w-[76%] min-w-0 justify-end">
        <MessageAttachments attachments={attachments} ko={ko} redacted={redacted} alignEnd/>
      </div>}
      {showBubble && <div className="chat-user-bubble max-w-[82%] sm:max-w-[76%] min-w-0 rounded-[16px] rounded-br-[6px] border border-[var(--chat-user-border)] bg-[var(--chat-user-bg)] px-4 py-2.5 whitespace-pre-wrap [word-break:keep-all] [overflow-wrap:anywhere] text-[14.75px] leading-[1.68] text-[var(--chat-user-ink)] shadow-[0_1px_2px_rgba(0,0,0,0.03)]">
        {redacted ? L(ko, '[Prompt hidden in privacy mode]', '[프라이버시 모드에서 프롬프트를 숨겼습니다]') : shown}
      </div>}
      {footer}
    </article>;
  }
  const helper = L(ko, 'Helper agent', '보조 에이전트');
  const reply = <article className="group min-w-0 space-y-1.5">
    {agentId && <p title={redacted ? helper : `${helper} · ${agentId}`} className="flex w-fit max-w-full items-center gap-1 rounded border border-[var(--border)] bg-[var(--surface-subtle)] px-1.5 py-px font-mono text-[10.5px] text-[var(--ink-muted)]">
      <Bot size={11} role="img" aria-label={helper} className="shrink-0"/><span className="min-w-0 truncate">{redacted ? helper : agentId}</span>
    </p>}
    {role !== 'assistant' && <p className="text-[11px] font-medium uppercase tracking-wide text-[var(--ink-muted)]">{role}</p>}
    {(hasText || !hasAttachments) && <div className="chat-prose text-[14.75px] leading-[1.76] [word-break:keep-all] [overflow-wrap:anywhere]">{redacted ? <p className="text-[var(--ink-secondary)]">{L(ko, '[Response hidden in privacy mode]', '[프라이버시 모드에서 응답을 숨겼습니다]')}</p> : <LazyMarkdownContent text={shown}/>}</div>}
    {hasAttachments && <MessageAttachments attachments={attachments} ko={ko} redacted={redacted}/>}
    {footer}
  </article>;
  return bare ? reply : <AssistantRow provider={provider} lead={lead} streaming={streaming} className={lead ? '' : '-mt-1.5'}>{reply}</AssistantRow>;
});

const EarlierBtn = ({ hidden, ko, onMore, onAll }: { hidden: number; ko: boolean; onMore: () => void; onAll: () => void }) => <div className="flex items-center justify-center gap-2 py-1">
  <button type="button" onClick={onMore} className="te-key cursor-pointer rounded-[6px] px-3 py-1 text-[11.5px] font-medium">
    {L(ko, `Show earlier (${Math.min(WINDOW_STEP, hidden)} of ${hidden})`, `이전 메시지 보기 (${hidden}건 남음)`)}
  </button>
  {hidden > WINDOW_STEP && <button type="button" onClick={onAll} className="cursor-pointer rounded-[5px] px-2 py-1 font-mono text-[11px] text-[var(--ink-muted)] transition-colors hover:text-[var(--ink)]">{L(ko, 'All', '전체')}</button>}
</div>;

export function historyWindowLimit(limit: number, length: number, searching: boolean, targetRow = -1) {
  return Math.max(limit, searching ? length : targetRow >= 0 ? length - targetRow : 0);
}

/** Keep the first mounted row (`held`) while the reader is above the end. Dropping it would move the text. */
export const historyWindowStart = (limit: number, length: number, searching: boolean, targetRow = -1, held = -1) => {
  const start = Math.max(0, length - historyWindowLimit(limit, length, searching, targetRow));
  return held >= 0 ? Math.min(held, start) : start;
};

function useHistoryWindow(length: number, targetRow = -1, idAt: (i: number) => string = String) {
  const [limit, setLimit] = useState(WINDOW_STEP), searching = useContext(ConversationSearchContext), place = useContext(ReadingPlaceContext), first = useRef({ at: 0, id: '' });
  const { at, id } = first.current;
  let held = -1;
  if (id && place && !place.following()) {
    held = at < length && idAt(at) === id ? at : 0; // rows are added at the end, so a long chat is rarely searched
    while (held < length && idAt(held) !== id) held++;
    if (held === length) held = -1;
  }
  const start = historyWindowStart(limit, length, searching, targetRow, held), shown = historyWindowLimit(limit, length, searching, targetRow);
  useLayoutEffect(() => { first.current = { at: start, id: start < length ? idAt(start) : '' }; });
  // Keep the matched row mounted when Find closes, without expanding for future messages.
  useLayoutEffect(() => { if (shown > limit) setLimit(shown); }, [shown, limit]);
  const more = (rows: number) => { const update = () => setLimit(length - start + rows); if (place) place.keep(update); else update(); };
  return [start, more] as const;
}

export function PrivateTranscript({ items, selected, ko = false }: { ko?: boolean; items: ChatItem[]; selected?: TapeSelection }) {
  const target = selected ? items.findIndex(it => it.id === selected.id) : -1;
  const [start, more] = useHistoryWindow(items.length, target, i => items[i].id);
  return <>
    {start > 0 && <EarlierBtn hidden={start} ko={ko} onMore={() => more(WINDOW_STEP)} onAll={() => more(start)}/>}
    <AnonymousTimeline ko={ko} items={start ? items.slice(start) : items} selected={selected} offset={start}/>
  </>;
}

export const Transcript = memo(function Transcript({ messages, provider, ko, redacted, streaming }: {
  messages: SessionMessage[]; provider: ProviderKind; ko: boolean; redacted?: boolean; streaming?: boolean;
}) {
  const [start, more] = useHistoryWindow(messages.length), slice = start > 0 ? messages.slice(start) : messages;
  return <>
    {start > 0 && <EarlierBtn hidden={start} ko={ko} onMore={() => more(WINDOW_STEP)} onAll={() => more(start)}/>}
    {slice.map((m, idx) => {
      const i = start + idx, live = streaming && i === messages.length - 1 && m.role === 'assistant';
      return <ChatMessage key={i} messageId={String(i)} archived role={m.role} text={m.text} attachments={m.attachments} timestamp={m.timestamp} provider={provider} ko={ko} redacted={redacted} lead={i === 0 || messages[i - 1].role === 'user'} streaming={live} incomplete={live}/>;
    })}
  </>;
});

export interface HistoryBoundary { firstNewTurn?: string; initialPrompt?: string; capturedAt?: string; }

const trimmedPrior = new WeakMap<SessionMessage[], string[]>();
export function reconcileHistory(prior: SessionMessage[], items: ChatItem[], boundary?: HistoryBoundary) {
  if (!prior.length || !items.length) return { prior, items };
  const cutoff = boundary?.capturedAt ? Date.parse(boundary.capturedAt) : Infinity;
  let endOfReplay = boundary?.firstNewTurn ? items.findIndex(it => it.turn_id === boundary.firstNewTurn) : -1;
  if (endOfReplay < 0 && boundary?.initialPrompt) {
    for (let i = items.length - 1; i >= 0; i--) {
      const it = items[i];
      if (it.kind === 'message' && it.role === 'user' && it.text.trim() === boundary.initialPrompt && Date.parse(it.timestamp) <= cutoff) { endOfReplay = i; break; }
    }
  }
  let priorTexts = trimmedPrior.get(prior);
  if (!priorTexts) trimmedPrior.set(prior, priorTexts = prior.map(m => m.text.trim()));
  const matched = new Map<number, string>();
  for (let i = (endOfReplay < 0 ? items.length : endOfReplay) - 1, end = prior.length; i >= 0 && end; i--) {
    const it = items[i];
    if (it.kind !== 'message' || (endOfReplay < 0 && Date.parse(it.timestamp) > cutoff)) continue;
    const text = it.text.trim();
    const bare = !text && parseAttachments(it.metadata).length > 0; // attachments without text match only their own kind
    for (let j = end - 1; j >= 0; j--) if (priorTexts[j] === text && prior[j].role === it.role && (!bare || prior[j].attachments?.length)) { matched.set(j, it.id); end = j; break; }
  }
  let count = prior.length;
  while (matched.has(count - 1)) count--;
  const dupes = new Set(Array.from(matched).filter(([idx]) => idx < count).map(([, id]) => id));
  return { prior: count === prior.length ? prior : prior.slice(0, count), items: dupes.size ? items.filter(it => !dupes.has(it.id)) : items };
}

const Divider = ({ children }: { children: string }) => <div role="separator" aria-label={children} className="flex items-center gap-3 font-mono text-[10px] font-medium uppercase tracking-[0.04em] text-[var(--ink-muted)]"><span className="flex-1 border-t border-dashed border-[var(--border)]"/>{children}<span className="flex-1 border-t border-dashed border-[var(--border)]"/></div>;

export const PriorConversation = memo(function PriorConversation({ messages, provider, ko }: { messages: SessionMessage[]; provider: ProviderKind; ko: boolean }) {
  return messages.length ? <div className="space-y-5"><Transcript messages={messages} provider={provider} ko={ko}/><Divider>{L(ko, 'Live conversation continues here', '여기서부터 라이브 대화')}</Divider></div> : null;
});

export const rec = (v: JsonValue | undefined) => (v && typeof v === 'object' && !Array.isArray(v) ? v : undefined);
const str = (v: JsonValue | undefined) => (typeof v === 'string' && v.trim() ? v : undefined);

function claudePatch(item: ChatItem) {
  const result = rec(rec(item.metadata)?.tool_use_result), path = str(result?.filePath), hunks = result?.structuredPatch;
  if (!path || !Array.isArray(hunks)) return '';
  const lines = ['--- ' + path, '+++ ' + path];
  for (const v of hunks) {
    const h = rec(v); if (!h || !Array.isArray(h.lines)) continue;
    lines.push(`@@ -${h.oldStart},${h.oldLines} +${h.newStart},${h.newLines} @@`);
    for (const line of h.lines) if (typeof line === 'string') lines.push(line);
  }
  return lines.length > 2 ? lines.join('\n') : '';
}
const patchCache = new WeakMap<ChatItem, string>();
function cachedPatch(item: ChatItem) {
  let patch = patchCache.get(item);
  if (patch === undefined) patchCache.set(item, patch = claudePatch(item));
  return patch;
}
const itemDiff = (item: ChatItem) => (item.kind === 'file_change' || item.kind === 'diff' ? item.diff ?? item.text : item.kind === 'tool_call' ? item.diff || cachedPatch(item) : '');

const toolIcons: Record<string, LucideIcon> = {};
for (const [icon, names] of [
  [Terminal, 'Bash BashOutput run_command send_command_input command_status exec_command write_stdin'],
  [FileText, 'Read read_file view_file'],
  [Pencil, 'Write Edit MultiEdit NotebookEdit edit_file write_file write_to_file replace_file_content multi_replace_file_content sed_file notebook_edit apply_patch'],
  [Search, 'Grep Glob grep_search find_by_name list_dir'],
  [Globe, 'WebSearch WebFetch search_web read_url_content open_browser_url read_browser_page browser_subagent'],
  [ListChecks, 'TodoWrite TaskCreate TaskUpdate update_steps update_focus'],
  [Bot, 'Task Agent invoke_subagent define_subagent manage_subagents'],
] as [LucideIcon, string][]) for (const n of names.split(' ')) toolIcons[n] = icon;

const claudeArgs = ['file_path', 'notebook_path', 'path', 'command', 'pattern', 'query', 'url', 'description', 'skill', 'prompt'];
/** `say` is what the agent itself calls the step. It is shown instead of `detail`, the raw command or argument. */
export type StepSummary = { icon: LucideIcon; name: string; say?: string; detail?: string; call?: boolean; runsCommand?: boolean; command?: string; output?: string };
/** What a kind of step is called while it runs. Most names in `toolSummary` are for one that has ended. */
const doingLabels = new Map<LucideIcon, [string, string]>([
  [Terminal, ['Running command', '명령 실행 중']], [FileText, ['Reading file', '파일 읽는 중']], [Pencil, ['Editing file', '파일 수정 중']], [Search, ['Searching', '검색 중']],
  [Globe, ['On the web', '웹 확인 중']], [ListChecks, ['Updating plan', '계획 정리 중']], [Bot, ['Agent working', '에이전트 작업 중']],
]);
export const doingLabel = (icon: LucideIcon, ko: boolean) => { const label = doingLabels.get(icon); return label ? L(ko, ...label) : L(ko, 'Using tool', '도구 사용 중'); };
const shortPath = (p?: string) => { const s = p?.split(/[/\\]/).filter(Boolean); return s && s.length > 2 ? '…/' + s.slice(-2).join('/') : p; };
const lineNum = (v: JsonValue | undefined) => (typeof v === 'number' && Number.isSafeInteger(v) && v >= 0 ? String(v) : typeof v === 'string' && /^\d+$/.test(v) ? v : undefined);
const amount = (v: JsonValue | undefined) => { const n = typeof v === 'number' ? v : Number(str(v)); return Number.isFinite(n) && n >= 0 ? n : undefined; };
const durationOf = (it: ChatItem) => amount(rec(it.metadata)?.duration_seconds);
export function durationLabel(sec: number, ko: boolean) {
  if (Math.round(sec) < 60) { const s = Number(sec.toFixed(1)); return L(ko, `${s}s`, `${s}초`); }
  const n = Math.round(sec), h = Math.floor(n / 3600), m = Math.floor(n / 60) % 60;
  return h ? L(ko, `${h}h ${m}m`, `${h}시간 ${m}분`) : L(ko, `${m}m ${n % 60}s`, `${m}분 ${n % 60}초`);
}
/** Live Claude marks a call completed when it is sent; only `tool_result` means it ended. A search on Claude's own servers never gets one. */
export const awaitsResult = (it: ChatItem) => { const m = rec(it.metadata); return rec(m?.block)?.type === 'tool_use' && !m?.tool_result; };
/** The status to show. A call without a result is in progress, and once its turn is over nothing is claimed about it. */
export const statusOf = (it: ChatItem) => (phaseOf(it.status) === 'done' && awaitsResult(it) ? 'in_progress' : it.status);
/** The patch a step shows. A new file from Claude has no hunks of its own, so its content stands in once the call has succeeded. */
function stepDiff(item: ChatItem) {
  const patch = itemDiff(item); if (patch || item.kind !== 'tool_call') return patch;
  const phase = phaseOf(statusOf(item)); return isChangePhase(phase) && !isActivePhase(phase) ? reviewDiff(item) : '';
}
const subagentTools = new Set(['invoke_subagent', 'Task', 'Agent']);
export const isSubagentCall = (it: ChatItem) => it.kind === 'subagent' || (it.kind === 'tool_call' && subagentTools.has(it.tool_name ?? ''));
const subagentsLabel = (n: number, ko: boolean) => L(ko, `Started ${n} subagents`, `에이전트 ${n}개 실행`);
const isAutoDenied = (it: ChatItem, p: ProviderKind) => p === 'antigravity' && it.status?.toLowerCase() === 'denied';
export function countsAsChange(it: ChatItem, provider: ProviderKind) {
  return isChangePhase(phaseOf(it.status)) && !isAutoDenied(it, provider);
}
const isWritingReply = (it: ChatItem, activeTurnId?: string) => {
  if (it.role !== 'assistant' || it.kind !== 'message') return false;
  const p = phaseOf(it.status); return isActivePhase(p) || (!!activeTurnId && it.turn_id === activeTurnId && (!p || p === 'other'));
};
export const isCompletedReply = (it: ChatItem, activeTurnId?: string) => {
  const p = phaseOf(it.status); return it.kind === 'message' && it.role === 'assistant' && !!it.text.trim() && p !== 'failed' && p !== 'stopped' && !isWritingReply(it, activeTurnId);
};

function subagentStats(item: ChatItem, ko: boolean) {
  const phase = phaseOf(item.status); if (!isSubagentCall(item) || (phase && phase !== 'done')) return undefined;
  const meta = rec(item.metadata), native = rec(meta?.tool_use_result);
  const tools = amount(meta?.tool_uses) ?? amount(native?.totalToolUseCount), tokens = amount(meta?.tokens) ?? amount(native?.totalTokens);
  const ms = amount(native?.totalDurationMs), sec = amount(meta?.duration) ?? (ms === undefined ? undefined : ms / 1000);
  const parts = [
    ...(tools !== undefined ? [L(ko, `${tools} tool${tools === 1 ? '' : 's'}`, `도구 ${tools}개`)] : []),
    ...(tokens !== undefined ? [(tokens >= 1000 ? Number((tokens / 1000).toFixed(1)) + 'k' : tokens) + L(ko, ' tok', ' 토큰')] : []),
    ...(sec !== undefined ? [durationLabel(sec, ko)] : []),
  ];
  return parts.length ? `${L(ko, 'Done', '완료')} (${parts.join(' · ')})` : undefined;
}

const AGY_TOOLS: Record<string, [string, string, ('file' | 'search' | 'web' | 'url' | 'read' | 'cmd')?]> = {
  run_command: ['Ran command', '명령 실행', 'cmd'], read_file: ['Read file', '파일 읽기', 'read'], view_file: ['Read file', '파일 읽기', 'read'],
  edit_file: ['Edited file', '파일 수정', 'file'], replace_file_content: ['Edited file', '파일 수정', 'file'], multi_replace_file_content: ['Edited file', '파일 수정', 'file'],
  sed_file: ['Edited file', '파일 수정', 'file'], notebook_edit: ['Edited file', '파일 수정', 'file'], write_file: ['Wrote file', '파일 작성', 'file'], write_to_file: ['Wrote file', '파일 작성', 'file'],
  grep_search: ['Searched', '검색', 'search'], find_by_name: ['Searched', '검색', 'search'], list_dir: ['Searched', '검색', 'search'],
  search_web: ['Web search', '웹 검색', 'web'], read_url_content: ['Checked the web', '웹 확인', 'web'], send_command_input: ['Sent terminal input', '터미널 입력'],
  command_status: ['Checked command status', '명령 상태 확인'], open_browser_url: ['Opened page', '페이지 열기', 'url'], read_browser_page: ['Read page', '페이지 읽기', 'url'],
  browser_subagent: ['Browser task', '브라우저 작업'], invoke_subagent: ['Ran agent', '에이전트 실행'], define_subagent: ['Defined agent', '에이전트 정의'],
  manage_subagents: ['Managed agents', '에이전트 관리'], update_steps: ['Updated plan', '계획 업데이트'], update_focus: ['Updated focus', '작업 초점 변경'],
};

const listItem = /^(?:[-*+•]|\d+[.)])\s+/, sentenceEnd = /[.!?。]["'”’)\]]*\s+(?=[A-Z0-9\p{Lo}"'“‘([])/gu;
/** `*so*`, but not `*.ts` or `2 * 3 * 4`. */
const emphasis = /(^|[\s(])\*(?=[^\s.*/])([^*]*[^\s*])\*(?=$|[\s.,!?)])/g;
/** Hangul and the like take the room of two Latin letters. */
const widthOf = (s: string) => s.length + (s.match(/[\u1100-\uffdc]/g)?.length ?? 0);
/**
 * The last sentence of a thought, or of what the agent wrote between two steps: that is where it says what it does next.
 * Code, tables, headings, lists and Codex's lines for its own app (`::name{…}`) are passed over, and with `open` also a sentence that is still being written.
 * A short one ("Fixing it.") says little alone: the one before it comes along when both fit in `room`.
 */
export function closingSentence(text: string, open = false, room = 0): string | undefined {
  const lines = text.slice(-6000).split('\n').map(l => l.trim()), isFence = (l: string) => l.startsWith('```');
  // Counted over the whole text: the part that is looked at can begin inside a block of code.
  let fenced = (text.match(/^[ \t]*```/gm)?.length ?? 0) % 2 === 1, listed: string | undefined;
  for (let i = lines.length - 1; i >= 0; i--) {
    const raw = lines[i];
    if (isFence(raw)) { fenced = !fenced; continue; }
    if (fenced || !/[\p{L}\p{N}]/u.test(raw) || /^(?:\||#{1,6}\s|::[\w-]+\{)/.test(raw)) continue;
    const line = raw.replace(listItem, '').replace(/^>\s*/, '').replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1').replace(/\*\*|__|`/g, '').replace(emphasis, '$1$2').replace(/\s+/g, ' ').trim();
    const starts = [0]; for (const m of line.matchAll(sentenceEnd)) starts.push(m.index + m[0].length);
    const end = open && i === lines.length - 1 && !/[.!?。:]["'”’)\]]*$/.test(line) ? starts.pop()! : line.length;
    let last = line.slice(starts.at(-1) ?? 0, end).trim();
    if (!last) continue;
    const both = line.slice(starts.at(-2) ?? 0, end).trim(); if (widthOf(last) < 45 && widthOf(both) <= room) last = both;
    if (listItem.test(raw)) { listed ??= last; continue; }
    return last.slice(0, 300);
  }
  return listed?.slice(0, 300);
}

/** Codex wraps every command in a login shell. */
const bareCommand = (c?: string) => {
  const inner = c && /^(?:\/\S*\/)?(?:ba|z)?sh -l?c\s+([\s\S]+)$/.exec(c)?.[1].trim(); if (!inner) return c;
  if (inner.length > 1 && inner.startsWith('"') && inner.endsWith('"')) return inner.slice(1, -1).replace(/\\(["\\$`])/g, '$1');
  return inner.length > 1 && inner.startsWith("'") && inner.endsWith("'") ? inner.slice(1, -1).replaceAll(`'\\''`, "'") : inner;
};
/** Codex tells which files a command reads or what it looks for. Commands it cannot tell stay commands. */
function codexRead(meta: ReturnType<typeof rec>, ko: boolean): StepSummary | undefined {
  const actions = (Array.isArray(meta?.commandActions) ? meta.commandActions : []).map(a => rec(a)), type = str(actions[0]?.type);
  if (!type || actions.some(a => a?.type !== type)) return undefined;
  const all = (key: string) => Array.from(new Set(actions.flatMap(a => str(a?.[key]) ?? []))).join(', ');
  if (type === 'read') return { icon: FileText, name: L(ko, 'Read file', '파일 읽기'), detail: all('name') || all('path') };
  if (type === 'search') return { icon: Search, name: L(ko, 'Searched', '검색'), detail: [all('query'), all('path')].filter(Boolean).join(' · ') };
  if (type === 'listFiles') return { icon: Search, name: L(ko, 'Listed files', '폴더 보기'), detail: all('path') };
}

export function toolSummary(item: ChatItem, provider: ProviderKind, ko: boolean, streaming: boolean): StepSummary {
  const meta = rec(item.metadata), subagent = item.kind === 'subagent', running = streaming && isActivePhase(phaseOf(statusOf(item)));
  const generic = item.title || item.tool_name || (subagent ? L(ko, 'Subagent', '하위 에이전트') : L(ko, 'Tool call', '도구 호출'));
  const tense = (icon: LucideIcon, en: string, kr: string) => (running ? doingLabel(icon, ko) : L(ko, en, kr));
  if (item.kind === 'reasoning') return { icon: Brain, name: running ? L(ko, 'Thinking', '생각하는 중') : L(ko, 'Thought', '생각'), say: closingSentence(item.text, running) };
  /** The agent's own title for a command, unless it only repeats the tool or the command. */
  const title = item.title?.trim(), titled = title && title !== item.tool_name && title !== item.command?.trim() ? title : undefined;
  if (provider === 'antigravity') {
    const info = rec(meta?.tool_info) ?? rec(meta?.subagent_info), params = rec(info?.parameters);
    const tool = str(info?.name) ?? str(item.tool_name) ?? (item.kind === 'command' ? 'run_command' : item.title);
    const base = { icon: toolIcons[tool ?? ''] ?? (subagent ? Bot : Wrench), output: str(info?.output) };
    const hint = str(params?.toolSummary) ?? str(info?.description) ?? str(info?.summary), spec = tool ? AGY_TOOLS[tool] : undefined;
    if (spec) {
      const [en, kr, mode] = spec, name = tense(base.icon, en, kr);
      if (mode === 'cmd') { const cmd = item.command ?? str(params?.CommandLine); return { ...base, name, say: str(params?.toolSummary) ?? titled, detail: cmd, runsCommand: true, command: cmd }; }
      if (mode === 'read') { const s = lineNum(params?.StartLine), e = lineNum(params?.EndLine), r = s && e ? `${s}-${e}` : s ?? e; return { ...base, name, detail: (shortPath(str(params?.Path) ?? item.title) ?? '') + (r ? '#L' + r : '') }; }
      return { ...base, name, detail: mode === 'file' ? shortPath(str(params?.Path ?? params?.TargetFile) ?? item.title) : mode === 'search' ? str(params?.Query ?? params?.Pattern ?? params?.Path ?? item.title) : mode === 'web' ? str(params?.query ?? params?.Url ?? item.title) : mode === 'url' ? str(params?.Url) ?? hint : hint };
    }
    if (item.kind === 'tool_call' || subagent) return { ...base, name: item.title || tool || generic, detail: hint };
  }
  const claude = provider === 'claude';
  if (item.kind === 'command') {
    if (claude) return { icon: Terminal, name: 'Bash', call: true, say: titled, detail: item.command ?? L(ko, 'Terminal', '터미널'), runsCommand: true, command: item.command };
    const read = codexRead(meta, ko); if (read) return { ...read, name: tense(read.icon, read.name, read.name), command: item.command };
    return { icon: Terminal, name: running ? L(ko, 'Running', '실행 중') : L(ko, 'Ran', '실행함'), detail: bareCommand(item.command) ?? item.title ?? L(ko, 'Terminal', '터미널'), runsCommand: true, command: item.command };
  }
  if (item.kind === 'file_change' || item.kind === 'diff') {
    const files = (Array.isArray(meta?.changes) ? meta.changes.flatMap(c => str(rec(c)?.path) ?? []) : []).map(p => p.split('/').pop()).join(', ');
    return { icon: Pencil, name: item.title || (files ? (claude ? 'Update' : L(ko, 'Edited', '수정함')) : L(ko, 'File changes', '파일 변경')), call: claude && !item.title && !!files, detail: item.title ? undefined : files || undefined };
  }
  const icon = subagent ? Bot : toolIcons[item.tool_name ?? ''] ?? Wrench;
  if (claude && item.tool_name) {
    const input = rec(meta?.tool_input) ?? rec(rec(meta?.block)?.input), key = claudeArgs.find(n => str(input?.[n])), arg = key && str(input?.[key]);
    // The end of a path says which file it is, and what is looked for more than where.
    const path = key?.endsWith('path') ? shortPath(arg) : undefined, detail = (icon === Search && [str(input?.pattern), path].filter(Boolean).join(' · ')) || (path ?? arg);
    if (item.tool_name === 'Edit' || item.tool_name === 'MultiEdit' || item.tool_name === 'Write') {
      const edits = Array.isArray(input?.edits) ? input.edits : undefined;
      const creating = item.tool_name === 'Write' ? rec(meta?.tool_use_result)?.type !== 'update'
        : edits ? edits.length > 0 && edits.every(e => rec(e)?.old_string === '') : input?.old_string === '';
      return { icon, name: creating ? L(ko, 'Create', '파일 생성') : L(ko, 'Update', '파일 수정'), detail, call: !ko };
    }
    const said = str(input?.description);
    if (item.tool_name === 'Bash') return { icon, name: 'Bash', say: said, detail, call: true, runsCommand: true, command: str(input?.command) };
    return { icon, name: item.tool_name, say: key === 'description' ? said : undefined, detail, call: true };
  }
  if (provider === 'codex') {
    const args = rec(meta?.arguments);
    if (str(meta?.type) === 'webSearch') return { icon: Globe, name: tense(Globe, 'Searched', '검색함'), detail: str(meta?.query) };
    if (subagent) return { icon: Bot, name: tense(Bot, 'Ran agent', '에이전트 실행함'), detail: str(meta?.prompt) ?? str(args?.prompt) ?? str(args?.message) ?? titled ?? (item.tool_name === 'wait' ? undefined : item.tool_name) };
    // A live call is already named `server/tool`.
    const tool = item.tool_name?.includes('/') ? item.tool_name : [str(meta?.server), item.tool_name].filter(Boolean).join('.');
    const argKey = ['file_path', 'path', 'query', 'pattern', 'url', 'cmd', 'command', 'prompt', 'message', 'workdir', 'cwd', 'input'].find(k => str(args?.[k]));
    const rawArg = argKey && str(args?.[argKey]), argDetail = argKey?.endsWith('path') || argKey === 'workdir' || argKey === 'cwd' ? shortPath(rawArg) : rawArg;
    const said = !argDetail ? str(args?.toolSummary) ?? str(args?.description) : undefined;
    if (tool) return {
      icon, name: argDetail || said ? (running ? doingLabel(icon, ko) : tool) : tense(icon, 'Called', '호출함'),
      say: said, detail: argDetail ? (running ? `${tool} · ${argDetail}` : argDetail) : tool, call: !running && Boolean(argDetail || said),
      runsCommand: item.tool_name === 'exec_command' || item.tool_name === 'run_command', command: str(args?.cmd) ?? str(args?.command),
    };
  }
  return { icon, name: generic };
}

const phaseLabel: Record<Phase, [string, string]> = {
  active: ['In progress', '진행 중'], pending: ['In progress', '진행 중'], done: ['Done', '완료'],
  failed: ['Failed', '실패'], stopped: ['Stopped', '중단됨'], skipped: ['Skipped', '건너뜀'], other: ['', ''],
};

/** A command or argument on one line. */
export const briefOf = (detail?: string) => detail?.trim().slice(0, 400).replace(/\s+/g, ' ').slice(0, 160);

function Step({ ko, streaming, icon: Icon, name, say, detail, call, status, denied, duration, stat, open, onToggle, preview, children }: {
  ko: boolean; streaming: boolean; icon: LucideIcon; name: string; say?: string; detail?: string; call?: boolean; status?: string; denied?: boolean;
  duration?: number; stat?: ReactNode; open: boolean; onToggle: () => void; preview?: ReactNode; children?: ReactNode;
}) {
  const level = useContext(IndentContext), phase = !streaming && isActivePhase(phaseOf(status)) ? undefined : phaseOf(status), deniedTxt = L(ko, 'Auto-denied', '자동 거부됨');
  const state = denied ? deniedTxt : phase && phase !== 'other' ? phaseLabel[phase][ko ? 1 : 0] : undefined;
  const brief = say ? undefined : briefOf(detail), body = Children.toArray(children).length > 0 ? children : null, below = open ? body : preview;
  const dot = denied ? 'bg-[var(--warn-ink)]' : isActivePhase(phase) ? `${pulse} bg-[var(--chat-accent)]` : phase === 'failed' ? 'bg-[var(--danger-ink)]' : phase === 'done' ? 'bg-[var(--ok-ink)]' : 'bg-[var(--border-strong)]';
  const row = <>
    <span role={state ? 'img' : undefined} aria-label={state} aria-hidden={state ? undefined : true} className={'size-1.5 shrink-0 rounded-full ' + dot}/>
    <Icon size={13} aria-hidden="true" className="shrink-0 text-[var(--ink-muted)]"/>
    <span title={name} className={'min-w-0 truncate font-medium text-[var(--ink)] ' + (call ? 'font-mono text-[12px]' : '')}>{name}</span>
    {say && <span title={say} className="min-w-8 shrink-[99999] truncate">{say}</span>}
    {brief && <code title={detail} className="min-w-8 shrink-[99999] truncate rounded bg-[var(--surface-subtle)] px-1.5 py-px font-mono text-[11.5px] text-[var(--ink-secondary)]">{brief}</code>}
    {stat}
    {duration !== undefined && <span className="shrink-0 rounded bg-[var(--surface-subtle)] px-1 font-mono text-[10.5px] tabular-nums text-[var(--ink-muted)]">{durationLabel(duration, ko)}</span>}
    {denied ? <span className="shrink-0 rounded border border-[var(--warn-border)] bg-[var(--warn-bg)] px-1.5 font-[family-name:var(--chat-font)] text-[11px] font-medium text-[var(--warn-ink)]">{deniedTxt}</span>
      : phase === 'failed' ? <span className="shrink-0 font-[family-name:var(--chat-font)] text-[11.5px] font-medium text-[var(--danger-ink)]">{phaseLabel.failed[ko ? 1 : 0]}</span>
      : (phase === 'stopped' || phase === 'other') && <span title={phase === 'other' ? status : undefined} className={'shrink-0 font-[family-name:var(--chat-font)] text-[11.5px] text-[var(--ink-muted)] ' + (phase === 'other' ? 'max-w-28 truncate' : '')}>{phase === 'other' ? status : phaseLabel.stopped[ko ? 1 : 0]}</span>}
  </>;
  const cls = 'flex max-w-full min-w-0 items-center gap-2 rounded-md py-0.5 text-left text-[13px] text-[var(--ink-secondary)]';
  return <div className="min-w-0">
    {body ? <button type="button" aria-expanded={open} onClick={onToggle} className={cls + ' transition-colors hover:text-[var(--ink)]'}>{row}<ChevronRight size={13} aria-hidden="true" className={'shrink-0 opacity-60 transition-transform ' + (open ? 'rotate-90' : '')}/></button> : <div className={cls}>{row}</div>}
    {below && <IndentContext.Provider value={level + 1}><div className={'mt-1.5 min-w-0 space-y-2 ' + (level < INDENT_LEVELS ? 'ml-[2.5px] border-l border-[var(--border)] pl-[17px]' : '')}>{below}</div></IndentContext.Provider>}
  </div>;
}

const INDENT_LEVELS = 4, AUTO_OPEN_AGENTS = 8, AUTO_DIFF_LINES = 240;
const commandTools = new Set(['Bash', 'run_command', 'exec_command', 'shell', 'shell_command', 'local_shell']);
const runsCommand = (it: ChatItem) => it.kind === 'command' || commandTools.has(it.tool_name ?? '');
const countLines = (s: string, cap = AUTO_DIFF_LINES + 1) => {
  if (!s) return 0;
  let n = 1;
  for (let at = s.indexOf('\n'); at >= 0 && n < cap; at = s.indexOf('\n', at + 1)) n++;
  return n;
};
/** Indented wrappers around a node. Past the cap, nesting costs no width. */
const IndentContext = createContext(0);
/** Subagents that start closed because their turn has too many siblings. */
const FoldContext = createContext<ReadonlySet<string>>(new Set());

// A jump may cross the history window, a folded activity and nested tool calls.
const RevealContext = createContext<{ selection: TapeSelection; path: Set<string> } | null>(null);
function useReveal(items: ChatItem[], expand: (open: boolean) => void) {
  const reveal = useContext(RevealContext);
  const hit = reveal && items.some(it => reveal.path.has(it.id)) ? reveal.selection : undefined;
  useLayoutEffect(() => { if (hit) expand(true); }, [hit, expand]);
  return !!hit;
}

function ItemAnchor({ id, children }: { id: string; children: ReactNode }) {
  const reveal = useContext(RevealContext);
  return <TapeAnchor selected={reveal?.selection.id === id ? reveal.selection : undefined}>{children}</TapeAnchor>;
}

const outCls = 'overflow-auto whitespace-pre-wrap break-words font-mono text-[12px] leading-relaxed text-[var(--ink-secondary)]';
export function failedPatchMessage(phase: Phase | undefined, text: string, patch: string) {
  if (phase !== 'failed' || !patch) return '';
  const message = text.trim();
  return message && message !== patch.trim() ? text : '';
}
const WorkStep = memo(function WorkStep({ item, provider, ko, streaming, children }: { item: ChatItem; provider: ProviderKind; ko: boolean; streaming: boolean; children?: ReactNode }) {
  const [choice, setChoice] = useState<boolean>(), [raw, setRaw] = useState(false), hasChildren = Children.count(children) > 0;
  useReveal([item], setChoice);
  const { icon, name, say, detail, call, runsCommand: isCmd, command, output: legacyOut } = toolSummary(item, provider, ko, streaming);
  const text = item.text || legacyOut || '', status = statusOf(item), phase = phaseOf(status), patch = stepDiff(item), stats = subagentStats(item, ko);
  const folded = useContext(FoldContext).has(item.id), patchLines = countLines(patch);
  // A running command opens to show its output, but not when the agent has put into words what it does.
  const open = choice ?? ((hasChildren && !folded)
    || ((item.kind === 'file_change' || item.kind === 'diff' || Boolean(patch)) && patchLines <= AUTO_DIFF_LINES)
    || ((item.kind === 'command' || Boolean(isCmd) || runsCommand(item)) && ((streaming && isActivePhase(phase) && !say) || phase === 'failed')));
  const lines = provider === 'claude' && !patch && (item.kind === 'tool_call' || item.kind === 'command') ? text.trim().split('\n') : [];
  const preview = lines[0] ? <><pre className={outCls + ' max-h-[5.2em] overflow-hidden'}>{lines.slice(0, 3).join('\n').slice(0, 480)}</pre>{lines.length > 3 && <p className="text-[var(--ink-muted)]">{L(ko, `… +${lines.length - 3} lines`, `… +${lines.length - 3}줄`)}</p>}</> : undefined;
  const failure = failedPatchMessage(phase, item.text, patch);
  const content: ReactNode = patch ? <>{failure && <pre className={outCls + ' max-h-60'}>{failure}</pre>}<UnifiedDiff diff={patch} ko={ko}/></>
    : (item.kind === 'command' || Boolean(isCmd) || runsCommand(item) || command) && (command || item.cwd || text) ? <div className="overflow-hidden rounded-[8px] border border-[var(--chat-term-border)] bg-[var(--chat-term-bg)] font-mono text-[11.5px] leading-relaxed text-[var(--chat-term-ink)]">
      {command && <p className="whitespace-pre-wrap break-all border-b border-dashed border-[var(--chat-term-border)] px-3 py-2"><span aria-hidden="true" className="select-none text-[var(--chat-term-muted)]">$ </span>{command}</p>}
      {item.cwd && <p className={'truncate px-3 pt-2 text-[var(--chat-term-muted)] ' + (text ? '' : 'pb-2')}>{item.cwd}</p>}
      {text && <pre className="max-h-96 overflow-auto p-3">{text}</pre>}
    </div> : text ? (item.kind === 'subagent' || item.kind === 'reasoning' ? <LazyMarkdownContent compact text={text}/> : <pre className={outCls + ' max-h-60'}>{text}</pre>) : undefined;
  return <Step ko={ko} streaming={streaming} icon={icon} name={name} say={say} detail={detail} call={call} status={status} denied={isAutoDenied(item, provider)}
    duration={stats ? undefined : durationOf(item)} stat={patch ? <DiffStat diff={patch}/> : stats && <span title={stats} className="min-w-0 shrink-[99] truncate font-[family-name:var(--chat-font)] text-[11.5px] text-[var(--ink-muted)]">{stats}</span>}
    open={open} onToggle={() => setChoice(!open)} preview={preview}>
    {/* A click inside keeps the agent open: folding it later would unmount what was opened there. */}
    {content}{hasChildren && <div className="space-y-2" onClickCapture={() => setChoice(true)}>{children}</div>}
    {(item.kind === 'tool_call' || item.kind === 'subagent') && item.metadata != null && <div>
      <button type="button" aria-expanded={raw} onClick={() => setRaw(v => !v)} className="rounded px-1 text-[10.5px] font-medium text-[var(--ink-muted)] hover:text-[var(--ink)]">{L(ko, 'Raw', '원문')}</button>
      {raw && <pre className="mt-1 max-h-60 overflow-auto rounded-lg border border-[var(--chat-card-border)] bg-[var(--chat-code-bg)] p-2 font-mono text-[10.5px] text-[var(--ink-secondary)]">{JSON.stringify(item.metadata, null, 2)}</pre>}
    </div>}
  </Step>;
});

const Block = memo(function Block({ item, provider, ko, redacted, bare, lead, live, streaming, activeTurnId, children }: {
  item: ChatItem; provider: ProviderKind; ko: boolean; redacted?: boolean; bare?: boolean; lead?: boolean; live?: boolean; streaming: boolean; activeTurnId?: string; children?: ReactNode;
}) {
  const { kind, text, title } = item;
  if (kind === 'message') return <ChatMessage messageId={item.id} agentId={str(rec(item.metadata)?.agent_id)?.trim()} role={item.role} text={text} attachments={parseAttachments(item.metadata)} timestamp={item.timestamp} provider={provider} ko={ko} redacted={redacted} bare={bare} lead={lead} streaming={live} incomplete={streaming && isWritingReply(item, activeTurnId)} completed={isCompletedReply(item, activeTurnId)}/>;
  if (kind === 'plan') return item.plan_steps?.length || text?.trim() ? <PlanCard steps={item.plan_steps ?? []} text={text} ko={ko} streaming={streaming}/> : null;
  const switched = cliSwitch(item);
  if (switched) return <Divider>{switched.from && switched.to ? L(ko, `${providerNames[switched.to]} continues from here`, `여기서부터 ${providerNames[switched.to]}`) : text}</Divider>;
  if (kind === 'artifact') return isCompactBoundary(item) ? <Divider>{L(ko, 'Conversation compacted', '대화 컨텍스트가 요약되었습니다')}</Divider> : text?.trim() ? <details className={card + ' px-3.5 py-2.5 text-[13px]'}><summary className="cursor-pointer font-medium text-[var(--ink-secondary)]"><FileText size={14} className="mr-2 inline"/>{title || L(ko, 'Artifact', '산출물')}</summary><div className="pt-2"><LazyMarkdownContent text={text}/></div></details> : null;
  if (kind === 'error') {
    const limit = title === 'codex_error' && text === 'subscription_limit';
    return <section role="alert" className="min-w-0 space-y-1 rounded-lg border border-[var(--danger-border)] bg-[var(--danger-bg)] px-3.5 py-2.5 text-[13px] text-[var(--danger-ink)]">
      <strong><TriangleAlert size={14} className="mr-2 inline"/>{(!limit && title) || L(ko, 'Error', '오류')}</strong>
      <p className="whitespace-pre-wrap break-words">{limit ? L(ko, ...subscriptionLimitMessage) : text}</p>
    </section>;
  }
  return <WorkStep streaming={streaming} item={item} provider={provider} ko={ko}>{children}</WorkStep>;
});

export const isPrompt = (it: ChatItem) => it.kind === 'message' && it.role === 'user';
/** A slash command that nocap answers by itself, and its answer. The agent never sees them. */
export const isLocal = (it: ChatItem) => it.id.startsWith('local:');
/** Antigravity's one-line goal. The bar above the composer shows it, not the transcript. */
export const isFocus = (it: ChatItem) => it.kind === 'artifact' && (it.title === 'focus' || rec(it.metadata)?.focus === true);
const isCompactBoundary = (it: ChatItem) => it.kind === 'artifact' && it.title === 'compact_boundary';
/** Where another CLI took the chat over. Everything before it, back to the previous switch, came from `from`. A CLI this build does not know is left out, but the switch still counts. */
export function cliSwitch(it: ChatItem): { from?: ProviderKind; to?: ProviderKind } | undefined {
  if (it.kind !== 'artifact' || it.title !== 'cli_switch') return undefined;
  const m = rec(it.metadata), known = (v: unknown) => (typeof v === 'string' && Object.hasOwn(providerNames, v) ? v as ProviderKind : undefined);
  return { from: known(m?.from), to: known(m?.to) };
}
const isBreak = (it: ChatItem) => isPrompt(it) || isCompactBoundary(it) || !!cliSwitch(it);
/** Switched away and back with nothing said in between. */
const isIdleSwitch = (it: ChatItem) => { const s = cliSwitch(it); return !!s?.from && s.from === s.to; };
const isHiddenArtifact = (it: ChatItem) => isIdleSwitch(it) || (it.kind === 'artifact' && !isCompactBoundary(it) && !it.text?.trim()) || (it.kind === 'reasoning' && !it.text?.trim()) || (it.kind === 'plan' && !it.plan_steps?.length && !it.text?.trim());
export const stepKinds = new Set<ChatItem['kind']>(['reasoning', 'command', 'file_change', 'diff', 'tool_call', 'subagent']);

function activityRuns(items: ChatItem[]) {
  const rows: ChatItem[][] = []; let run: ChatItem[] | undefined;
  for (const it of items) { if (stepKinds.has(it.kind)) { if (!run || it.turn_id !== run[0].turn_id) rows.push(run = []); run.push(it); } else { run = undefined; rows.push([it]); } }
  return rows;
}

const TRAIL = 3;
function summarizeActivity(items: ChatItem[], descendants: Map<string, ChatItem[]>, provider: ProviderKind, ko: boolean, streaming: boolean) {
  let count = 0, running = 0, busy = 0, cut = 0, cmds = 0, reads = 0, searches = 0, edits = 0, agents = 0, failed = 0, denied = 0, stopped = 0, duration: number | undefined;
  let only: StepSummary | undefined;
  const patches: string[] = [], ended: { id: string; failed: boolean; summary: StepSummary }[] = [];
  const visit = (item: ChatItem, top: boolean) => {
    // A thought is not a step, or the parts would not add up to the count.
    if (!stepKinds.has(item.kind) || item.kind === 'reasoning') return;
    const s = toolSummary(item, provider, ko, streaming), p = phaseOf(statusOf(item)), sec = durationOf(item), patch = stepDiff(item);
    only = count++ ? undefined : s; if (s.runsCommand) cmds++; if (s.icon === FileText) reads++; if (s.icon === Search) searches++; if (s.icon === Pencil) edits++; if (isSubagentCall(item)) agents++;
    if (streaming && (!p || isActivePhase(p))) running++; else if (isActivePhase(p)) cut++; else if (top) ended.push({ id: item.id, failed: p === 'failed', summary: s });
    if (p === 'failed') failed++; if (isAutoDenied(item, provider)) denied++; else if (p === 'stopped') stopped++;
    if (sec !== undefined) duration = (duration ?? 0) + sec;
    if (patch && isChangePhase(p)) patches.push(patch);
    descendants.get(item.id)?.forEach(it => visit(it, false));
  };
  for (const it of items) { const before = running; visit(it, true); if (running > before) busy++; }
  const parts = [
    cmds && L(ko, `${cmds} command${cmds === 1 ? '' : 's'}`, `명령 ${cmds}회`), reads && L(ko, `${reads} file${reads === 1 ? '' : 's'} read`, `파일 읽기 ${reads}개`),
    searches && L(ko, `${searches} search${searches === 1 ? '' : 'es'}`, `검색 ${searches}회`), edits && L(ko, `${edits} edit${edits === 1 ? '' : 's'}`, `수정 ${edits}개`),
    agents && agents < count && L(ko, `${agents} agent${agents === 1 ? '' : 's'}`, `에이전트 ${agents}개`),
  ], problems = [failed && L(ko, `${failed} failed`, `실패 ${failed}개`), denied && L(ko, `${denied} auto-denied`, `자동 거부 ${denied}개`), stopped && L(ko, `${stopped} stopped`, `중단 ${stopped}개`)];
  return { count, only, running, busy, cut, failed, denied, stopped, breakdown: [...(only ? [] : parts), ...problems].filter(Boolean) as string[], trail: ended.slice(-TRAIL), duration, diff: patches.join('\n') };
}

/** What every node of a run needs to draw itself and its nested steps. */
interface NodeContext { childrenMap: Map<string, ChatItem[]>; provider: ProviderKind; ko: boolean; redacted?: boolean; streaming: boolean; activeTurnId?: string; }
interface ItemNodeProps extends NodeContext { item: ChatItem; bare: boolean; lead?: boolean; live?: boolean; }
/** `current`: the running turn's newest steps, with nothing after them yet. */
interface ActivityGroupProps extends NodeContext { items: ChatItem[]; current?: boolean; }

const isStreamingStep = (it: ChatItem, { streaming, activeTurnId }: Pick<NodeContext, 'streaming' | 'activeTurnId'>) => streaming && (!activeTurnId || !it.turn_id || it.turn_id === activeTurnId);
/** An agent launched in the background has its result at once and works on. */
const inBackground = (it: ChatItem) => { const result = rec(rec(it.metadata)?.tool_use_result); return result?.isAsync === true || result?.status === 'async_launched'; };
const isRunningAgent = (it: ChatItem) => { const p = phaseOf(statusOf(it)); return !p || isActivePhase(p) || (p === 'done' && inBackground(it)); };
/** With more than AUTO_OPEN_AGENTS siblings in a turn, only the first few running ones start open. */
function foldedAgents(roots: ChatItem[], childMap: Map<string, ChatItem[]>, live: Pick<NodeContext, 'streaming' | 'activeTurnId'>) {
  const out: string[] = [];
  for (const siblings of [roots, ...Array.from(childMap.values())]) {
    const turns = new Map<string | undefined, ChatItem[]>();
    for (const it of siblings) if (isSubagentCall(it)) { const t = turns.get(it.turn_id); if (t) t.push(it); else turns.set(it.turn_id, [it]); }
    turns.forEach(agents => {
      if (agents.length <= AUTO_OPEN_AGENTS) return;
      let left = AUTO_OPEN_AGENTS;
      for (const it of agents) if (!(isStreamingStep(it, live) && isRunningAgent(it) && left-- > 0)) out.push(it.id);
    });
  }
  return out;
}
const sameContext = (a: NodeContext, b: NodeContext) => a.provider === b.provider && a.ko === b.ko && a.redacted === b.redacted && a.streaming === b.streaming && a.activeTurnId === b.activeTurnId;
/** `childrenMap` is new on every delta, so its nested steps are compared instead of the map. */
export const sameItemNode = (a: ItemNodeProps, b: ItemNodeProps) => a.item === b.item && a.bare === b.bare && a.lead === b.lead && a.live === b.live && sameContext(a, b) && sameDescendants(a.item.id, a.childrenMap, b.childrenMap);
/** Leaves out `children`, which are always new: `renderRun` must build them from these props alone. */
export const sameActivityGroup = (a: ActivityGroupProps, b: ActivityGroupProps) => sameContext(a, b) && !a.current === !b.current && a.items.length === b.items.length && a.items.every((it, i) => it === b.items[i] && sameDescendants(it.id, a.childrenMap, b.childrenMap));

/** One step in a line that says what it was about: the agent's own words, or the kind of step and its argument. */
const StepText = ({ name, say, detail }: StepSummary) => {
  const brief = say ? undefined : briefOf(detail);
  return <>{!say && <span className="min-w-0 truncate">{name}</span>}{say && <span title={say} className="min-w-0 truncate">{say}</span>}
    {brief && <code title={detail} className="min-w-0 shrink-[99999] truncate rounded bg-[var(--surface-subtle)] px-1 font-mono text-[11px]">{brief}</code>}</>;
};

const ActivityGroup = memo(function ActivityGroup({ items, current, children, ...ctx }: ActivityGroupProps & { children: ReactNode }) {
  const { childrenMap: descendants, provider, ko } = ctx, streaming = isStreamingStep(items[0], ctx);
  const [open, setOpen] = useState<boolean>(), panel = useId(), level = useContext(IndentContext), indent = level < INDENT_LEVELS;
  const revealing = useReveal(items, setOpen);
  const { count, only, running, busy, cut, failed, denied, stopped, breakdown, trail, duration, diff } = useMemo(() => summarizeActivity(items, descendants, provider, ko, streaming), [items, descendants, provider, ko, streaming]);
  const halted = failed || denied || stopped, Icon = halted ? TriangleAlert : Check, working = streaming && (!!current || running > 0);
  // Nothing reads as "done" while the turn runs, when the agent is only between two steps, or when a step never came to an end.
  const done = !halted && !streaming && !cut;
  // Nobody tells when one in the background ends.
  const outcome = items.every(isSubagentCall) ? busy > 0 && !items.some(inBackground) ? L(ko, `${busy} subagent${busy === 1 ? '' : 's'} working`, `에이전트 ${busy}개 작업 중`) : subagentsLabel(items.length, ko)
    : !count ? working ? L(ko, 'Thinking', '생각하는 중') : L(ko, 'Thought', '생각') : L(ko, `${count} steps`, `${count}개 단계${done ? ' 완료' : ''}`);
  const calmBar = 'min-w-0 rounded-lg border border-transparent bg-[color-mix(in_srgb,var(--ink)_3%,transparent)] transition-colors';
  return <section className={indent ? (open || halted ? card : calmBar) : 'min-w-0'}>
    <button type="button" aria-expanded={!!open} aria-controls={panel} onClick={() => setOpen(v => !v)} className="flex w-full min-w-0 items-center gap-2 rounded-lg px-3 py-2 text-left text-xs text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)]">
      {working ? <span aria-label={L(ko, 'In progress', '진행 중')} role="img" className={`mx-1 size-1.5 shrink-0 rounded-full bg-[var(--chat-accent)] ${open ? '' : pulse}`}/>
        : <Icon size={14} aria-hidden="true" className={'shrink-0 ' + (failed ? 'text-[var(--danger-ink)]' : denied ? 'text-[var(--warn-ink)]' : done ? 'text-[var(--ok-ink)]' : 'text-[var(--ink-muted)]')}/>}
      <span className="flex min-w-0 flex-1 flex-wrap items-baseline gap-x-1.5 gap-y-0.5">
        <span className={'max-w-full truncate font-medium text-[var(--ink)]' + (only?.call ? ' font-mono' : '')}>{only ? only.name : outcome}</span>
        {only && (only.say ? <span title={only.say} className="min-w-0 max-w-full truncate">{only.say}</span> : only.detail && <code title={only.detail} className="max-w-full truncate rounded bg-[var(--surface-subtle)] px-1 font-mono text-[11px]">{briefOf(only.detail)}</code>)}
        {breakdown.map(label => <span key={label} className="whitespace-nowrap text-[var(--ink-muted)]">· {label}</span>)}
        {duration !== undefined && <span className="font-mono text-[10.5px] tabular-nums text-[var(--ink-muted)]">({durationLabel(duration, ko)})</span>}
        {diff && <DiffStat diff={diff}/>}
      </span>
      <ChevronRight size={14} aria-hidden="true" className={'shrink-0 text-[var(--ink-muted)] transition-transform motion-reduce:transition-none ' + (open ? 'rotate-90' : '')}/>
    </button>
    {current && working && !open && !only && trail.length > 0 && <ol aria-label={L(ko, 'Latest steps', '최근 단계')} className="space-y-1 pb-2.5 pl-3 pr-3">{trail.map(({ id, failed, summary }) =>
      <li key={id} className="flex min-w-0 items-center gap-2 text-[12.5px] text-[var(--ink-secondary)]"><summary.icon size={12} aria-hidden="true" className="mx-px shrink-0 text-[var(--ink-muted)]"/><StepText {...summary}/>
        {failed && <span className="shrink-0 text-[11.5px] font-medium text-[var(--danger-ink)]">{phaseLabel.failed[ko ? 1 : 0]}</span>}</li>)}</ol>}
    <div id={panel} aria-hidden={!open} className={'grid ' + (revealing ? '' : 'transition-[grid-template-rows,visibility] duration-200 motion-reduce:transition-none ') + (open ? 'visible grid-rows-[1fr]' : 'invisible grid-rows-[0fr]')}>
      <div className="min-h-0 overflow-hidden">{open !== undefined && <IndentContext.Provider value={level + 1}><ol className={'mb-2.5 space-y-2 pt-1 ' + (indent ? 'mx-3 border-l border-[var(--chat-card-border)] pl-3' : '')}>{Children.map(children, child => <li className="min-w-0">{child}</li>)}</ol></IndentContext.Provider>}</div>
    </div>
  </section>;
}, sameActivityGroup);

const SubagentFold = memo(function SubagentFold({ items, ko, streaming, children }: { items: ChatItem[]; ko: boolean; streaming: boolean; children: ReactNode }) {
  const [open, setOpen] = useState(false), phases = items.map(it => phaseOf(statusOf(it)));
  useReveal(items, setOpen);
  const status = phases.some(isActivePhase) ? 'in_progress' : phases.includes('failed') ? 'failed' : phases.every(p => p === 'done') ? 'completed' : undefined;
  return <Step ko={ko} streaming={streaming} icon={Bot} name={subagentsLabel(items.length, ko)} status={status} open={open} onToggle={() => setOpen(v => !v)}>{children}</Step>;
});

function sameDescendants(id: string, a: Map<string, ChatItem[]>, b: Map<string, ChatItem[]>): boolean {
  const la = a.get(id), lb = b.get(id); if (la === lb) return true;
  if (!la || !lb || la.length !== lb.length) return false;
  for (let i = 0; i < la.length; i++) if (la[i] !== lb[i] || !sameDescendants(la[i].id, a, b)) return false;
  return true;
}

function renderRun(ctx: NodeContext, items: ChatItem[], bare: boolean, lead?: boolean, live?: boolean, current?: boolean): ReactNode {
  if (items.length === 1) return <ItemNode key={items[0].id} item={items[0]} bare={bare} lead={lead} live={live} {...ctx}/>;
  const node = (it: ChatItem) => <ItemNode key={it.id} item={it} bare {...ctx}/>, parts: ChatItem[][] = [];
  for (const it of items) { const last = parts[parts.length - 1]; if (last && isSubagentCall(it) && isSubagentCall(last[0])) last.push(it); else parts.push([it]); }
  return <ActivityGroup key={items[0].id} items={items} current={current} {...ctx}>
    {parts.map(p => p.length === 1 || p.length === items.length ? p.map(node) : <SubagentFold streaming={isStreamingStep(p[0], ctx)} key={p[0].id} items={p} ko={ctx.ko}>{p.map(node)}</SubagentFold>)}
  </ActivityGroup>;
}

const ItemNode = memo(function ItemNode({ item, bare, lead, live, ...ctx }: ItemNodeProps) {
  const { childrenMap, provider, ko, redacted, activeTurnId } = ctx, nested = childrenMap.get(item.id), streaming = isStreamingStep(item, ctx);
  return <ItemAnchor id={item.id}><Block item={item} provider={provider} ko={ko} redacted={redacted} bare={bare} lead={lead} live={live && streaming} streaming={streaming} activeTurnId={item.turn_id === activeTurnId ? activeTurnId : undefined}>{nested && activityRuns(nested).map(sub => renderRun(ctx, sub, true))}</Block></ItemAnchor>;
}, sameItemNode);

const RunRow = memo(function RunRow({ run, childrenMap, provider, skin, ko, redacted, lead, live, current, streaming, gap, activeTurnId }: {
  /** Set when another CLI than the one that has the chat now said this. */
  skin?: ProviderKind;
  run: ChatItem[]; childrenMap: Map<string, ChatItem[]>; provider: ProviderKind; ko: boolean; redacted?: boolean; lead: boolean; live: boolean; current: boolean; streaming: boolean; gap: string; activeTurnId?: string;
}) {
  const block = renderRun({ childrenMap, provider, ko, redacted, streaming, activeTurnId }, run, false, lead, live, current);
  return <div className={gap} data-provider-skin={skin}>{run[0].kind === 'message' || isCompactBoundary(run[0]) || cliSwitch(run[0]) ? block : <AssistantRow provider={provider} lead={lead} streaming={live}>{block}</AssistantRow>}</div>;
}, (a, b) => a.provider === b.provider && a.ko === b.ko && a.redacted === b.redacted && a.lead === b.lead && a.live === b.live && a.current === b.current && a.streaming === b.streaming && a.gap === b.gap &&
  a.activeTurnId === b.activeTurnId && a.skin === b.skin && a.run.length === b.run.length && a.run.every((it, i) => it === b.run[i] && sameDescendants(it.id, a.childrenMap, b.childrenMap)));

/* ── Changed files: the summary card that closes a finished turn ── */

/** What one item did to one file. `body` is the patch without its file headers; it is empty when only the path is known. */
interface FileEdit { path: string; from?: string; body: string[]; added: number; removed: number; }
interface ChangedFile { key: string; path: string; title: string; added: number; removed: number; diff: string; }

const editTools = new Set(Object.keys(toolIcons).filter(name => toolIcons[name] === Pencil));
const pathKeys = ['file_path', 'filePath', 'notebook_path', 'path', 'Path', 'TargetFile'];
const patchStart = /^(?:diff --git |@@ -\d|--- .*\r?\n\+\+\+ |\*\*\* (?:Add|Update|Delete) File: )/m, applyHeader = /^\*\*\* (Add File|Update File|Delete File|Move to): (.+)$/;
const gitHeader = /^diff --git ("(?:\\.|[^"\\])*"|.+?) ("(?:\\.|[^"\\])*"|b\/.*|\S+)$/, hunkHeader = /^@@ -\d+(?:,(\d+))? \+\d+(?:,(\d+))? @@/;
const gitEscapes: Record<string, string> = { a: '\x07', b: '\b', t: '\t', n: '\n', v: '\v', f: '\f', r: '\r' }, utf8 = new TextDecoder(), noPaths: ReadonlySet<string> = new Set();

const tidy = (p: string) => p.trim().normalize('NFC').replace(/\/(?:\.?\/)+/g, '/').replace(/^(?:\.\/)+/, '');
const isAbsolute = (p: string) => /^(?:[/~]|[A-Za-z]:[\\/])/.test(p);
const endsWithPath = (long: string, tail: string) => long === tail || long.endsWith('/' + tail.replace(/^\//, ''));
/** Two spellings of one item's file: relative and absolute, or (Antigravity's headers) without the leading slash. */
const samePath = (a: string, b: string) => endsWithPath(a, b) || endsWithPath(b, a);
const pathOf = (v: JsonValue | undefined) => { const o = rec(v); return o && pathKeys.map(k => str(o[k])).find(Boolean); };
/** `apply_patch` takes the patch itself as input: a bare string, or a field of it. */
const patchText = (v: JsonValue | undefined): string => typeof v === 'string' ? (patchStart.test(v) ? v : '') : v && typeof v === 'object' ? Object.values(v).map(patchText).find(Boolean) ?? '' : '';

/** Git quotes unusual paths and writes their bytes in octal. */
const headerPath = (raw: string) => {
  const p = raw.split('\t', 1)[0];
  return p.length > 1 && p.startsWith('"') && p.endsWith('"')
    ? p.slice(1, -1).replace(/(?:\\[0-3][0-7]{2})+|\\(.)/g, (bytes, ch?: string) => (ch ? gitEscapes[ch] ?? ch : utf8.decode(Uint8Array.from(bytes.split('\\').slice(1), o => parseInt(o, 8))))) : p;
};
/** `a/` and `b/` are git's own prefixes, unless the tool reported a path that really starts that way. */
function pairPaths(a: string, b: string, known: ReadonlySet<string>) {
  const none = '/dev/null', git = (a === none || a.startsWith('a/')) && (b === none || b.startsWith('b/'));
  const clean = (p: string) => (p === none ? '' : git && !known.has(tidy(p)) ? tidy(p.slice(2)) : tidy(p));
  const from = clean(a); return { path: clean(b) || from, from: from || undefined };
}

/** Splits a patch by file and counts its changed lines. Reads git diffs, bare `---`/`+++` pairs, `apply_patch` text and a lone unnamed hunk. */
function parsePatch(text: string, known: ReadonlySet<string>): FileEdit[] {
  const files: FileEdit[] = [], lines = text.split(/\r?\n/); if (lines.at(-1) === '') lines.pop();
  let cur: FileEdit | undefined, awaitsPair = false, applying = false, oldLeft = 0, newLeft = 0;
  const open = (path = '', from?: string) => { const f: FileEdit = { path, from, body: [], added: 0, removed: 0 }; files.push(f); awaitsPair = applying = false; oldLeft = newLeft = 0; return f; };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i], sign = line[0], hunk = hunkHeader.exec(line);
    if (line.startsWith('*** ')) { // Other markers (`*** End Patch`, `*** End of File`) only frame the patch.
      const [, verb, path] = applyHeader.exec(line) ?? [];
      if (verb === 'Move to') { if (cur) { cur.from = cur.path; cur.path = tidy(path); } }
      else if (verb) { cur = open(tidy(path)); applying = true; }
      continue;
    }
    if (line.startsWith('diff ')) {
      const g = gitHeader.exec(line), pair = g ? pairPaths(headerPath(g[1]), headerPath(g[2]), known) : undefined;
      cur = open(pair?.path, pair?.from); awaitsPair = true; continue;
    }
    if (!applying && line.startsWith('--- ') && lines[i + 1]?.startsWith('+++ ')) {
      const { path, from } = pairPaths(headerPath(line.slice(4)), headerPath(lines[i + 1].slice(4)), known);
      // Inside a hunk these are a removed "-- " and an added "++ " line. Archived Codex hunks carry made-up counts, so a reported path still wins.
      if ((!oldLeft && !newLeft) || known.has(path)) {
        if (cur && awaitsPair) { cur.path = path; cur.from = from; awaitsPair = false; } else cur = open(path, from);
        i++; continue;
      }
    }
    const file = cur ??= open();
    if (hunk) { oldLeft = +(hunk[1] ?? 1); newLeft = +(hunk[2] ?? 1); }
    else if (sign === '+') { file.added++; if (newLeft) newLeft--; }
    else if (sign === '-') { file.removed++; if (oldLeft) oldLeft--; }
    else if (sign === ' ' || !line) { // An empty context line may have lost its leading space.
      if (!line && !applying && !oldLeft && !newLeft) continue;
      if (oldLeft) oldLeft--; if (newLeft) newLeft--;
    } // Anything else, such as "\ No newline at end of file", is a note and not a line of the file.
    if (hunk || (sign && '+- '.includes(sign))) awaitsPair = false;
    file.body.push(line || ' ');
  }
  return files;
}

/** An added or deleted file may arrive as its plain content, which is a one-sided hunk without the signs. */
function contentPatch(text: string, sign: '+' | '-', plain = false) {
  const lines = text.split(/\r?\n/); if (lines.at(-1) === '') lines.pop();
  if (!plain && lines.every(l => !l || l[0] === sign || l[0] === '\\' || /^(?:diff |index |--- |\+\+\+ |@@ |new file |deleted file )/.test(l))) return text;
  return [sign === '+' ? `@@ -0,0 +1,${lines.length} @@` : `@@ -1,${lines.length} +0,0 @@`, ...lines.map(l => sign + l)].join('\n');
}

function codexChange(c: Record<string, JsonValue>) {
  const how = rec(c.kind), type = str(how?.type) ?? str(c.kind), path = str(how?.move_path) ?? str(how?.movePath) ?? str(c.path);
  const text = typeof c.diff === 'string' ? c.diff : '';
  return { path, body: type === 'add' ? contentPatch(text, '+') : type === 'delete' ? contentPatch(text, '-') : text };
}

// Only the turn drawer joins separate tool calls. Keep the original output in the timeline.
function namedPatch(item: ChatItem) {
  const patch = itemDiff(item), meta = rec(item.metadata);
  if (item.kind === 'tool_call') {
    const result = rec(meta?.tool_use_result), path = str(result?.filePath);
    if (!patch && path && result?.type === 'create' && typeof result.content === 'string' && result.content) {
      return `--- ${path}\n+++ ${path}\n${contentPatch(result.content, '+', true)}`;
    }
    return patch;
  }
  // Live writes have a git prefix. An archived path can literally start with b/.
  const path = (item.tool_name === 'write_file' || item.tool_name === 'write_to_file') && item.title?.replace(/^\/+/, '');
  if (path && patch.startsWith(`--- /dev/null\n+++ b/${path}\n`)) return patch.replace('+++ b/', '+++ ');
  // The Codex adapter already supplies headers for multi-file patches.
  const changes = meta?.changes, change = Array.isArray(changes) && changes.length === 1 ? rec(changes[0]) : undefined;
  if (!patch || !change || change.diff !== patch || /^(?:diff --git |--- .*\r?\n\+\+\+ )/.test(patch)) return patch;
  const part = codexChange(change);
  return part.path ? `--- ${part.path}\n+++ ${part.path}\n${part.body}` : patch;
}

const reviewCache = new WeakMap<ChatItem, string>();
export function reviewDiff(item: ChatItem) {
  if (item.kind !== 'file_change' && !(item.kind === 'tool_call' && item.tool_name === 'Write')) return itemDiff(item);
  let patch = reviewCache.get(item);
  if (patch === undefined) reviewCache.set(item, patch = namedPatch(item));
  return patch;
}

function readEdits(item: ChatItem): FileEdit[] {
  const { kind, title = '' } = item, tool = item.tool_name ?? '', call = kind === 'tool_call';
  if (!call && kind !== 'file_change' && kind !== 'diff') return [];
  const meta = rec(item.metadata), result = rec(meta?.tool_use_result);
  const inputs = [meta?.tool_input, rec(meta?.block)?.input, meta?.input, rec(meta?.tool_info)?.parameters];
  // Without a diff, the text of a file change is usually the tool's plain output.
  let patch = call || kind === 'diff' || item.diff != null || patchStart.test(item.text) ? itemDiff(item) : '';
  if (call && !patch) {
    // Claude marks the request completed before approval. An interrupted request can have no result.
    if (!editTools.has(tool) || (rec(meta?.block)?.type === 'tool_use' && !meta?.tool_result && !result)) return [];
    if (tool === 'apply_patch') patch = inputs.map(patchText).find(Boolean) ?? '';
    else if (result?.type === 'create' && typeof result.content === 'string' && result.content) patch = reviewDiff(item) || contentPatch(result.content, '+', true);
  }
  const changes = (Array.isArray(meta?.changes) ? meta.changes : []).map(c => rec(c)).filter(c => !!c);
  if (changes.some(c => typeof c.diff === 'string')) return changes.flatMap(c => { // Codex: `item.diff` is these patches joined.
    const { path, body } = codexChange(c);
    if (!path) return [];
    const parts = parsePatch(body, noPaths);
    return { path: tidy(path), body: parts.flatMap(p => p.body), added: parts.reduce((n, p) => n + p.added, 0), removed: parts.reduce((n, p) => n + p.removed, 0) };
  });
  const listed = changes.flatMap(c => str(c.path) ?? []), only = listed.length ? undefined : [result, meta, ...inputs].map(pathOf).find(Boolean);
  const known = Array.from(new Set((only ? [only] : listed).map(tidy)));
  // An Antigravity edit may carry its path in the title alone.
  const names = known.length || call || !/^(?:\/.+|[^\s…]*[./][^\s…]*)$/.test(title) ? known : [tidy(title)], unseen = new Set(known), edits: FileEdit[] = [];
  const reported = (p: string) => { const near = names.filter(n => samePath(n, p)); return near.includes(p) ? p : near.length === 1 ? near[0] : undefined; };
  for (const edit of parsePatch(patch, new Set(names))) {
    const own = edit.path ? reported(edit.path) : names[0], path = own && own.length > edit.path.length ? own : edit.path; if (!path) continue;
    edits.push({ ...edit, path });
    for (const p of [own, edit.from && reported(edit.from)]) if (p) unseen.delete(p);
  }
  for (const path of edits.length ? unseen : names) edits.push({ path, body: [], added: 0, removed: 0 });
  return edits;
}
const editCache = new WeakMap<ChatItem, FileEdit[]>();
function itemEdits(item: ChatItem) {
  let edits = editCache.get(item);
  if (!edits) editCache.set(item, edits = readEdits(item));
  return edits;
}

/** Every file the items and their nested steps changed, in first-seen order, one entry per file however its path was written. */
function changedFiles(items: ChatItem[], descendants: Map<string, ChatItem[]>, provider: ProviderKind, cwd?: string): ChangedFile[] {
  const edits: (FileEdit & { cwd?: string })[] = [], cwds = new Set<string>(), dir = (p?: string) => (p ? tidy(p).replace(/\/+$/, '') : '') || undefined;
  const visit = (it: ChatItem) => {
    const own = dir(it.cwd); if (own) cwds.add(own);
    if (countsAsChange(it, provider)) for (const e of itemEdits(it)) edits.push({ ...e, cwd: own });
    descendants.get(it.id)?.forEach(visit);
  };
  items.forEach(visit);
  if (!edits.length) return [];
  const fallback = dir(cwd); if (!cwds.size && fallback) cwds.add(fallback);
  const absolute = new Set(edits.map(e => e.path).filter(isAbsolute)), inside = (d: string) => Array.from(absolute).filter(p => p.startsWith(d + '/')).length;
  // Commands may run in subfolders: the workspace is the folder that holds the most edits, the outermost one on a tie.
  const roots = Array.from(cwds).sort((a, b) => inside(b) - inside(a) || a.length - b.length), root = roots[0], files = new Map<string, ChangedFile>();
  for (const e of edits) {
    const spots = isAbsolute(e.path) ? [] : (e.cwd ? [e.cwd, ...roots] : roots).map(d => `${d}/${e.path}`), key = spots.find(p => absolute.has(p)) ?? spots[0] ?? e.path;
    const path = root && key.startsWith(root + '/') ? key.slice(root.length + 1) : key;
    let f = files.get(key); if (!f) files.set(key, f = { key, path, title: absolute.has(key) ? key : path, added: 0, removed: 0, diff: '' });
    f.added += e.added; f.removed += e.removed;
    // Each patch gets its own git header, which makes UnifiedDiff restart its hunk counters.
    if (e.body.length) f.diff += `${f.diff && '\n'}diff --git a/${path} b/${path}\n--- a/${path}\n+++ b/${path}\n${e.body.join('\n')}`;
  }
  return Array.from(files.values());
}

const LineCounts = ({ added, removed }: { added: number; removed: number }) => <span className="shrink-0 font-mono text-[11px] tabular-nums"><span className="text-[var(--ok-ink)]">+{added}</span> <span className="text-[var(--danger-ink)]">−{removed}</span></span>;

const ChangedFilesCard = memo(function ChangedFilesCard({ items, descendants, provider, ko, cwd }: {
  items: ChatItem[]; descendants: Map<string, ChatItem[]>; provider: ProviderKind; ko: boolean; cwd?: string;
}) {
  const [open, setOpen] = useState<ReadonlySet<string>>(() => new Set()), id = useId();
  const files = useMemo(() => changedFiles(items, descendants, provider, cwd), [items, descendants, provider, cwd]);
  if (!files.length) return null;
  const added = files.reduce((n, f) => n + f.added, 0), removed = files.reduce((n, f) => n + f.removed, 0);
  const previews = files.filter(f => f.diff), allOpen = previews.every(f => open.has(f.key));
  const toggle = (key: string) => setOpen(cur => { const next = new Set(cur); if (!next.delete(key)) next.add(key); return next; });
  return <section className={card + ' mt-3.5 overflow-hidden'}>
    <header className="flex flex-wrap items-center gap-x-2 gap-y-1 px-3 py-2">
      <Pencil size={13} aria-hidden="true" className="shrink-0 text-[var(--ink-muted)]"/>
      <h3 className="te-label">{L(ko, 'Changed files', '변경된 파일')}</h3>
      <span className="font-mono text-[11px] tabular-nums text-[var(--ink-muted)]">{L(ko, `${files.length} file${files.length === 1 ? '' : 's'}`, `파일 ${files.length}개`)}</span>
      {added + removed > 0 && <LineCounts added={added} removed={removed}/>}
      {previews.length > 1 && <button type="button" onClick={() => setOpen(new Set(allOpen ? [] : previews.map(f => f.key)))} className="ml-auto cursor-pointer rounded-md px-1 text-[11.5px] font-medium text-[var(--ink-muted)] underline-offset-2 transition-colors hover:text-[var(--ink)] hover:underline">
        {allOpen ? L(ko, 'Collapse all', '모두 접기') : L(ko, 'Expand all', '모두 펼치기')}
      </button>}
    </header>
    <ul className="divide-y divide-[var(--chat-card-border)] border-t border-[var(--chat-card-border)]">{files.map((f, i) => {
      const cut = Math.max(f.path.lastIndexOf('/'), f.path.lastIndexOf('\\')) + 1, shown = !!f.diff && open.has(f.key), panel = `${id}-${i}`;
      const cls = 'flex w-full min-w-0 items-center gap-2 px-3 py-1.5 text-left';
      const row = <>
        {f.diff ? <ChevronRight size={13} aria-hidden="true" className={'shrink-0 text-[var(--ink-muted)] transition-transform motion-reduce:transition-none ' + (shown ? 'rotate-90' : '')}/>
          : <span aria-hidden="true" className="grid size-[13px] shrink-0 place-items-center"><span className="size-1 rounded-full bg-[var(--border-strong)]"/></span>}
        <span title={f.title} className="flex min-w-0 flex-1 font-mono text-[12px]">
          {cut > 0 && <span dir="rtl" className="min-w-0 truncate text-left text-[var(--ink-muted)]"><bdi>{f.path.slice(0, cut)}</bdi></span>}
          <span className="max-w-full shrink-0 truncate font-medium text-[var(--ink)]">{f.path.slice(cut)}</span>
        </span>
        {f.added + f.removed > 0 && <LineCounts added={f.added} removed={f.removed}/>}
      </>;
      return <li key={f.key} className="min-w-0">
        {f.diff ? <button type="button" aria-expanded={shown} aria-controls={shown ? panel : undefined} onClick={() => toggle(f.key)} className={cls + ' cursor-pointer transition-colors hover:bg-[var(--surface-hover)] focus-visible:-outline-offset-2'}>{row}</button> : <div className={cls}>{row}</div>}
        {shown && <div id={panel} className="border-t border-dashed border-[var(--chat-card-border)] bg-[var(--chat-code-bg)]/40 px-3 py-2"><UnifiedDiff diff={f.diff} file={f.path} ko={ko}/></div>}
      </li>;
    })}</ul>
  </section>;
}, (a, b) => a.provider === b.provider && a.ko === b.ko && a.cwd === b.cwd && a.items.length === b.items.length && a.items.every((it, i) => it === b.items[i] && sameDescendants(it.id, a.descendants, b.descendants)));

interface Turn { id?: string; first: number; last: number; items: ChatItem[]; /** It was stopped while the agent thought without a word. No row shows that thought. */ mute?: boolean; }
/** Turns by the index of their last row. A prompt or a compaction ends a turn, and so does the next turn id; rows without an id stay with their neighbours. */
function turnsByLastRow(rows: ChatItem[][], items: ChatItem[]) {
  const turns: Turn[] = [], final = new Map(items.filter(it => it.turn_id && !it.parent_tool_use_id).map(it => [it.turn_id, it])); let cur: Turn | undefined;
  rows.forEach((run, i) => {
    if (isBreak(run[0])) { cur = undefined; return; }
    const id = run[0].turn_id || undefined;
    if (!cur || (id && cur.id && id !== cur.id)) turns.push(cur = { first: i, last: i, items: [] });
    cur.id ??= id; cur.last = i; cur.items.push(...run);
  });
  for (const t of turns) { const it = t.id ? final.get(t.id) : undefined; t.mute = it?.kind === 'reasoning' && isHiddenArtifact(it); }
  return new Map(turns.map(t => [t.last, t]));
}

/** Seconds from the user's message to the agent's last word, for a turn with steps. A restored chat has no times of its own. */
function workedFor(rows: ChatItem[][], { id, first, last, items, mute }: Turn) {
  const next = (i: number, by: number) => { do i += by; while (rows[i] && isLocal(rows[i][0])); return i; };
  let endIdx = items.length - 1;
  while (endIdx >= 0 && items[endIdx].kind === 'artifact') endIdx--;
  const same = (i: number) => !!id && rows[i]?.[0].turn_id === id, end = items[endIdx];
  // Nothing tells when a stopped turn ended. A compaction, or a message sent into the turn, splits it: the work went on below.
  if (!end || end.kind !== 'message' || mute || !isChangePhase(phaseOf(end.status)) || same(next(last, 1))) return undefined;
  let start = next(first, -1); while (same(next(start, -1))) start = next(start, -1);
  const prompt = rows[start]?.[0]; if (!prompt || !isPrompt(prompt)) return undefined;
  if (!rows.slice(start, last + 1).some(run => run.some(it => stepKinds.has(it.kind) && it.kind !== 'reasoning'))) return undefined;
  const sec = (Date.parse(end.timestamp) - Date.parse(prompt.timestamp)) / 1000;
  return sec >= 2 ? Math.round(sec) : undefined;
}

/** Nests items under the call that started them. An item whose parents lead back to itself stays at the top level, or nothing would draw it. */
export function chatTree(items: ChatItem[]) {
  const parents = new Map<string, ChatItem>(), parentIds = new Map<string, string>(), shown: ChatItem[] = [];
  for (const it of items) {
    if (it.kind !== 'tool_call' && it.kind !== 'subagent') continue;
    parents.set(it.id, it); const tid = rec(it.metadata)?.tool_use_id; if (typeof tid === 'string') parents.set(tid, it);
  }
  for (const it of items) {
    if (isFocus(it) || isHiddenArtifact(it)) continue;
    shown.push(it);
    const parent = it.parent_tool_use_id && parents.get(it.parent_tool_use_id);
    if (parent) parentIds.set(it.id, parent.id);
  }
  // Each id is walked once: a walk stops at the first id an earlier one has settled.
  const settled = new Set<string>();
  for (const start of Array.from(parentIds.keys())) {
    const walk = new Set<string>();
    let id: string | undefined = start;
    while (id && !settled.has(id) && !walk.has(id)) { walk.add(id); id = parentIds.get(id); }
    while (id && walk.has(id)) { const up = parentIds.get(id); parentIds.delete(id); walk.delete(id); settled.add(id); id = up; }
    for (const done of walk) settled.add(done);
  }
  const roots: ChatItem[] = [], childMap = new Map<string, ChatItem[]>();
  for (const it of shown) {
    const up = parentIds.get(it.id), siblings = up === undefined ? roots : childMap.get(up);
    if (siblings) siblings.push(it); else childMap.set(up!, [it]);
  }
  return { roots, childMap, parentIds };
}

export default memo(function ChatItemRenderer({ items, provider, ko, redacted, streaming, activeTurnId, selection }: {
  selection?: TapeSelection;
  items: ChatItem[]; provider: ProviderKind; ko: boolean; redacted?: boolean; streaming?: boolean; activeTurnId?: string;
}) {
  const { roots, rows, turns, children, parentIds, cwd } = useMemo(() => {
    const { roots, childMap, parentIds } = chatTree(items);
    const rows = activityRuns(roots);
    return { roots, rows, turns: turnsByLastRow(rows, items), children: childMap, parentIds, cwd: items.find(it => it.cwd)?.cwd };
  }, [items]);
  const rowProviders = useMemo(() => {
    const out: ProviderKind[] = []; let at = provider;
    for (let i = rows.length - 1; i >= 0; i--) { out[i] = at; at = cliSwitch(rows[i][0])?.from ?? at; }
    return out;
  }, [rows, provider]);
  // `parentIds` is new on every delta. The key keeps the context value, and so all its readers, still while the path is the same.
  const pathKey = useMemo(() => {
    const path = new Set<string>();
    let id = selection?.id;
    while (id && !path.has(id)) { path.add(id); id = parentIds.get(id); }
    return JSON.stringify(Array.from(path));
  }, [selection, parentIds]);
  const reveal = useMemo(() => (selection ? { selection, path: new Set<string>(JSON.parse(pathKey)) } : null), [selection, pathKey]);
  // Same trick as `pathKey`: the set stays the same object while its ids do.
  const foldKey = useMemo(() => JSON.stringify(foldedAgents(roots, children, { streaming: streaming ?? true, activeTurnId })), [roots, children, streaming, activeTurnId]);
  const folded = useMemo(() => new Set<string>(JSON.parse(foldKey)), [foldKey]);
  const targetRow = reveal ? rows.findIndex(run => run.some(item => reveal.path.has(item.id))) : -1;
  const [start, more] = useHistoryWindow(rows.length, targetRow, i => rows[i][0].id);
  let latest = -1; if (streaming) for (let i = rows.length - 1; i >= 0 && !isBreak(rows[i][0]); i--) latest = i;
  const visible = start > 0 ? rows.slice(start) : rows;
  const working = (its: ChatItem[]): boolean => its.some(it => isActivePhase(phaseOf(it.status)) || working(children.get(it.id) ?? []));
  const inActiveTurn = (it: ChatItem) => !activeTurnId || !it.turn_id || it.turn_id === activeTurnId;
  const afterTurn = (i: number) => {
    const turn = turns.get(i); if (!turn) return [];
    // The running turn is the one with the active id. While that id, or the turn's own, is unknown, it is the last one.
    const current = activeTurnId && turn.id ? turn.id === activeTurnId : i === rows.length - 1;
    if (streaming && (current || working(turn.items))) return [];
    const id = turn.items[0].id, sec = workedFor(rows, turn);
    return [sec !== undefined && <p key={'worked:' + id} className="mt-1.5 text-[11px] text-[var(--ink-muted)]/80">{L(ko, `Worked for ${durationLabel(sec, ko)}`, `${durationLabel(sec, ko)} 동안 작업함`)}</p>,
      !redacted && <ChangedFilesCard key={'files:' + id} items={turn.items} descendants={children} provider={rowProviders[i]} ko={ko} cwd={cwd}/>];
  };
  return <RevealContext.Provider value={reveal}><FoldContext.Provider value={folded}><div>
    {start > 0 && <EarlierBtn hidden={start} ko={ko} onMore={() => more(WINDOW_STEP)} onAll={() => more(start)}/>}
    {visible.flatMap((run, idx) => {
      const i = start + idx, it = run[0], before = rows[i - 1]?.[0];
      return [<RunRow key={it.id} run={run} childrenMap={children} provider={rowProviders[i]} skin={rowProviders[i] === provider ? undefined : rowProviders[i]} ko={ko} redacted={redacted} lead={!isBreak(it) && (!before || isBreak(before))} live={i === latest && inActiveTurn(it)} current={!!streaming && i === rows.length - 1 && inActiveTurn(it)} streaming={streaming ?? true}
        gap={!before ? '' : isBreak(it) || isBreak(before) ? 'mt-8' : 'mt-3.5'} activeTurnId={activeTurnId}/>, ...afterTurn(i)];
    })}
  </div></FoldContext.Provider></RevealContext.Provider>;
});
