import { Fragment, memo, useEffect, useMemo, useRef, useState, useSyncExternalStore, type ComponentProps, type KeyboardEvent, type MouseEvent, type ReactNode } from 'react';
import ReactMarkdown, { type Components } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { Check, Copy } from 'lucide-react';
import { BrokenImage, ImageLightbox } from './ImageLightbox';

interface Props { text: string; compact?: boolean; ko?: boolean }

const REMARK_PLUGINS = [remarkGfm];
const langListeners = new Set<() => void>();
let langObserver: MutationObserver | null = null;
function subscribeLang(listener: () => void) {
  langListeners.add(listener);
  if (!langObserver) {
    langObserver = new MutationObserver(() => langListeners.forEach(fn => fn()));
    langObserver.observe(document.documentElement, { attributes: true, attributeFilter: ['lang'] });
  }
  return () => {
    langListeners.delete(listener);
    if (!langListeners.size) { langObserver?.disconnect(); langObserver = null; }
  };
}
const documentIsKorean = () => document.documentElement.lang.toLowerCase().startsWith('ko');

function CodeBlock({ className, children, ko }: { className?: string; children?: ReactNode; ko: boolean }) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);
  const lang = /language-([\w-]+)/.exec(className || '')?.[1] || '';
  const codeText = String(children ?? '').replace(/\n$/, '');

  useEffect(() => () => { if (timerRef.current !== null) window.clearTimeout(timerRef.current); }, []);

  const handleCopy = () => {
    navigator.clipboard.writeText(codeText).then(() => {
      setCopied(true);
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
      timerRef.current = window.setTimeout(() => setCopied(false), 1500);
    }).catch(() => {});
  };

  return (
    <div className="my-2.5 overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--surface)]">
      <div className="flex items-center justify-between border-b border-[var(--border)] bg-[var(--surface-subtle)] px-3 py-1.5 font-mono-num text-[10px] text-[var(--ink-muted)]">
        <span>{lang || 'code'}</span>
        <button type="button" onClick={handleCopy} className="inline-flex cursor-pointer items-center gap-1 rounded px-1.5 py-0.5 text-[var(--ink-secondary)] transition hover:opacity-80">
          {copied ? <Check className="h-3 w-3" /> : <Copy className="h-3 w-3" />}
          <span>{copied ? (ko ? '복사됨' : 'Copied') : (ko ? '복사' : 'Copy')}</span>
        </button>
      </div>
      <pre className="overflow-x-auto p-3 font-mono-num text-[length:max(11.5px,0.88em)] leading-relaxed">
        <code>{codeText}</code>
      </pre>
    </div>
  );
}

function MarkdownImage({ src, alt = '', title, ko }: { src: string; alt?: string; title?: string; ko: boolean }) {
  const [loaded, setLoaded] = useState(false), [failed, setFailed] = useState(false), [zoomed, setZoomed] = useState(false);
  const remote = /^[\x00-\x20]*(?:https?:|[/\\]{2})/i.test(src.replace(/[\t\r\n]/g, ''));
  if (remote && !loaded) {
    return (
      <button type="button" className="rounded border border-[var(--border)] px-2 py-1 text-[var(--ink-secondary)]"
        onClick={e => { e.preventDefault(); e.stopPropagation(); setLoaded(true); }}>
        {ko ? '외부 이미지 불러오기' : 'Load external image'}{alt && ` · ${alt}`}
      </button>
    );
  }
  if (failed) return <BrokenImage name={alt || undefined} ko={ko} attachment={false} />;
  // An image inside a link keeps acting as that link.
  const open = (e: MouseEvent<HTMLImageElement> | KeyboardEvent<HTMLImageElement>) => {
    if (e.currentTarget.closest('a')) return;
    e.preventDefault(); e.stopPropagation(); setZoomed(true);
  };
  return (
    <>
      <img src={src} alt={alt} title={title} referrerPolicy="no-referrer" role="button" tabIndex={0} className="cursor-zoom-in"
        aria-label={`${alt ? `${alt} · ` : ''}${ko ? '클릭하여 확대' : 'Click to expand'}`}
        onClick={open} onKeyDown={e => { if (e.key === 'Enter' || e.key === ' ') open(e); }} onError={() => { setZoomed(false); setFailed(true); }} />
      {zoomed && <ImageLightbox items={[{ src, name: alt || title || (ko ? '이미지' : 'Image') }]} ko={ko} onClose={() => setZoomed(false)} />}
    </>
  );
}

