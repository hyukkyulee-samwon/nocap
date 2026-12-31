import { memo, useLayoutEffect, useRef, useState } from 'react';

type Panel = 'diff' | 'side' | 'split';
const labels = {
  diff: ['Resize changes panel', '변경 내역 패널 너비 조절'],
  side: ['Resize side chat', '사이드 대화 너비 조절'],
  split: ['Resize split panes', '분할 창 너비 조절'],
};
const key = (panel: Panel) => 'nocap-sessions-' + panel + '-width';
const clamp = (n: number, min: number, max: number) => Math.max(min, Math.min(max, Math.round(n)));

// Docked panels leave enough room for the main composer. A narrow window uses an overlay.
export function panelSize(panel: Panel, total: number, available: number, preferred: number | null) {
  const split = panel === 'split', minimum = split ? 320 : panel === 'side' ? 300 : 280;
  const overlay = !split && (available < minimum + 320 || (panel === 'side' && total < 1024));
  const max = Math.max(0, Math.floor(overlay ? total - 24 : available - 320)), min = Math.min(minimum, max);
  const initial = split ? available / 2 : Math.min(440, total * (panel === 'side' ? 0.26 : 0.235));
  const width = clamp(preferred && Number.isFinite(preferred) && preferred > 0 ? preferred : initial, min, max);
  return { width, min, max, overlay };
}

export const RightPanelResize = memo(function RightPanelResize({ panel, ko }: { panel: Panel; ko: boolean }) {
  const ref = useRef<HTMLDivElement>(null);
  const [preferred, setPreferred] = useState<number | null>(() => {
    try { return Number(localStorage.getItem(key(panel))) || null; } catch { return null; }
  });
  const [space, setSpace] = useState({ total: 0, available: 0 });
  const [preview, setPreview] = useState<number | null>(null);
  const drag = useRef<{ pointer: number; x: number; width: number; latest: number } | null>(null);
  const { width, min, max, overlay } = panelSize(panel, space.total, space.available, preview ?? preferred);

  useLayoutEffect(() => {
    const host = ref.current!.parentElement!;
    const area = panel === 'split' ? host : host.closest<HTMLElement>('[data-session-workspace]') ?? host.parentElement!;
    const sidebar = panel === 'split' ? null : area.querySelector<HTMLElement>('[data-session-sidebar]');
    const measure = () => {
      const total = area.clientWidth, available = total - (sidebar?.offsetWidth ?? 0);
      setSpace(prev => prev.total === total && prev.available === available ? prev : { total, available });
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(area);
    if (sidebar) observer.observe(sidebar);
    return () => observer.disconnect();
  }, [panel]);

  // Update just the grid or drawer, without rerendering the conversation on each pointer move.
  useLayoutEffect(() => {
    const host = ref.current!.parentElement!;
    host.style.setProperty('--ws-right-size', width + 'px');
    host.toggleAttribute('data-panel-overlay', overlay);
    return () => { host.style.removeProperty('--ws-right-size'); host.removeAttribute('data-panel-overlay'); };
  }, [width, overlay]);

  function commit(next: number | null) {
    setPreferred(next);
    try {
      if (next === null) localStorage.removeItem(key(panel));
      else localStorage.setItem(key(panel), String(next));
    } catch { /* Still resizable when storage is unavailable. */ }
  }

  function finish(e: React.PointerEvent, save: boolean) {
    const d = drag.current;
    if (!d || d.pointer !== e.pointerId) return;
    drag.current = null;
    setPreview(null);
    if (save && d.latest !== d.width) commit(clamp(d.latest, min, max));
  }

  return <div ref={ref} role="separator" aria-orientation="vertical" tabIndex={0}
    aria-label={labels[panel][ko ? 1 : 0]} aria-valuenow={width} aria-valuemin={min} aria-valuemax={max}
    title={ko ? '드래그해서 너비 조절 · 더블클릭으로 초기화' : 'Drag to resize · double-click to reset'}
    className="ws-right-resize" data-dragging={preview !== null || undefined}
    onPointerDown={e => {
      if (e.button !== 0 || !e.isPrimary || drag.current) return;
      e.preventDefault();
      e.currentTarget.setPointerCapture(e.pointerId);
      drag.current = { pointer: e.pointerId, x: e.clientX, width, latest: width };
    }}
    onPointerMove={e => {
      const d = drag.current;
      if (!d || d.pointer !== e.pointerId) return;
      d.latest = clamp(d.width + d.x - e.clientX, min, max);
      setPreview(d.latest);
    }}
    onPointerUp={e => finish(e, true)} onPointerCancel={e => finish(e, false)} onLostPointerCapture={e => finish(e, false)}
    onDoubleClick={() => commit(null)}
    onKeyDown={e => {
      const step = e.shiftKey ? 64 : 16;
      switch (e.key) {
        case 'ArrowLeft': commit(Math.min(width + step, max)); break;
        case 'ArrowRight': commit(Math.max(width - step, min)); break;
        case 'Home': commit(min); break;
        case 'End': commit(max); break;
        case 'Enter': commit(null); break;
        default: return;
      }
      e.preventDefault(); e.stopPropagation();
    }}/>
});
