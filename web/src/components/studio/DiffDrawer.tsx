import { useEffect, useMemo, useRef, useState } from 'react';
import { Copy, MessageSquarePlus, Plus, X } from 'lucide-react';

export type DiffLineComment = {
  file: string; line: string; comment: string; lineNumber: number;
  oldLineNumber?: number; newLineNumber?: number;
};

export interface DiffFile {
  /** Path after the change, or before it for a deletion. Empty when the diff names no file. */
  file: string;
  added: number;
  removed: number;
  diff: string;
}

type DiffRow = {
  line: string; kind: 'header' | 'meta' | 'add' | 'remove' | 'context';
  oldLineNumber?: number; newLineNumber?: number;
};
type ParsedFile = Omit<DiffFile, 'diff'> & { rows: DiffRow[] };

const gitEscapes: Record<string, string> = {
  a: '\x07', b: '\b', t: '\t', n: '\n', v: '\v', f: '\f', r: '\r', '"': '"', '\\': '\\',
};
const utf8 = new TextDecoder();

function decodePath(raw: string) {
  const path = raw.split('\t', 1)[0];
  if (!path.startsWith('"') || !path.endsWith('"')) return path;
  return path.slice(1, -1).replace(/(?:\\[0-3][0-7]{2})+|\\(["\\abtnvfr])/g, (escaped, char?: string) =>
    char ? gitEscapes[char] : utf8.decode(Uint8Array.from(escaped.split('\\').slice(1), octal => parseInt(octal, 8))));
}

function filePath(oldPath: string, newPath: string, gitPrefixes: boolean) {
  const prefixed = gitPrefixes || (oldPath.startsWith('a/') && newPath.startsWith('b/'));
  if (newPath === '/dev/null') return prefixed ? oldPath.replace(/^a\//, '') : oldPath;
  return prefixed ? newPath.replace(/^b\//, '') : newPath;
}

// Git quotes each operand independently and can leave spaces in an unquoted path.
const gitHeader = /^diff --git ("(?:\\.|[^"\\])*"|.+?) ("(?:\\.|[^"\\])*"|b\/.*|\S+)$/;
const hunkHeader = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/;

function parseDiff(diff: string): ParsedFile[] {
  if (!diff.trim()) return [];
  const lines = diff.split(/\r?\n/);
  if (lines.at(-1) === '') lines.pop();
  const sections: ParsedFile[] = [];
  let section: ParsedFile | undefined;
  let awaitingPaths = false;
  let gitPrefixes = false;
  let oldRemaining = 0, newRemaining = 0;
  let oldLine = 1, newLine = 1;

  function start(file: string) {
    const part: ParsedFile = { file, rows: [], added: 0, removed: 0 };
    sections.push(part);
    oldRemaining = newRemaining = 0;
    oldLine = newLine = 1;
    awaitingPaths = gitPrefixes = false;
    return part;
  }

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (line.startsWith('diff ')) {
      const git = gitHeader.exec(line);
      const before = git ? decodePath(git[1]) : '';
      const after = git ? decodePath(git[2]) : '';
      section = start(filePath(before, after, false));
      gitPrefixes = before.startsWith('a/') && after.startsWith('b/');
      awaitingPaths = true;
      section.rows.push({ line, kind: 'header' });
      continue;
    }
    if (!oldRemaining && !newRemaining && line.startsWith('--- ') && lines[i + 1]?.startsWith('+++ ')) {
      const next = lines[++i];
      const file = filePath(decodePath(line.slice(4)), decodePath(next.slice(4)), gitPrefixes && awaitingPaths);
      if (!section || !awaitingPaths) section = start(file);
      section.file = file;
      section.rows.push({ line, kind: 'header' }, { line: next, kind: 'header' });
      awaitingPaths = false;
      continue;
    }
    section ??= start('');
    const hunk = line.startsWith('@@') && hunkHeader.exec(line);
    const row: DiffRow = { line, kind: 'meta' };
    if (hunk) {
      oldLine = Number(hunk[1]);
      oldRemaining = Number(hunk[2] ?? 1);
      newLine = Number(hunk[3]);
      newRemaining = Number(hunk[4] ?? 1);
      awaitingPaths = false;
    } else if (line.startsWith('+') || line.startsWith('-') || line.startsWith(' ')) {
      awaitingPaths = false;
      row.kind = line[0] === '+' ? 'add' : line[0] === '-' ? 'remove' : 'context';
      if (row.kind !== 'add') {
        row.oldLineNumber = oldLine++;
        if (oldRemaining) oldRemaining--;
      }
      if (row.kind !== 'remove') {
        row.newLineNumber = newLine++;
        if (newRemaining) newRemaining--;
      }
      if (row.kind === 'add') section.added++;
      if (row.kind === 'remove') section.removed++;
    }
    section.rows.push(row);
  }
  const files = new Map<string, ParsedFile>();
  for (const part of sections) {
    const file = files.get(part.file);
    if (!file) files.set(part.file, part);
    else {
      file.added += part.added;
      file.removed += part.removed;
      for (const row of part.rows) file.rows.push(row);
    }
  }
  return Array.from(files.values());
}

export function parseDiffFiles(diff: string): DiffFile[] {
  return parseDiff(diff).map(({ file, added, removed, rows }) => ({
    file, added, removed, diff: rows.map(row => row.line).join('\n'),
  }));
}

function totalStat(files: ParsedFile[]) {
  return files.reduce((sum, file) => ({
    added: sum.added + file.added, removed: sum.removed + file.removed, lines: sum.lines + file.rows.length,
  }), { added: 0, removed: 0, lines: 0 });
}

export function diffStat(diff: string) {
  return totalStat(parseDiff(diff));
}

// `+N −M` when the text is a unified diff, otherwise its line count.
export function DiffStat({ diff, className = '' }: { diff: string; className?: string }) {
  const stat = useMemo(() => diffStat(diff), [diff]);
  return <Stat {...stat} className={className}/>;
}

function Stat({ added, removed, lines, className = '' }: ReturnType<typeof diffStat> & { className?: string }) {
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

type CommentHandler = (payload: DiffLineComment) => void;
const PREVIEW_LINES = 400;

function FileRows({ section, file = section.file, hideHeaders, ko, onCommentLine }: {
  section: ParsedFile; file?: string; hideHeaders?: boolean; ko: boolean; onCommentLine?: CommentHandler;
}) {
  const [expanded, setExpanded] = useState(false);
  const [commenting, setCommenting] = useState<string | null>(null);
  const [previous, setPrevious] = useState(section);
  // Reset before a replacement diff can render or submit the previous draft.
  if (previous !== section) {
    setPrevious(section);
    setCommenting(null);
    setExpanded(false);
  }
  const rows = useMemo(() => hideHeaders ? section.rows.filter(row => row.kind !== 'header') : section.rows, [section, hideHeaders]);
  const visible = expanded ? rows : rows.slice(0, PREVIEW_LINES);
  return <>
    <pre className="overflow-x-auto rounded-lg border border-[var(--chat-card-border)] bg-[var(--chat-code-bg)] py-1.5 font-mono text-[11px] leading-relaxed text-[var(--ink)]">
      {visible.map(({ kind, line, newLineNumber, oldLineNumber }, index) => {
        const lineNumber = newLineNumber ?? oldLineNumber;
        const target = `${file}:${lineNumber ?? ''}:${index}`;
        const color = kind === 'add' ? 'bg-[var(--ok-bg)] text-[var(--ok-ink)]'
          : kind === 'remove' ? 'bg-[var(--danger-bg)] text-[var(--danger-ink)]'
          : kind === 'context' ? '' : 'bg-[var(--chat-code-head)] font-semibold text-[var(--ink-secondary)]';
        if (!onCommentLine || lineNumber === undefined) {
          return <span key={target} className={'block min-h-[1lh] w-max min-w-full px-3 ' + color}>{line}</span>;
        }
        const open = commenting === target;
        return <span key={target} className="block">
          <span className={'group/line flex min-h-[1lh] w-max min-w-full pr-3 ' + color}>
            <span className="sticky left-0 flex w-6 shrink-0 items-center justify-center">
              <button type="button" aria-label={ko ? '이 줄에 코멘트' : 'Comment on this line'} aria-expanded={open}
                onClick={() => setCommenting(open ? null : target)}
                className={'grid size-4 place-items-center rounded bg-[var(--chat-accent)] text-[var(--chat-send-ink)] shadow-sm transition-opacity focus-visible:opacity-100 group-hover/line:opacity-100 '
                  + (open ? 'opacity-100' : 'opacity-0')}>
                <Plus size={11} strokeWidth={2.5} aria-hidden="true"/>
              </button>
            </span>
            <span>{line}</span>
          </span>
          {open && <CommentInput ko={ko} onCancel={() => setCommenting(null)}
            onSubmit={comment => { onCommentLine({ file, line, lineNumber, oldLineNumber, newLineNumber, comment }); setCommenting(null); }}/>}
        </span>;
      })}
    </pre>
    {!expanded && rows.length > PREVIEW_LINES && <button type="button" className={iconButton} onClick={() => setExpanded(true)}>
      {ko ? `더 보기 · 전체 ${rows.length}줄` : `Show all ${rows.length} lines`}
    </button>}
  </>;
}

export function UnifiedDiff({ diff, file, ko = false, onCommentLine }: {
  diff: string; file?: string; ko?: boolean; onCommentLine?: CommentHandler;
}) {
  const files = useMemo(() => parseDiff(diff), [diff]);
  return <>{files.map(section => <FileRows key={section.file || file || ''} section={section} file={section.file || file}
    hideHeaders={file !== undefined} ko={ko} onCommentLine={onCommentLine}/>)}</>;
}

const iconButton = 'inline-flex h-7 items-center gap-1.5 rounded-md px-2 text-[12px] text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:opacity-40 disabled:hover:bg-transparent';

// Header, file chips and per-file sections, shared by the panel and the drawer.
function DiffInspector({ diff, ko, onClose, onCommentLine, titleId }: DiffInspectorProps & { titleId: string }) {
  const [feedback, setFeedback] = useState('');
  const files = useMemo(() => parseDiff(diff), [diff]);
  const sections = useRef(new Map<string, HTMLElement>());
  const named = files.some(f => f.file);
  return <>
    <header className="flex h-11 shrink-0 items-center gap-2 border-b border-[var(--chat-header-border)] bg-[var(--chat-header-bg)] pl-4 pr-2">
      <h2 id={titleId} className="text-[13px] font-semibold tracking-[-0.01em]">{ko ? '턴 변경 사항' : 'Turn diff'}</h2>
      {files.length > 1 && <span className="text-[11px] text-[var(--ink-muted)] tabular">{ko ? `파일 ${files.length}개` : `${files.length} files`}</span>}
      <Stat {...totalStat(files)} className="text-[11px]"/>
      <button type="button" className={iconButton + ' ml-auto'} disabled={!diff} onClick={async () => {
        try { await navigator.clipboard.writeText(diff); setFeedback(ko ? '복사됨' : 'Copied'); }
        catch { setFeedback(ko ? '복사 실패' : 'Copy failed'); }
      }}><Copy size={13} aria-hidden="true"/><span role="status">{feedback || (ko ? '복사' : 'Copy')}</span></button>
      <button type="button" onClick={onClose} aria-label={ko ? '닫기' : 'Close'} className={iconButton + ' w-7 justify-center px-0'}><X size={15}/></button>
    </header>
    {named && <nav aria-label={ko ? '변경된 파일' : 'Changed files'}
      className="flex shrink-0 gap-1.5 overflow-x-auto border-b border-[var(--chat-header-border)] bg-[var(--chat-header-bg)] px-3 py-2">
      {files.map(f => <button key={f.file} type="button" title={f.file}
        onClick={() => sections.current.get(f.file)?.scrollIntoView({
          block: 'start', behavior: window.matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth',
        })}
        className="inline-flex h-6 shrink-0 items-center gap-1.5 rounded-md border border-[var(--chat-pill-border)] bg-[var(--chat-pill-bg)] px-2 font-mono text-[11px] text-[var(--ink-secondary)] transition-colors hover:border-[var(--border-strong)] hover:text-[var(--ink)]">
        <span className="max-w-[14rem] truncate">{f.file.split('/').pop() || (ko ? '변경' : 'changes')}</span>
        <span className="tabular text-[10px]"><span className="text-[var(--ok-ink)]">+{f.added}</span> <span className="text-[var(--danger-ink)]">−{f.removed}</span></span>
      </button>)}
    </nav>}
    <div className="min-h-0 flex-1 overflow-y-auto">
      {!files.length && <p className="px-4 py-10 text-center text-[13px] text-[var(--ink-muted)]">{ko ? '변경 사항이 없습니다.' : 'No changes yet.'}</p>}
      {files.map(f => <section key={f.file} ref={el => {
        if (el) sections.current.set(f.file, el);
        else sections.current.delete(f.file);
      }} className="scroll-mt-0 px-3 pb-3">
        {f.file && <h3 title={f.file} className="sticky top-0 z-10 -mx-3 flex items-center gap-2 bg-[var(--chat-canvas)] px-4 py-2 font-mono text-[11.5px] font-medium text-[var(--ink)]">
          {/* Truncate from the left so the filename stays visible. */}
          <span dir="rtl" className="min-w-0 truncate text-left"><bdi>{f.file}</bdi></span>
          <Stat added={f.added} removed={f.removed} lines={f.rows.length} className="shrink-0"/>
        </h3>}
        <div className={f.file ? '' : 'pt-3'}>
          <FileRows section={f} hideHeaders={!!f.file} ko={ko} onCommentLine={onCommentLine}/>
        </div>
      </section>)}
    </div>
    {onCommentLine && files.length > 0 && <p className="shrink-0 border-t border-[var(--chat-header-border)] px-4 py-1.5 text-[11px] text-[var(--ink-muted)]">
      {ko ? '줄에 마우스를 올리고 + 를 눌러 코멘트를 남기세요.' : 'Hover a line and press + to comment on it.'}
    </p>}
  </>;
}

interface DiffInspectorProps {
  diff: string; threadKey?: string; ko: boolean; onClose: () => void; onCommentLine?: CommentHandler;
}

/** The diff as an inline right-hand split panel: it sits beside the chat and never covers it. */
export function DiffPanel({ diff, threadKey, ko, onClose, onCommentLine }: DiffInspectorProps) {
  return <aside aria-labelledby="turn-diff-panel-title"
    className="flex h-full min-h-0 w-[clamp(280px,23.5vw,440px)] min-w-0 max-w-[50%] shrink flex-col border-l border-[var(--chat-header-border)] bg-[var(--chat-canvas)] text-[var(--ink)]">
    <DiffInspector key={threadKey} diff={diff} ko={ko} onClose={onClose} onCommentLine={onCommentLine} titleId="turn-diff-panel-title"/>
  </aside>;
}

/** The same inspector as a modal side drawer. */
export default function DiffDrawer({ diff, threadKey, ko, onClose, onCommentLine }: DiffInspectorProps) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => { dialog.current?.showModal(); }, []);
  return <dialog ref={dialog} onClose={onClose} aria-labelledby="turn-diff-title"
    onClick={e => { if (e.target === dialog.current && e.clientX < dialog.current.getBoundingClientRect().left) onClose(); }}
    className="fixed inset-y-0 right-0 left-auto m-0 h-dvh max-h-dvh w-[min(44rem,96vw)] max-w-full border-l border-[var(--chat-header-border)] bg-[var(--chat-canvas)] p-0 text-[var(--ink)] shadow-xl backdrop:bg-black/35">
    <div className="flex h-full min-h-0 flex-col">
      <DiffInspector key={threadKey} diff={diff} ko={ko} onClose={onClose} onCommentLine={onCommentLine} titleId="turn-diff-title"/>
    </div>
  </dialog>;
}
