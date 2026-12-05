import { useCallback, useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type RefObject } from 'react';
import { ArrowUp, ChevronDown, ChevronUp, Maximize2, Minimize2, PanelLeftOpen, Search, SquarePen, X } from 'lucide-react';
import type { ProviderKind } from '../../types';
import type { AgentStatus } from './SessionTree';
import { accentStyle, ProviderMark, providerStyle } from './ProviderControlsBar';

// The chrome every AI app has around its conversations: a sidebar that
// resizes and folds away, a reading-width toggle, find-in-conversation, and a
// landing state. Shared by the archived pane and the live pane.

export const iconButton = 'rounded-lg p-1.5 text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:opacity-45';

/** State mirrored to localStorage. `read` receives null when nothing is saved. */
export function useStoredState<T>(key: string, read: (raw: string | null) => T, write: (value: T) => string) {
  const [value, setValue] = useState<T>(() => {
    try { return read(localStorage.getItem(key)); } catch { return read(null); }
  });
  const encode = useRef(write);
  useEffect(() => {
    try { localStorage.setItem(key, encode.current(value)); } catch { /* Private mode or a full quota: keep the in-memory value. */ }
  }, [key, value]);
  return [value, setValue] as const;
}

export function useStoredFlag(key: string, fallback: boolean) {
  return useStoredState<boolean>(key, raw => raw == null ? fallback : raw === '1', on => on ? '1' : '0');
}

// ── Sidebar width ──────────────────────────────────────────────────────────

const WIDTH_KEY = 'nocap-sessions-sidebar-width';
export const SIDEBAR_WIDTH = { initial: 304, min: 220, max: 560, step: 16 };
/** The CSS variable the sidebar reads its width from. */
export const SIDEBAR_WIDTH_VAR = '--sessions-sidebar-width';

// The sidebar never takes more than half the window.
const widthCap = () => Math.max(SIDEBAR_WIDTH.min, Math.min(SIDEBAR_WIDTH.max, Math.floor(window.innerWidth * 0.5)));
const clampWidth = (width: number) => Math.round(Math.max(SIDEBAR_WIDTH.min, Math.min(width, widthCap())));

/**
 * The sidebar's width, draggable from its right edge. While dragging the width
 * is written straight to a CSS variable on `host`, so the pane tracks the
 * pointer without re-rendering the conversation; React hears about it on release.
 */
export function useSidebarResize(host: RefObject<HTMLElement | null>) {
  const [saved, setSaved] = useState(() => {
    const stored = Number(localStorage.getItem(WIDTH_KEY));
    return Number.isFinite(stored) && stored > 0
      ? Math.max(SIDEBAR_WIDTH.min, Math.min(SIDEBAR_WIDTH.max, Math.round(stored))) : SIDEBAR_WIDTH.initial;
  });
  const [cap, setCap] = useState(widthCap);
  const [dragging, setDragging] = useState(false);
  const endDrag = useRef<(() => void) | null>(null);
  const width = Math.min(saved, cap);

  useEffect(() => {
    const onResize = () => setCap(widthCap());
    window.addEventListener('resize', onResize);
    return () => {
      window.removeEventListener('resize', onResize);
      endDrag.current?.();
    };
  }, []);

  const commit = useCallback((next: number) => {
    const clamped = clampWidth(next);
    setSaved(clamped);
    try { localStorage.setItem(WIDTH_KEY, String(clamped)); } catch { /* Kept for this session only. */ }
  }, []);

  const startDrag = (event: React.PointerEvent) => {
    if (event.button !== 0 || endDrag.current) return;
    event.preventDefault();
    const origin = event.clientX - width;
    let latest = width;
    let moved = false;
    const move = (e: PointerEvent) => {
      const next = clampWidth(e.clientX - origin);
      if (next === latest) return;
      latest = next;
      moved = true;
      host.current?.style.setProperty(SIDEBAR_WIDTH_VAR, next + 'px');
    };
    const end = () => {
      endDrag.current = null;
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', end);
      window.removeEventListener('pointercancel', end);
      window.removeEventListener('blur', end);
      document.body.classList.remove('select-none');
      document.body.style.cursor = '';
      setDragging(false);
      if (moved) commit(latest);
    };
    endDrag.current = end;
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', end);
    window.addEventListener('pointercancel', end);
    window.addEventListener('blur', end);
    document.body.classList.add('select-none');
    document.body.style.cursor = 'col-resize';
    setDragging(true);
  };

  return {
    width, min: SIDEBAR_WIDTH.min, max: cap, dragging, startDrag,
    nudge: (delta: number) => commit(width + delta),
    setWidth: commit,
    reset: () => commit(SIDEBAR_WIDTH.initial),
    /** Spread onto the element named by `host`. */
    hostStyle: { [SIDEBAR_WIDTH_VAR]: width + 'px' } as CSSProperties,
  };
}

