import { useLayoutEffect, useRef, useState, type CSSProperties, type InputHTMLAttributes, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { X } from 'lucide-react';

/** Bilingual picker: `const t = tr(ko); t('한국어', 'English')`. */
export const tr = (ko: boolean) => (k: string, e: string) => (ko ? k : e);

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

function dismissTop(e: KeyboardEvent) {
  if (e.key !== 'Escape' || e.isComposing || e.keyCode === 229 || e.defaultPrevented) return;
  if (document.querySelector('dialog[open]')) return; // Native dialogs handle cancel themselves.
  e.preventDefault();
  e.stopImmediatePropagation();
  if (!e.repeat) modalStack.at(-1)?.();
}

export function useEscape(active: boolean, onClose: () => void, blocked?: () => boolean) {
  const close = useLatest(onClose);
  const block = useLatest(blocked);
  useLayoutEffect(() => {
    if (!active) return;
    const dismiss = () => { if (!block.current?.()) close.current(); };
    if (!modalStack.length) window.addEventListener('keydown', dismissTop, true);
    modalStack.push(dismiss);
    return () => {
      modalStack.splice(modalStack.indexOf(dismiss), 1);
      if (!modalStack.length) window.removeEventListener('keydown', dismissTop, true);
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
    const el = dialog.current;
    if (!el) return;
    if (!el.contains(document.activeElement)) (el.querySelector<HTMLElement>('[data-autofocus]') ?? el).focus({ preventScroll: true });
    return () => {
      if (previous instanceof HTMLElement && previous.isConnected && (el.contains(document.activeElement) || document.activeElement === document.body)) {
        previous.focus({ preventScroll: true });
      }
    };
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
        onKeyDown={e => {
          if (e.key !== 'Tab' || e.defaultPrevented) return;
          const controls = Array.from(e.currentTarget.querySelectorAll<HTMLElement>('a[href], button, input, textarea, select, [tabindex]'))
            .filter(el => el.tabIndex >= 0 && !el.matches(':disabled') && el.getClientRects().length);
          const first = controls[0], last = controls.at(-1);
          if (!first || (e.shiftKey ? e.target === first || e.target === e.currentTarget : e.target === last)) {
            e.preventDefault();
            (e.shiftKey ? last : first)?.focus();
          }
        }}
        className={`max-h-[min(90dvh,calc(100vh-2rem))] w-full rounded-[10px] border text-[var(--ink)] shadow-2xl outline-none ${shell} ${className}`} style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border-strong)' }}>
        {children}
      </div>
    </div>
  );
  return typeof document === 'undefined' ? overlay : createPortal(overlay, document.body);
}
