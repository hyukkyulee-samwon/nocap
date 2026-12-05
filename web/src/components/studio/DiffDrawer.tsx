import { useEffect, useMemo, useRef, useState } from 'react';
import { Copy, X } from 'lucide-react';

const header = /^(diff |index |@@|\+\+\+ |--- )/;

export function diffStat(diff: string) {
  let added = 0;
  let removed = 0;
  let lines = 0;
  if (diff.trim()) {
    for (const line of diff.trimEnd().split('\n')) {
      lines++;
      if (header.test(line)) continue;
      if (line.startsWith('+')) added++;
      else if (line.startsWith('-')) removed++;
    }
  }
  return { added, removed, lines };
}

// `+N −M` when the text is a unified diff, otherwise its line count.
export function DiffStat({ diff, className = '' }: { diff: string; className?: string }) {
  const { added, removed, lines } = useMemo(() => diffStat(diff), [diff]);
  if (!lines) return null;
  return <span className={'inline-flex items-center gap-1 font-mono text-[10px] tabular ' + className}>
    {added || removed ? <>
      <span className="text-[var(--ok-ink)]">+{added}</span>
      <span className="text-[var(--danger-ink)]">−{removed}</span>
    </> : <span className="text-[var(--ink-muted)]">{lines}</span>}
  </span>;
}

export function UnifiedDiff({ diff }: { diff: string }) {
  return <pre className="overflow-x-auto rounded-lg border border-[var(--chat-card-border)] bg-[var(--chat-code-bg)] text-[var(--ink)] py-2 font-mono text-[11px] leading-relaxed">
    {diff.split('\n').map((line, index) => {
      const color = header.test(line) ? 'bg-[var(--chat-code-head)] font-semibold text-[var(--ink-secondary)]'
        : line.startsWith('+') ? 'bg-[var(--ok-bg)] text-[var(--ok-ink)]'
        : line.startsWith('-') ? 'bg-[var(--danger-bg)] text-[var(--danger-ink)]' : '';
      return <span key={index} className={'block min-h-[1lh] w-max min-w-full px-3 ' + color}>{line}</span>;
    })}
  </pre>;
}

export default function DiffDrawer({ diff, ko, onClose }: { diff: string; ko: boolean; onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [feedback, setFeedback] = useState('');
  useEffect(() => { dialog.current?.showModal(); }, []);
  return <dialog ref={dialog} onClose={onClose} aria-labelledby="turn-diff-title"
    onClick={e => { if (e.target === dialog.current && e.clientX < dialog.current.getBoundingClientRect().left) onClose(); }}
    className="fixed inset-y-0 right-0 left-auto m-0 h-dvh max-h-dvh w-[min(44rem,96vw)] max-w-full border-l border-[var(--chat-card-border)] bg-[var(--chat-canvas)] text-[var(--ink)] shadow-xl backdrop:bg-black/35">
    <div className="sticky top-0 flex items-center gap-3 border-b border-[var(--chat-header-border)] bg-[var(--chat-header-bg)] px-5 py-4">
      <h2 id="turn-diff-title" className="text-sm font-semibold">{ko ? '턴 변경 사항' : 'Turn diff'}</h2>
      <DiffStat diff={diff} className="mr-auto text-[11px]"/>
      <button type="button" className="ml-auto inline-flex items-center gap-1 text-xs" disabled={!diff} onClick={async () => {
        try { await navigator.clipboard.writeText(diff); setFeedback(ko ? '복사됨' : 'Copied'); }
        catch { setFeedback(ko ? '복사 실패' : 'Copy failed'); }
      }}><Copy size={14}/>{feedback || (ko ? '복사' : 'Copy')}</button>
      <button type="button" onClick={onClose} aria-label={ko ? '닫기' : 'Close'}><X size={17}/></button>
    </div>
    <div className="p-4">{diff ? <UnifiedDiff diff={diff}/> : <p className="text-sm">{ko ? '변경 사항이 없습니다.' : 'No changes yet.'}</p>}</div>
  </dialog>;
}
