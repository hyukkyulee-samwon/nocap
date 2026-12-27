import { memo, useCallback, useEffect, useId, useMemo, useRef, useState, type CSSProperties, type KeyboardEvent as ReactKeyboardEvent, type HTMLAttributes, type ReactNode } from 'react';
import { Search, X } from 'lucide-react';
import type { Lang } from '../i18n';
import type { ProviderKind } from '../types';
import { trapTab, useEscape } from './modalShared';

const fillOverride = (color?: string): CSSProperties | undefined => (color ? ({ '--graph-fill': color } as CSSProperties) : undefined);

export type Tone = 'ok' | 'warn' | 'danger' | 'signal' | 'muted' | 'info';

export function ToneChip({ tone, className = '', children, ...props }: HTMLAttributes<HTMLSpanElement> & { tone: Tone }) {
  return (
    <span {...props} data-tone={tone} className={`te-chip inline-flex items-center gap-1 rounded-[4px] border px-1.5 py-px font-mono-num text-[11px] font-semibold ${className}`}>
      {children}
    </span>
  );
}

export function SegmentedControl<T extends string | number>({ ariaLabel, options, value, onChange, className = '' }: {
  ariaLabel: string; options: readonly { id: T; label: ReactNode; title?: string; disabled?: boolean }[];
  value: T; onChange: (id: T) => void; className?: string;
}) {
  return (
    <div role="group" aria-label={ariaLabel} className={`te-well inline-flex max-w-full flex-wrap gap-0.5 p-0.5 ${className}`}>
      {options.map(({ id, label, disabled, title }) => (
        <button key={id} type="button" aria-pressed={value === id} disabled={disabled} title={title}
          onClick={() => { if (value !== id) onChange(id); }}
          className={'inline-flex min-h-6 cursor-pointer items-center justify-center gap-1.5 rounded-[5px] border px-2 py-1 text-[11px] font-semibold disabled:cursor-not-allowed disabled:opacity-45 '
            + (value === id ? 'te-key-primary' : 'border-transparent text-(--ink-on-well) hover:bg-(--surface-hover)')}>
          {label}
        </button>
      ))}
    </div>
  );
}

const clampPct = (n: number) => Number.isFinite(n) ? Math.max(0, Math.min(100, n)) : 0;
const barHeight = (value: number, max: number) => value > 0 && max > 0 ? `max(1px, ${clampPct(value / max * 100)}%)` : '1px';

/** Discrete LED segmented telemetry gauge (`data-graph="led-meter"`). */
export const LedMeter = memo(function LedMeter({
  pct, pacePin = null, provider, color, segments = 20, height = 'md', glow = false, protectedPct = 0, paceTitle, className = '',
}: {
  pct: number | null; pacePin?: number | null; provider?: ProviderKind; color?: string;
  segments?: number; height?: 'sm' | 'md' | 'lg'; glow?: boolean; protectedPct?: number; paceTitle?: string; className?: string;
}) {
  const clamped = clampPct(pct ?? 0);
  const paceClamped = pacePin !== null ? clampPct(pacePin) : null;
  const hasDeficit = paceClamped !== null && clamped > 0 && clamped < paceClamped;
  const span = 100 / segments;
  const hCls = height === 'lg' ? 'h-3.5' : height === 'sm' ? 'h-2' : 'h-2.5';

  return (
    <div data-graph="led-meter" data-graph-provider={provider} style={fillOverride(color)} className={`relative w-full pt-1.5 ${className}`}>
      <div className="flex w-full items-center gap-[2.5px]">
        {Array.from({ length: segments }, (_, i) => {
          const s0 = i * span, s1 = s0 + span;
          const fill = pct !== null ? Math.max(0, Math.min(100, ((clamped - s0) / span) * 100)) : 0;
          const d0 = hasDeficit && paceClamped !== null ? Math.max(s0, clamped) : 0;
          const d1 = hasDeficit && paceClamped !== null ? Math.min(s1, paceClamped) : 0;
          const dW = d1 > d0 ? ((d1 - d0) / span) * 100 : 0;
          const borderColor = fill >= 99.5 ? 'transparent' : dW >= 99.5 ? 'var(--warn-border)' : 'var(--graph-border)';
          return (
            <span
              key={i}
              aria-hidden="true"
              className={`relative flex-1 overflow-hidden rounded-[2px] border bg-[var(--graph-track)] ${hCls}`}
              style={{ borderColor, boxShadow: glow && fill >= 99.5 ? '0 0 5px var(--graph-glow)' : undefined }}
            >
              {dW > 0 && (
                <span className="absolute inset-y-0 bg-[var(--warn-bg)]" style={{ left: `${((d0 - s0) / span) * 100}%`, width: `${dW}%`, boxShadow: 'inset 0 0 0 0.5px var(--warn-border)' }} />
              )}
              {fill > 0 && <span className="absolute inset-y-0 left-0 min-w-px bg-[var(--graph-fill)]" style={{ width: `${fill}%` }} />}
            </span>
          );
        })}
      </div>
      {protectedPct > 0 && (
        <span aria-hidden="true" className="te-protected-zone" style={{ width: `${clampPct(protectedPct)}%` }} />
      )}
      {paceClamped !== null && <span className="pace-pin" style={{ left: `${paceClamped}%`, top: '4px', bottom: '-2px' }} title={paceTitle} />}
    </div>
  );
});

