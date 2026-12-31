import { Fragment, memo, useEffect, useMemo, useRef, useState, useSyncExternalStore, type ComponentProps, type KeyboardEvent, type MouseEvent, type ReactNode } from 'react';
import ReactMarkdown, { type Components } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { Check, Copy } from 'lucide-react';
import { BrokenImage, ImageLightbox } from './ImageLightbox';

interface Props { text: string; compact?: boolean; ko?: boolean }

export type NocapCustomLinkDetail =
  | { kind: 'swarm'; href: string }
  | { kind: 'conversation'; id: string; href: string }
  | { kind: 'file'; href: string };

const ALLOWED_URL_SCHEMES = new Set([
  'http:',
  'https:',
  'mailto:',
  'sidecar:',
  'conversation:',
  'file:',
]);

export function safeMarkdownUrlTransform(url: string): string {
  const trimmed = url.replace(/^[\u0000-\u0020\u007f-\u009f\s]+|[\u0000-\u0020\u007f-\u009f\s]+$/g, '');
  if (!trimmed || /[\u0000-\u001f\u007f]/.test(trimmed)) return '';
  if (trimmed.startsWith('#')) return trimmed;
  if (/^[/\\]{2}/.test(trimmed)) return '';
  const colon = trimmed.indexOf(':');
  if (colon < 0) return trimmed;
  const slash = trimmed.indexOf('/'), quest = trimmed.indexOf('?'), hash = trimmed.indexOf('#');
  if ((slash >= 0 && colon > slash) || (quest >= 0 && colon > quest) || (hash >= 0 && colon > hash)) {
    return trimmed;
  }
  const scheme = trimmed.slice(0, colon + 1).toLowerCase();
  return ALLOWED_URL_SCHEMES.has(scheme) ? trimmed : '';
}

function dispatchCustomLink(detail: NocapCustomLinkDetail) {
  const target: Pick<EventTarget, 'dispatchEvent'> | undefined =
    typeof window !== 'undefined' ? window : (globalThis as unknown as Pick<EventTarget, 'dispatchEvent'>);
  if (typeof target?.dispatchEvent === 'function' && typeof CustomEvent === 'function') {
    target.dispatchEvent(new CustomEvent('nocap:custom-link', { detail }));
  }
}

