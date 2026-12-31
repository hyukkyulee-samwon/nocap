import { useEffect, useLayoutEffect, useRef, useSyncExternalStore, type RefObject } from 'react';
import { isMac } from '../../shortcuts';

/** A drawer can reflow the same draft without firing an input event. */
export function useComposerHeight(field: RefObject<HTMLTextAreaElement | null>, draft: string, limit: number, visible = true) {
  useLayoutEffect(() => {
    const el = field.current;
    if (!el || !visible) return;
    const fit = () => {
      el.style.height = 'auto';
      el.style.height = Math.min(limit, el.scrollHeight) + 'px';
    };
    fit();
    let width = el.clientWidth;
    const observer = new ResizeObserver(() => {
      if (el.clientWidth !== width) { width = el.clientWidth; fit(); }
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [field, draft, limit, visible]);
}

export type ComposerSendKey = 'enter' | 'mod_enter';

const SEND_KEY_STORAGE = 'nocap-composer-send-key';
const readSendKey = (): ComposerSendKey => {
  try { return localStorage.getItem(SEND_KEY_STORAGE) === 'mod_enter' ? 'mod_enter' : 'enter'; } catch { return 'enter'; }
};
let sendKey = readSendKey();
const sendKeyListeners = new Set<() => void>();
const publishSendKey = (next: ComposerSendKey) => { if (next !== sendKey) { sendKey = next; sendKeyListeners.forEach(fn => fn()); } };
const onSendKeyStorage = (e: StorageEvent) => { if (e.key === SEND_KEY_STORAGE || e.key === null) publishSendKey(readSendKey()); };
function subscribeSendKey(fn: () => void) {
  if (!sendKeyListeners.size) {
    window.addEventListener('storage', onSendKeyStorage);
    sendKey = readSendKey(); // Another tab may have changed it while no composer was mounted.
  }
  sendKeyListeners.add(fn);
  return () => { sendKeyListeners.delete(fn); if (!sendKeyListeners.size) window.removeEventListener('storage', onSendKeyStorage); };
}
function setSendKey(next: ComposerSendKey) {
  try { localStorage.setItem(SEND_KEY_STORAGE, next); } catch { /* applies to this page only */ }
  publishSendKey(next);
}

/** The persisted send-key preference, shared live by every open composer. */
export function useComposerSendKey(): readonly [ComposerSendKey, (next: ComposerSendKey) => void] {
  return [useSyncExternalStore(subscribeSendKey, () => sendKey), setSendKey];
}

export function isComposerSendKey(e: React.KeyboardEvent, mode: ComposerSendKey): boolean {
  if (e.key !== 'Enter' || e.altKey) return false;
  return mode === 'mod_enter' ? e.metaKey || e.ctrlKey : !e.shiftKey;
}

export const sendKeyLabel = (mode: ComposerSendKey) => (mode === 'enter' ? 'Enter' : isMac ? '⌘Enter' : 'Ctrl+Enter');

export function SendKeyToggle({ ko, compact = false, className = '' }: { ko: boolean; compact?: boolean; className?: string }) {
  const [mode, setMode] = useComposerSendKey(), mod = mode === 'mod_enter', glyph = mod ? (isMac ? '⌘↵' : 'Ctrl+↵') : '↵';
  const title = ko
    ? `전송 키: ${sendKeyLabel(mode)} · ${mod ? 'Enter는 줄바꿈' : 'Shift+Enter는 줄바꿈'} (클릭해서 전환)`
    : `Send key: ${sendKeyLabel(mode)} · ${mod ? 'Enter adds a new line' : 'Shift+Enter adds a new line'} (click to switch)`;
  // role="switch" keeps the controls popover open while toggling.
  return <button type="button" role="switch" aria-checked={mod} aria-label={ko ? `${sendKeyLabel('mod_enter')}로 전송` : `Send with ${sendKeyLabel('mod_enter')}`} title={title}
    onClick={() => setMode(mod ? 'enter' : 'mod_enter')}
    className={`inline-flex shrink-0 cursor-pointer items-center rounded-[5px] px-1.5 py-1 font-mono text-[11px] text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] ${className}`}>
    {compact ? glyph : ko ? `${sendKeyLabel(mode)} 전송` : `${glyph} Send`}
  </button>;
}

/** WebKit can report compositionend just before the Escape that dismissed the IME. */
export const COMMIT_KEY_MS = 35;

/** Blocks submits (and Esc) that belong to an unfinished IME composition, from the keyboard or a click. */
export function useComposerGuard(submitSelector = 'button[type="submit"]') {
  const target = useRef<EventTarget | null>(null), endedAt = useRef(-Infinity), ime = useRef(false), tap = useRef(false);
  const blocked = () => (target.current instanceof Element && target.current.isConnected) || ime.current;
  return {
    blocked,
    formEvents: {
      onCompositionStart: (e: React.CompositionEvent) => { target.current = e.target; },
      onCompositionEnd: () => { target.current = null; endedAt.current = performance.now(); },
      onKeyDownCapture: (e: React.KeyboardEvent) => {
        tap.current = false;
        ime.current = e.nativeEvent.isComposing || e.keyCode === 229 || (e.nativeEvent as KeyboardEvent & { which?: number }).which === 229
          || (e.key === 'Escape' && performance.now() - endedAt.current < COMMIT_KEY_MS);
      },
      onKeyUpCapture: () => { ime.current = false; },
      onPointerDownCapture: () => { tap.current = blocked(); ime.current = false; },
      onClickCapture: (e: React.MouseEvent) => {
        if (tap.current && e.target instanceof Element && e.target.closest(submitSelector)) e.preventDefault();
        tap.current = false;
      },
      onBlur: (e: React.FocusEvent) => { if (target.current === e.target) target.current = null; ime.current = false; },
    },
    submit: (e: React.FormEvent, action: () => void) => { e.preventDefault(); if (!blocked()) action(); },
  };
}

/** A file dropped outside a drop target would otherwise navigate the tab (or the app's web view) to that file. */
export function useWindowFileDropGuard() {
  useEffect(() => {
    const guard = (e: DragEvent) => {
      if (e.defaultPrevented || !e.dataTransfer?.types.includes('Files')) return;
      e.preventDefault();
      if (e.type === 'dragover') e.dataTransfer.dropEffect = 'none';
    };
    window.addEventListener('dragover', guard);
    window.addEventListener('drop', guard);
    return () => { window.removeEventListener('dragover', guard); window.removeEventListener('drop', guard); };
  }, []);
}
