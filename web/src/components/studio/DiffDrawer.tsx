import { useEffect, useMemo, useRef, useState } from 'react';
import { Copy, MessageSquarePlus, Plus, X } from 'lucide-react';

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

export type DiffLineComment = { file: string; line: string; comment: string };

export interface DiffFile {
  /** Path after the change, or before it for a deletion. Empty when the diff names no file. */
  file: string;
  added: number;
  removed: number;
  /** This file's slice of the diff, headers included. */
  diff: string;
}

const stripPrefix = (path: string) => path.replace(/^[ab]\//, '').replace(/\t.*$/, '').trim();

// The path a header line names, if it names one.
function headerPath(line: string) {
  if (line.startsWith('+++ ') || line.startsWith('--- ')) {
    const path = line.slice(4).trim();
    return path === '/dev/null' ? undefined : stripPrefix(path);
  }
  const git = /^diff --git a\/(.+?) b\/(.+)$/.exec(line);
  return git ? git[2] : undefined;
}

// Splits a unified diff into one section per file. A section opens at
// `diff --git`, or at a `---`/`+++` pair when the diff carries no git headers.
export function parseDiffFiles(diff: string): DiffFile[] {
  if (!diff.trim()) return [];
  const lines = diff.trimEnd().split('\n');
  const sections: { file: string; lines: string[]; hunks: boolean }[] = [];
  let current: (typeof sections)[number] | undefined;
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const pair = line.startsWith('--- ') && lines[i + 1]?.startsWith('+++ ');
    // A `---` pair right after `diff --git` belongs to that header, not to a new file.
    if (line.startsWith('diff ') || (pair && (!current || current.hunks)) || !current) {
      current = { file: '', lines: [], hunks: false };
      sections.push(current);
    }
    if (line.startsWith('@@')) current.hunks = true;
    else if (!current.hunks) {
      const path = headerPath(line);
      // `+++` is the new path and wins; anything earlier is a fallback.
      if (path && (line.startsWith('+++ ') || !current.file)) current.file = path;
    }
    current.lines.push(line);
  }
  return sections.map(section => {
    const text = section.lines.join('\n');
    const { added, removed } = diffStat(text);
    return { file: section.file, added, removed, diff: text };
  });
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

function CommentInput({ ko, onSubmit, onCancel }: { ko: boolean; onSubmit: (comment: string) => void; onCancel: () => void }) {
  const [draft, setDraft] = useState('');
  return <span className="sticky left-0 flex w-full items-center gap-2 border-y border-[var(--chat-card-border)] bg-[var(--chat-raised)] px-3 py-1.5 font-[family-name:var(--chat-font)]">
    <MessageSquarePlus size={13} aria-hidden="true" className="shrink-0 text-[var(--chat-accent-ink)]"/>
    <input autoFocus value={draft} onChange={e => setDraft(e.target.value)}
      aria-label={ko ? '줄 코멘트' : 'Line comment'}
      placeholder={ko ? '코멘트 입력 후 Enter → 채팅 입력창에 바로 삽입' : 'Comment, then Enter → inserted into the chat composer'}
      onKeyDown={e => {
        // Enter also confirms a Hangul composition; that one is not a submit.
        if (e.nativeEvent.isComposing) return;
        if (e.key === 'Enter') {
          e.preventDefault();
          if (draft.trim()) onSubmit(draft.trim());
        } else if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          onCancel();
        }
      }}
      className="min-w-0 flex-1 bg-transparent text-[12px] text-[var(--ink)] outline-none placeholder:text-[var(--ink-muted)]"/>
    <button type="button" onClick={onCancel} aria-label={ko ? '취소' : 'Cancel'}
      className="grid size-5 shrink-0 place-items-center rounded text-[var(--ink-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]"><X size={12}/></button>
  </span>;
}

/**
 * A unified diff, one tinted row per line. With `onCommentLine`, hovering a
 * changed or context line reveals a `+` that opens an inline comment input.
 * With `file`, the diff is one file's section: its header lines are dropped,
 * since whoever passes `file` already shows the path.
 */
