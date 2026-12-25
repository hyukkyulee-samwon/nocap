import { useEffect, useLayoutEffect, useRef, useState, type MouseEvent as ReactMouseEvent } from 'react';
import { createPortal } from 'react-dom';
import { ChevronLeft, ChevronRight, Download, ExternalLink, Image as ImageIcon, X } from 'lucide-react';
import { useEscape, useLatest } from './modalShared';

export interface LightboxItem { src: string; name: string }

const btn = 'inline-flex h-8 cursor-pointer items-center justify-center gap-1.5 rounded-md bg-white/15 text-xs font-medium text-white transition-colors hover:bg-white/25';
const isForeign = (src: string) => {
  try { const u = new URL(src, location.href); return /^https?:$/.test(u.protocol) && u.origin !== location.origin; } catch { return true; }
};

/** Shown in place of the browser's broken-image icon. */
export function BrokenImage({ name, ko, attachment = true, className = '' }: { name?: string; ko: boolean; attachment?: boolean; className?: string }) {
  return <span role="img" aria-label={`${name ? `${name} · ` : ''}${ko ? '이미지를 불러올 수 없음' : 'Image unavailable'}`}
    className={`inline-flex max-w-[260px] items-center gap-2 rounded-lg border border-dashed border-[var(--border-strong)] bg-[var(--surface-subtle)] px-3 py-2 text-left text-[11.5px] text-[var(--ink-secondary)] ${className}`}>
    <ImageIcon size={16} aria-hidden="true" className="shrink-0 opacity-70"/>
    <span className="min-w-0">
      {name && <span className="block truncate font-medium text-[var(--ink)]" title={name}>{name}</span>}
      <span className="block text-[11px] text-[var(--ink-muted)]">{attachment ? (ko ? '첨부 이미지를 불러올 수 없음 (만료됨)' : 'Attachment expired or unavailable') : (ko ? '이미지를 불러올 수 없음' : 'Image unavailable')}</span>
    </span>
  </span>;
}

