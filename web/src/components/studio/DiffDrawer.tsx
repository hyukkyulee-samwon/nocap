import { useEffect, useRef, useState } from 'react';
import { Copy, X } from 'lucide-react';

export function UnifiedDiff({ diff }: { diff: string }) {
  return <pre className="overflow-x-auto rounded-lg border border-[var(--border)] bg-[var(--surface-subtle)] py-2 text-[11px] leading-relaxed">
    {diff.split('\n').map((line, index) => {
      const color = /^(diff |index |@@|\+\+\+ |--- )/.test(line) ? 'font-semibold text-[var(--ink-secondary)]'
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
    className="fixed inset-y-0 right-0 left-auto m-0 h-dvh max-h-dvh w-[min(44rem,96vw)] max-w-full border-l border-[var(--border)] bg-[var(--surface)] text-[var(--ink)] shadow-xl backdrop:bg-black/35">
    <div className="sticky top-0 flex items-center gap-3 border-b border-[var(--border)] bg-[var(--surface)] px-5 py-4">
      <h2 id="turn-diff-title" className="flex-1 text-sm font-semibold">{ko ? '턴 변경 사항' : 'Turn diff'}</h2>
      <button type="button" className="inline-flex items-center gap-1 text-xs" disabled={!diff} onClick={async () => {
        try { await navigator.clipboard.writeText(diff); setFeedback(ko ? '복사됨' : 'Copied'); }
        catch { setFeedback(ko ? '복사 실패' : 'Copy failed'); }
      }}><Copy size={14}/>{feedback || (ko ? '복사' : 'Copy')}</button>
      <button type="button" onClick={onClose} aria-label={ko ? '닫기' : 'Close'}><X size={17}/></button>
    </div>
    <div className="p-4">{diff ? <UnifiedDiff diff={diff}/> : <p className="text-sm">{ko ? '변경 사항이 없습니다.' : 'No changes yet.'}</p>}</div>
  </dialog>;
}