export function UnifiedDiff({ diff, file, ko = false, onCommentLine }: {
  diff: string; file?: string; ko?: boolean; onCommentLine?: (payload: DiffLineComment) => void;
}) {
  const [commenting, setCommenting] = useState<number | null>(null);
  const rows = useMemo(() => {
    const lines = diff.split('\n');
    const firstHunk = file === undefined ? -1 : lines.findIndex(line => line.startsWith('@@'));
    let current = file ?? '';
    let inHunk = false;
    return lines.flatMap((line, index) => {
      // Inside a hunk a `--- ` or `+++ ` line is content unless the pair opens the next file.
      const boundary = line.startsWith('diff ') || line.startsWith('@@')
        || (line.startsWith('--- ') && !!lines[index + 1]?.startsWith('+++ '))
        || (line.startsWith('+++ ') && !!lines[index - 1]?.startsWith('--- '));
      const head = inHunk ? boundary : header.test(line);
      if (line.startsWith('@@')) inHunk = true;
      else if (head) {
        inHunk = false;
        if (file === undefined) current = headerPath(line) ?? current;
      }
      return index < firstHunk ? [] : [{ line, index, head, file: current }];
    });
  }, [diff, file]);
  return <pre className="overflow-x-auto rounded-lg border border-[var(--chat-card-border)] bg-[var(--chat-code-bg)] py-1.5 font-mono text-[11px] leading-relaxed text-[var(--ink)]">
    {rows.map(row => {
      const { line, index, head } = row;
      const color = head ? 'bg-[var(--chat-code-head)] font-semibold text-[var(--ink-secondary)]'
        : line.startsWith('+') ? 'bg-[var(--ok-bg)] text-[var(--ok-ink)]'
        : line.startsWith('-') ? 'bg-[var(--danger-bg)] text-[var(--danger-ink)]' : '';
      if (!onCommentLine) return <span key={index} className={'block min-h-[1lh] w-max min-w-full px-3 ' + color}>{line}</span>;
      const open = commenting === index;
      return <span key={index} className="block">
        <span className={'group/line flex min-h-[1lh] w-max min-w-full pr-3 ' + color}>
          <span className="sticky left-0 flex w-6 shrink-0 items-center justify-center">
            {!head && <button type="button" aria-label={ko ? '이 줄에 코멘트' : 'Comment on this line'} aria-expanded={open}
              onClick={() => setCommenting(open ? null : index)}
              className={'grid size-4 place-items-center rounded bg-[var(--chat-accent)] text-[var(--chat-send-ink)] shadow-sm transition-opacity focus-visible:opacity-100 group-hover/line:opacity-100 '
                + (open ? 'opacity-100' : 'opacity-0')}>
              <Plus size={11} strokeWidth={2.5} aria-hidden="true"/>
            </button>}
          </span>
          <span>{line}</span>
        </span>
        {open && <CommentInput ko={ko} onCancel={() => setCommenting(null)}
          onSubmit={comment => { onCommentLine({ file: row.file, line, comment }); setCommenting(null); }}/>}
      </span>;
    })}
  </pre>;
}

const iconButton = 'inline-flex h-7 items-center gap-1.5 rounded-md px-2 text-[12px] text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:opacity-40 disabled:hover:bg-transparent';