export function renderMarkdownLink({ href, children }: { href?: string; children?: ReactNode }) {
  const safeHref = typeof href === 'string' ? safeMarkdownUrlTransform(href) : '';
  if (!safeHref) {
    return <span className="text-[var(--ink-secondary)]">{children}</span>;
  }
  if (/^sidecar:/i.test(safeHref)) {
    return (
      <a
        href={safeHref}
        onClick={e => {
          e.preventDefault();
          e.stopPropagation();
          dispatchCustomLink({ kind: 'swarm', href: safeHref });
        }}
        className="inline-flex cursor-pointer items-center gap-1 rounded-md border border-[var(--border)] bg-[var(--surface-subtle)] px-2 py-0.5 text-[0.92em] font-medium text-[var(--ink)] no-underline transition hover:bg-[var(--surface-hover)]"
      >
        {children}
      </a>
    );
  }
  if (/^conversation:/i.test(safeHref)) {
    const id = safeHref.replace(/^conversation:\/*/i, '').replace(/\/+$/g, '');
    return (
      <a
        href={safeHref}
        onClick={e => {
          e.preventDefault();
          e.stopPropagation();
          dispatchCustomLink({ kind: 'conversation', id, href: safeHref });
        }}
        className="cursor-pointer underline decoration-current/35 underline-offset-[3px] text-[var(--tone-info-ink)] transition hover:opacity-75"
      >
        {children}
      </a>
    );
  }
  if (/^file:/i.test(safeHref)) {
    return (
      <a
        href={safeHref}
        title={safeHref}
        onClick={e => {
          e.preventDefault();
          e.stopPropagation();
          dispatchCustomLink({ kind: 'file', href: safeHref });
        }}
        className="cursor-pointer underline decoration-current/35 underline-offset-[3px] text-[var(--tone-info-ink)] transition hover:opacity-75"
      >
        {children}
      </a>
    );
  }
  return (
    <a href={safeHref} target="_blank" rel="noreferrer" className="underline decoration-current/35 underline-offset-[3px] text-[var(--tone-info-ink)] transition hover:opacity-75">
      {children}
    </a>
  );
}

interface MdastNode {
  type: string;
  value?: string;
  children?: MdastNode[];
}

const SOFT_BREAK_SKIP_NODES = new Set([
  'code',
  'inlineCode',
  'html',
  'math',
  'inlineMath',
  'link',
  'linkReference',
  'tableCell',
]);

const TRAILING_BREAK_TRIM_BLOCKS = new Set(['paragraph', 'heading']);

// CommonMark leaves **"설정"**을 as literal text because a closing quote
// followed by a Korean particle cannot close emphasis. Work on parsed prose
// so backticks, fences, link destinations and valid emphasis stay intact.
function koreanStrong(children: MdastNode[]): MdastNode[] {
  if (!children.some(n => n.type === 'text' && n.value?.includes('**'))) return children;
  const out: MdastNode[] = [];
  let open = -1, attachedStart = false;
  const append = (value: string) => { if (value) out.push({ type: 'text', value }); };
  for (const node of children) {
    if (node.type !== 'text' || !node.value) {
      if (node.type === 'break' || node.type === 'html') open = -1;
      out.push(node);
      continue;
    }
    const text = node.value;
    let from = 0;
    for (const match of text.matchAll(/\*{2,}/g)) {
      const at = match.index;
      if (match[0].length !== 2 || text[at - 1] === '\\') continue;
      const part = text.slice(from, at);
      if (/[\r\n]/.test(part)) open = -1;
      append(part);
      from = at + 2;
      const last = out.at(-1);
      const after = text[from] ?? '';
      const attachedEnd = /[가-힣]/.test(after) &&
        (last?.type !== 'text' || /[\p{P}\p{S}]$/u.test(last.value ?? ''));
      if (open >= 0 && out.length > open + 1 && (attachedEnd || attachedStart) &&
          !(last?.type === 'text' && /\s$/.test(last.value ?? ''))) {
        const content = out.splice(open + 1);
        out[open] = { type: 'strong', children: content };
        open = -1;
      } else {
        open = /\s/.test(after) ? -1 : out.length;
        attachedStart = /[가-힣]/.test(text[at - 1] ?? '') && /[\p{P}\p{S}]/u.test(after);
        append('**');
      }
    }
    const rest = text.slice(from);
    if (/[\r\n]/.test(rest)) open = -1;
    append(rest);
  }
  return out;
}

function applySoftBreaks(node: MdastNode): void {
  if (node.children && (node.type === 'paragraph' || node.type === 'heading' || node.type === 'tableCell' || node.type === 'link')) {
    node.children = koreanStrong(node.children);
  }
  if (SOFT_BREAK_SKIP_NODES.has(node.type) || !Array.isArray(node.children)) return;
  const children = node.children;
  let next: MdastNode[] | null = null;
  for (let i = 0; i < children.length; i++) {
    const child = children[i];
    if (child.type === 'text' && typeof child.value === 'string' && /[\r\n]/.test(child.value)) {
      if (!next) next = children.slice(0, i);
      const parts = child.value.split(/\r\n|\r|\n/);
      for (let j = 0; j < parts.length; j++) {
        if (j > 0) next.push({ type: 'break' });
        if (parts[j]) next.push({ type: 'text', value: parts[j] });
      }
    } else {
      applySoftBreaks(child);
      if (next) next.push(child);
    }
  }
  const out = next ?? children;
  if (TRAILING_BREAK_TRIM_BLOCKS.has(node.type)) {
    while (out.length > 0 && out[out.length - 1].type === 'break') out.pop();
  }
  if (next) node.children = next;
}

export function remarkSoftBreaks() {
  return (tree: MdastNode) => {
    applySoftBreaks(tree);
  };
}

const REMARK_PLUGINS = [remarkGfm, remarkSoftBreaks];
const langListeners = new Set<() => void>();
let langObserver: MutationObserver | null = null;
function subscribeLang(listener: () => void) {
  if (typeof document === 'undefined' || typeof MutationObserver === 'undefined') return () => {};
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
const documentIsKorean = () => typeof document !== 'undefined' && document.documentElement.lang.toLowerCase().startsWith('ko');
const serverIsKorean = () => false;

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
    <div className="my-3.5 overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--surface)]">
      <div className="flex items-center justify-between border-b border-[var(--border)] bg-[var(--surface-subtle)] px-3.5 py-1.5 font-mono-num text-[11px] text-[var(--ink-muted)]">
        <span>{lang || 'code'}</span>
        <button type="button" onClick={handleCopy} className="inline-flex cursor-pointer items-center gap-1 rounded px-1.5 py-0.5 text-[var(--ink-secondary)] transition hover:opacity-80">
          {copied ? <Check className="h-3 w-3" /> : <Copy className="h-3 w-3" />}
          <span>{copied ? (ko ? '복사됨' : 'Copied') : (ko ? '복사' : 'Copy')}</span>
        </button>
      </div>
      <pre className="overflow-x-auto px-3.5 py-3 font-mono-num text-[length:max(12px,0.86em)] leading-[1.65]">
        <code>{codeText}</code>
      </pre>
    </div>
  );
}

// A Mac file path is not a route on the dashboard. Keep attachment URLs and
// network images on their normal paths, including the external-image consent gate.
export function isLocalPreview(src: string): boolean {
  const path = src.replace(/^file:\/\//, '');
  return /^\/(?![\/\\]|api\/|assets\/)/.test(path) && /\.(?:png|jpe?g|webp|gif)$/i.test(path);
}

function MarkdownImage({ src: source, alt = '', title, ko }: { src: string; alt?: string; title?: string; ko: boolean }) {
  const [loaded, setLoaded] = useState(false), [failed, setFailed] = useState(false), [zoomed, setZoomed] = useState(false);
  const local = isLocalPreview(source);
  const [preview, setPreview] = useState<string>();
  useEffect(() => {
    if (!local) return;
    const controller = new AbortController();
    let url: string | undefined;
    void fetch('/api/harness/preview-image', {
      method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ src: source }),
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
  }, [local, source]);
  if (failed) return <BrokenImage name={alt || undefined} ko={ko} attachment={false} />;
  const src = local ? preview : source;
  if (!src) return <span aria-busy="true" className="text-xs text-[var(--ink-muted)]">{alt}</span>;
  const remote = /^[\x00-\x20]*(?:https?:|[/\\]{2})/i.test(src.replace(/[\t\r\n]/g, ''));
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
export function splitBlocks(rawText: string): string[] {
  const text = rawText.includes('\r') ? rawText.replace(/\r\n?/g, '\n') : rawText;
  if (text.length <= MIN_CHUNK || text.includes(']:')) return [text];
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
  return <ReactMarkdown remarkPlugins={REMARK_PLUGINS} urlTransform={safeMarkdownUrlTransform} components={components}>{text}</ReactMarkdown>;
});

export default memo(function MarkdownContent({ text, compact = false, ko }: Props) {
  const documentKo = useSyncExternalStore(subscribeLang, documentIsKorean, serverIsKorean);
  const korean = ko ?? documentKo;
  const components = useMemo<Components>(() => ({
    img: ({ src, alt, title }: ComponentProps<'img'>) =>
      typeof src === 'string' && src ? <MarkdownImage key={src} src={src} alt={alt} title={title} ko={korean} /> : null,
    a: ({ href, children }) => renderMarkdownLink({ href, children }),
    pre: ({ children }) => <>{children}</>,
    code: ({ className, children, ...props }) =>
      Boolean(className) || String(children ?? '').includes('\n')
        ? <CodeBlock className={className} ko={korean}>{children}</CodeBlock>
        : <code {...props} className="md-inline-code rounded-[5px] bg-[color-mix(in_srgb,var(--ink)_6.5%,transparent)] px-[0.42em] py-[0.14em] font-mono-num text-[length:max(11.5px,0.875em)] text-[var(--ink)]">{children}</code>,
    table: ({ children }) => (
      <div className="my-3.5 overflow-x-auto rounded-lg border border-[var(--border)]">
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