const LED_TONE = { signal: 'var(--signal)', ok: 'var(--ok-ink)', warn: 'var(--warn-ink)', danger: 'var(--danger-ink)', idle: 'transparent' } as const;
export const HardwareLed = memo(function HardwareLed({
  tone = 'idle', size = 'sm', color, className = '',
}: { tone?: keyof typeof LED_TONE | 'custom'; size?: 'xs' | 'sm' | 'md'; color?: string; className?: string }) {
  const dim = size === 'md' ? 'h-2.5 w-2.5' : size === 'xs' ? 'h-1.5 w-1.5' : 'h-2 w-2';
  const style: CSSProperties = tone === 'idle'
    ? { border: '1.5px solid var(--ink-muted)' }
    : { backgroundColor: tone === 'custom' ? (color ?? 'var(--ink-muted)') : LED_TONE[tone], boxShadow: '0 0 0 1.5px color-mix(in srgb, var(--surface-subtle) 90%, transparent)' };
  return <span aria-hidden="true" className={`inline-block shrink-0 rounded-full ${dim} ${className}`} style={style} />;
});

export interface SpectrumBucket {
  key: string; axisLabel: string; fullLabel: string; value: number; valueText: string; subText?: string;
}

/** Recessed vertical VU spectrum bar chart (`data-graph="spectrum"`). */
export const SpectrumBarChart = memo(function SpectrumBarChart({
  title, buckets, maxLabel, midLabel, avgLabel, peakLabel, emptyLabel, provider,
}: {
  title: string; buckets: SpectrumBucket[]; maxLabel: string; midLabel: string;
  avgLabel?: string; peakLabel?: string; emptyLabel?: string; provider?: ProviderKind;
}) {
  const [activeIdx, setActiveIdx] = useState<number | null>(null);
  const { maxVal, peakIdx, tickIndices } = useMemo(() => {
    let max = 0, peak = -1;
    buckets.forEach((b, i) => { if (b.value > max) { max = b.value; peak = i; } });
    const n = buckets.length;
    const ticks = n <= 4 ? Array.from({ length: n }, (_, i) => i) : [...new Set([0, Math.floor((n - 1) * 0.33), Math.floor((n - 1) * 0.66), n - 1])];
    return { maxVal: max, peakIdx: peak, tickIndices: ticks };
  }, [buckets]);

  if (buckets.length === 0) {
    return emptyLabel ? <div className="te-well px-3 py-4 text-center font-mono-num text-[11px] text-[var(--ink-muted)]">{emptyLabel}</div> : null;
  }
  const shownIdx = activeIdx !== null && activeIdx < buckets.length ? activeIdx : buckets.length - 1;
  const shown = buckets[shownIdx];

  return (
    <div data-graph="spectrum" data-graph-provider={provider} className="te-well overflow-hidden p-3" onMouseLeave={() => setActiveIdx(null)}>
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-dashed border-[var(--border)] pb-2">
        <div className="flex flex-wrap items-center gap-2">
          <HardwareLed tone={activeIdx !== null ? 'signal' : 'ok'} size="xs" />
          <span className="te-label">{title}</span>
          {peakLabel && <span className="rounded-[3px] border border-[var(--border)] bg-[var(--surface)] px-1.5 py-0.2 font-mono-num text-[11px] font-semibold text-[var(--ink-secondary)]">PEAK {peakLabel}</span>}
          {avgLabel && <span className="font-mono-num text-[11px] text-[var(--ink-muted)]">AVG {avgLabel}</span>}
        </div>
        {shown && (
          <div className="flex items-center gap-2 font-mono-num text-[11px]" aria-live="polite">
            <span className="text-[var(--ink-muted)]">{shown.fullLabel}</span>
            <span className="font-bold text-[var(--ink)]">{shown.valueText}</span>
            {shown.subText && <span className="text-[11px] text-[var(--ink-secondary)]">{shown.subText}</span>}
          </div>
        )}
      </div>

      <div className="relative mt-2.5 flex gap-2.5">
        <div className="relative flex-1">
          <div className="pointer-events-none absolute inset-0 flex flex-col justify-between" aria-hidden="true">
            <div className="border-t border-dashed border-[var(--graph-grid)]" />
            <div className="border-t border-dashed border-[var(--graph-grid)] opacity-70" />
            <div className="border-t border-[var(--graph-axis)]" />
          </div>
          <div className="relative z-[1] flex h-[88px] items-end gap-[3px]" role="group" aria-label={title}>
            {buckets.map((b, i) => {
              const isSelected = activeIdx === i;
              const state = isSelected || (activeIdx === null && i === buckets.length - 1) ? 'active' : i === peakIdx && b.value > 0 ? 'peak' : 'normal';
              return (
                <button
                  key={b.key}
                  type="button"
                  onMouseEnter={() => setActiveIdx(i)}
                  onFocus={() => setActiveIdx(i)}
                  onBlur={() => setActiveIdx(cur => (cur === i ? null : cur))}
                  aria-label={`${b.fullLabel}: ${b.valueText}${b.subText ? ` (${b.subText})` : ''}`}
                  className="group relative flex h-full min-w-0 flex-1 cursor-pointer flex-col justify-end rounded-[3px] px-[1px] transition-colors"
                  style={{ backgroundColor: isSelected ? 'var(--graph-hover)' : 'transparent' }}
                >
                  <span aria-hidden="true" className="pointer-events-none absolute inset-x-[1px] inset-y-0 rounded-[2px] border border-[var(--graph-border)]/45 bg-[var(--surface)]/30" />
                  {b.value > 0 ? (
                    <span aria-hidden="true" data-state={state} className="te-spec-bar te-bar-v relative z-[1] w-full overflow-hidden rounded-t-[2px]" style={{ height: barHeight(b.value, maxVal) }} />
                  ) : (
                    <span aria-hidden="true" className="relative z-[1] h-px w-full rounded-full bg-[var(--graph-axis)] opacity-60" />
                  )}
                </button>
              );
            })}
          </div>
        </div>
        <div className="flex min-w-12 shrink-0 flex-col justify-between text-right font-mono-num text-[11px] leading-none text-[var(--ink-muted)]" aria-hidden="true">
          <span>{maxLabel}</span><span>{midLabel}</span><span>$0</span>
        </div>
      </div>

      <div className="mt-1.5 flex items-center justify-between pr-[54px] font-mono-num text-[11px] text-[var(--ink-muted)]" aria-hidden="true">
        {tickIndices.map(i => (
          <span key={buckets[i].key} className={i === shownIdx ? 'font-bold text-[var(--ink)]' : undefined}>{buckets[i].axisLabel}</span>
        ))}
      </div>
    </div>
  );
});