/** Sits across the sidebar's right border: drag, arrow keys, double-click to reset. */
export function SidebarResizeHandle({ resize, ko }: { resize: ReturnType<typeof useSidebarResize>; ko: boolean }) {
  return <div className="relative z-20 w-0 shrink-0">
    <div role="separator" aria-orientation="vertical" tabIndex={0}
      aria-label={ko ? '사이드바 너비 조절' : 'Resize sidebar'}
      aria-valuenow={resize.width} aria-valuemin={resize.min} aria-valuemax={resize.max}
      title={ko ? '드래그해서 너비 조절 · 더블클릭으로 초기화' : 'Drag to resize · double-click to reset'}
      data-dragging={resize.dragging || undefined}
      onPointerDown={resize.startDrag}
      onDoubleClick={resize.reset}
      onKeyDown={e => {
        if (e.key === 'ArrowLeft') resize.nudge(-SIDEBAR_WIDTH.step);
        else if (e.key === 'ArrowRight') resize.nudge(SIDEBAR_WIDTH.step);
        else if (e.key === 'Home') resize.setWidth(resize.min);
        else if (e.key === 'End') resize.setWidth(resize.max);
        else if (e.key === 'Enter') resize.reset();
        else return;
        e.preventDefault();
      }}
      className="group/resize absolute inset-y-0 -left-[3px] w-1.5 cursor-col-resize touch-none outline-none">
      {/* Lies exactly over the sidebar's own 1px border, and thickens when grabbed. */}
      <span aria-hidden="true" className="pointer-events-none absolute inset-y-0 left-[2px] w-px bg-transparent transition-colors group-hover/resize:w-0.5 group-hover/resize:bg-[var(--ink-muted)] group-focus-visible/resize:w-0.5 group-focus-visible/resize:bg-[var(--ink-secondary)] group-data-[dragging]/resize:w-0.5 group-data-[dragging]/resize:bg-[var(--ink-secondary)]"/>
    </div>
  </div>;
}

// ── Chat header pieces ─────────────────────────────────────────────────────

/** The transcript and composer column: normal reading width, or wide. */
export const readingWidth = (wide: boolean) => wide ? 'max-w-5xl' : 'max-w-3xl';

/** With the sidebar folded away, the header carries its two essentials. */
export function SidebarReopen({ ko, onOpen, onNewChat }: { ko: boolean; onOpen: () => void; onNewChat: () => void }) {
  const open = ko ? '사이드바 열기 (⌘\\)' : 'Open sidebar (⌘\\)';
  const fresh = ko ? '새 대화 (⌘⇧O)' : 'New chat (⌘⇧O)';
  return <div className="flex shrink-0 items-center gap-0.5">
    <button type="button" onClick={onOpen} title={open} aria-label={open} className={iconButton + ' cursor-pointer'}><PanelLeftOpen size={16}/></button>
    <button type="button" onClick={onNewChat} title={fresh} aria-label={fresh} className={iconButton + ' cursor-pointer'}><SquarePen size={15}/></button>
  </div>;
}

