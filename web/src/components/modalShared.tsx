import { useEffect, useRef, type CSSProperties, type InputHTMLAttributes, type ReactNode } from 'react';
import { X } from 'lucide-react';

/** Bilingual picker: `const t = tr(ko); t('한국어', 'English')`. */
export const tr = (ko: boolean) => (k: string, e: string) => (ko ? k : e);

export const inputStyle: CSSProperties = {
  backgroundColor: 'var(--surface)',
  borderColor: 'var(--border-strong)',
  color: 'var(--ink)',
};
export const INPUT_CLS = 'mt-1 w-full rounded-lg border px-2.5 py-2 text-xs';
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

/** Calls `onClose` on Escape while `active`, unless `blocked()` returns true. */
export function useEscape(active: boolean, onClose: () => void, blocked?: () => boolean) {
  const close = useLatest(onClose);
  const block = useLatest(blocked);
  useEffect(() => {
    if (!active) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !block.current?.()) close.current();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [active, close, block]);
}

type Tone = 'danger' | 'ok' | 'warn' | 'muted';
const TONES: Record<Tone, CSSProperties> = {
  danger: { backgroundColor: 'var(--danger-bg)', borderColor: 'var(--danger-border)', color: 'var(--danger-ink)' },
  ok: { backgroundColor: 'var(--ok-bg)', borderColor: 'var(--border)', color: 'var(--ok-ink)' },
  warn: { backgroundColor: 'var(--warn-bg)', borderColor: 'var(--border)', color: 'var(--warn-ink)' },
  muted: { backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)', color: 'var(--ink-muted)' },
};

export function Notice({ tone, children, className = 'mt-3' }: { tone: Tone; children: ReactNode; className?: string }) {
  return (
    <div role={tone === 'danger' ? 'alert' : undefined} className={`${className} rounded-lg border px-3 py-2 text-xs`} style={TONES[tone]}>
      {children}
    </div>
  );
}

export function Pill({ tone, children }: { tone: Tone; children: ReactNode }) {
  return (
    <span className="rounded-full px-1.5 py-0.5 text-[10px] font-semibold" style={{ ...TONES[tone], borderColor: undefined }}>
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
  className = 'inline-flex items-center gap-0.5 rounded-lg p-0.5 text-[11px]',
}: {
  value: T;
  options: readonly { id: T; label: ReactNode }[];
  onChange: (v: T) => void;
  className?: string;
}) {
  return (
    <div className={className} style={{ backgroundColor: 'var(--surface-subtle)', border: '1px solid var(--border)' }}>
      {options.map((o) => (
        <button
          key={o.id}
          type="button"
          onClick={() => onChange(o.id)}
          className="rounded-md px-2.5 py-1 font-semibold transition cursor-pointer"
          style={value === o.id ? primaryStyle : { color: 'var(--ink-secondary)' }}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}

export function CloseButton({ onClick, label = 'Close' }: { onClick: () => void; label?: string }) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-label={label}
      className="rounded-md p-1 transition hover:opacity-70 cursor-pointer"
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
  className = 'max-h-[90vh] w-full max-w-lg overflow-y-auto rounded-2xl border p-5 shadow-xl',
  canClose,
}: {
  onClose: () => void;
  children: ReactNode;
  className?: string;
  canClose?: () => boolean;
}) {
  const pressed = useRef(false);
  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/45 p-4 backdrop-blur-[2px]"
      onMouseDown={(e) => {
        pressed.current = e.target === e.currentTarget;
      }}
      onClick={(e) => {
        if (pressed.current && e.target === e.currentTarget && (canClose?.() ?? true)) onClose();
        pressed.current = false;
      }}
    >
      <div role="dialog" aria-modal="true" className={className} style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}>
        {children}
      </div>
    </div>
  );
}