/** Compact 7-day vertical VU mini-spectrum for AccountCard (`data-graph="mini-spectrum"`). */
export const MiniSpectrumMeter = memo(function MiniSpectrumMeter({
  items, provider, color, defaultTag = '7D',
}: { items: { key: string; shortLabel: string; value: number; valueText: string }[]; provider?: ProviderKind; color?: string; defaultTag?: string }) {
  const [hovered, setHovered] = useState<number | null>(null);
  const maxVal = useMemo(() => Math.max(...items.map(i => i.value), 0), [items]);
  const shown = hovered !== null ? items[hovered] : items[items.length - 1];

  return (
    <div data-graph="mini-spectrum" data-graph-provider={provider} style={fillOverride(color)} className="te-well flex w-[132px] shrink-0 flex-col gap-1.5 px-2.5 py-2" onMouseLeave={() => setHovered(null)}>
      <div className="flex items-baseline justify-between gap-1 font-mono-num text-[11px] leading-none">
        <span className="font-bold tracking-wider text-[var(--ink-muted)]">{hovered !== null && shown ? shown.shortLabel : defaultTag}</span>
        <span className="truncate font-bold text-[var(--ink)]">{shown ? shown.valueText : '—'}</span>
      </div>
      <div className="relative flex h-7 items-end gap-[3px] border-b border-[var(--graph-axis)] pb-[2px]">
        {items.map((b, idx) => {
          const active = hovered === idx || (hovered === null && idx === items.length - 1);
          return (
            <button
              key={b.key}
              type="button"
              onMouseEnter={() => setHovered(idx)}
              onFocus={() => setHovered(idx)}
              onBlur={() => setHovered(cur => (cur === idx ? null : cur))}
              aria-label={`${b.shortLabel}: ${b.valueText}`}
              title={`${b.shortLabel}: ${b.valueText}`}
              className="relative flex h-full flex-1 cursor-pointer items-end rounded-[2px] bg-[var(--surface)]/45"
            >
              {b.value > 0 ? (
                <span
                  aria-hidden="true"
                  className="te-bar-v w-full rounded-t-[1.5px]"
                  style={{
                    height: barHeight(b.value, maxVal),
                    boxShadow: 'inset 0 1px var(--graph-fill)',
                    backgroundColor: active ? 'var(--graph-fill)' : 'color-mix(in srgb, var(--graph-fill) 45%, var(--surface))',
                  }}
                />
              ) : (
                <span aria-hidden="true" className="h-px w-full bg-[var(--graph-axis)] opacity-55" />
              )}
            </button>
          );
        })}
      </div>
    </div>
  );
});