// Header, file chips and per-file sections, shared by the panel and the drawer.
function DiffInspector({ diff, ko, onClose, onCommentLine, titleId }: {
  diff: string; ko: boolean; onClose: () => void; onCommentLine?: (payload: DiffLineComment) => void; titleId?: string;
}) {
  const [feedback, setFeedback] = useState('');
  const files = useMemo(() => parseDiffFiles(diff), [diff]);
  const sections = useRef<(HTMLElement | null)[]>([]);
  const named = files.some(f => f.file);
  return <>
    <header className="flex h-11 shrink-0 items-center gap-2 border-b border-[var(--chat-header-border)] bg-[var(--chat-header-bg)] pl-4 pr-2">
      <h2 id={titleId} className="text-[13px] font-semibold tracking-[-0.01em]">{ko ? '턴 변경 사항' : 'Turn diff'}</h2>
      {files.length > 1 && <span className="text-[11px] text-[var(--ink-muted)] tabular">{ko ? `파일 ${files.length}개` : `${files.length} files`}</span>}
      <DiffStat diff={diff} className="text-[11px]"/>
      <button type="button" className={iconButton + ' ml-auto'} disabled={!diff} onClick={async () => {
        try { await navigator.clipboard.writeText(diff); setFeedback(ko ? '복사됨' : 'Copied'); }
        catch { setFeedback(ko ? '복사 실패' : 'Copy failed'); }
      }}><Copy size={13} aria-hidden="true"/><span role="status">{feedback || (ko ? '복사' : 'Copy')}</span></button>
      <button type="button" onClick={onClose} aria-label={ko ? '닫기' : 'Close'} className={iconButton + ' w-7 justify-center px-0'}><X size={15}/></button>
    </header>
    {named && <nav aria-label={ko ? '변경된 파일' : 'Changed files'}
      className="flex shrink-0 gap-1.5 overflow-x-auto border-b border-[var(--chat-header-border)] bg-[var(--chat-header-bg)] px-3 py-2">
      {files.map((f, i) => <button key={i} type="button" title={f.file}
        onClick={() => sections.current[i]?.scrollIntoView({ block: 'start', behavior: 'smooth' })}
        className="inline-flex h-6 shrink-0 items-center gap-1.5 rounded-md border border-[var(--chat-pill-border)] bg-[var(--chat-pill-bg)] px-2 font-mono text-[11px] text-[var(--ink-secondary)] transition-colors hover:border-[var(--border-strong)] hover:text-[var(--ink)]">
        <span className="max-w-[14rem] truncate">{f.file.split('/').pop() || (ko ? '변경' : 'changes')}</span>
        <span className="tabular text-[10px]"><span className="text-[var(--ok-ink)]">+{f.added}</span> <span className="text-[var(--danger-ink)]">−{f.removed}</span></span>
      </button>)}
    </nav>}
    <div className="min-h-0 flex-1 overflow-y-auto">
      {!files.length && <p className="px-4 py-10 text-center text-[13px] text-[var(--ink-muted)]">{ko ? '변경 사항이 없습니다.' : 'No changes yet.'}</p>}
      {files.map((f, i) => <section key={i} ref={el => { sections.current[i] = el; }} className="scroll-mt-0 px-3 pb-3">
        {f.file && <h3 title={f.file} className="sticky top-0 z-10 -mx-3 flex items-center gap-2 bg-[var(--chat-canvas)] px-4 py-2 font-mono text-[11.5px] font-medium text-[var(--ink)]">
          {/* Truncate from the left so the filename stays visible. */}
          <span dir="rtl" className="min-w-0 truncate text-left"><bdi>{f.file}</bdi></span>
          <DiffStat diff={f.diff} className="shrink-0"/>
        </h3>}
        <div className={f.file ? '' : 'pt-3'}>
          <UnifiedDiff diff={f.diff} file={f.file || undefined} ko={ko} onCommentLine={onCommentLine}/>
        </div>
      </section>)}
    </div>
    {onCommentLine && files.length > 0 && <p className="shrink-0 border-t border-[var(--chat-header-border)] px-4 py-1.5 text-[11px] text-[var(--ink-muted)]">
      {ko ? '줄에 마우스를 올리고 + 를 눌러 코멘트를 남기세요.' : 'Hover a line and press + to comment on it.'}
    </p>}
  </>;
}

/** The diff as an inline right-hand split panel: it sits beside the chat and never covers it. */
export function DiffPanel({ diff, ko, onClose, onCommentLine }: {
  diff: string; ko: boolean; onClose: () => void; onCommentLine?: (p: { file: string; line: string; comment: string }) => void;
}) {
  return <aside aria-labelledby="turn-diff-panel-title"
    className="flex h-full min-h-0 w-[min(36rem,46%)] min-w-0 max-w-[50%] shrink flex-col border-l border-[var(--chat-header-border)] bg-[var(--chat-canvas)] text-[var(--ink)]">
    <DiffInspector diff={diff} ko={ko} onClose={onClose} onCommentLine={onCommentLine} titleId="turn-diff-panel-title"/>
  </aside>;
}

/** The same inspector as a modal side drawer. */
export default function DiffDrawer({ diff, ko, onClose, onCommentLine }: {
  diff: string; ko: boolean; onClose: () => void; onCommentLine?: (p: { file: string; line: string; comment: string }) => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => { dialog.current?.showModal(); }, []);
  return <dialog ref={dialog} onClose={onClose} aria-labelledby="turn-diff-title"
    onClick={e => { if (e.target === dialog.current && e.clientX < dialog.current.getBoundingClientRect().left) onClose(); }}
    className="fixed inset-y-0 right-0 left-auto m-0 h-dvh max-h-dvh w-[min(44rem,96vw)] max-w-full border-l border-[var(--chat-header-border)] bg-[var(--chat-canvas)] p-0 text-[var(--ink)] shadow-xl backdrop:bg-black/35">
    <div className="flex h-full min-h-0 flex-col">
      <DiffInspector diff={diff} ko={ko} onClose={onClose} onCommentLine={onCommentLine} titleId="turn-diff-title"/>
    </div>
  </dialog>;
}