const MIN_CHUNK = 1000;
const BLOCK_START = /^(?:\p{L}|#{1,6} )/u;

// Splits only where an unindented block after a blank line must begin a new top-level block,
// so finished chunks keep their parsed output while the tail streams.
function splitBlocks(text: string): string[] {
  if (text.length <= MIN_CHUNK || text.includes(']:') || text.includes('\r')) return [text];
  const chunks: string[] = [];
  let start = 0, blank = false, fence = '';
  for (let pos = 0; pos < text.length;) {
    const nl = text.indexOf('\n', pos), end = nl < 0 ? text.length : nl, line = text.slice(pos, end);
    if (fence) {
      const close = /^ {0,3}(`{3,}|~{3,})[ \t]*$/.exec(line)?.[1];
      if (close && close[0] === fence[0] && close.length >= fence.length) fence = '';
      blank = false;
    } else {
      if (/^ {0,3}<|^ {1,3}(?:`{3}|~{3})/.test(line)) break;
      const open = /^(?:(`{3,})[^`]*|(~{3,}).*)$/.exec(line);
      if (open) fence = open[1] ?? open[2];
      else if (blank && pos - start >= MIN_CHUNK && BLOCK_START.test(line)) { chunks.push(text.slice(start, pos)); start = pos; }
      blank = /^[ \t]*$/.test(line);
    }
    pos = end + 1;
  }
  chunks.push(text.slice(start));
  return chunks;
}

const MarkdownChunk = memo(function MarkdownChunk({ text, components }: { text: string; components: Components }) {
  return <ReactMarkdown remarkPlugins={REMARK_PLUGINS} components={components}>{text}</ReactMarkdown>;
});

export default memo(function MarkdownContent({ text, compact = false, ko }: Props) {
  const documentKo = useSyncExternalStore(subscribeLang, documentIsKorean);
  const korean = ko ?? documentKo;
  const components = useMemo<Components>(() => ({
    img: ({ src, alt, title }: ComponentProps<'img'>) =>
      typeof src === 'string' && src ? <MarkdownImage key={src} src={src} alt={alt} title={title} ko={korean} /> : null,
    a: ({ href, children }) => (
      <a href={href} target="_blank" rel="noreferrer" className="underline decoration-current/40 underline-offset-2 transition hover:opacity-75">{children}</a>
    ),
    pre: ({ children }) => <>{children}</>,
    code: ({ className, children, ...props }) =>
      Boolean(className) || String(children ?? '').includes('\n')
        ? <CodeBlock className={className} ko={korean}>{children}</CodeBlock>
        : <code {...props} className="rounded border border-[var(--border)] bg-[var(--surface)] px-1.5 py-0.5 font-mono-num text-[length:max(11px,0.88em)] text-[var(--ink)]">{children}</code>,
    table: ({ children }) => (
      <div className="my-2.5 overflow-x-auto rounded-lg border border-[var(--border)]">
        <table className="w-full border-collapse text-left text-[length:max(11.5px,0.88em)] [&_code]:text-[length:1em]">{children}</table>
      </div>
    ),
  }), [korean]);
  const chunks = useMemo(() => splitBlocks(text), [text]);

  return (
    <div className={compact ? 'md-prose md-prose-compact' : 'md-prose'}>
      {chunks.map((chunk, i) => <Fragment key={i}>{i > 0 && '\n'}<MarkdownChunk text={chunk} components={components} /></Fragment>)}
    </div>
  );
});