/** Collapsed 14-bar sparkline strip for AnalyticsPanel header (`data-graph="collapsed-spectrum"`). */
export const CollapsedSpectrumStrip = memo(function CollapsedSpectrumStrip({
  items, maxValue,
}: { items: { key: string; value: number }[]; maxValue: number }) {
  return (
    <div data-graph="collapsed-spectrum" className="te-well hidden h-[30px] items-end gap-0.5 px-2 py-1.5 sm:flex" aria-hidden="true">
      {items.map((b, i) => {
        const latest = i === items.length - 1;
        return (
          <span
            key={b.key}
            className="w-1.5 rounded-[1.5px]"
            style={{
              height: barHeight(b.value, maxValue),
              backgroundColor: b.value <= 0 ? 'var(--graph-border)' : latest ? 'var(--graph-bar-active)' : 'var(--graph-bar)',
              opacity: b.value <= 0 ? 0.45 : latest ? 1 : 0.78,
            }}
          />
        );
      })}
    </div>
  );
});

/** Calibrated horizontal VU bar with 25/50/75% ruler ticks (`data-graph="vu-bar"`). */
export const HorizontalVuBar = memo(function HorizontalVuBar({
  pct, provider, color, height = 'sm',
}: { pct: number; provider?: ProviderKind; color?: string; height?: 'sm' | 'md' }) {
  const clamped = clampPct(pct);
  return (
    <div
      data-graph="vu-bar"
      data-graph-provider={provider}
      style={fillOverride(color)}
      className={`relative w-full overflow-hidden rounded-[3px] border border-[var(--graph-border)] bg-[var(--graph-track)] ${height === 'md' ? 'h-2.5' : 'h-2'}`}
      aria-hidden="true"
    >
      {clamped > 0 && (
        <div className="te-bar-h h-full min-w-px bg-[var(--graph-fill)]" style={{ width: `${clamped}%` }} />
      )}
      {[25, 50, 75].map(tick => <span key={tick} className="te-vu-tick" style={{ left: `${tick}%` }} />)}
    </div>
  );
});

export interface CommandItem {
  id: string; group: string; label: string; detail?: string; shortcut?: string;
  icon?: ReactNode; accent?: boolean; disabled?: boolean; onRun: () => void;
}

function filterCommandItems(items: CommandItem[], rawQuery: string): CommandItem[] {
  const q = rawQuery.trim().toLowerCase();
  return q
    ? items.filter(it => it.label.toLowerCase().includes(q) || (it.detail?.toLowerCase().includes(q) ?? false) || it.group.toLowerCase().includes(q))
    : items;
}

