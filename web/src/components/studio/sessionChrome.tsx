import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type RefObject } from 'react';
import { ArrowUp, ChevronDown, ChevronUp, Flame, PanelLeftOpen, Search, SquarePen, X } from 'lucide-react';
import type { ProviderKind } from '../../types';
import type { AgentStatus } from './SessionTree';
import { accentStyle, ProviderMark, providerStyle } from './ProviderControlsBar';
import { HardwareLed } from '../InstrumentPrimitives';
import { modalEscapeAction } from '../modalShared';

export const iconButton = 'rounded-[6px] p-1.5 text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:opacity-45';
export const SIDEBAR_WIDTH_VAR = '--sessions-sidebar-width';
const W = { key: 'nocap-sessions-sidebar-width', init: 304, min: 220, max: 560, step: 16 };
const capW = () => Math.max(W.min, Math.min(W.max, Math.floor(window.innerWidth * 0.5)));
const clampW = (w: number) => Math.round(Math.max(W.min, Math.min(w, capW())));

export function useStoredState<T>(key: string, read: (raw: string | null) => T, write: (v: T) => string) {
  const [value, setValue] = useState<T>(() => { try { return read(localStorage.getItem(key)); } catch { return read(null); } });
  const enc = useRef(write); useLayoutEffect(() => { enc.current = write; });
  useEffect(() => { try { localStorage.setItem(key, enc.current(value)); } catch {} }, [key, value]);
  return [value, setValue] as const;
}
export const useStoredFlag = (key: string, fallback: boolean) => useStoredState<boolean>(key, raw => (raw == null ? fallback : raw === '1'), on => (on ? '1' : '0'));

export function useSidebarResize(host: RefObject<HTMLElement | null>) {
  const [saved, setSaved] = useStoredState(W.key, raw => { const n = Number(raw); return Number.isFinite(n) && n > 0 ? Math.max(W.min, Math.min(W.max, Math.round(n))) : W.init; }, String);
  const [cap, setCap] = useState(capW), [dragging, setDragging] = useState(false);
  const endDrag = useRef<(() => void) | null>(null), width = Math.min(saved, cap), wRef = useRef(width); wRef.current = width;
  useEffect(() => { const onR = () => setCap(capW()); window.addEventListener('resize', onR); return () => { window.removeEventListener('resize', onR); endDrag.current?.(); }; }, []);
  const commit = useCallback((next: number) => setSaved(clampW(next)), [setSaved]);
  const startDrag = useCallback((ev: React.PointerEvent) => {
    if (ev.button !== 0 || endDrag.current) return;
    ev.preventDefault();
    const origin = ev.clientX - wRef.current; let latest = wRef.current, moved = false;
    const move = (e: PointerEvent) => { const n = clampW(e.clientX - origin); if (n !== latest) { latest = n; moved = true; host.current?.style.setProperty(SIDEBAR_WIDTH_VAR, n + 'px'); } };
    const toggle = (on: boolean) => {
      const fn = on ? window.addEventListener : window.removeEventListener; fn('pointermove', move);
      for (const k of ['pointerup', 'pointercancel', 'blur'] as const) fn(k, end);
      document.body.classList.toggle('select-none', on); document.body.style.cursor = on ? 'col-resize' : '';
    };
    const end = () => { endDrag.current = null; toggle(false); setDragging(false); if (moved) commit(latest); };
    endDrag.current = end; toggle(true); setDragging(true);
  }, [commit, host]);
  return useMemo(() => ({ width, min: W.min, max: cap, dragging, startDrag, setWidth: commit, nudge: (d: number) => commit(wRef.current + d), reset: () => commit(W.init), hostStyle: { [SIDEBAR_WIDTH_VAR]: width + 'px' } as CSSProperties }), [width, cap, dragging, startDrag, commit]);
}

