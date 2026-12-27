import { useLayoutEffect, useRef, useState, type CSSProperties, type InputHTMLAttributes, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { X } from 'lucide-react';
import { maskIdentity } from '../utils';
import { COMMIT_KEY_MS } from './studio/composerInput';

/** Bilingual picker: `const t = tr(ko); t('한국어', 'English')`. */
export const tr = (ko: boolean) => (k: string, e: string) => (ko ? k : e);

export function isSubmitEnter(e: React.KeyboardEvent) {
  return e.key === 'Enter' && !e.repeat && !e.nativeEvent.isComposing && e.keyCode !== 229;
}

export function preventRepeatedEnter(e: Pick<KeyboardEvent, 'key' | 'repeat' | 'preventDefault'>) {
  if (e.key === 'Enter' && e.repeat) e.preventDefault();
}

// Project names can contain spaces. Stop at a quote, line break or notification separator.
export const HOME_PATH_SRC = String.raw`/(?:Users|home)/(?:(?! [·—] )[^\r\n"')])+`;
export function notificationMasker(labels: (string | null | undefined)[], aliases?: Map<string, string>) {
  const names = [...new Set(labels)].filter((s): s is string => !!s?.trim()).sort((a, b) => b.length - a.length)
    .map(s => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'));
  const pattern = new RegExp([HOME_PATH_SRC, String.raw`[^\s@<>()\[\],;:"·—]+@[^\s@<>()\[\],;:"·—]+`, ...names].join('|'), 'gi');
  return (s: string) => s.replace(pattern, m => /^\/(?:Users|home)\//.test(m) ? '~/•••' : aliases ? aliases.get(m.toLowerCase()) ?? 'CH' : maskIdentity(m, true));
}

/** Chat and bot notifications read "<event> · <project or bot>" over a prompt, command or run summary. The Mac app hides the same parts. */
export function notificationPreview({ action, title, body }: { action?: string; title: string; body: string }, privacy: boolean, ko = false) {
  // Old alerts hard-coded 0% and may include names no longer in the account list.
  const service = title.match(/^(?:⚡ )?(?:OpenAI )?(Codex|Claude|Antigravity)\b/)?.[1];
  const prefix = service ? service + ' · ' : '';
  if (action === 'open_dashboard' && title.endsWith('0% 자동 페일오버 완료'))
    return { title: prefix + (ko ? '계정 자동 전환 완료' : 'Account switched automatically'), body: '' };
  if (action === 'open_dashboard' && /^(No backup account is available after checking quota\.|쿼터를 확인한 결과 전환할 수 있는 예비 계정이 없습니다\.)$/.test(body))
    return { title: prefix + (ko ? '전환할 다른 계정이 없습니다.' : 'No other account available.'), body: '' };
  if (action?.startsWith('switch_account:') && (privacy || title.endsWith('0% 한도 소진 · 수동 전환 가능')))
    return { title: prefix + (ko ? '계정 전환 제안' : 'Suggested account switch'), body: '' };
  if (privacy && action === 'open_account_switching')
    return { title, body: body.split('\n').slice(1).join('\n') };
  const hide = privacy && (action === 'open_session_chat' || action === 'open_sessions' || action?.startsWith('open_thread:')
    || action === 'open_bots' || action?.startsWith('bot_'));
  return hide ? { title: title.split(' · ', 1)[0], body: '' } : { title, body };
}

export const inputStyle: CSSProperties = {
  backgroundColor: 'var(--surface)',
  borderColor: 'var(--border-strong)',
  color: 'var(--ink)',
};
export const INPUT_CLS = 'mt-1 w-full rounded-[6px] border px-2.5 py-2 text-xs';
export const primaryStyle: CSSProperties = { backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' };

/** Parses a non-empty numeric string, clamped to `min`. Empty / invalid -> null. */
export const safeNum = (raw: string, min = 0): number | null => {
  if (!raw.trim()) return null;
  const n = parseFloat(raw);
  return Number.isFinite(n) ? Math.max(min, n) : null;
};
/** Parses a datetime-local string to ISO. Empty / invalid -> null. */
export const safeIso = (raw: string): string | null => {
  if (!raw.trim()) return null;
  const d = new Date(raw);
  return Number.isNaN(d.getTime()) ? null : d.toISOString();
};

/** Always-current ref to a value (stable identity for effects/listeners). */
export function useLatest<T>(value: T) {
  const ref = useRef(value);
  ref.current = value;
  return ref;
}

// Dispatch once per keystroke, including when the top dialog refuses dismissal.
const modalStack: (() => void)[] = [];
export const isModalOpen = () => modalStack.length > 0 || !!document.querySelector('dialog[open], [role="dialog"][aria-modal="true"]');

let compositionEndedAt = -Infinity;
function recordCompositionEnd() { compositionEndedAt = performance.now(); }

export function modalEscapeAction(e: Pick<KeyboardEvent, 'key' | 'defaultPrevented' | 'isComposing' | 'keyCode' | 'repeat'>, endedAt: number, now: number) {
  if (e.key !== 'Escape' || e.defaultPrevented) return 'ignore';
  if (now - endedAt < COMMIT_KEY_MS) return 'consume';
  if (e.isComposing || e.keyCode === 229) return 'ignore';
  return e.repeat ? 'consume' : 'dismiss';
}

export function useSearchEscape(query: string, clear: () => void, active = true) {
  const endedAt = useRef(-Infinity);
  return {
    onCompositionEnd: () => { endedAt.current = performance.now(); },
    onKeyDown(e: React.KeyboardEvent<HTMLInputElement>) {
      if (!active || e.key !== 'Escape' || e.defaultPrevented || isModalOpen()) return;
      const action = modalEscapeAction(e.nativeEvent, endedAt.current, performance.now());
      if (action === 'ignore') return;
      e.preventDefault();
      e.stopPropagation();
      if (action === 'dismiss') {
        if (query) clear();
        else e.currentTarget.blur();
      }
    },
  };
}

function dismissTop(e: KeyboardEvent) {
  const action = modalEscapeAction(e, compositionEndedAt, performance.now());
  if (action === 'ignore') return;
  if (document.querySelector('dialog[open]')) return; // Native dialogs handle cancel themselves.
  e.preventDefault();
  e.stopImmediatePropagation();
  if (action === 'dismiss') modalStack.at(-1)?.();
}

export function useEscape(active: boolean, onClose: () => void, blocked?: () => boolean) {
  const close = useLatest(onClose);
  const block = useLatest(blocked);
  useLayoutEffect(() => {
    if (!active) return;
    const dismiss = () => { if (!block.current?.()) close.current(); };
    if (!modalStack.length) {
      window.addEventListener('compositionend', recordCompositionEnd, true);
      window.addEventListener('keydown', dismissTop, true);
    }
    modalStack.push(dismiss);
    return () => {
      modalStack.splice(modalStack.indexOf(dismiss), 1);
      if (!modalStack.length) {
        window.removeEventListener('compositionend', recordCompositionEnd, true);
        window.removeEventListener('keydown', dismissTop, true);
        compositionEndedAt = -Infinity;
      }
    };
  }, [active, close, block]);
}

export const modalHeader = 'flex shrink-0 items-center gap-2 border-b border-dashed border-[var(--border)] px-5 py-3.5';
export const modalBody = 'min-h-0 flex-1 overflow-y-auto overscroll-contain px-5 py-4';
export const modalWell = 'rounded-[7px] border border-[var(--border)] bg-[var(--surface-subtle)]';

type Tone = 'danger' | 'ok' | 'warn' | 'muted';

export function Notice({ tone, children, className = 'mt-3' }: { tone: Tone; children: ReactNode; className?: string }) {
  return (
    <div role={tone === 'danger' ? 'alert' : undefined} data-tone={tone} className={`te-chip ${className} rounded-[7px] border px-3 py-2 text-xs`}>
      {children}
    </div>
  );
}

export function Pill({ tone, children }: { tone: Tone; children: ReactNode }) {
  return (
    <span data-tone={tone} className="te-chip rounded-[4px] px-1.5 py-0.5 font-mono-num text-[10px] font-semibold">
      {children}
    </span>
  );
}

/** Labelled form field. */
export function Field({ label, children, className }: { label: ReactNode; children: ReactNode; className?: string }) {
  return (
    <label className={`block ${className ?? ''}`}>
      <span className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>{label}</span>
      {children}
    </label>
  );
}

type InputProps = Omit<InputHTMLAttributes<HTMLInputElement>, 'onChange' | 'value'> & {
  ref?: React.Ref<HTMLInputElement>;
  value: string;
  onChange: (v: string) => void;
};
export function Input({ value, onChange, className = INPUT_CLS, style, ...rest }: InputProps) {
  return <input {...rest} value={value} onChange={(e) => onChange(e.target.value)} className={className} style={{ ...inputStyle, ...style }} />;
}

/** Labelled input in one line: <LabeledInput label=".." value onChange type .. /> */
export function LabeledInput({ label, ...rest }: InputProps & { label: ReactNode }) {
  return (
    <Field label={label}>
      <Input {...rest} />
    </Field>
  );
}

export function CurrencySelect({ value, onChange }: { value: string; onChange: (v: string) => void }) {
  return (
    <select value={value} onChange={(e) => onChange(e.target.value)} className={INPUT_CLS} style={inputStyle}>
      <option value="USD">USD ($)</option>
      <option value="KRW">KRW (₩)</option>
    </select>
  );
}

/** Two-or-more option segmented toggle. */
export function Segmented<T extends string>({
  value,
  options,
  onChange,
  ariaLabel,
  className = 'te-well inline-flex items-center gap-0.5 p-0.5 text-[11px]',
}: {
  value: T;
  options: readonly { id: T; label: ReactNode }[];
  onChange: (v: T) => void;
  ariaLabel?: string;
  className?: string;
}) {
  return (
    <div role={ariaLabel ? 'group' : undefined} aria-label={ariaLabel} className={className}>
      {options.map((o) => (
        <button
          key={o.id}
          type="button"
          aria-pressed={value === o.id}
          onClick={() => onChange(o.id)}
          className={`rounded-[5px] px-2.5 py-1 font-semibold cursor-pointer ${value === o.id ? 'te-key-primary' : 'text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]'}`}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}

export function CloseButton({ onClick, label = 'Close', disabled }: { onClick: () => void; label?: string; disabled?: boolean }) {
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={disabled}
      aria-label={label}
      title={label + ' · Esc'}
      className="te-key inline-flex size-7 shrink-0 cursor-pointer items-center justify-center rounded-[5px] disabled:cursor-default disabled:opacity-40"
      style={{ color: 'var(--ink-muted)' }}
    >
      <X className="h-4 w-4" />
    </button>
  );
}

export function tabNeighbor<T>(controls: readonly T[], target: T, backwards: boolean): T | undefined {
  const index = controls.indexOf(target);
  return backwards ? controls[index - 1] ?? controls.at(-1) : controls[index + 1] ?? controls[0];
}

export function trapTab(e: React.KeyboardEvent<HTMLElement>) {
  if (e.key !== 'Tab' || e.defaultPrevented) return;
  const dialog = e.currentTarget, target = e.target as HTMLElement;
  if (!dialog.contains(target)) return;
  const controls = Array.from(dialog.querySelectorAll<HTMLElement>('a[href], button, input, textarea, select, [tabindex]'))
    .filter(el => el.tabIndex >= 0 && !el.matches(':disabled') && el.getClientRects().length);
  const first = controls[0], last = controls.at(-1), next = tabNeighbor(controls, target, e.shiftKey);
  if (!first || (e.shiftKey ? target === first || target === dialog : target === last)) {
    e.preventDefault();
    next?.focus();
    return;
  }
  // WebKit skips buttons unless macOS Keyboard navigation is on, so Tab can leave from any control.
  setTimeout(() => {
    if (dialog.isConnected && !dialog.contains(document.activeElement)) next?.focus();
  }, 0);
}

export function dialogReturnTarget(dialog: HTMLElement, previous: HTMLElement | null) {
  const { activeElement, body } = dialog.ownerDocument;
  return previous?.isConnected && (activeElement === body || dialog.contains(activeElement)) ? previous : null;
}

export function focusDialog(el: HTMLElement, previous: Element | null = document.activeElement) {
  // The opener is gone when its dialog closed in the same commit. That dialog has handed the focus back by now.
  if (!previous?.isConnected) previous = document.activeElement;
  if (!el.contains(document.activeElement)) (el.querySelector<HTMLElement>('[data-autofocus]') ?? el).focus({ preventScroll: true });
  return () => {
    if (previous instanceof HTMLElement) dialogReturnTarget(el, previous)?.focus({ preventScroll: true });
  };
}

/**
 * Backdrop + dialog card. Backdrop click closes only when the press also started
 * on the backdrop (so text-selection drags out of inputs never dismiss the modal).
 */
export function ModalShell({
  onClose,
  children,
  className = 'max-w-lg overflow-y-auto p-5 [&>:first-child]:sticky [&>:first-child]:-top-5 [&>:first-child]:z-10 [&>:first-child]:bg-[var(--surface)]',
  label, labelledBy, framed = false,
  canClose,
}: {
  onClose: () => void;
  children: ReactNode;
  className?: string;
  canClose?: () => boolean;
  label?: string;
  labelledBy?: string;
  framed?: boolean;
}) {
  const pressed = useRef(false);
  const dialog = useRef<HTMLDivElement>(null);
  // Capture before React commits any autoFocus controls inside the dialog.
  const [previous] = useState(() => typeof document === 'undefined' ? null : document.activeElement);
  useLayoutEffect(() => {
    if (dialog.current) return focusDialog(dialog.current, previous);
  }, [previous]);
  const shell = framed ? 'flex flex-col overflow-hidden' : '';
  const overlay = (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center overflow-hidden overscroll-contain bg-black/50 p-4 backdrop-blur-[2px]"
      onMouseDown={(e) => {
        pressed.current = e.target === e.currentTarget;
      }}
      onClick={(e) => {
        if (pressed.current && e.target === e.currentTarget && (canClose?.() ?? true)) onClose();
        pressed.current = false;
      }}
    >
      <div ref={dialog} tabIndex={-1} role="dialog" aria-modal="true" aria-label={label} aria-labelledby={labelledBy}
        onKeyDown={trapTab}
        className={`max-h-[min(90dvh,calc(100vh-2rem))] w-full rounded-[10px] border text-[var(--ink)] shadow-2xl outline-none ${shell} ${className}`} style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border-strong)' }}>
        {children}
      </div>
    </div>
  );
  return typeof document === 'undefined' ? overlay : createPortal(overlay, document.body);
}
