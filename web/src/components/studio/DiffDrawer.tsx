import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Copy, MessageSquarePlus, Plus, X } from 'lucide-react';
import { isComposerSendKey, sendKeyLabel, useComposerGuard, useComposerSendKey } from './composerInput';

export type DiffLineComment = { file: string; line: string; comment: string; lineNumber: number; oldLineNumber?: number; newLineNumber?: number };
type DiffRow = { line: string; kind: 'header' | 'meta' | 'add' | 'remove' | 'context' | 'eof'; oldLineNumber?: number; newLineNumber?: number };
type ParsedFile = { file: string; added: number; removed: number; rows: DiffRow[] };
type StatData = { added: number; removed: number; lines: number };
type CommentHandler = (payload: DiffLineComment) => void;

const gitEsc: Record<string, string> = { a: '\x07', b: '\b', t: '\t', n: '\n', v: '\v', f: '\f', r: '\r', '"': '"', '\\': '\\' };
const utf8 = new TextDecoder(), gitHeader = /^diff --git ("(?:\\.|[^"\\])*"|.+?) ("(?:\\.|[^"\\])*"|b\/.*|\S+)$/, hunkHeader = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/;
const PREVIEW_LINES = 400, statCache = new Map<string, StatData>(), parseCache = new Map<string, ParsedFile[]>();
const iconBtn = 'inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-[5px] px-2 text-[12px] text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:opacity-40 disabled:hover:bg-transparent';
const plusBtn = 'grid size-4 place-items-center rounded-[4px] bg-[var(--chat-accent)] text-[var(--chat-send-ink)] shadow-sm transition-opacity focus-visible:opacity-100 group-hover/line:opacity-100 ';
const chipCls = 'inline-flex h-6 shrink-0 cursor-pointer items-center gap-1.5 rounded-[5px] border border-[var(--chat-pill-border)] bg-[var(--chat-pill-bg)] px-2 font-mono text-[11px] text-[var(--ink-secondary)] transition-colors hover:border-[var(--border-strong)] hover:text-[var(--ink)]';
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
  let sec: ParsedFile | undefined, awaitP = false, gitP = false, oldR = 0, newR = 0, oldL = 1, newL = 1;
  const start = (file: string) => { const p: ParsedFile = { file, rows: [], added: 0, removed: 0 }; secs.push(p); oldR = newR = 0; oldL = newL = 1; awaitP = gitP = false; return p; };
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
      if (h) { oldL = +h[1]; oldR = +(h[2] ?? 1); newL = +h[3]; newR = +(h[4] ?? 1); awaitP = false; }
      else if (line[0] === '\\') row.kind = 'eof'; // "\ No newline at end of file" annotates the previous line; it is not one.
      else if (line[0] === '+' || line[0] === '-' || line[0] === ' ') {
        awaitP = false; row.kind = line[0] === '+' ? 'add' : line[0] === '-' ? 'remove' : 'context';
        if (row.kind !== 'add') { row.oldLineNumber = oldL++; if (oldR) oldR--; }
        if (row.kind !== 'remove') { row.newLineNumber = newL++; if (newR) newR--; }
        if (row.kind === 'add') sec.added++; else if (row.kind === 'remove') sec.removed++;
      }
      sec.rows.push(row);
    }
  }
  const files = new Map<string, ParsedFile>();
  for (const p of secs) { const cur = files.get(p.file); if (!cur) files.set(p.file, p); else { cur.added += p.added; cur.removed += p.removed; cur.rows.push(...p.rows); } }
  return Array.from(files.values());
});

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
    else if (ch === 32) { if (oldR) oldR--; if (newR) newR--; }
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