const handleBar = 'pointer-events-none absolute inset-y-0 left-[2px] w-px bg-transparent transition-colors group-hover/resize:w-0.5 group-hover/resize:bg-[var(--ink-muted)] group-focus-visible/resize:w-0.5 group-focus-visible/resize:bg-[var(--ink-secondary)] group-data-[dragging]/resize:w-0.5 group-data-[dragging]/resize:bg-[var(--ink-secondary)]';
export const SidebarResizeHandle = memo(function SidebarResizeHandle({ resize, ko }: { resize: ReturnType<typeof useSidebarResize>; ko: boolean }) {
  return <div className="relative z-20 w-0 shrink-0">
    <div role="separator" aria-orientation="vertical" tabIndex={0} data-dragging={resize.dragging || undefined} aria-label={ko ? '사이드바 너비 조절' : 'Resize sidebar'} aria-valuenow={resize.width} aria-valuemin={resize.min} aria-valuemax={resize.max}
      title={ko ? '드래그해서 너비 조절 · 더블클릭으로 초기화' : 'Drag to resize · double-click to reset'} onPointerDown={resize.startDrag} onDoubleClick={resize.reset}
      onKeyDown={e => { const fn: Record<string, () => void> = { ArrowLeft: () => resize.nudge(-W.step), ArrowRight: () => resize.nudge(W.step), Home: () => resize.setWidth(resize.min), End: () => resize.setWidth(resize.max), Enter: resize.reset }; if (fn[e.key]) { fn[e.key](); e.preventDefault(); } }}
      className="group/resize absolute inset-y-0 -left-[3px] w-1.5 cursor-col-resize touch-none outline-none"><span aria-hidden="true" className={handleBar}/></div>
  </div>;
});

export const readingWidth = (wide: boolean) => (wide ? 'max-w-5xl' : 'max-w-3xl');
export const isFarFromTop = (el: HTMLElement) => el.scrollTop > Math.max(600, el.clientHeight * 1.5);

export const SidebarReopen = memo(function SidebarReopen({ ko, onOpen, onNewChat }: { ko: boolean; onOpen: () => void; onNewChat: () => void }) {
  return <div className="flex shrink-0 items-center gap-0.5">
    {([[ko ? '사이드바 열기 (⌘\\)' : 'Open sidebar (⌘\\)', onOpen, <PanelLeftOpen key="o" size={16}/>], [ko ? '새 대화 (⌘⇧O)' : 'New chat (⌘⇧O)', onNewChat, <SquarePen key="n" size={15}/>]] as [string, () => void, React.ReactNode][])
      .map(([lbl, fn, icon]) => <button key={lbl} type="button" onClick={fn} title={lbl} aria-label={lbl} className={iconButton + ' cursor-pointer'}>{icon}</button>)}
  </div>;
});

export const ScrollTopButton = memo(function ScrollTopButton({ ko, onClick }: { ko: boolean; onClick: () => void }) {
  const lbl = ko ? '맨 위로' : 'Top';
  return <button type="button" onClick={onClick} title={lbl} aria-label={lbl} className="te-key absolute bottom-3 right-4 z-10 inline-flex size-8 cursor-pointer items-center justify-center rounded-[7px]"><ArrowUp size={14}/></button>;
});

interface FindHit { card: HTMLElement; range: Range; }
const EMPTY_FOUND = { hits: [] as FindHit[], capped: false, needle: '' }, SKIP_TAGS = new Set(['FOOTER', 'SCRIPT', 'STYLE']);
const FIND_LIMIT = 500;

export function findWindowStart(total: number, at: number, size = FIND_LIMIT) {
  return Math.max(0, Math.min(total - size, at - Math.floor(size / 2)));
}

export function findViewportMatch(total: number, top: number, bottomAt: (i: number) => number | undefined) {
  let lo = 0, hi = total, at = total;
  while (lo < hi) {
    const mid = Math.floor((lo + hi) / 2);
    let i = mid, bottom = bottomAt(i);
    // Skip hidden matches, then exclude the whole probed span from the next search.
    while (bottom === undefined && i + 1 < hi) bottom = bottomAt(++i);
    if (bottom === undefined) hi = mid;
    else if (bottom < top) lo = i + 1;
    else { at = i; hi = mid; }
  }
  return at;
}

