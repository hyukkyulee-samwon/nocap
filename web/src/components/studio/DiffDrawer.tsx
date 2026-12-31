import { memo, useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { flushSync } from 'react-dom';
import { Check, ChevronRight, Copy, MessageSquarePlus, Plus, X } from 'lucide-react';
import { isComposerSendKey, sendKeyLabel, useComposerGuard, useComposerSendKey } from './composerInput';
import { RightPanelResize } from './RightPanelResize';
import { watchWidth } from './paneScroll';

export type DiffLineComment = { file: string; line: string; comment: string; lineNumber: number; oldLineNumber?: number; newLineNumber?: number };
/** `numbered`: the line numbers come from a hunk header. Without one they only count rows, so they are not shown. */
type DiffRow = { line: string; kind: 'header' | 'meta' | 'add' | 'remove' | 'context' | 'eof'; oldLineNumber?: number; newLineNumber?: number; numbered?: boolean };
type ParsedFile = { file: string; added: number; removed: number; rows: DiffRow[] };
type StatData = { added: number; removed: number; lines: number };
type CommentHandler = (payload: DiffLineComment) => void;

const gitEsc: Record<string, string> = { a: '\x07', b: '\b', t: '\t', n: '\n', v: '\v', f: '\f', r: '\r', '"': '"', '\\': '\\' };
const utf8 = new TextDecoder(), gitHeader = /^diff --git ("(?:\\.|[^"\\])*"|.+?) ("(?:\\.|[^"\\])*"|b\/.*|\S+)$/, hunkHeader = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/;
const PREVIEW_LINES = 400, statCache = new Map<string, StatData>(), parseCache = new Map<string, ParsedFile[]>();
const iconBtn = 'inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-[5px] px-2 text-[12px] text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:opacity-40 disabled:hover:bg-transparent';
const plusBtn = 'absolute right-1 top-1/2 grid size-4 -translate-y-1/2 cursor-pointer place-items-center rounded-[4px] bg-[var(--chat-accent)] text-[var(--chat-send-ink)] shadow-sm transition-opacity focus-visible:opacity-100 group-hover/line:opacity-100 ';
const chipCls = 'inline-flex h-6 shrink-0 cursor-pointer items-center gap-1.5 rounded-[5px] border border-[var(--chat-pill-border)] bg-[var(--chat-pill-bg)] px-2 font-mono text-[11px] text-[var(--ink-secondary)] transition-colors hover:border-[var(--border-strong)] hover:text-[var(--ink)]';
const chevron = 'shrink-0 transition-transform motion-reduce:transition-none ';
const hdrBar = 'shrink-0 border-b border-dashed border-[var(--chat-header-border)] bg-[var(--chat-header-bg)]';
const rowTone: Record<DiffRow['kind'], string> = { add: 'bg-[var(--ok-bg)] text-[var(--ok-ink)]', remove: 'bg-[var(--danger-bg)] text-[var(--danger-ink)]', context: '', header: 'bg-[var(--chat-code-head)] font-semibold text-[var(--ink-secondary)]', meta: 'bg-[var(--chat-code-head)] font-semibold text-[var(--ink-secondary)]', eof: 'italic text-[10.5px] text-[var(--ink-muted)]' };

function lru<V>(cache: Map<string, V>, key: string, max: number, compute: () => V): V {
  const hit = cache.get(key); if (hit !== undefined) { cache.delete(key); cache.set(key, hit); return hit; }
  const val = compute(); if (cache.size >= max) cache.delete(cache.keys().next().value!); cache.set(key, val); return val;
}
const decodePath = (raw: string) => {
  const p = raw.split('\t', 1)[0];
  return !p.startsWith('"') || !p.endsWith('"') ? p : p.slice(1, -1).replace(/(?:\\[0-3][0-7]{2})+|\\(["\\abtnvfr])/g, (e, ch?: string) => (ch ? gitEsc[ch] : utf8.decode(Uint8Array.from(e.split('\\').slice(1), o => parseInt(o, 8)))));
};
const filePath = (oldP: string, newP: string, gitP: boolean) => { const pref = gitP || (oldP.startsWith('a/') && newP.startsWith('b/')); return newP === '/dev/null' ? (pref ? oldP.replace(/^a\//, '') : oldP) : (pref ? newP.replace(/^b\//, '') : newP); };

const parseDiff = (diff: string) => lru(parseCache, diff, 16, () => {
  if (!diff.trim()) return [];
  const lines = diff.split(/\r?\n/); if (lines.at(-1) === '') lines.pop();
  const secs: ParsedFile[] = [];
  let sec: ParsedFile | undefined, awaitP = false, gitP = false, numbered = false, oldR = 0, newR = 0, oldL = 1, newL = 1;
  const start = (file: string) => { const p: ParsedFile = { file, rows: [], added: 0, removed: 0 }; secs.push(p); oldR = newR = 0; oldL = newL = 1; awaitP = gitP = numbered = false; return p; };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (line.startsWith('diff ')) {
      const g = gitHeader.exec(line), b = g ? decodePath(g[1]) : '', a = g ? decodePath(g[2]) : '';
      sec = start(filePath(b, a, false)); gitP = b.startsWith('a/') && a.startsWith('b/'); awaitP = true; sec.rows.push({ line, kind: 'header' });
    } else if (!oldR && !newR && line.startsWith('--- ') && lines[i + 1]?.startsWith('+++ ')) {
      const next = lines[++i], file = filePath(decodePath(line.slice(4)), decodePath(next.slice(4)), gitP && awaitP);
      if (!sec || !awaitP) sec = start(file);
      sec.file = file; sec.rows.push({ line, kind: 'header' }, { line: next, kind: 'header' }); awaitP = false;
    } else {
      sec ??= start('');
      const h = line.startsWith('@@') && hunkHeader.exec(line), row: DiffRow = { line, kind: 'meta' };
      if (line.startsWith('@@')) numbered = !!h; // apply_patch hunks start with a bare "@@"
      if (h) { oldL = +h[1]; oldR = +(h[2] ?? 1); newL = +h[3]; newR = +(h[4] ?? 1); awaitP = false; }
      else if (line[0] === '\\') row.kind = 'eof'; // "\ No newline at end of file" annotates the previous line; it is not one.
      else if (line[0] === '+' || line[0] === '-' || line[0] === ' ' || (!line && (oldR || newR))) { // some tools strip the space of a blank context line
        awaitP = false; row.numbered = numbered; row.kind = line[0] === '+' ? 'add' : line[0] === '-' ? 'remove' : 'context';
        if (row.kind !== 'add') { row.oldLineNumber = oldL++; if (oldR) oldR--; }
        if (row.kind !== 'remove') { row.newLineNumber = newL++; if (newR) newR--; }
        if (row.kind === 'add') sec.added++; else if (row.kind === 'remove') sec.removed++;
      }
      sec.rows.push(row);
    }
  }
  const files = new Map<string, ParsedFile>();
  for (const p of secs) { const cur = files.get(p.file); if (!cur) files.set(p.file, p); else { cur.added += p.added; cur.removed += p.removed; for (const r of p.rows) cur.rows.push(r); } } // a spread this long can overflow the stack
  return Array.from(files.values());
});

const rowNo = (r: DiffRow) => r.newLineNumber ?? r.oldLineNumber;
const sameFile = (a: ParsedFile, b: ParsedFile) => a === b || (a.rows.length === b.rows.length && a.rows.every((r, i) => { const o = b.rows[i]; return r.kind === o.kind && r.line === o.line && r.oldLineNumber === o.oldLineNumber && r.newLineNumber === o.newLineNumber; }));
/** Keeps the previous object for each file a streamed diff left alone, so its memoized rows do not render again. */
function reuseFiles(prev: ParsedFile[], next: ParsedFile[]) {
  if (!prev.length) return next;
  const old = new Map(prev.map(f => [f.file, f] as const));
  return next.map(f => { const p = old.get(f.file); return p && sameFile(p, f) ? p : f; });
}
type OpenComment = { row: DiffRow; index: number; id: number };
type CommentDraft = OpenComment & { text: string };
export function createDiffDrafts() {
  const drafts = new Map<string, CommentDraft>();
  return {
    keys: () => Array.from(drafts.keys(), key => key.split('\0', 1)[0]),
    read: (thread: string, file: string) => drafts.get(thread + '\0' + file),
    migrate(from: string, to: string) {
      if (from === to) return;
      for (const [key, draft] of drafts) if (key.startsWith(from + '\0')) {
        const dest = to + key.slice(from.length);
        if (!drafts.has(dest)) drafts.set(dest, draft);
        drafts.delete(key);
      }
    },
    write(thread: string, file: string, draft: CommentDraft | null) {
      const key = thread + '\0' + file;
      if (draft?.text) drafts.set(key, draft); else drafts.delete(key);
    },
  };
}
/** The commented line in a newer version of the diff: same kind and text, nearest line number. -1 when it is gone. */
function findRow(rows: DiffRow[], { row, index }: OpenComment) {
  let best = rows.indexOf(row), near = Infinity;
  if (best >= 0) return best;
  rows.forEach((r, i) => {
    if (r.kind !== row.kind || r.line !== row.line) return;
    const gap = Math.abs((rowNo(r) ?? 0) - (rowNo(row) ?? 0));
    if (gap < near || (gap === near && Math.abs(i - index) < Math.abs(best - index))) { near = gap; best = i; }
  });
  return best;
}

export const diffStat = (diff: string) => lru(statCache, diff, 64, () => {
  if (!diff.trim()) return { added: 0, removed: 0, lines: 0 };
  let added = 0, removed = 0, lines = 0, oldR = 0, newR = 0, pos = 0;
  for (const len = diff.length; pos <= len;) {
    let nl = diff.indexOf('\n', pos);
    const end = nl < 0 ? len : nl, lineEnd = end > pos && diff.charCodeAt(end - 1) === 13 ? end - 1 : end;
    if (nl < 0 && pos === len) break;
    const ch = pos < lineEnd ? diff.charCodeAt(pos) : 0;
    if (ch !== 92) lines++; // "\ No newline at end of file" is a note, not a diff line
    if (ch === 100 && diff.startsWith('diff ', pos)) oldR = newR = 0;
    else if (!oldR && !newR && ch === 45 && diff.startsWith('--- ', pos) && nl >= 0 && diff.startsWith('+++ ', nl + 1)) { pos = nl + 1; nl = diff.indexOf('\n', pos); lines++; if (nl < 0) break; pos = nl + 1; continue; }
    else if (ch === 64 && diff.startsWith('@@', pos)) { const m = hunkHeader.exec(diff.slice(pos, lineEnd)); if (m) { oldR = +(m[2] ?? 1); newR = +(m[4] ?? 1); } }
    else if (ch === 43) { added++; if (newR) newR--; }
    else if (ch === 45) { removed++; if (oldR) oldR--; }
    else if (ch === 32 || !ch) { if (oldR) oldR--; if (newR) newR--; }
    if (nl < 0) break;
    pos = nl + 1;
  }
  return { added, removed, lines };
});

function Stat({ added, removed, lines, className = '' }: StatData & { className?: string }) {
  if (!lines) return null;
  return <span className={'inline-flex items-center gap-1 font-mono text-[10px] tabular ' + className}>{added || removed ? <><span className="text-[var(--ok-ink)]">+{added}</span><span className="text-[var(--danger-ink)]">−{removed}</span></> : <span className="text-[var(--ink-muted)]">{lines}</span>}</span>;
}
export const DiffStat = memo(function DiffStat({ diff, className = '' }: { diff: string; className?: string }) { return <Stat {...useMemo(() => diffStat(diff), [diff])} className={className}/>; });

function CommentInput({ ko, gone, initial, onEdit, onSubmit, onCancel }: { ko: boolean; gone: boolean; initial: string; onEdit: (text: string) => void; onSubmit: (c: string) => void; onCancel: () => void }) {
  const [draft, setDraft] = useState(initial), noteId = useId(), guard = useComposerGuard(), [sendKey] = useComposerSendKey(), keyName = sendKeyLabel(sendKey);
  const bar = useRef<HTMLSpanElement>(null), [width, setWidth] = useState<number>();
  useLayoutEffect(() => watchWidth(bar.current?.closest('pre'), setWidth), []);
  return <span ref={bar} style={{ width }} {...guard.formEvents} className="sticky left-0 flex flex-wrap items-center gap-x-2 gap-y-1 border-y border-[var(--chat-card-border)] bg-[var(--chat-raised)] px-3 py-1.5 font-[family-name:var(--chat-font)]">
    {gone && <span id={noteId} className="w-full text-[var(--warn-ink)]">{ko ? '원래 줄이 변경됨' : 'Original line changed'}</span>}
    <MessageSquarePlus size={13} aria-hidden="true" className="shrink-0 text-[var(--chat-accent-ink)]"/>
    <input autoFocus={!initial} value={draft} aria-describedby={gone ? noteId : undefined} onChange={e => { setDraft(e.target.value); onEdit(e.target.value); }} aria-label={ko ? '줄 코멘트' : 'Line comment'} placeholder={ko ? `코멘트 입력 후 ${keyName} → 채팅 입력창에 바로 삽입` : `Comment, then ${keyName} → inserted into the chat composer`}
      onKeyDown={e => { if (guard.blocked()) return; if (e.key === 'Enter') { e.preventDefault(); if (isComposerSendKey(e, sendKey) && draft.trim()) onSubmit(draft.trim()); } else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); onCancel(); } }}
      className="min-w-0 flex-1 bg-transparent text-[12px] text-[var(--ink)] outline-none placeholder:text-[var(--ink-muted)]"/>
    <button type="button" onClick={onCancel} aria-label={ko ? '취소' : 'Cancel'} className="grid size-5 shrink-0 place-items-center rounded text-[var(--ink-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]"><X size={12}/></button>
  </span>;
}

interface CommentScope { threadKey?: string; drafts?: ReturnType<typeof createDiffDrafts>; }
const FileRows = memo(function FileRows({ section, file = section.file, hideHeaders, ko, onCommentLine, threadKey, drafts }: CommentScope & { section: ParsedFile; file?: string; hideHeaders?: boolean; ko: boolean; onCommentLine?: CommentHandler }) {
  const [commenting, setCommenting] = useState<CommentDraft | null>(() => threadKey ? drafts?.read(threadKey, file) ?? null : null);
  const [expanded, setExpanded] = useState(false), nextId = useRef(commenting?.id ?? 0), box = useRef<HTMLPreElement>(null), plus = useRef<HTMLButtonElement>(null);
  const save = (draft: CommentDraft | null) => { if (threadKey) drafts?.write(threadKey, file, draft); };
  const rows = useMemo(() => (hideHeaders ? section.rows.filter(r => r.kind !== 'header') : section.rows), [section, hideHeaders]);
  const editing = onCommentLine ? commenting : null, at = useMemo(() => (editing ? findRow(rows, editing) : -1), [rows, editing]);
  // The commented line stays visible even when edits above push it past the preview.
  const visible = expanded ? rows : rows.slice(0, Math.max(PREVIEW_LINES, at + 1)), split = editing ? at + 1 : visible.length;
  const focusArea = () => box.current?.closest<HTMLElement>('[data-diff-scroll]')?.focus({ preventScroll: true });
  const close = () => {
    if (at >= PREVIEW_LINES) setExpanded(true);
    if (plus.current?.isConnected) plus.current.focus({ preventScroll: true }); else focusArea();
    save(null); setCommenting(null);
  };
  const submit = (comment: string) => {
    if (!editing) return;
    const targetRow = rows[at] ?? editing.row;
    // Without a hunk header the numbers only count rows, so they must not be reported as file lines.
    const oldLineNumber = targetRow.numbered ? targetRow.oldLineNumber : undefined, newLineNumber = targetRow.numbered ? targetRow.newLineNumber : undefined;
    onCommentLine?.({ file, line: targetRow.line, lineNumber: newLineNumber ?? oldLineNumber ?? 0, oldLineNumber, newLineNumber, comment }); close();
  };
  const renderRow = (row: DiffRow, i: number) => {
    const no = rowNo(row), open = !!editing && i === at;
    if (no === undefined || !(onCommentLine || row.numbered)) return <span key={i} className={'block min-h-[1lh] w-max min-w-full px-3 ' + rowTone[row.kind]}>{row.line}</span>;
    return <span key={i} className={'group/line flex min-h-[1lh] w-max min-w-full pr-3 ' + rowTone[row.kind]}>
      {/* The number is generated content, so no browser copies it along with the code. */}
      <span className="sticky left-0 mr-2 flex w-10 shrink-0 select-none items-center justify-end bg-[var(--chat-code-bg)] pr-1.5">
        <span aria-hidden="true" data-line={row.numbered ? no : undefined} className="tabular text-[10px] text-[var(--ink-muted)] before:content-[attr(data-line)]"/>
        {onCommentLine && <button ref={open ? plus : undefined} type="button" aria-label={ko ? '이 줄에 코멘트' : 'Comment on this line'} aria-expanded={open} onKeyDown={e => { if (e.key === 'Enter' && e.repeat) e.preventDefault(); }}
          onClick={() => { if (open) close(); else { save(null); setCommenting({ row, index: i, id: ++nextId.current, text: '' }); } }} className={plusBtn + (open ? 'opacity-100' : 'opacity-0')}><Plus size={11} strokeWidth={2.5} aria-hidden="true"/></button>}
      </span>
      <span>{row.line}</span>
    </span>;
  };
  return <>
    <pre ref={box} className="overflow-x-auto rounded-lg border border-[var(--chat-card-border)] bg-[var(--chat-code-bg)] py-1.5 font-mono text-[11px] leading-relaxed text-[var(--ink)]">
      {/* Every row is as wide as the longest one, or the sticky numbers of short rows would scroll away. The editor keeps the width of the box. */}
      <span className="block w-max min-w-full">
        {/* Three fixed slots: rows move around the editor, which never remounts while a diff streams in. */}
        {visible.slice(0, split).map(renderRow)}
        {editing && <CommentInput key={editing.id} ko={ko} gone={at < 0} initial={editing.text} onEdit={text => save({ ...editing, text })} onCancel={close} onSubmit={submit}/>}
        {visible.slice(split).map((row, i) => renderRow(row, split + i))}
      </span>
    </pre>
    {visible.length < rows.length && <button type="button" className={iconBtn} onClick={() => { focusArea(); setExpanded(true); }}>{ko ? `더 보기 · 전체 ${rows.length}줄` : `Show all ${rows.length} lines`}</button>}
  </>;
});

export const UnifiedDiff = memo(function UnifiedDiff({ diff, file, ko = false, onCommentLine }: { diff: string; file?: string; ko?: boolean; onCommentLine?: CommentHandler }) {
  // Rows keep their state while a diff grows. Any other change is a different diff and starts over.
  const files = useMemo(() => parseDiff(diff), [diff]), [seen, setSeen] = useState({ diff, run: 0 });
  if (seen.diff !== diff) setSeen({ diff, run: seen.run + (diff.startsWith(seen.diff) ? 0 : 1) });
  return <>{files.map(s => <FileRows key={`${seen.run}:${s.file || file || ''}`} section={s} file={s.file || file} hideHeaders={file !== undefined} ko={ko} onCommentLine={onCommentLine}/>)}</>;
});

interface DiffInspectorProps extends CommentScope { diff: string; /** The diff was cut off at a size limit. */ truncated?: boolean; ko: boolean; onClose: () => void; onCommentLine?: CommentHandler; }
function DiffInspector({ diff, truncated, threadKey, drafts, ko, onClose, onCommentLine, titleId }: DiffInspectorProps & { titleId: string }) {
  const uid = useId(), [navOpen, setNavOpen] = useState(true), [collapsed, setCollapsed] = useState<ReadonlySet<string>>(() => new Set());
  const [copied, setCopied] = useState<{ key: string; ok: boolean } | null>(null), copyTimer = useRef<number | undefined>(undefined), alive = useRef(true); // key: a file path, or '' for the whole diff
  const sections = useRef(new Map<string, HTMLElement>()), scroller = useRef<HTMLDivElement>(null), commentRef = useRef(onCommentLine), prevFiles = useRef<ParsedFile[]>([]);
  const files = useMemo(() => reuseFiles(prevFiles.current, parseDiff(diff)), [diff]), total = useMemo(() => diffStat(diff), [diff]);
  useLayoutEffect(() => { commentRef.current = onCommentLine; prevFiles.current = files; });
  const stableComment = useCallback((p: DiffLineComment) => commentRef.current?.(p), []), commentProp = onCommentLine ? stableComment : undefined;
  useEffect(() => { alive.current = true; return () => { alive.current = false; clearTimeout(copyTimer.current); }; }, []);
  const copy = async (key: string, text: string) => {
    let ok = true;
    try { await navigator.clipboard.writeText(text); } catch { ok = false; }
    if (!alive.current) return;
    setCopied({ key, ok }); clearTimeout(copyTimer.current); copyTimer.current = window.setTimeout(() => setCopied(null), 1800);
  };
  const copyLabel = (key: string) => copied?.key !== key ? '' : !copied.ok ? (ko ? '복사 실패' : 'Copy failed') : key ? (ko ? '경로 복사됨' : 'Path copied') : (ko ? '복사됨' : 'Copied');
  // Flushed right away so the caller can scroll against the new layout.
  const fold = (path: string, closed: boolean) => flushSync(() => setCollapsed(cur => { const next = new Set(cur); if (closed) next.add(path); else next.delete(path); return next; }));
  const toggle = (path: string) => {
    const closing = !collapsed.has(path); fold(path, closing);
    if (closing) sections.current.get(path)?.scrollIntoView({ block: 'nearest' }); // its top may be far above the sticky heading
  };
  const jump = (path: string) => {
    fold(path, false);
    const el = sections.current.get(path); if (!el) return;
    el.scrollIntoView({ block: 'start', behavior: window.matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth' });
    (el.querySelector<HTMLElement>('h3 button') ?? scroller.current)?.focus({ preventScroll: true });
  };
  const onKeyDown = (e: React.KeyboardEvent) => {
    const step = e.code === 'BracketLeft' ? -1 : e.code === 'BracketRight' ? 1 : 0;
    if (!step || files.length < 2 || e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || e.shiftKey || e.nativeEvent.isComposing || e.keyCode === 229 || (e.target instanceof Element && e.target.closest('input, textarea, select, [contenteditable]'))) return;
    e.preventDefault();
    const els = files.map(f => sections.current.get(f.file)), top = (scroller.current?.getBoundingClientRect().top ?? 0) + 1;
    // The focused file first: a short last file can never scroll to the top.
    const focused = els.findIndex(el => el?.contains(document.activeElement)), cur = focused >= 0 ? focused : Math.max(0, els.filter(el => el && el.getBoundingClientRect().top <= top).length - 1);
    const next = files[cur + step]; if (next) jump(next.file);
  };
  const hints = [onCommentLine && (ko ? '줄 번호 옆 + 로 코멘트 (마우스를 올리거나 Tab)' : 'Comment with the + beside a line (hover or Tab to it)'), files.length > 1 && (ko ? '[ ] 키로 이전·다음 파일' : '[ and ] for previous / next file')].filter(Boolean);
  return <div className="contents" onKeyDown={onKeyDown}>
    <header className={`flex h-11 items-center gap-2 pl-4 pr-2 ${hdrBar}`}>
      <h2 id={titleId} className="min-w-0 truncate text-[13px] font-semibold tracking-[-0.01em]">{ko ? '턴 변경 사항' : 'Turn diff'}</h2>
      {files.length > 1 && <button type="button" aria-expanded={navOpen} aria-controls={uid + '-nav'} title={ko ? '파일 목록 펼치기/접기' : 'Show or hide the file list'} onClick={() => setNavOpen(v => !v)} className="inline-flex h-7 shrink-0 cursor-pointer items-center gap-0.5 whitespace-nowrap rounded-[5px] px-1 text-[11px] text-[var(--ink-muted)] tabular transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]">
        <ChevronRight size={12} aria-hidden="true" className={chevron + (navOpen ? 'rotate-90' : '')}/>{ko ? `파일 ${files.length}개` : `${files.length} files`}
      </button>}
      <Stat {...total} className="text-[11px]"/>
      <button type="button" className={iconBtn + ' ml-auto shrink-0 whitespace-nowrap'} disabled={!diff} onClick={() => void copy('', diff)}><Copy size={13} aria-hidden="true"/>{copyLabel('') || (ko ? '복사' : 'Copy')}</button>
      <button type="button" onClick={onClose} aria-label={ko ? '닫기' : 'Close'} className={iconBtn + ' w-7 shrink-0 justify-center px-0'}><X size={15}/></button>
      <span role="status" className="sr-only">{copied ? copyLabel(copied.key) : ''}</span>
    </header>
    {truncated && <p data-diff-truncated className={`px-4 py-1.5 text-[11px] text-[var(--ink-muted)] ${hdrBar}`}>{ko ? '변경 사항이 커서 앞부분만 표시됩니다.' : 'Large diff — showing a partial preview.'}</p>}
    {files.length > 1 && <nav id={uid + '-nav'} hidden={!navOpen} aria-label={ko ? '변경된 파일' : 'Changed files'} className={`flex gap-1.5 overflow-x-auto px-3 py-2 ${hdrBar}`}>
      {files.map(f => <button key={f.file} type="button" title={f.file} className={chipCls} onClick={() => jump(f.file)}>
        <span className="max-w-[14rem] truncate">{f.file.split('/').pop() || (ko ? '변경' : 'changes')}</span><Stat added={f.added} removed={f.removed} lines={f.rows.length}/>
      </button>)}
    </nav>}
    <div ref={scroller} data-diff-scroll tabIndex={0} role="region" aria-label={ko ? '변경 내용' : 'Diff content'} className="min-h-0 flex-1 overflow-y-auto focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--signal)]">
      {!files.length && <p className="px-4 py-10 text-center text-[13px] text-[var(--ink-muted)]">{ko ? '변경 사항이 없습니다.' : 'No changes yet.'}</p>}
      {files.map((f, i) => {
        const closed = !!f.file && collapsed.has(f.file), body = `${uid}-file-${i}`, note = copyLabel(f.file), copyPath = ko ? '경로 복사' : 'Copy path';
        return <section key={f.file} ref={el => { if (el) sections.current.set(f.file, el); else sections.current.delete(f.file); }} className="scroll-mt-0 px-3 pb-3">
          {f.file && <div className="sticky top-0 z-10 -mx-3 flex items-center gap-1 bg-[var(--chat-canvas)] py-1 pl-2.5 pr-2">
            <h3 className="min-w-0 flex-1 font-mono text-[11.5px] font-medium text-[var(--ink)]">
              <button type="button" title={f.file} aria-expanded={!closed} aria-controls={body} onClick={() => toggle(f.file)} className="flex w-full cursor-pointer items-center gap-1.5 rounded-[5px] px-1 py-1 text-left transition-colors hover:bg-[var(--surface-hover)] focus-visible:-outline-offset-2">
                <ChevronRight size={13} aria-hidden="true" className={chevron + 'text-[var(--ink-muted)] ' + (closed ? '' : 'rotate-90')}/>
                <span dir="rtl" className="min-w-0 truncate text-left"><bdi>{f.file}</bdi></span><Stat added={f.added} removed={f.removed} lines={f.rows.length} className="shrink-0"/>
              </button>
            </h3>
            <button type="button" aria-label={copyPath} title={note || copyPath} onClick={() => void copy(f.file, f.file)} className={iconBtn + ' w-7 shrink-0 justify-center px-0'}>
              {!note ? <Copy size={12} aria-hidden="true"/> : copied?.ok ? <Check size={12} aria-hidden="true" className="text-[var(--ok-ink)]"/> : <X size={12} aria-hidden="true" className="text-[var(--danger-ink)]"/>}
            </button>
          </div>}
          <div id={body} hidden={closed} className={f.file ? '' : 'pt-3'}><FileRows section={f} hideHeaders={!!f.file} ko={ko} onCommentLine={commentProp} threadKey={threadKey} drafts={drafts}/></div>
        </section>;
      })}
    </div>
    {files.length > 0 && hints.length > 0 && <p className="shrink-0 border-t border-[var(--chat-header-border)] px-4 py-1.5 text-[11px] text-[var(--ink-muted)]">{hints.join(' · ')}</p>}
  </div>;
}
export function DiffPanel({ diff, truncated, threadKey, drafts, ko, onClose, onCommentLine }: DiffInspectorProps) {
  return <aside data-diff-panel tabIndex={-1} aria-labelledby="turn-diff-panel-title" className="ws-right-panel flex h-full min-h-0 min-w-0 shrink-0 flex-col border-l border-[var(--chat-header-border)] bg-[var(--chat-canvas)] text-[var(--ink)] outline-none">
    <RightPanelResize panel="diff" ko={ko}/>
    <DiffInspector key={threadKey} diff={diff} truncated={truncated} threadKey={threadKey} drafts={drafts} ko={ko} onClose={onClose} onCommentLine={onCommentLine} titleId="turn-diff-panel-title"/>
  </aside>;
}