function CommentInput({ ko, onSubmit, onCancel }: { ko: boolean; onSubmit: (c: string) => void; onCancel: () => void }) {
  const [draft, setDraft] = useState(''), guard = useComposerGuard(), [sendKey] = useComposerSendKey(), keyName = sendKeyLabel(sendKey);
  return <span {...guard.formEvents} className="sticky left-0 flex w-full items-center gap-2 border-y border-[var(--chat-card-border)] bg-[var(--chat-raised)] px-3 py-1.5 font-[family-name:var(--chat-font)]">
    <MessageSquarePlus size={13} aria-hidden="true" className="shrink-0 text-[var(--chat-accent-ink)]"/>
    <input autoFocus value={draft} onChange={e => setDraft(e.target.value)} aria-label={ko ? '줄 코멘트' : 'Line comment'} placeholder={ko ? `코멘트 입력 후 ${keyName} → 채팅 입력창에 바로 삽입` : `Comment, then ${keyName} → inserted into the chat composer`}
      onKeyDown={e => { if (guard.blocked()) return; if (e.key === 'Enter') { e.preventDefault(); if (isComposerSendKey(e, sendKey) && draft.trim()) onSubmit(draft.trim()); } else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); onCancel(); } }}
      className="min-w-0 flex-1 bg-transparent text-[12px] text-[var(--ink)] outline-none placeholder:text-[var(--ink-muted)]"/>
    <button type="button" onClick={onCancel} aria-label={ko ? '취소' : 'Cancel'} className="grid size-5 shrink-0 place-items-center rounded text-[var(--ink-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]"><X size={12}/></button>
  </span>;
}

const FileRows = memo(function FileRows({ section, file = section.file, hideHeaders, ko, onCommentLine }: { section: ParsedFile; file?: string; hideHeaders?: boolean; ko: boolean; onCommentLine?: CommentHandler }) {
  const [expanded, setExpanded] = useState(false), [commenting, setCommenting] = useState<string | null>(null), [prev, setPrev] = useState(section);
  if (prev !== section) { setPrev(section); setCommenting(null); setExpanded(false); }
  const rows = useMemo(() => (hideHeaders ? section.rows.filter(r => r.kind !== 'header') : section.rows), [section, hideHeaders]);
  const visible = expanded ? rows : rows.slice(0, PREVIEW_LINES);
  return <>
    <pre className="overflow-x-auto rounded-lg border border-[var(--chat-card-border)] bg-[var(--chat-code-bg)] py-1.5 font-mono text-[11px] leading-relaxed text-[var(--ink)]">
      {visible.map(({ kind, line, newLineNumber, oldLineNumber }, i) => {
        const lineNumber = newLineNumber ?? oldLineNumber, target = `${file}:${lineNumber ?? ''}:${i}`;
        if (!onCommentLine || lineNumber === undefined) return <span key={target} className={'block min-h-[1lh] w-max min-w-full px-3 ' + rowTone[kind]}>{line}</span>;
        const open = commenting === target;
        return <span key={target} className="block">
          <span className={'group/line flex min-h-[1lh] w-max min-w-full pr-3 ' + rowTone[kind]}>
            <span className="sticky left-0 flex w-6 shrink-0 items-center justify-center">
              <button type="button" aria-label={ko ? '이 줄에 코멘트' : 'Comment on this line'} aria-expanded={open} onClick={() => setCommenting(open ? null : target)} className={plusBtn + (open ? 'opacity-100' : 'opacity-0')}><Plus size={11} strokeWidth={2.5} aria-hidden="true"/></button>
            </span>
            <span>{line}</span>
          </span>
          {open && <CommentInput ko={ko} onCancel={() => setCommenting(null)} onSubmit={comment => { onCommentLine({ file, line, lineNumber, oldLineNumber, newLineNumber, comment }); setCommenting(null); }}/>}
        </span>;
      })}
    </pre>
    {!expanded && rows.length > PREVIEW_LINES && <button type="button" className={iconBtn} onClick={() => setExpanded(true)}>{ko ? `더 보기 · 전체 ${rows.length}줄` : `Show all ${rows.length} lines`}</button>}
  </>;
});

export const UnifiedDiff = memo(function UnifiedDiff({ diff, file, ko = false, onCommentLine }: { diff: string; file?: string; ko?: boolean; onCommentLine?: CommentHandler }) {
  return <>{useMemo(() => parseDiff(diff), [diff]).map(s => <FileRows key={s.file || file || ''} section={s} file={s.file || file} hideHeaders={file !== undefined} ko={ko} onCommentLine={onCommentLine}/>)}</>;
});

