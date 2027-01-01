import { useEffect, useRef, useState, type KeyboardEvent, type MouseEvent } from 'react';
import { BrokenImage, ImageLightbox } from './ImageLightbox';

interface ImageProps {
  src: string;
  alt?: string;
  title?: string;
  ko?: boolean;
  className?: string;
}

interface LocalImageProps extends ImageProps {
  codexSessionId?: string;
  threadId?: string;
  viewId?: string;
}

// This is only a routing check. The Mac verifies the file and its conversation scope.
export function isLocalPreview(src: string): boolean {
  const path = src.replace(/^file:\/\//, '');
  return /^\/(?![\/\\]|api\/|assets\/)/.test(path) && /\.(?:png|jpe?g|webp|gif)$/i.test(path);
}

export function LocalImagePreview(props: LocalImageProps) {
  const { src, codexSessionId, threadId, viewId } = props;
  if (!isLocalPreview(src)) return <BrokenImage name={props.alt} ko={!!props.ko} attachment={false} />;
  return <Preview key={JSON.stringify([src, codexSessionId, threadId, viewId])} {...props} local />;
}

// Keep the external-image consent gate and attachment URLs separate from local tool paths.
export function MarkdownImage(props: ImageProps) {
  return isLocalPreview(props.src) ? <LocalImagePreview {...props} /> : <Preview key={props.src} {...props} />;
}

function Preview({ src: source, alt = '', title, ko = false, className = '', local, codexSessionId, threadId, viewId }: LocalImageProps & { local?: boolean }) {
  const [loaded, setLoaded] = useState(false), [failed, setFailed] = useState(false), [zoomed, setZoomed] = useState(false);
  const [preview, setPreview] = useState<string>();
  const [visible, setVisible] = useState(false);
  const container = useRef<HTMLSpanElement>(null);
  const [height, setHeight] = useState(96);

  // Defer the POST itself. Unload distant blobs without collapsing the transcript
  // or revoking an image currently open in the lightbox.
  useEffect(() => {
    const element = container.current;
    if (!element || failed) return;
    if (typeof IntersectionObserver === 'undefined') { setVisible(true); return; }
    const observer = new IntersectionObserver(entries => {
      const entry = entries[entries.length - 1];
      if (!entry.isIntersecting && entry.boundingClientRect.height) setHeight(entry.boundingClientRect.height);
      setVisible(entry.isIntersecting);
    }, { rootMargin: '320px 0px' });
    observer.observe(element);
    return () => observer.disconnect();
  }, [failed]);

  const load = local && !failed && (visible || zoomed);
  useEffect(() => {
    if (!local) return;
    if (!load) { setPreview(undefined); return; }
    const controller = new AbortController();
    let url: string | undefined;
    void fetch('/api/harness/preview-image', {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ src: source, codex_session_id: codexSessionId, thread_id: threadId, view_id: viewId }),
      signal: controller.signal, redirect: 'error',
    }).then(async res => {
      if (!res.ok || !res.headers.get('content-type')?.startsWith('image/')) throw Error('image_unavailable');
      const blob = await res.blob();
      if (!controller.signal.aborted) {
        url = URL.createObjectURL(blob);
        setPreview(url);
      }
    }).catch(() => { if (!controller.signal.aborted) setFailed(true); });
    return () => { controller.abort(); if (url) URL.revokeObjectURL(url); };
  }, [local, load, source, codexSessionId, threadId, viewId]);

  if (failed) {
    const unavailable = <BrokenImage name={alt || undefined} ko={ko} attachment={false} className="min-w-0" />;
    if (!local) return unavailable;
    return <span className="inline-flex max-w-full items-center gap-2">
      {unavailable}
      <button type="button" className="shrink-0 rounded-md border border-[var(--border)] px-2 py-1.5 text-xs text-[var(--ink-secondary)] hover:bg-[var(--surface-hover)]"
        onClick={e => { e.preventDefault(); e.stopPropagation(); setFailed(false); }}>
        {ko ? '다시 시도' : 'Retry'}
      </button>
    </span>;
  }
  const src = local ? preview : source;
  const remote = !local && /^[\x00-\x20]*(?:https?:|[/\\]{2})/i.test(source.replace(/[\t\r\n]/g, ''));
  if (remote && !loaded) {
    return (
      <button type="button" className="rounded border border-[var(--border)] px-2 py-1 text-[var(--ink-secondary)]"
        onClick={e => { e.preventDefault(); e.stopPropagation(); setLoaded(true); }}>
        {ko ? '외부 이미지 불러오기' : 'Load external image'}{alt && ` · ${alt}`}
      </button>
    );
  }
  // An image inside a link keeps acting as that link.
  const open = (e: MouseEvent<HTMLImageElement> | KeyboardEvent<HTMLImageElement>) => {
    if (e.currentTarget.closest('a')) return;
    e.preventDefault(); e.stopPropagation(); setZoomed(true);
  };
  const image = src && (
    <>
      <img src={src} alt={alt} title={title} referrerPolicy="no-referrer" decoding="async" role="button" tabIndex={0} className={`cursor-zoom-in ${className}`}
        aria-label={`${alt ? `${alt} · ` : ''}${ko ? '클릭하여 확대' : 'Click to expand'}`}
        onClick={open} onKeyDown={e => { if (e.key === 'Enter' || e.key === ' ') open(e); }} onError={() => { setZoomed(false); setFailed(true); }} />
      {zoomed && <ImageLightbox items={[{ src, name: alt || title || (ko ? '이미지' : 'Image') }]} ko={ko} onClose={() => setZoomed(false)} />}
    </>
  );
  if (!local) return image;
  return (
    <span ref={container} className="block min-w-0 max-w-full">
      {image || <span aria-busy="true" className="block truncate text-xs text-[var(--ink-muted)]" style={{ height }}>{alt}</span>}
    </span>
  );
}