export function ImageLightbox({ items, initialIndex = 0, ko, onClose }: { items: readonly LightboxItem[]; initialIndex?: number; ko: boolean; onClose: () => void }) {
  const [index, setIndex] = useState(initialIndex), [failed, setFailed] = useState<string | null>(null);
  // `width` is the doubled fit-to-screen width; `x`/`y` are where in the image (0–1) to centre the zoomed view.
  const [zoom, setZoom] = useState<{ width: number; x: number; y: number } | null>(null);
  const root = useRef<HTMLDivElement>(null), frame = useRef<HTMLDivElement>(null), image = useRef<HTMLImageElement>(null);
  const count = items.length, at = Math.min(index, count - 1), item = items[at];

  // Shares the modal stack: Esc closes only this preview, never the panel or dialog under it.
  useEscape(true, onClose);
  const step = (delta: number) => { if (count > 1) { setZoom(null); setFailed(null); setIndex((at + delta + count) % count); } };
  const latestStep = useLatest(step);
  useEffect(() => {
    if (count < 2) return;
    const onKey = (e: KeyboardEvent) => {
      if ((e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') || e.metaKey || e.ctrlKey || e.altKey || e.shiftKey) return;
      e.preventDefault(); e.stopPropagation();
      latestStep.current(e.key === 'ArrowLeft' ? -1 : 1);
    };
    window.addEventListener('keydown', onKey, true);
    return () => window.removeEventListener('keydown', onKey, true);
  }, [count, latestStep]);
  useEffect(() => {
    const previous = document.activeElement;
    root.current?.focus({ preventScroll: true });
    return () => { if (previous instanceof HTMLElement && previous.isConnected) previous.focus({ preventScroll: true }); };
  }, []);
  useLayoutEffect(() => {
    const el = frame.current;
    if (!zoom || !el) return;
    el.scrollLeft = zoom.x * el.scrollWidth - el.clientWidth / 2;
    el.scrollTop = zoom.y * el.scrollHeight - el.clientHeight / 2;
  }, [zoom]);

  if (!item) return null;
  const toggleZoom = (e?: ReactMouseEvent) => {
    const el = image.current;
    if (zoom || !el) { setZoom(null); return; }
    const box = el.getBoundingClientRect();
    if (!box.width || !box.height) return;
    setZoom({ width: box.width * 2, x: e ? (e.clientX - box.left) / box.width : 0.5, y: e ? (e.clientY - box.top) / box.height : 0.5 });
  };
  const foreign = isForeign(item.src), broken = failed === item.src, label = item.name || (ko ? '이미지' : 'Image');
  const nav = (delta: number, text: string) => <button type="button" onClick={e => { e.stopPropagation(); step(delta); }} aria-label={text} title={text}
    className={`${btn} absolute top-1/2 z-10 size-10 -translate-y-1/2 ${delta < 0 ? 'left-3' : 'right-3'}`}>{delta < 0 ? <ChevronLeft size={20} aria-hidden="true"/> : <ChevronRight size={20} aria-hidden="true"/>}</button>;

  return createPortal(
    <div ref={root} role="dialog" aria-modal="true" aria-label={label} tabIndex={-1} onClick={e => { e.stopPropagation(); onClose(); }}
      className="fixed inset-0 z-[80] flex flex-col items-center justify-center gap-3 bg-black/85 p-4 outline-none backdrop-blur-sm">
      <div className="flex w-full max-w-5xl items-center justify-between gap-2 text-white" onClick={e => e.stopPropagation()}>
        <span className="min-w-0 truncate text-xs font-medium text-white/90">{label}{count > 1 && <span className="ml-2 font-mono-num text-white/60">{at + 1} / {count}</span>}</span>
        <div className="flex shrink-0 items-center gap-1.5">
          <button type="button" disabled={broken} aria-pressed={!!zoom} onClick={() => toggleZoom()} title={ko ? '1배 / 2배 확대 전환' : 'Toggle 1x / 2x zoom'} aria-label={ko ? '2배 확대' : '2x zoom'}
            className={`${btn} px-2.5 font-mono-num disabled:opacity-40`}>{zoom ? '2x' : '1x'}</button>
          <a href={item.src} {...(foreign ? { target: '_blank', rel: 'noreferrer' } : { download: label })} className={`${btn} px-2.5`}>
            {foreign ? <ExternalLink size={13} aria-hidden="true"/> : <Download size={13} aria-hidden="true"/>}{foreign ? (ko ? '열기' : 'Open') : (ko ? '다운로드' : 'Download')}
          </a>
          <button type="button" onClick={onClose} aria-label={ko ? '미리보기 닫기' : 'Close preview'} className={`${btn} size-8`}><X size={16} aria-hidden="true"/></button>
        </div>
      </div>
      {broken ? <span onClick={e => e.stopPropagation()}><BrokenImage name={label} ko={ko}/></span>
        : <div ref={frame} onClick={e => e.stopPropagation()} className={`max-h-[82vh] max-w-[92vw] rounded-lg shadow-2xl ${zoom ? 'overflow-auto overscroll-contain' : 'overflow-hidden'}`}>
          <img ref={image} key={item.src} src={item.src} alt={label} referrerPolicy={foreign ? 'no-referrer' : undefined} draggable={false}
            onClick={toggleZoom} onError={() => { setZoom(null); setFailed(item.src); }}
            style={zoom ? { width: zoom.width, maxWidth: 'none' } : undefined}
            className={zoom ? 'block cursor-zoom-out' : 'block max-h-[82vh] max-w-[92vw] cursor-zoom-in object-contain'}/>
        </div>}
      {count > 1 && <>{nav(-1, ko ? '이전 이미지' : 'Previous image')}{nav(1, ko ? '다음 이미지' : 'Next image')}</>}
    </div>,
    document.body,
  );
}