export function ChatPaneTools({ ko, wide, toggleWide, onFind }: {
  ko: boolean; wide: boolean; toggleWide: () => void; onFind: () => void;
}) {
  const find = ko ? '대화에서 찾기 (⌘F)' : 'Find in conversation (⌘F)';
  const width = wide ? (ko ? '기본 너비로 보기' : 'Normal width') : (ko ? '넓게 보기' : 'Wide view');
  return <>
    <button type="button" onClick={onFind} title={find} aria-label={find} className={iconButton + ' cursor-pointer'}><Search size={15}/></button>
    <button type="button" aria-pressed={wide} onClick={toggleWide} title={width} aria-label={width}
      className={iconButton + ' cursor-pointer aria-pressed:text-[var(--ink)]'}>
      {wide ? <Minimize2 size={15}/> : <Maximize2 size={15}/>}
    </button>
  </>;
}

/** Offered once the reader is well down a long transcript. */
export function ScrollTopButton({ ko, onClick }: { ko: boolean; onClick: () => void }) {
  const label = ko ? '맨 위로' : 'Top';
  return <button type="button" onClick={onClick} title={label} aria-label={label}
    className="absolute bottom-3 right-4 z-10 inline-flex size-8 items-center justify-center rounded-full border border-[var(--border-strong)] bg-[var(--surface)] text-[var(--ink-secondary)] shadow-md transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]">
    <ArrowUp size={14}/>
  </button>;
}

/** How far down counts as "far": a screen and a half past the top. */
export const isFarFromTop = (el: HTMLElement) => el.scrollTop > Math.max(600, el.clientHeight * 1.5);

// ── Find in conversation ───────────────────────────────────────────────────

interface FindHit { card: HTMLElement; range: Range; }
const FIND_LIMIT = 500;
const FIND_ALL = 'nocap-find';
const FIND_ACTIVE = 'nocap-find-active';

// Every visible occurrence of `needle` under `root`, in reading order. Matching
// runs over the rendered text, so it sees exactly what the reader sees: a
// redacted transcript yields nothing it does not show.
function findHits(root: HTMLElement, needle: string) {
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
    // Timestamps and copy buttons sit in each message's footer.
    acceptNode: node => node.parentElement?.closest('footer') ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT,
  });
  const nodes: Text[] = [];
  const starts: number[] = [];
  let text = '';
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const value = (node as Text).data;
    if (!value) continue;
    const lower = value.toLowerCase();
    nodes.push(node as Text);
    starts.push(text.length);
    // Offsets must line up with the node; a few scripts change length when lowercased.
    text += lower.length === value.length ? lower : value;
  }
  const hits: FindHit[] = [];
  let first = 0;
  let at = text.indexOf(needle);
  for (; at >= 0 && hits.length < FIND_LIMIT; at = text.indexOf(needle, at + needle.length)) {
    while (first + 1 < nodes.length && starts[first + 1] <= at) first++;
    const end = at + needle.length;
    let last = first;
    while (last + 1 < nodes.length && starts[last + 1] < end) last++;
    const range = document.createRange();
    range.setStart(nodes[first], at - starts[first]);
    range.setEnd(nodes[last], end - starts[last]);
    // Inside a collapsed step or a closed <details>: nothing to scroll to.
    if (!range.getClientRects().length) continue;
    const parent = nodes[first].parentElement;
    const card = parent?.closest<HTMLElement>('article, section, details') ?? parent?.closest<HTMLElement>('pre, li, p, div');
    if (card) hits.push({ card, range });
  }
  return { hits, capped: at >= 0 };
}

// The CSS Custom Highlight API paints matches without touching the DOM React
// owns. Where it is missing, the tinted message cards still mark every match.
function paintMatches(all: Range[], active?: Range) {
  if (typeof Highlight === 'undefined' || !CSS.highlights) return;
  if (all.length) CSS.highlights.set(FIND_ALL, new Highlight(...all));
  else CSS.highlights.delete(FIND_ALL);
  if (active) CSS.highlights.set(FIND_ACTIVE, new Highlight(active));
  else CSS.highlights.delete(FIND_ACTIVE);
}

/**
 * A floating find bar over a transcript. `scope` is the scrolling element that
 * holds the messages; bump `focusNonce` to bring the bar's field back into focus.
 * `onReveal` runs just before the bar scrolls to a match, so a pane that pins
 * itself to the latest message can let go first.
 */