export function handlePaletteKeyDown(e: ReactKeyboardEvent<HTMLDivElement>) {
  if (e.nativeEvent.isComposing || e.keyCode === 229) return;
  trapTab(e);
}

/** Instant-open Teenage Engineering Command Deck (⌘K in every view). `searchItem` adds a last row for the typed text itself. */
export function CommandPalette({ open, lang, items, searchItem, onClose }: {
  open: boolean; lang: Lang; items: CommandItem[]; searchItem?: (query: string) => CommandItem | null; onClose: () => void;
}) {
  const [query, setQuery] = useState('');
  const [activeId, setActiveId] = useState<string | null>(null);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const optionRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const prevFocusRef = useRef<HTMLElement | null>(null);
  const listId = useId();

  // On the window, not the dialog: Escape has to work wherever the focus went.
  useEscape(open, onClose);

  useEffect(() => {
    if (!open) return;
    prevFocusRef.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    inputRef.current?.focus();
    return () => {
      setQuery('');
      setActiveId(null);
      // However it was closed (Esc, ⌘K, backdrop), typing goes on where it was, unless something else took the focus.
      const prev = prevFocusRef.current;
      prevFocusRef.current = null;
      if (prev?.isConnected && document.activeElement === document.body) prev.focus({ preventScroll: true });
    };
  }, [open]);

  const matches = useCallback((text: string) => {
    const found = filterCommandItems(items, text), extra = text.trim() ? searchItem?.(text.trim()) : null;
    return extra ? [...found, extra] : found;
  }, [items, searchItem]);
  const filtered = useMemo(() => matches(query), [matches, query]);
  const matchedIdx = activeId !== null ? filtered.findIndex(it => it.id === activeId) : -1;
  const safeIdx = filtered.length ? (matchedIdx >= 0 ? matchedIdx : 0) : -1;
  const resolvedId = safeIdx >= 0 ? filtered[safeIdx].id : null;

  useEffect(() => {
    if (open && activeId !== resolvedId) setActiveId(resolvedId);
  }, [open, activeId, resolvedId]);

  useEffect(() => { if (open && safeIdx >= 0) optionRefs.current[safeIdx]?.scrollIntoView({ block: 'nearest' }); }, [open, safeIdx]);

  const executeItem = useCallback((item: CommandItem) => {
    if (item.disabled) return;
    const prev = prevFocusRef.current;
    prevFocusRef.current = null;
    onClose();
    // Before the command runs: a dialog it opens hands the focus back to this element when it closes.
    if (prev?.isConnected) prev.focus({ preventScroll: true });
    item.onRun();
  }, [onClose]);

  const handleInputKeyDown = (e: ReactKeyboardEvent<HTMLInputElement>) => {
    if (e.nativeEvent.isComposing || e.keyCode === 229) return;
    if (e.key === 'ArrowDown') { e.preventDefault(); if (filtered.length) setActiveId(filtered[(safeIdx + 1) % filtered.length].id); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); if (filtered.length) setActiveId(filtered[(safeIdx - 1 + filtered.length) % filtered.length].id); }
    else if (e.key === 'Enter' && !e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey && safeIdx >= 0) {
      e.preventDefault();
      if (!e.repeat) executeItem(filtered[safeIdx]);
    }
  };

  if (!open) return null;
  const ko = lang === 'ko';
  const activeOptionId = safeIdx >= 0 ? `${listId}-opt-${filtered[safeIdx].id}` : undefined;

  return (
    <div className="fixed inset-0 z-50 flex items-start justify-center bg-black/50 px-4 pt-[min(4rem,10vh)] pb-2 backdrop-blur-[2px]" onMouseDown={e => { if (e.target === e.currentTarget) onClose(); }}>
      <div role="dialog" aria-modal="true" aria-label={ko ? '명령 팔레트' : 'Command Palette'} onKeyDown={handlePaletteKeyDown}
        onMouseDown={e => { if (e.target !== inputRef.current) e.preventDefault(); /* a click must not take the focus out of the search field */ }}
        className="te-modal-shell flex max-h-full w-full max-w-lg flex-col overflow-hidden">
        <div className="flex shrink-0 items-center gap-2.5 border-b border-[var(--border)] bg-[var(--surface-subtle)] px-3.5 py-2.5">
          <HardwareLed tone="signal" size="sm" />
          <Search className="h-3.5 w-3.5 shrink-0 text-[var(--ink-muted)]" aria-hidden />
          <input ref={inputRef} type="text" role="combobox" aria-autocomplete="list" aria-expanded="true" aria-controls={listId} aria-activedescendant={activeOptionId}
            aria-label={ko ? '명령 검색' : 'Search commands'} value={query}
            onChange={e => { const next = e.target.value; setQuery(next); setActiveId(matches(next)[0]?.id ?? null); }} onKeyDown={handleInputKeyDown}
            placeholder={ko ? '뷰 이동, 계정 전환, 설정, 볼트, 리캡 검색...' : 'Jump to view, switch account, settings, vault, recap...'}
            className="min-w-0 flex-1 bg-transparent text-xs text-[var(--ink)] outline-none placeholder:text-[var(--ink-muted)] focus-visible:outline-none" />
          <button type="button" onClick={onClose} aria-label={ko ? '닫기' : 'Close'}
            className="inline-flex cursor-pointer items-center gap-1 rounded border border-[var(--border-strong)] bg-[var(--surface)] px-1.5 py-0.5 font-mono-num text-[11px] text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)]">
            <span>ESC</span><X className="h-2.5 w-2.5" aria-hidden />
          </button>
        </div>

        <div id={listId} role="listbox" aria-label={ko ? '명령 목록' : 'Commands'} className="min-h-0 max-h-[360px] overflow-y-auto p-1.5">
          {filtered.length === 0 ? (
            <div className="py-8 text-center font-mono-num text-xs text-[var(--ink-muted)]">{ko ? '일치하는 명령이 없습니다.' : 'No matching commands.'}</div>
          ) : filtered.map((item, i) => {
            const active = i === safeIdx;
            return (
              <div key={item.id} role="presentation">
                {item.group !== (i > 0 ? filtered[i - 1].group : null) && <div className="te-label px-2.5 pb-1 pt-2 first:pt-1" aria-hidden="true">{item.group}</div>}
                <button
                  ref={el => { optionRefs.current[i] = el; }} id={`${listId}-opt-${item.id}`} role="option" aria-selected={active} aria-disabled={item.disabled || undefined}
                  type="button" disabled={item.disabled} tabIndex={-1} onMouseMove={() => { if (!active) setActiveId(item.id); /* not on enter: arrow keys scroll rows under a resting pointer */ }} onClick={() => executeItem(item)}
                  className={`flex w-full cursor-pointer items-center justify-between gap-3 rounded-[6px] px-2.5 py-2 text-left text-xs transition-colors disabled:cursor-not-allowed disabled:opacity-45 ${active ? 'bg-[var(--surface-hover)] text-[var(--ink)]' : 'bg-transparent text-[var(--ink-secondary)]'}`}
                >
                  <div className="flex min-w-0 items-center gap-2.5">
                    {item.icon && <span className="shrink-0" style={{ color: item.accent ? 'var(--signal)' : active ? 'var(--ink)' : 'var(--ink-muted)' }}>{item.icon}</span>}
                    <div className="min-w-0">
                      <div className="truncate font-semibold text-[var(--ink)]">{item.label}</div>
                      {item.detail && <div className="truncate font-mono-num text-[11px] text-[var(--ink-muted)]">{item.detail}</div>}
                    </div>
                  </div>
                  {item.shortcut && <kbd className="shrink-0 rounded border border-[var(--border-strong)] bg-[var(--surface-subtle)] px-1.5 py-0.5 font-mono-num text-[11px] font-semibold text-[var(--ink-secondary)]">{item.shortcut}</kbd>}
                </button>
              </div>
            );
          })}
        </div>

        <div className="flex items-center justify-between border-t border-dashed border-[var(--border)] bg-[var(--surface-subtle)] px-3.5 py-1.5 font-mono-num text-[11px] text-[var(--ink-muted)]">
          <span>{ko ? 'NOCAP // 명령 팔레트' : 'NOCAP // COMMAND DECK'}</span>
          <span>{ko ? '↑↓ 선택 · ↵ 실행 · ESC 닫기' : '↑↓ SELECT · ↵ RUN · ESC CLOSE'}</span>
        </div>
      </div>
    </div>
  );
}
