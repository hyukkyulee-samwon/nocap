import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from 'react';
import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { Check, Copy } from 'lucide-react';

interface Props {
  text: string;
  compact?: boolean;
  /** Korean labels. Left unset, this follows the document language. */
  ko?: boolean;
}

// The app writes its language to <html lang> after it renders, so the attribute is
// watched, not read once. Every block shares one observer.
const langListeners = new Set<() => void>();
let langObserver: MutationObserver | null = null;
function subscribeLang(listener: () => void) {
  langListeners.add(listener);
  if (!langObserver) {
    langObserver = new MutationObserver(() => langListeners.forEach(notify => notify()));
    langObserver.observe(document.documentElement, { attributes: true, attributeFilter: ['lang'] });
  }
  return () => {
    langListeners.delete(listener);
    if (!langListeners.size) {
      langObserver?.disconnect();
      langObserver = null;
    }
  };
}
const documentIsKorean = () => document.documentElement.lang.toLowerCase().startsWith('ko');

function CodeBlock({
  className,
  children,
  ko,
}: {
  className?: string;
  children?: React.ReactNode;
  ko: boolean;
}) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);
  const langMatch = /language-([\w-]+)/.exec(className || '');
  const lang = langMatch?.[1] || '';
  const codeText = String(children ?? '').replace(/\n$/, '');

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    };
  }, []);

  const handleCopy = () => {
    navigator.clipboard
      .writeText(codeText)
      .then(() => {
        setCopied(true);
        if (timerRef.current !== null) window.clearTimeout(timerRef.current);
        timerRef.current = window.setTimeout(() => setCopied(false), 1500);
      })
      .catch(() => {});
  };

  return (
    <div
      className="my-2.5 overflow-hidden rounded-xl border"
      style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface)' }}
    >
      <div
        className="flex items-center justify-between px-3 py-1.5 text-[10px] font-mono-num"
        style={{
          borderBottom: '1px solid var(--border)',
          backgroundColor: 'var(--surface-subtle)',
          color: 'var(--ink-muted)',
        }}
      >
        <span>{lang || 'code'}</span>
        <button
          type="button"
          onClick={handleCopy}
          className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 transition hover:opacity-80 cursor-pointer"
          style={{ color: 'var(--ink-secondary)' }}
        >
          {copied ? <Check className="h-3 w-3" /> : <Copy className="h-3 w-3" />}
          <span>{copied ? (ko ? '복사됨' : 'Copied') : (ko ? '복사' : 'Copy')}</span>
        </button>
      </div>
      <pre className="overflow-x-auto p-3 text-[length:max(11.5px,0.88em)] leading-relaxed font-mono-num">
        <code>{codeText}</code>
      </pre>
    </div>
  );
}

function MarkdownImage({ src, alt = '', title, ko }: { src: string; alt?: string; title?: string; ko: boolean }) {
  const [loaded, setLoaded] = useState(false);
  // Browsers also accept protocol-relative URLs, backslashes and embedded ASCII tabs/newlines.
  const remote = /^[\x00-\x20]*(?:https?:|[/\\]{2})/i.test(src.replace(/[\t\r\n]/g, ''));
  if (remote && !loaded) {
    return <button type="button" className="rounded border border-[var(--border)] px-2 py-1 text-[var(--ink-secondary)]"
      onClick={event => {
        // A Markdown image can itself be wrapped in a link.
        event.preventDefault();
        event.stopPropagation();
        setLoaded(true);
      }}>
      {ko ? '외부 이미지 불러오기' : 'Load external image'}{alt && ` · ${alt}`}
    </button>;
  }
  return <img src={src} alt={alt} title={title} referrerPolicy="no-referrer"/>;
}

// Code and tables scale with the prose around them (0.88em), and never drop below
// the fixed sizes they had in compact 12px prose.
export default function MarkdownContent({ text, compact = false, ko }: Props) {
  const documentKo = useSyncExternalStore(subscribeLang, documentIsKorean);
  const korean = ko ?? documentKo;
  const image = useCallback(({ src, alt, title }: React.ComponentProps<'img'>) =>
    typeof src === 'string' && src ? <MarkdownImage key={src} src={src} alt={alt} title={title} ko={korean}/> : null, [korean]);
  return (
    <div className={compact ? 'md-prose md-prose-compact' : 'md-prose'}>
      <ReactMarkdown
        remarkPlugins={[remarkGfm]}
        components={{
          img: image,
          a: ({ href, children }) => (
            <a
              href={href}
              target="_blank"
              rel="noreferrer"
              className="underline decoration-current/40 underline-offset-2 transition hover:opacity-75"
            >
              {children}
            </a>
          ),
          pre: ({ children }) => <>{children}</>,
          code: ({ className, children, ...props }) => {
            const isBlock = Boolean(className) || String(children ?? '').includes('\n');
            if (isBlock) {
              return <CodeBlock className={className} ko={korean}>{children}</CodeBlock>;
            }
            return (
              <code
                {...props}
                className="rounded px-1.5 py-0.5 font-mono-num text-[length:max(11px,0.88em)]"
                style={{
                  backgroundColor: 'var(--surface)',
                  border: '1px solid var(--border)',
                  color: 'var(--ink)',
                }}
              >
                {children}
              </code>
            );
          },
          table: ({ children }) => (
            <div
              className="my-2.5 overflow-x-auto rounded-lg border"
              style={{ borderColor: 'var(--border)' }}
            >
              <table className="w-full border-collapse text-left text-[length:max(11.5px,0.88em)] [&_code]:text-[length:1em]">
                {children}
              </table>
            </div>
          ),
        }}
      >
        {text}
      </ReactMarkdown>
    </div>
  );
}