export function ConversationSearch({ scope, focusNonce, onClose, onReveal, ko }: {
  scope: RefObject<HTMLElement | null>; focusNonce: number; onClose: () => void; onReveal?: () => void; ko: boolean;
}) {
  const [query, setQuery] = useState('');
  const [found, setFound] = useState<{ hits: FindHit[]; capped: boolean }>({ hits: [], capped: false });
  const [active, setActive] = useState(0);
  const field = useRef<HTMLInputElement>(null);
  const scannedFor = useRef('');
  const reveal = useRef(false);
  const beforeReveal = useRef(onReveal);
  useLayoutEffect(() => { beforeReveal.current = onReveal; });
  const needle = query.normalize('NFC').toLowerCase();
  const { hits } = found;
  const current = hits.length ? Math.min(active, hits.length - 1) : -1;

  useEffect(() => {
    field.current?.focus();
    field.current?.select();
  }, [focusNonce]);

  // Rescan as the transcript changes underneath: a streaming reply, a poll, lazy Markdown.
  useEffect(() => {
    const root = scope.current;
    if (!root || !needle.trim()) {
      scannedFor.current = '';
      setFound({ hits: [], capped: false });
      return;
    }
    let timer = 0;
    const scan = () => {
      const next = findHits(root, needle);
      if (scannedFor.current !== needle) {
        scannedFor.current = needle;
        // Like a browser's find: start from what is on screen, not from the first message.
        const top = root.getBoundingClientRect().top;
        const onScreen = next.hits.findIndex(hit => hit.range.getBoundingClientRect().bottom >= top);
        setActive(onScreen < 0 ? Math.max(0, next.hits.length - 1) : onScreen);
        reveal.current = true;
      }
      setFound(next);
    };
    scan();
    const observer = new MutationObserver(() => {
      window.clearTimeout(timer);
      timer = window.setTimeout(scan, 160);
    });
    observer.observe(root, { childList: true, subtree: true, characterData: true });
    return () => {
      observer.disconnect();
      window.clearTimeout(timer);
    };
  }, [scope, needle]);

  useLayoutEffect(() => {
    const cards = new Set(hits.map(hit => hit.card));
    const hit = current >= 0 ? hits[current] : undefined;
    cards.forEach(card => card.setAttribute('data-find-hit', ''));
    hit?.card.setAttribute('data-find-active', '');
    paintMatches(hits.map(h => h.range), hit?.range);
    return () => {
      cards.forEach(card => {
        card.removeAttribute('data-find-hit');
        card.removeAttribute('data-find-active');
      });
      paintMatches([]);
    };
  }, [hits, current]);

  // Scroll only when the reader asked to move, never because the transcript re-rendered.
  useEffect(() => {
    const root = scope.current;
    const hit = current >= 0 ? hits[current] : undefined;
    if (!reveal.current || !root || !hit) return;
    reveal.current = false;
    const view = root.getBoundingClientRect();
    const rect = hit.range.getBoundingClientRect();
    if (rect.top >= view.top + 64 && rect.bottom <= view.bottom - 32) return;
    beforeReveal.current?.();
    root.scrollTo({
      top: root.scrollTop + rect.top - view.top - root.clientHeight * 0.35,
      behavior: window.matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth',
    });
  }, [scope, hits, current]);

  function step(delta: number) {
    if (!hits.length) return;
    reveal.current = true;
    setActive((Math.max(current, 0) + delta + hits.length) % hits.length);
  }

  const total = hits.length + (found.capped ? '+' : '');
  const control = 'rounded-md p-1 text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:opacity-35 disabled:hover:bg-transparent';
  return <div role="search" className="absolute right-4 top-2 z-20 flex max-w-[calc(100%-2rem)] items-center gap-0.5 rounded-xl border border-[var(--border-strong)] bg-[var(--surface)] py-1 pl-2.5 pr-1 shadow-lg">
    <Search size={13} aria-hidden="true" className="shrink-0 text-[var(--ink-muted)]"/>
    <input ref={field} type="text" value={query} spellCheck={false} autoComplete="off"
      aria-label={ko ? '대화에서 찾기' : 'Find in conversation'}
      placeholder={ko ? '대화에서 찾기' : 'Find in conversation'}
      className="mx-1.5 w-44 min-w-0 bg-transparent text-[12.5px] text-[var(--ink)] outline-none placeholder:text-[var(--ink-muted)] focus-visible:outline-none"
      onChange={e => setQuery(e.target.value)}
      onKeyDown={e => {
        if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          onClose();
        } else if (e.key === 'Enter' && !e.nativeEvent.isComposing && e.keyCode !== 229) {
          e.preventDefault();
          step(e.shiftKey ? -1 : 1);
        }
      }}/>
    <span aria-live="polite" className="min-w-14 shrink-0 px-1 text-right font-mono-num text-[11px] text-[var(--ink-muted)]">
      {!needle.trim() ? '' : hits.length ? `${current + 1} / ${total}` : (ko ? '결과 없음' : 'No results')}
    </span>
    <button type="button" disabled={!hits.length} onClick={() => step(-1)} className={control}
      title={ko ? '이전 (⇧↵)' : 'Previous (⇧↵)'} aria-label={ko ? '이전 결과' : 'Previous match'}><ChevronUp size={14}/></button>
    <button type="button" disabled={!hits.length} onClick={() => step(1)} className={control}
      title={ko ? '다음 (↵)' : 'Next (↵)'} aria-label={ko ? '다음 결과' : 'Next match'}><ChevronDown size={14}/></button>
    <button type="button" onClick={onClose} className={control}
      title={ko ? '닫기 (Esc)' : 'Close (Esc)'} aria-label={ko ? '찾기 닫기' : 'Close find'}><X size={14}/></button>
  </div>;
}