interface DiffInspectorProps { diff: string; threadKey?: string; ko: boolean; onClose: () => void; onCommentLine?: CommentHandler; }
function DiffInspector({ diff, ko, onClose, onCommentLine, titleId }: DiffInspectorProps & { titleId: string }) {
  const [feedback, setFeedback] = useState(''), fbTimer = useRef<number | null>(null), sections = useRef(new Map<string, HTMLElement>()), commentRef = useRef(onCommentLine);
  useLayoutEffect(() => { commentRef.current = onCommentLine; });
  const files = useMemo(() => parseDiff(diff), [diff]), total = useMemo(() => diffStat(diff), [diff]);
  const stableComment = useCallback((p: DiffLineComment) => commentRef.current?.(p), []), commentProp = onCommentLine ? stableComment : undefined;
  useEffect(() => { setFeedback(''); return () => { if (fbTimer.current != null) clearTimeout(fbTimer.current); }; }, [diff]);
  return <>
    <header className={`flex h-11 items-center gap-2 pl-4 pr-2 ${hdrBar}`}>
      <h2 id={titleId} className="text-[13px] font-semibold tracking-[-0.01em]">{ko ? '턴 변경 사항' : 'Turn diff'}</h2>
      {files.length > 1 && <span className="text-[11px] text-[var(--ink-muted)] tabular">{ko ? `파일 ${files.length}개` : `${files.length} files`}</span>}
      <Stat {...total} className="text-[11px]"/>
      <button type="button" className={iconBtn + ' ml-auto'} disabled={!diff} onClick={async () => {
        try { await navigator.clipboard.writeText(diff); setFeedback(ko ? '복사됨' : 'Copied'); } catch { setFeedback(ko ? '복사 실패' : 'Copy failed'); }
        if (fbTimer.current != null) clearTimeout(fbTimer.current); fbTimer.current = window.setTimeout(() => setFeedback(''), 1800);
      }}><Copy size={13} aria-hidden="true"/><span role="status">{feedback || (ko ? '복사' : 'Copy')}</span></button>
      <button type="button" onClick={onClose} aria-label={ko ? '닫기' : 'Close'} className={iconBtn + ' w-7 justify-center px-0'}><X size={15}/></button>
    </header>
    {files.some(f => f.file) && <nav aria-label={ko ? '변경된 파일' : 'Changed files'} className={`flex gap-1.5 overflow-x-auto px-3 py-2 ${hdrBar}`}>
      {files.map(f => <button key={f.file} type="button" title={f.file} className={chipCls} onClick={() => sections.current.get(f.file)?.scrollIntoView({ block: 'start', behavior: window.matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth' })}>
        <span className="max-w-[14rem] truncate">{f.file.split('/').pop() || (ko ? '변경' : 'changes')}</span><Stat added={f.added} removed={f.removed} lines={f.rows.length}/>
      </button>)}
    </nav>}
    <div className="min-h-0 flex-1 overflow-y-auto">
      {!files.length && <p className="px-4 py-10 text-center text-[13px] text-[var(--ink-muted)]">{ko ? '변경 사항이 없습니다.' : 'No changes yet.'}</p>}
      {files.map(f => <section key={f.file} ref={el => { if (el) sections.current.set(f.file, el); else sections.current.delete(f.file); }} className="scroll-mt-0 px-3 pb-3">
        {f.file && <h3 title={f.file} className="sticky top-0 z-10 -mx-3 flex items-center gap-2 bg-[var(--chat-canvas)] px-4 py-2 font-mono text-[11.5px] font-medium text-[var(--ink)]"><span dir="rtl" className="min-w-0 truncate text-left"><bdi>{f.file}</bdi></span><Stat added={f.added} removed={f.removed} lines={f.rows.length} className="shrink-0"/></h3>}
        <div className={f.file ? '' : 'pt-3'}><FileRows section={f} hideHeaders={!!f.file} ko={ko} onCommentLine={commentProp}/></div>
      </section>)}
    </div>
    {onCommentLine && files.length > 0 && <p className="shrink-0 border-t border-[var(--chat-header-border)] px-4 py-1.5 text-[11px] text-[var(--ink-muted)]">{ko ? '줄에 마우스를 올리고 + 를 눌러 코멘트를 남기세요.' : 'Hover a line and press + to comment on it.'}</p>}
  </>;
}
export function DiffPanel({ diff, threadKey, ko, onClose, onCommentLine }: DiffInspectorProps) {
  return <aside aria-labelledby="turn-diff-panel-title" className="flex h-full min-h-0 w-[clamp(280px,23.5vw,440px)] min-w-0 max-w-[50%] shrink flex-col border-l border-[var(--chat-header-border)] bg-[var(--chat-canvas)] text-[var(--ink)]">
    <DiffInspector key={threadKey} diff={diff} ko={ko} onClose={onClose} onCommentLine={onCommentLine} titleId="turn-diff-panel-title"/>
  </aside>;
}
