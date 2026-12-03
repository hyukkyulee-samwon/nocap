import { useEffect, useRef, useState } from 'react';
import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { Check, Copy } from 'lucide-react';

interface Props {
  text: string;
  compact?: boolean;
}

function CodeBlock({
  className,
  children,
}: {
  className?: string;
  children?: React.ReactNode;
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
          <span>{copied ? 'Copied' : 'Copy'}</span>
        </button>
      </div>
      <pre className="overflow-x-auto p-3 text-[11.5px] leading-relaxed font-mono-num">
        <code>{codeText}</code>
      </pre>
    </div>
  );
}

export default function MarkdownContent({ text, compact = false }: Props) {
  return (
    <div className={compact ? 'md-prose md-prose-compact' : 'md-prose'}>
      <ReactMarkdown
        remarkPlugins={[remarkGfm]}
        components={{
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
              return <CodeBlock className={className}>{children}</CodeBlock>;
            }
            return (
              <code
                {...props}
                className="rounded px-1.5 py-0.5 font-mono-num text-[11px]"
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
              <table className="w-full border-collapse text-left text-[11.5px]">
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