// ── Landing ────────────────────────────────────────────────────────────────

/** Shown when no conversation is open: one click starts a chat with any provider. */
export function WorkspaceLanding({ ko, order, counts, cookProvider, onNewChat }: {
  ko: boolean; order: ProviderKind[]; counts: Record<ProviderKind, number>; cookProvider?: ProviderKind;
  onNewChat: (provider: ProviderKind) => void;
}) {
  const keys: [string, string][] = [
    ['⌘⇧O', ko ? '새 대화' : 'New chat'],
    ['⌘K', ko ? '대화 검색' : 'Search chats'],
    ['⌘\\', ko ? '사이드바' : 'Sidebar'],
  ];
  return <div className="mx-auto flex min-h-[60vh] max-w-2xl flex-col items-center justify-center px-2 py-12 text-center">
    <h2 className="text-[22px] font-semibold tracking-tight text-[var(--ink)]">
      {ko ? '어디서 시작할까요?' : 'Where do you want to start?'}
    </h2>
    <p className="mt-2 text-[13px] text-[var(--ink-secondary)]">
      {ko ? 'Antigravity · Claude · Codex 대화를 한곳에서 이어가세요.' : 'Pick up your Antigravity, Claude and Codex chats in one place.'}
    </p>
    <div className="mt-7 grid w-full gap-3 sm:grid-cols-3">
      {order.map(provider => <button key={provider} type="button" style={accentStyle(provider)} onClick={() => onNewChat(provider)}
        className="group/card relative flex cursor-pointer flex-col items-start gap-3 rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-4 text-left shadow-xs transition hover:-translate-y-px hover:border-[var(--accent)] hover:shadow-md motion-reduce:hover:translate-y-0">
        {cookProvider === provider && <span title={ko ? '소진 순서 1순위' : 'First in cook order'}
          className="absolute right-3 top-3 rounded-full bg-[var(--btn-primary-bg)] px-1.5 text-[9.5px] font-bold leading-4 text-[var(--btn-primary-ink)]">#1</span>}
        <ProviderMark provider={provider} size={26} className="text-[var(--ink)]"/>
        <span>
          <span className="block text-[14px] font-semibold text-[var(--ink)]">{providerStyle[provider].short}</span>
          <span className="mt-0.5 block text-[11.5px] text-[var(--ink-muted)]">
            {counts[provider] > 0 ? (ko ? `대화 ${counts[provider]}개` : `${counts[provider]} chat${counts[provider] > 1 ? 's' : ''}`) : (ko ? '아직 대화 없음' : 'No chats yet')}
          </span>
        </span>
        <span className="inline-flex items-center gap-1 text-[12px] font-medium text-[var(--ink-secondary)] transition-colors group-hover/card:text-[var(--ink)]">
          <SquarePen size={13} aria-hidden="true"/>{ko ? '새 대화 시작' : 'Start a new chat'}
        </span>
      </button>)}
    </div>
    <p className="mt-7 flex flex-wrap items-center justify-center gap-x-4 gap-y-1.5 text-[11px] text-[var(--ink-muted)]">
      {keys.map(([key, label]) => <span key={key} className="inline-flex items-center gap-1.5">
        <kbd className="rounded-md border border-[var(--border-strong)] bg-[var(--surface)] px-1.5 py-0.5 font-mono-num text-[10.5px] text-[var(--ink-secondary)]">{key}</kbd>{label}
      </span>)}
    </p>
  </div>;
}

// ── Status ─────────────────────────────────────────────────────────────────

const statusTone: Record<AgentStatus, { dot: string; pulse: boolean; label: [string, string] }> = {
  needs_you: { dot: 'bg-amber-500', pulse: true, label: ['Needs you', '확인 필요'] },
  working: { dot: 'bg-blue-500', pulse: true, label: ['Working', '작업 중'] },
  done: { dot: 'bg-emerald-500', pulse: false, label: ['Done', '완료'] },
  idle: { dot: 'bg-[var(--ink-muted)] opacity-35', pulse: false, label: ['Idle', '대기'] },
};

export const statusLabel = (status: AgentStatus, ko: boolean) => statusTone[status].label[ko ? 1 : 0];

/**
 * A chat's status as one dot: amber and pulsing when it needs the reader, blue
 * and pulsing while it works, emerald once done, muted when idle. `still`
 * holds the pulse, for a legend; `decorative` hides it from assistive tech
 * where the status is already spelled out beside it.
 */
export function StatusDot({ status, ko = false, size = 6, still, decorative, className = '' }: {
  status: AgentStatus; ko?: boolean; size?: number; still?: boolean; decorative?: boolean; className?: string;
}) {
  const tone = statusTone[status];
  const label = statusLabel(status, ko);
  const named = !decorative && status !== 'idle';
  return <span role={named ? 'img' : undefined} aria-label={named ? label : undefined} aria-hidden={named ? undefined : true}
    title={named ? label : undefined} data-status={status} style={{ width: size, height: size }}
    className={'inline-block shrink-0 rounded-full ' + tone.dot + (tone.pulse && !still ? ' animate-pulse motion-reduce:animate-none ' : ' ') + className}/>;
}

// ── Time ───────────────────────────────────────────────────────────────────

const startOfDay = (ms: number) => {
  const d = new Date(ms);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
};

/** A sidebar-sized age: 방금 · 5분 · 3시간 · 어제 · 12/4, or now · 5m · 3h · 1d · Dec 4. */
export function formatRelativeTime(iso: string, ko: boolean, now = Date.now()): string {
  const at = Date.parse(iso);
  if (Number.isNaN(at)) return '';
  const minutes = Math.floor((now - at) / 60_000);
  if (minutes < 1) return ko ? '방금' : 'now';
  if (minutes < 60) return ko ? `${minutes}분` : `${minutes}m`;
  if (minutes < 24 * 60) return ko ? `${Math.floor(minutes / 60)}시간` : `${Math.floor(minutes / 60)}h`;
  const days = Math.round((startOfDay(now) - startOfDay(at)) / 86_400_000);
  if (days <= 1) return ko ? '어제' : '1d';
  if (days < 7) return ko ? `${days}일` : `${days}d`;
  const date = new Date(at);
  const sameYear = date.getFullYear() === new Date(now).getFullYear();
  if (ko) return (sameYear ? '' : String(date.getFullYear()).slice(2) + '/') + `${date.getMonth() + 1}/${date.getDate()}`;
  return date.toLocaleDateString('en-US', sameYear ? { month: 'short', day: 'numeric' } : { month: 'short', year: 'numeric' });
}