const BLOCK_TAGS = new Set('ARTICLE SECTION DIV P PRE LI HEADER SUMMARY BUTTON TR TD TH H1 H2 H3 H4 H5 H6 BR BLOCKQUOTE DETAILS'.split(' '));
const fold = (text: string) => text.normalize('NFC').toLowerCase();
let graphemes: Intl.Segmenter | undefined;
export function findHits(root: HTMLElement, needle: string, savedStart?: number) {
  if (!needle) return { hits: [], capped: false, start: 0 };
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, { acceptNode: n => {
    if (n.nodeType !== 1) return NodeFilter.FILTER_ACCEPT;
    const el = n as HTMLElement;
    if (SKIP_TAGS.has(el.nodeName) || el.hidden || el.getAttribute('aria-hidden') === 'true') return NodeFilter.FILTER_REJECT;
    return BLOCK_TAGS.has(el.nodeName) ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_SKIP;
  } });
  const original = new Map<number, number[]>();
  const nodes: Text[] = [], starts: number[] = []; let text = '';
  for (let n = walker.nextNode(); n; n = walker.nextNode()) {
    // The walker sees block boundaries already. Inline emphasis can still split a word.
    if (n.nodeType === 1) { text += '\0'; continue; }
    const v = (n as Text).data; if (!v) continue;
    const normalized = v.normalize('NFC');
    let low = normalized.toLowerCase();
    if (normalized.length !== v.length || low.length !== normalized.length) {
      if (typeof Intl.Segmenter === 'function') original.set(nodes.length, []);
      else low = v;
    }
    nodes.push(n as Text); starts.push(text.length); text += low;
  }
  // Only map a length-changing node if a hit actually needs its original UTF-16 offsets.
  const positionsFor = (i: number) => {
    const positions = original.get(i);
    if (!positions || positions.length) return positions;
    const value = nodes[i].data;
    graphemes ??= new Intl.Segmenter();
    for (const { index, segment } of graphemes.segment(value)) {
      const size = fold(segment).length;
      for (let j = 0; j < size; j++) positions.push(index);
    }
    positions.push(value.length);
    return positions;
  };
  const offsets: number[] = [];
  for (let at = text.indexOf(needle); at >= 0; at = text.indexOf(needle, at + needle.length)) offsets.push(at);
  const rangeAt = (i: number) => {
    const at = offsets[i], end = at + needle.length;
    let first = 0, hi = starts.length;
    while (first + 1 < hi) { const mid = Math.floor((first + hi) / 2); if (starts[mid] <= at) first = mid; else hi = mid; }
    let last = first;
    while (last + 1 < nodes.length && starts[last + 1] < end) last++;
    const from = at - starts[first], to = end - starts[last], positions = positionsFor(last);
    let stop = to;
    if (positions) while (stop < positions.length && positions[stop] === positions[stop - 1]) stop++;
    const range = document.createRange(); range.setStart(nodes[first], positionsFor(first)?.[from] ?? from); range.setEnd(nodes[last], positions?.[stop] ?? stop);
    return range;
  };
  let start = savedStart ?? 0;
  if (offsets.length <= FIND_LIMIT) start = 0;
  else if (start >= offsets.length) start = offsets.length - FIND_LIMIT;
  else if (savedStart === undefined) {
    const at = findViewportMatch(offsets.length, root.getBoundingClientRect().top, i => {
      const range = rangeAt(i);
      return range.getClientRects().length ? range.getBoundingClientRect().bottom : undefined;
    });
    start = findWindowStart(offsets.length, at);
  }
  const hits: FindHit[] = [], cards = new Map<Element, HTMLElement | null>();
  let i = start;
  for (; i < offsets.length && hits.length < FIND_LIMIT; i++) {
    const range = rangeAt(i), p = range.startContainer.parentElement;
    if (!p || !range.getClientRects().length) continue;
    let card = cards.get(p); if (card === undefined) { card = p.closest<HTMLElement>('article, section, details') ?? p.closest<HTMLElement>('pre, li, p, div'); cards.set(p, card); }
    if (card) hits.push({ card, range });
  }
  return { hits, capped: start > 0 || i < offsets.length, start };
}
function revealFindHit(root: HTMLElement, range: Range, beforeReveal?: () => void) {
  const pre = range.startContainer.parentElement?.closest('pre');
  if (pre) {
    const box = pre.getBoundingClientRect(), hit = range.getBoundingClientRect();
    if (pre.scrollHeight > pre.clientHeight && (hit.top < box.top || hit.bottom > box.bottom)) pre.scrollTop += hit.top - box.top - pre.clientHeight * 0.35;
    if (pre.scrollWidth > pre.clientWidth && (hit.left < box.left + 48 || hit.right > box.right)) pre.scrollLeft += hit.left - box.left - 48; // clear sticky line numbers
  }
  const view = root.getBoundingClientRect(), rect = range.getBoundingClientRect();
  if (rect.top >= view.top + 64 && rect.bottom <= view.bottom - 32) return;
  beforeReveal?.();
  root.scrollTo({ top: root.scrollTop + rect.top - view.top - root.clientHeight * 0.35, behavior: window.matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth' });
}
function paintMatches(all: Range[], active?: Range) {
  if (typeof Highlight === 'undefined' || !CSS.highlights) return;
  if (all.length) CSS.highlights.set('nocap-find', new Highlight(...all)); else CSS.highlights.delete('nocap-find');
  if (active) CSS.highlights.set('nocap-find-active', new Highlight(active)); else CSS.highlights.delete('nocap-find-active');
}

/** Streaming changes can arrive without a pause. Keep the first scan and delay later scans by at most a second. */
export function scanSchedule(scan: () => void) {
  let latest = 0, first = true;
  const run = () => { timer = undefined; first = false; scan(); };
  let timer: number | undefined = window.setTimeout(run, 120);
  return {
    changed() {
      if (first) return; // the scan that is coming sees this change too
      const now = performance.now();
      if (timer === undefined) latest = now + 1000; else clearTimeout(timer);
      timer = window.setTimeout(run, Math.max(0, Math.min(160, latest - now)));
    },
    stop() { clearTimeout(timer); },
  };
}

export function ConversationSearch({ scope, focusNonce, onClose, onExpand, onReveal, ko }: { scope: RefObject<HTMLElement | null>; focusNonce: number; onClose: () => void; onExpand: (active: boolean) => void; onReveal?: () => void; ko: boolean }) {
  const [query, setQuery] = useState(''), [found, setFound] = useState(EMPTY_FOUND), [active, setActive] = useState(0);
  const field = useRef<HTMLInputElement>(null), reveal = useRef(false), beforeReveal = useRef(onReveal), expand = useRef(onExpand);
  const compositionEndedAt = useRef(-Infinity);
  beforeReveal.current = onReveal; expand.current = onExpand;
  const needle = fold(query), { hits } = found.needle === needle ? found : EMPTY_FOUND, current = hits.length ? Math.min(active, hits.length - 1) : -1;
  useEffect(() => { field.current?.focus(); field.current?.select(); }, [focusNonce]);
  useEffect(() => {
    const root = scope.current;
    if (!root || !needle.trim()) { expand.current(false); setFound(EMPTY_FOUND); return; }
    let start: number | undefined;
    const scan = () => {
      expand.current(true);
      obs.takeRecords();
      const next = findHits(root, needle, start);
      if (start === undefined) {
        start = next.start;
        const top = root.getBoundingClientRect().top, idx = next.hits.findIndex(h => h.range.getBoundingClientRect().bottom >= top);
        setActive(idx < 0 ? Math.max(0, next.hits.length - 1) : idx); reveal.current = true;
      }
      setFound({ ...next, needle });
    };
    const schedule = scanSchedule(scan);
    const obs = new MutationObserver(schedule.changed);
    obs.observe(root, { childList: true, subtree: true, characterData: true, attributeFilter: ['aria-hidden', 'hidden', 'open'] });
    return () => { obs.disconnect(); schedule.stop(); };
  }, [scope, needle]);
  useLayoutEffect(() => {
    const cards = new Set(hits.map(h => h.card)), hit = current >= 0 ? hits[current] : undefined;
    cards.forEach(c => c.setAttribute('data-find-hit', '')); hit?.card.setAttribute('data-find-active', ''); paintMatches(hits.map(h => h.range), hit?.range);
    return () => { cards.forEach(c => { c.removeAttribute('data-find-hit'); c.removeAttribute('data-find-active'); }); paintMatches([]); };
  }, [hits, current]);
  useEffect(() => {
    const root = scope.current, hit = current >= 0 ? hits[current] : undefined; if (!reveal.current || !root || !hit) return;
    reveal.current = false; revealFindHit(root, hit.range, beforeReveal.current);
  }, [scope, hits, current]);
  const step = (d: number) => {
    if (!hits.length || !scope.current) return;
    const next = (current + d + hits.length) % hits.length;
    setActive(next);
    revealFindHit(scope.current, hits[next].range, beforeReveal.current);
  };
  const lbl = ko ? '대화에서 찾기' : 'Find in conversation', ctrl = 'rounded-[5px] p-1 text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:opacity-35 disabled:hover:bg-transparent';
  return <div role="search" className="absolute right-4 top-2 z-20 flex max-w-[calc(100%-2rem)] items-center gap-0.5 rounded-[8px] border border-[var(--border-strong)] bg-[var(--surface)] py-1 pl-2.5 pr-1 shadow-lg">
    <Search size={13} aria-hidden="true" className="shrink-0 text-[var(--ink-muted)]"/>
    <input ref={field} type="text" value={query} spellCheck={false} autoComplete="off" aria-label={lbl} placeholder={lbl} className="mx-1.5 w-44 min-w-0 bg-transparent text-[12.5px] text-[var(--ink)] outline-none placeholder:text-[var(--ink-muted)] focus-visible:outline-none"
      onChange={e => setQuery(e.target.value)} onCompositionEnd={() => { compositionEndedAt.current = performance.now(); }}
      onKeyDown={e => {
        if (e.key === 'Escape') {
          const action = modalEscapeAction(e.nativeEvent, compositionEndedAt.current, performance.now());
          e.stopPropagation();
          if (action !== 'ignore') e.preventDefault();
          if (action === 'dismiss') onClose();
        } else if (e.key === 'Enter' && !e.nativeEvent.isComposing && e.keyCode !== 229) { e.preventDefault(); step(e.shiftKey ? -1 : 1); }
      }}/>
    <span aria-live="polite" className="min-w-14 shrink-0 px-1 text-right font-mono-num text-[11px] text-[var(--ink-muted)]">{!needle.trim() ? '' : hits.length ? `${current + 1} / ${hits.length}${found.capped ? '+' : ''}` : found.needle === needle ? (ko ? '결과 없음' : 'No results') : ''}</span>
    {([[!hits.length, () => step(-1), ko ? '이전 (⇧↵)' : 'Previous (⇧↵)', ko ? '이전 결과' : 'Previous match', <ChevronUp key="u" size={14}/>], [!hits.length, () => step(1), ko ? '다음 (↵)' : 'Next (↵)', ko ? '다음 결과' : 'Next match', <ChevronDown key="d" size={14}/>], [false, onClose, ko ? '닫기 (Esc)' : 'Close (Esc)', ko ? '찾기 닫기' : 'Close find', <X key="x" size={14}/>]] as [boolean, () => void, string, string, React.ReactNode][])
      .map(([dis, fn, title, aria, icon]) => <button key={aria} type="button" disabled={dis} onClick={fn} className={ctrl} title={title} aria-label={aria}>{icon}</button>)}
  </div>;
}

const LANDING_KEYS: [string, string, string][] = [['⌘⇧O', 'New chat', '새 대화'], ['⌘⇧F', 'Search chats', '대화 검색'], ['⌘K', 'Commands', '명령 팔레트'], ['⌘\\', 'Sidebar', '사이드바']];
const cardCls = 'group/card relative flex cursor-pointer flex-col overflow-hidden rounded-[10px] border border-[var(--border)] bg-[var(--surface)] text-left shadow-xs transition-colors hover:border-[var(--signal)] hover:bg-[var(--surface-hover)]';
export const WorkspaceLanding = memo(function WorkspaceLanding({ ko, order, counts, cookProvider, onNewChat }: { ko: boolean; order: ProviderKind[]; counts: Record<ProviderKind, number>; cookProvider?: ProviderKind; onNewChat: (p: ProviderKind) => void }) {
  return <div className="mx-auto flex min-h-[60vh] max-w-2xl flex-col items-center justify-center px-2 py-12 text-center">
    <div className="mb-2.5 inline-flex items-center gap-2 rounded-[5px] border border-[var(--border)] bg-[var(--surface-subtle)] px-2.5 py-1">
      <HardwareLed tone="signal" size="xs"/>
      <span className="te-label">{ko ? '02 · 통합 에이전트 덱' : '02 · UNIFIED AGENT DECK'}</span>
    </div>
    <h2 className="text-[22px] font-semibold tracking-tight text-[var(--ink)]">{ko ? '어디서 시작할까요?' : 'Where do you want to start?'}</h2>
    <p className="mt-1.5 text-[13px] text-[var(--ink-secondary)]">{ko ? 'Antigravity · Claude · Codex 대화를 한곳에서 이어가세요.' : 'Pick up your Antigravity, Claude and Codex chats in one place.'}</p>
    <div className="mt-7 grid w-full gap-3 sm:grid-cols-3">{order.map((p, idx) => <button key={p} type="button" style={accentStyle(p)} onClick={() => onNewChat(p)} className={cardCls}>
      <div className="flex w-full items-center justify-between border-b border-dashed border-[var(--border)] bg-[var(--surface-subtle)]/55 px-3.5 py-2">
        <span className="te-label">CH-0{idx + 1}</span>
        {cookProvider === p ? (
          <span title={ko ? '소진 순서 1순위' : 'First in cook order'} className="inline-flex items-center gap-0.5 rounded-[4px] bg-[var(--signal)] px-1.5 py-0.5 font-mono-num text-[9.5px] font-bold leading-none text-[var(--signal-ink)]">
            <Flame size={9.5} aria-hidden="true"/>#1
          </span>
        ) : (
          <span className="font-mono-num text-[10px] text-[var(--ink-muted)]">{counts[p]}</span>
        )}
      </div>
      <div className="flex flex-1 flex-col items-start gap-3 p-4">
        <ProviderMark provider={p} size={24} className="text-[var(--ink)]"/>
        <span><span className="block text-[14px] font-semibold tracking-tight text-[var(--ink)]">{providerStyle[p].short}</span>
          <span className="mt-0.5 block font-mono-num text-[11px] text-[var(--ink-muted)]">{counts[p] > 0 ? (ko ? `대화 ${counts[p]}개` : `${counts[p]} chat${counts[p] > 1 ? 's' : ''}`) : (ko ? '아직 대화 없음' : 'No chats yet')}</span></span>
        <span className="mt-auto inline-flex items-center gap-1.5 text-[11.5px] font-semibold text-[var(--ink-secondary)] transition-colors group-hover/card:text-[var(--ink)]"><SquarePen size={13} aria-hidden="true"/>{ko ? '새 대화 시작' : 'Start a new chat'}</span>
      </div>
    </button>)}</div>
    <p className="mt-7 flex flex-wrap items-center justify-center gap-x-4 gap-y-1.5 text-[11px] text-[var(--ink-muted)]">
      {LANDING_KEYS.map(([k, en, kr]) => <span key={k} className="inline-flex items-center gap-1.5"><kbd className="rounded-[4px] border border-[var(--border-strong)] bg-[var(--surface)] px-1.5 py-0.5 font-mono-num text-[10px] text-[var(--ink-secondary)] shadow-[0_1px_0_var(--border-strong)]">{k}</kbd>{ko ? kr : en}</span>)}
    </p>
  </div>;
});

const statusLabels: Record<AgentStatus, [string, string]> = { needs_you: ['Needs you', '확인 필요'], working: ['Working', '작업 중'], done: ['Unread', '안 읽음'], idle: ['Idle', '대기'] };
export const statusLabel = (s: AgentStatus, ko: boolean) => statusLabels[s][ko ? 1 : 0];
export const StatusDot = memo(function StatusDot({ status, ko = false, size, still, decorative, className = '' }: { status: AgentStatus; ko?: boolean; size?: number; still?: boolean; decorative?: boolean; className?: string }) {
  const lbl = decorative ? undefined : statusLabel(status, ko);
  const dim = size ?? (status === 'done' ? undefined : 6);
  return <span role={decorative ? undefined : 'img'} aria-label={lbl} aria-hidden={decorative || undefined} title={lbl} data-status={status === 'needs_you' ? 'needs-you' : status} data-still={still || undefined} style={dim != null ? { width: dim, height: dim } : undefined} className={'status-dot ' + className}/>;
});

const fmtMD = new Intl.DateTimeFormat('en-US', { month: 'short', day: 'numeric' }), fmtMY = new Intl.DateTimeFormat('en-US', { month: 'short', year: 'numeric' });
const startOfDay = (ms: number) => { const d = new Date(ms); return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime(); };
export function formatRelativeTime(iso: string | number, ko: boolean, now = Date.now()): string {
  const at = typeof iso === 'number' ? iso : Date.parse(iso); if (!at || Number.isNaN(at)) return '';
  const m = Math.floor((now - at) / 60_000);
  if (m < 1) return ko ? '방금' : 'now';
  if (m < 60) return ko ? `${m}분` : `${m}m`;
  if (m < 1440) return ko ? `${Math.floor(m / 60)}시간` : `${Math.floor(m / 60)}h`;
  const days = Math.round((startOfDay(now) - startOfDay(at)) / 86_400_000);
  if (days <= 1) return ko ? '어제' : '1d';
  if (days < 7) return ko ? `${days}일` : `${days}d`;
  const d = new Date(at), same = d.getFullYear() === new Date(now).getFullYear();
  return ko ? `${same ? '' : String(d.getFullYear()).slice(2) + '/'}${d.getMonth() + 1}/${d.getDate()}` : (same ? fmtMD : fmtMY).format(d);
}
