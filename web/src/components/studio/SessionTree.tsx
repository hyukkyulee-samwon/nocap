import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState, type MouseEvent, type RefObject } from 'react';
import { Archive, ArrowUpRight, ChevronRight, Columns2, FolderGit2, GitBranch, Plus, Trash2 } from 'lucide-react';
import type { HarnessThreadSummary, ProviderKind, SessionSummary } from '../../types';
import { privateChatTitle } from '../../utils';
import { ProviderMark, providerStyle } from './ProviderControlsBar';
import { formatRelativeTime, StatusDot, useStoredState } from './sessionChrome';

export const providerOrder: ProviderKind[] = ['antigravity', 'claude', 'codex'];
export type RowState = 'approval' | 'streaming' | 'running' | 'live' | 'idle';
export type AgentStatus = 'needs_you' | 'working' | 'done' | 'idle';
export type ProviderFilter = 'all' | ProviderKind;
export interface ChatRow { key: string; provider: ProviderKind; title: string; project: string; cwd: string | null; updatedAt: string; time: number; state: RowState; approvals: number; session?: SessionSummary; thread?: HarnessThreadSummary; matchRole?: string; matchSnippet?: string; }
export interface OrcaHerdrSidebarProps {
  rows: ChatRow[]; unreadDoneIds?: Set<string>; searching?: boolean; filter?: ProviderFilter; onFilterChange?: (f: ProviderFilter) => void;
  ko: boolean; privacy: boolean; isSelected: (row: ChatRow) => boolean; isSplit?: (row: ChatRow) => boolean;
  onOpen: (row: ChatRow) => void; onOpenSplit?: (row: ChatRow) => void; onOpenNative: (s: SessionSummary) => void;
  onRemoveWorktree?: (root: string) => void; onNewChat: (p: ProviderKind, cwd?: string | null) => void; newChatProvider?: ProviderKind;
}

const WS_PROVIDERS: ProviderKind[] = ['codex', 'claude', 'antigravity'];
const GENERAL = '워크스페이스 없음', GENERAL_KEY = 'project:', ROWS_SHOWN = 6, OPEN_DEFAULT = 4, ARCHIVE_MS = 14 * 86_400_000;
const WT_RE = /\/(\.nocap-worktrees|\.claude\/+worktrees)\/+(?:\.\/+)*([^/]+)/g;
const rankOf: Record<AgentStatus, number> = { needs_you: 0, working: 1, done: 2, idle: 3 };
const filterLbl: Record<ProviderFilter, [string, string]> = { all: ['All', '전체'], codex: ['Codex', 'Codex'], claude: ['Claude', 'Claude'], antigravity: ['AGY', 'AGY'] };
const normP = (raw?: string | null) => (raw ?? '').normalize('NFC').trim();
const baseName = (cwd?: string | null) => cwd?.split('/').filter(Boolean).pop() ?? '';
const isScratch = (cwd?: string | null) => !!cwd && cwd.includes('/scratch-workspaces/');
const readFilter = (r: string | null): ProviderFilter => (r === 'antigravity' || r === 'claude' || r === 'codex' ? r : 'all');
const readProjects = (r: string | null): Record<string, boolean> => { const p: unknown = r ? JSON.parse(r) : {}; return !p || typeof p !== 'object' || Array.isArray(p) ? {} : Object.fromEntries(Object.entries(p).filter(([, v]) => typeof v === 'boolean')); };
const toggleIn = (id: string) => (prev: ReadonlySet<string>) => { const n = new Set(prev); if (!n.delete(id)) n.add(id); return n; };

export const stripMarkdownPreview = (raw: string) => raw.replace(/```[\s\S]*?```/g, ' [code] ').replace(/\[([^\]]+)\]\([^)]+\)/g, '$1').replace(/[*_`#>~]+/g, '').replace(/\s+/g, ' ').trim();
export function detectWorktree(cwd?: string | null) {
  if (!cwd) return null;
  let repoRoot: string | undefined, slug = '', managed: string | null = null;
  const enclosing: string[] = [];
  // Group by the first checkout, act on the last, and protect all managed ancestors.
  for (const m of cwd.matchAll(WT_RE)) {
    repoRoot ??= cwd.slice(0, m.index).normalize('NFC');
    slug = m[2];
    managed = m[1] === '.nocap-worktrees' ? cwd.slice(0, m.index + m[0].length) : null;
    if (managed) enclosing.push(managed);
  }
  if (repoRoot === undefined) return null;
  if (!cwd.startsWith('/') || /\/\.{1,2}(?:\/|$)/.test(cwd)) managed = null;
  return { slug: slug.normalize('NFC'), repoRoot, managed, enclosing };
}
const repoRoot = (cwd: string | null, wt: ReturnType<typeof detectWorktree>) => (cwd ? (wt?.repoRoot ?? cwd).normalize('NFC').replace(/\/+$/, '') || '/' : null);
export const managedWt = (cwd: string | null) => detectWorktree(cwd)?.managed ?? null;
const worktreeKey = (path: string) => path.normalize('NFC').replace(/\/(?:\.?\/)+/g, '/');
const threadState = (t: HarnessThreadSummary): { state: RowState; approvals: number } => {
  const approvals = t.pending_approval_count || (t.status === 'needs_approval' ? 1 : 0);
  return approvals ? { state: 'approval', approvals } : { state: t.active_turn_id || t.status === 'running' || t.status === 'stopping' ? 'streaming' : 'live', approvals: 0 };
};
const classifyRow = (row: ChatRow, unread?: Set<string>): AgentStatus => {
  if (row.state === 'approval') return 'needs_you';
  if (row.state === 'streaming') return 'working';
  const id = row.thread?.thread_id;
  if (unread?.has(row.key) || (id && (unread?.has(id) || unread?.has('live:' + id)))) return 'done';
  return row.state === 'running' ? 'working' : 'idle';
};

export function toRows(sessions: SessionSummary[], linked: Map<string, HarnessThreadSummary>, threads: HarnessThreadSummary[]): ChatRow[] {
  const cwdProject = new Map<string, string>();
  const rows: ChatRow[] = sessions.map(s => {
    const key = `${s.provider}:${s.id}`, thread = linked.get(key), live = thread ? threadState(thread) : undefined;
    const own = Date.parse(s.updated_at) || 0, tTime = thread ? Date.parse(thread.updated_at) || 0 : 0;
    const cwdBase = normP(baseName(s.cwd)), project = normP(s.project) || (isScratch(s.cwd) ? '' : cwdBase);
    if (s.cwd && project && project !== cwdBase) { const n = s.cwd.normalize('NFC').replace(/\/+$/, ''); if (n) cwdProject.set(`${s.provider}:${n}`, project); }
    return { key, provider: s.provider, session: s, thread, project, cwd: s.cwd ?? thread?.cwd ?? null, updatedAt: thread && tTime > own ? thread.updated_at : s.updated_at, time: Math.max(own, tTime), title: stripMarkdownPreview(s.title), state: live?.state ?? (s.status === 'active' ? 'running' : 'idle'), approvals: live?.approvals ?? 0 };
  });
  for (const t of threads) {
    const norm = t.cwd ? t.cwd.normalize('NFC').replace(/\/+$/, '') : '';
    const project = (norm && cwdProject.get(`${t.provider}:${norm}`)) || (isScratch(t.cwd) ? (t.provider === 'claude' ? 'Claude Scratch' : '') : normP(baseName(t.cwd)));
    rows.push({ key: 'live:' + t.thread_id, provider: t.provider, thread: t, project, cwd: t.cwd ?? null, title: t.title, updatedAt: t.updated_at, time: Date.parse(t.updated_at) || 0, ...threadState(t) });
  }
  return rows.sort((a, b) => b.time - a.time);
}

export function countChats(sessions: SessionSummary[], linked: Map<string, HarnessThreadSummary>, threads: HarnessThreadSummary[]) {
  const c: Record<ProviderFilter, number> = { all: 0, antigravity: 0, claude: 0, codex: 0 }, paired = new Set<string>();
  for (const s of sessions) {
    const t = linked.get(`${s.provider}:${s.id}`);
    if (t?.cli_sessions?.length) continue;
    if (t) paired.add(t.thread_id);
    c[s.provider]++;
  }
  for (const t of threads) if (!paired.has(t.thread_id)) c[t.provider]++;
  c.all = c.antigravity + c.claude + c.codex; return c;
}

export const ClaudeProfilePill = memo(function ClaudeProfilePill({ session, privacy, ko, variant = 'header', className = 'shrink-0' }: { session: SessionSummary; privacy: boolean; ko: boolean; variant?: 'header' | 'row'; className?: string }) {
  const label = session.profile_label?.trim(); if (session.provider !== 'claude' || !label) return null;
  const display = privacy ? (ko ? '전용 프로필' : 'Isolated profile') : label;
  return <span title={display} className={'min-w-0 truncate rounded-[4px] border border-[var(--border)] bg-[var(--surface-subtle)] font-mono text-[var(--ink-secondary)] ' + (variant === 'row' ? 'max-w-[38%] px-1.5 text-[10px] font-normal leading-4 ' + className : 'block w-fit max-w-48 px-2 py-0.5 text-[11px]')}>{display}</span>;
});

const Chev = ({ open, size = 12 }: { open: boolean; size?: number }) => <ChevronRight size={size} aria-hidden="true" className={'shrink-0 text-[var(--ink-muted)] transition-transform ' + (open ? 'rotate-90' : '')}/>;
const hoverRow = 'cursor-pointer rounded-[6px] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]';
const pill = 'inline-flex min-w-0 shrink items-center gap-0.5 truncate rounded-[4px] border border-[var(--border)] bg-[var(--surface-subtle)] px-1 font-mono text-[10px] font-normal leading-4 text-[var(--ink-muted)]';
const rowBtn = `flex w-full min-w-0 overflow-hidden items-center gap-1.5 rounded-[6px] border border-transparent py-[5px] px-1.5 text-left text-[12.5px] leading-snug text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] aria-[current=true]:border-[var(--border-strong)] aria-[current=true]:bg-[var(--surface)] aria-[current=true]:font-medium aria-[current=true]:text-[var(--ink)] aria-[current=true]:shadow-[0_1px_0_rgba(0,0,0,0.04)] data-[split]:text-[var(--ink)]`;
const actBtn = 'cursor-pointer rounded-[5px] p-0.5 text-[var(--ink-muted)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]';
const hoverBar = 'opacity-0 transition-opacity focus-visible:opacity-100 [@media(hover:none)]:opacity-100 pointer-events-none group-hover/row:pointer-events-auto group-focus-within/row:pointer-events-auto [@media(hover:none)]:pointer-events-auto absolute right-1 top-1/2 flex -translate-y-1/2 items-center gap-px rounded-[5px] border border-[var(--border)] bg-[var(--bg)] px-0.5 shadow-xs group-focus-within/row:opacity-100 group-hover/row:opacity-100';

// CLIs this chat ran on before its current one, in the order it last left them. One with no session was only passed through.
// Only the last visit of each CLI counts: relayText takes the final entry as the one right before the current CLI.
const relayOf = (t?: HarnessThreadSummary): ProviderKind[] => [...new Set((t?.cli_sessions ?? []).filter(s => s.native_resume_id && s.provider !== t?.provider).map(s => s.provider).reverse())].reverse().slice(-2);
const relayText = (from: ProviderKind[], to: ProviderKind, ko: boolean) => { const n = from.map(p => providerStyle[p].short), last = n.pop(); return `${ko ? 'CLI 전환' : 'CLI switch'}: ${last} → ${providerStyle[to].short}${n.length ? ` (${ko ? '이전' : 'earlier'}: ${n.join(', ')})` : ''}`; };
type Pane = 'main' | 'split';
const PaneMark = ({ pane, ko, className }: { pane: Pane; ko: boolean; className: string }) => { const l = pane === 'split' ? (ko ? '분할 창에 열림' : 'Open in split pane') : (ko ? '기본 창에 열림' : 'Open in main pane');
  return <span role="img" aria-label={l} title={l} className={'h-[9px] w-[11px] shrink-0 gap-px ' + className}>{(['main', 'split'] as const).map(p => <span key={p} className={'flex-1 rounded-[1.5px] border border-[var(--ink-secondary)] ' + (p === pane ? 'bg-[var(--ink-secondary)]' : '')}/>)}</span>; };

interface ActionsRef { onOpen: (r: ChatRow) => void; onOpenSplit?: (r: ChatRow) => void; onOpenNative: (s: SessionSummary) => void; onRemoveWorktree?: (root: string) => void; rowByKey: Map<string, ChatRow>; }
interface RowProps { row: ChatRow; status: AgentStatus; timeLabel: string; selected: boolean; pane?: Pane; hasSplit: boolean; cleanupRoot: string | null; projectLabel?: string; inbox?: boolean; ko: boolean; privacy: boolean; actionsRef: RefObject<ActionsRef>; }

const WorkspaceRow = memo(function WorkspaceRow({ row, status, timeLabel, selected, pane, hasSplit, cleanupRoot, projectLabel, inbox, ko, privacy, actionsRef }: RowProps) {
  const name = providerStyle[row.provider].short, title = privacy ? privateChatTitle(name, ko) : row.title || (ko ? '새 대화' : 'New chat');
  const wt = inbox ? null : detectWorktree(row.cwd), session = inbox ? undefined : row.session, hasActions = hasSplit || !!session || !!cleanupRoot;
  const latest = () => actionsRef.current.rowByKey.get(row.key) ?? row;
  const onClick = (e: MouseEvent) => (e.altKey && actionsRef.current.onOpenSplit ? actionsRef.current.onOpenSplit : actionsRef.current.onOpen)(latest());
  const relay = relayOf(row.thread), relayLbl = row.thread && relay.length > 0 ? relayText(relay, row.thread.provider, ko) : '', tight = projectLabel || wt ? 'hidden @[240px]:flex' : 'flex';
  const rm = ko ? '워크트리 정리' : 'Remove worktree', nat = ko ? `${name} 앱에서 열기` : `Open in ${name}`;
  const sp = (pane === 'split' ? (ko ? '분할 창으로 이동' : 'Go to split pane') : pane === 'main' ? (ko ? '분할 창으로 옮기기 · 서로 바꿈' : 'Move to split pane · swaps panes') : (ko ? '분할 창에서 열기' : 'Open in split pane')) + (ko ? ' (⌥+클릭)' : ' (⌥+Click)');
  return <li className="group/row relative @container">
    <button type="button" aria-current={selected ? 'true' : undefined} data-split={pane === 'split' || undefined} onClick={onClick} title={privacy ? undefined : title} className={rowBtn}>
      <span className="flex w-2 shrink-0 justify-center"><StatusDot status={status} ko={ko}/></span>
      <ProviderMark provider={row.provider} size={13} className="text-[var(--ink)]"/>
      <span className="min-w-12 flex-1 @[240px]:min-w-24">
        <span className="block truncate">{title}</span>
        {!privacy && row.matchSnippet && (
          <span className="mt-0.5 flex items-center gap-1 truncate font-mono text-[10px] font-normal text-[var(--ink-muted)]">
            <span className={row.matchRole === 'user' ? 'shrink-0 rounded-[3px] bg-[var(--signal)]/15 px-1 text-[9px] font-semibold text-[var(--signal)]' : 'shrink-0 rounded-[3px] bg-[var(--well)] px-1 text-[9px] text-[var(--ink-muted)]'}>
              {row.matchRole === 'user' ? (ko ? '프롬프트' : 'Prompt') : row.matchRole === 'assistant' ? (ko ? '응답' : 'Reply') : (ko ? '일치' : 'Match')}
            </span>
            <span className="truncate">{row.matchSnippet}</span>
          </span>
        )}
      </span>
      {relayLbl && <span role="img" aria-label={relayLbl} title={relayLbl} className={'shrink-0 items-center gap-0.5 text-[var(--ink-secondary)] ' + tight}>{relay.map(p => <ProviderMark key={p} provider={p} size={11}/>)}</span>}
      {projectLabel && <span className={pill + ' max-w-[34%]'}><span className="truncate">{projectLabel}</span></span>}
      {wt && <span title={privacy ? undefined : wt.slug} className={pill + ' max-w-[38%]'}><GitBranch size={9.5} aria-hidden="true" className="shrink-0 text-[var(--ok-ink)]"/><span className="truncate">{privacy ? (ko ? '워크트리' : 'worktree') : wt.slug}</span></span>}
      {!inbox && row.provider === 'antigravity' && !row.thread && row.session?.cli_resumable === false && <span className={pill} title={ko ? 'Antigravity 앱 전용 대화' : 'Lives in the Antigravity app'}><span className="truncate">{ko ? 'Mac 앱' : 'Mac app'}</span></span>}
      {session && <ClaudeProfilePill session={session} privacy={privacy} ko={ko} variant="row" className={wt ? 'hidden shrink @[240px]:block' : 'shrink'}/>}
      {row.approvals > 1 && <span className="shrink-0 font-mono-num text-[10px] font-semibold text-[var(--warn-ink)]">{row.approvals}</span>}
      {pane && <PaneMark pane={pane} ko={ko} className={pane === 'main' ? tight : 'flex'}/>}
      <time dateTime={row.updatedAt} className={'shrink-0 font-mono-num text-[10.5px] font-normal text-[var(--ink-muted)] ' + (hasActions ? 'group-focus-within/row:invisible group-hover/row:invisible' : '')}>{timeLabel}</time>
    </button>
    {hasActions && <span className={hoverBar}>
      {cleanupRoot && <button type="button" onClick={() => actionsRef.current.onRemoveWorktree?.(cleanupRoot)} title={rm} aria-label={privacy ? rm : `${rm} · ${wt?.slug}`} className={actBtn}><Trash2 size={13}/></button>}
      {hasSplit && <button type="button" onClick={() => actionsRef.current.onOpenSplit?.(latest())} title={sp} aria-label={sp} className={actBtn}><Columns2 size={13}/></button>}
      {session && <button type="button" onClick={() => { const s = latest().session; if (s) actionsRef.current.onOpenNative(s); }} title={nat} aria-label={nat} className={actBtn}><ArrowUpRight size={13}/></button>}
    </span>}
  </li>;
}, (a, b) => a.status === b.status && a.timeLabel === b.timeLabel && a.selected === b.selected && a.pane === b.pane && a.hasSplit === b.hasSplit && a.cleanupRoot === b.cleanupRoot &&
  a.projectLabel === b.projectLabel && a.inbox === b.inbox && a.ko === b.ko && a.privacy === b.privacy && a.row.key === b.row.key && a.row.title === b.row.title && a.row.provider === b.row.provider &&
  a.row.state === b.row.state && a.row.approvals === b.row.approvals && a.row.cwd === b.row.cwd && Boolean(a.row.session) === Boolean(b.row.session) && Boolean(a.row.thread) === Boolean(b.row.thread) &&
  a.row.session?.cli_resumable === b.row.session?.cli_resumable && a.row.session?.profile_label === b.row.session?.profile_label &&
  a.row.matchSnippet === b.row.matchSnippet && a.row.matchRole === b.row.matchRole && relayOf(a.row.thread).join() === relayOf(b.row.thread).join());

interface Group { key: string; name: string; pathHint?: string; cwd: string | null; root: string | null; status: AgentStatus; needsYouCount: number; latest: number; rows: ChatRow[]; recent: ChatRow[]; archived: ChatRow[]; }

export function OrcaHerdrSidebar({ rows, unreadDoneIds, searching = false, filter, onFilterChange, onOpenSplit, isSplit, onNewChat, newChatProvider, onRemoveWorktree, ko, privacy, isSelected, onOpen, onOpenNative }: OrcaHerdrSidebarProps) {
  const [ownFilter, setOwnFilter] = useStoredState<ProviderFilter>('nocap-sessions-workspace-filter', readFilter, String);
  const [folded, setFolded] = useStoredState('nocap-sessions-collapsed-workspaces', readProjects, JSON.stringify);
  const [inboxOpen, setInboxOpen] = useState(true), [unfolded, setUnfolded] = useState<ReadonlySet<string>>(() => new Set());
  const [archives, setArchives] = useState<ReadonlySet<string>>(() => new Set()), [autoFolded, setAutoFolded] = useState<ReadonlySet<string>>(() => new Set());
  // A search hides chats, also one that is working in the same worktree.
  const active = filter ?? ownFilter, hasRemove = !!onRemoveWorktree && !searching, hasSplit = !!onOpenSplit;
  const setFilter = (next: ProviderFilter) => { setOwnFilter(next); onFilterChange?.(next); };
  const index = useMemo(() => {
    const counts: Record<ProviderFilter, number> = { all: rows.length, codex: 0, claude: 0, antigravity: 0 };
    const inbox = { needsYou: [] as ChatRow[], working: [] as ChatRow[], done: [] as ChatRow[] };
    const statusByKey = new Map<string, AgentStatus>(), rootByKey = new Map<string, string | null>(), rowByKey = new Map<string, ChatRow>();
    const labels = new Map<string | null, { name: string; pathHint?: string }>(), aliasPrio = new Map<string, number>(), busyWt = new Set<string>(), wtList: [string, string][] = [];
    for (const r of rows) {
      counts[r.provider]++; rowByKey.set(r.key, r);
      const st = classifyRow(r, unreadDoneIds); statusByKey.set(r.key, st);
      if (st === 'needs_you') inbox.needsYou.push(r); else if (st === 'working') inbox.working.push(r); else if (st === 'done') inbox.done.push(r);
      const wt = detectWorktree(r.cwd), root = repoRoot(r.cwd, wt); rootByKey.set(r.key, root);
      if (!labels.has(root)) labels.set(root, { name: root ? (isScratch(root) ? 'Scratch' : baseName(root)) || root : GENERAL });
      if (root) { const name = normP(r.project), prio = wt ? 1 : 2; if (name && name !== baseName(root) && name !== normP(baseName(r.cwd)) && prio > (aliasPrio.get(root) ?? 0)) { labels.set(root, { name }); aliasPrio.set(root, prio); } }
      if (hasRemove) {
        if (st !== 'idle') for (const tree of [wt, detectWorktree(r.thread?.cwd)]) for (const w of tree?.enclosing ?? []) busyWt.add(worktreeKey(w));
        if (wt?.managed) wtList.push([r.key, wt.managed]);
      }
    }
    const nameN = new Map<string, number>(), sufN = new Map<string, number>(), suf = (r: string) => r.split('/').slice(-2).join('/');
    for (const [r, { name }] of labels) { nameN.set(name, (nameN.get(name) ?? 0) + 1); if (r) sufN.set(suf(r), (sufN.get(suf(r)) ?? 0) + 1); }
    for (const [r, l] of labels) if (r && nameN.get(l.name)! > 1) { const s = suf(r); l.pathHint = sufN.get(s) === 1 ? s : r; }
    const cleanupByKey = new Map<string, string>(); for (const [k, w] of wtList) if (!busyWt.has(worktreeKey(w))) cleanupByKey.set(k, w);
    return { counts, inbox, statusByKey, rootByKey, rowByKey, labels, cleanupByKey };
  }, [rows, unreadDoneIds, hasRemove]);
  const groups = useMemo(() => {
    const map = new Map<string, Group>();
    for (const r of rows) {
      if (active !== 'all' && r.provider !== active) continue;
      const root = index.rootByKey.get(r.key) ?? null, key = GENERAL_KEY + (root ?? '');
      let g = map.get(key);
      if (!g) { const l = index.labels.get(root)!; g = { key, name: l.name, pathHint: l.pathHint, cwd: isScratch(root) ? null : root, root, status: 'idle', needsYouCount: 0, latest: r.time, rows: [], recent: [], archived: [] }; map.set(key, g); }
      const s = index.statusByKey.get(r.key) ?? 'idle';
      g.rows.push(r); if (r.time > g.latest) g.latest = r.time; if (rankOf[s] < rankOf[g.status]) g.status = s; if (s === 'needs_you') g.needsYouCount++;
    }
    const now = Date.now(), list = Array.from(map.values()).sort((a, b) => rankOf[a.status] - rankOf[b.status] || b.latest - a.latest);
    for (const g of list) {
      if (g.rows.length <= ROWS_SHOWN) { g.recent = g.rows; continue; }
      for (const r of g.rows) (now - r.time > ARCHIVE_MS && r.state === 'idle' && index.statusByKey.get(r.key) === 'idle' ? g.archived : g.recent).push(r);
      if (!g.recent.length) { g.recent = g.rows; g.archived = []; }
    }
    return list;
  }, [rows, active, index]);
  const actionsRef = useRef<ActionsRef>({ onOpen, onOpenSplit, onOpenNative, onRemoveWorktree, rowByKey: index.rowByKey });
  useLayoutEffect(() => { actionsRef.current = { onOpen, onOpenSplit, onOpenNative, onRemoveWorktree, rowByKey: index.rowByKey }; });
  const selectedKeys = new Set<string>(), splitKeys = new Set<string>(); let firstSel: string | undefined, firstSplit: string | undefined;
  for (const r of rows) { if (isSelected(r)) { selectedKeys.add(r.key); firstSel ??= r.key; } if (isSplit?.(r)) { splitKeys.add(r.key); firstSplit ??= r.key; } }
  const openKeys = splitKeys.size ? new Set([...selectedKeys, ...splitKeys]) : selectedKeys; // rows open in either pane are never folded away
  useEffect(() => setAutoFolded(p => (p.size ? new Set() : p)), [searching, firstSel, firstSplit]);
  const now = Date.now(), labelFor = (root: string | null) => (!root ? (ko ? GENERAL : 'No workspace') : privacy ? (ko ? '워크스페이스' : 'workspace') : index.labels.get(root)!.name);
  const inboxSecs: [AgentStatus, ChatRow[]][] = [['needs_you', index.inbox.needsYou], ['working', index.inbox.working], ['done', index.inbox.done]];
  const inboxTotal = index.inbox.needsYou.length + index.inbox.working.length + index.inbox.done.length;
  const renderRow = (row: ChatRow, status: AgentStatus, inbox?: boolean, projectLabel?: string) => (
    <WorkspaceRow key={row.key} row={row} status={status} timeLabel={formatRelativeTime(row.time || row.updatedAt, ko, now)} selected={selectedKeys.has(row.key)} pane={splitKeys.has(row.key) ? 'split' : splitKeys.size > 0 && selectedKeys.has(row.key) ? 'main' : undefined}
      hasSplit={hasSplit} cleanupRoot={inbox ? null : index.cleanupByKey.get(row.key) ?? null} projectLabel={projectLabel} inbox={inbox} ko={ko} privacy={privacy} actionsRef={actionsRef}/>
  );
  const activeTabCls = 'te-key-primary flex min-w-0 flex-1 cursor-pointer items-center justify-center gap-1 rounded-[5px] px-1 py-1 text-[11px] font-semibold';
  const idleTabCls = 'flex min-w-0 flex-1 cursor-pointer items-center justify-center gap-1 rounded-[5px] px-1 py-1 text-[11px] font-medium text-[var(--ink-muted)] transition-colors hover:text-[var(--ink)]';
  const addBtnCls = 'mr-0.5 shrink-0 cursor-pointer rounded-[5px] p-1 text-[var(--ink-muted)] opacity-60 transition hover:bg-[var(--surface)] hover:text-[var(--ink)] hover:opacity-100 focus-visible:opacity-100 group-hover/proj:opacity-100';
  return <div className="space-y-3">
    {inboxTotal > 0 && <section aria-label={ko ? '인박스' : 'Inbox'} className="sticky top-0 z-10 -mx-2 border-b border-dashed border-[var(--border)] bg-[var(--bg)] px-2 pb-1.5">
      <button type="button" aria-expanded={inboxOpen} onClick={() => setInboxOpen(v => !v)} className="flex w-full cursor-pointer items-center gap-1.5 rounded-[5px] p-1.5 text-left">
        <span className="te-label">{ko ? '인박스' : 'Inbox'} · <span className="font-mono-num">{inboxTotal}</span></span>
        <span className="ml-auto flex items-center gap-2">{inboxSecs.map(([s, l]) => l.length > 0 && <span key={s} className="inline-flex items-center gap-1 font-mono-num text-[10.5px] text-[var(--ink-secondary)]"><StatusDot status={s} ko={ko} still/>{l.length}</span>)}</span>
        <Chev open={inboxOpen}/>
      </button>
      {inboxOpen && <ul className="max-h-56 overflow-y-auto">{inboxSecs.flatMap(([s, l]) => l.map(r => { const root = index.rootByKey.get(r.key) ?? null; return renderRow(r, s, true, (!privacy && index.labels.get(root)?.pathHint) || labelFor(root)); }))}</ul>}
    </section>}
    <section aria-label={ko ? '프로젝트' : 'Projects'}>
      <div role="group" aria-label={ko ? '제공자 필터' : 'Provider filter'} className="te-well mb-2.5 flex items-center gap-0.5 rounded-[7px] p-0.5">
        {(['all', ...WS_PROVIDERS] as ProviderFilter[]).map(id => {
          const isAct = active === id;
          return <button key={id} type="button" aria-pressed={isAct} onClick={() => setFilter(id)} className={isAct ? activeTabCls : idleTabCls}>
            <span className="truncate">{filterLbl[id][ko ? 1 : 0]}</span><span className={`font-mono-num text-[10px] font-normal ${isAct ? 'opacity-80' : 'text-[var(--ink-muted)]'}`}>{index.counts[id]}</span>
          </button>;
        })}
      </div>
      {!groups.length && <p className="te-well rounded-[7px] border-dashed py-8 text-center font-mono text-[11px] text-[var(--ink-muted)]">{searching ? (ko ? '검색 결과가 없습니다.' : 'No chats match your search.') : (ko ? '대화 없음' : 'No chats yet')}</p>}
      <div className="space-y-0.5">{groups.map((g, rank) => {
        const name = labelFor(g.root), hasSel = openKeys.size > 0 && g.rows.some(r => openKeys.has(r.key)), reveal = searching || hasSel;
        const open = reveal ? !autoFolded.has(g.key) : !(folded[g.key] ?? !(rank < OPEN_DEFAULT || g.status !== 'idle'));
        const showAll = searching || unfolded.has(g.key) || g.recent.length <= ROWS_SHOWN + 1, shown = showAll ? g.recent : g.recent.filter((r, i) => i < ROWS_SHOWN || openKeys.has(r.key));
        const revArch = searching || (openKeys.size > 0 && g.archived.some(r => openKeys.has(r.key))), archKey = 'archive:' + g.key, archOpen = revArch ? !autoFolded.has(archKey) : archives.has(g.key);
        const provider = newChatProvider ?? g.rows[0].provider, loc = (!privacy && g.pathHint) || name, addLbl = ko ? `${loc}에서 ${providerStyle[provider].short} 새 대화` : `New ${providerStyle[provider].short} chat in ${loc}`;
        return <div key={g.key}>
          <div className="group/proj flex items-center rounded-[6px] transition-colors hover:bg-[var(--surface-hover)]">
            <button type="button" aria-expanded={open} onClick={() => (reveal ? setAutoFolded(toggleIn(g.key)) : setFolded(p => ({ ...p, [g.key]: open })))} title={g.key === GENERAL_KEY || privacy ? undefined : g.cwd ?? g.name} className="flex min-w-0 flex-1 cursor-pointer items-center gap-1.5 rounded-[6px] px-1 py-1.5 text-left">
              <Chev open={open}/><FolderGit2 size={14} aria-hidden="true" className="shrink-0 text-[var(--ink-muted)]"/>
              <span className={(!privacy && g.pathHint ? 'max-w-[60%] ' : '') + 'min-w-0 truncate text-[12.5px] text-[var(--ink)] ' + (hasSel && !open ? 'font-semibold' : 'font-medium')}>{name}</span>
              {!privacy && g.pathHint && <span className="min-w-0 shrink-[9999] truncate font-mono text-[10px] text-[var(--ink-secondary)]">{g.pathHint}</span>}
              {g.status !== 'idle' && <StatusDot status={g.status} ko={ko}/>}
              {g.needsYouCount > 1 && <span className="shrink-0 font-mono-num text-[10px] font-semibold text-[var(--warn-ink)]">{g.needsYouCount}</span>}
              <span className="ml-auto shrink-0 pl-1 font-mono-num text-[10.5px] text-[var(--ink-muted)]">{g.rows.length}</span>
            </button>
            <button type="button" onClick={() => onNewChat(provider, g.cwd)} title={addLbl} aria-label={addLbl} className={addBtnCls}><Plus size={13}/></button>
          </div>
          {open && <ul className="mb-1.5 ml-[11px] space-y-px border-l border-dashed border-[var(--border)] pl-1.5">
            {shown.map(r => renderRow(r, index.statusByKey.get(r.key) ?? 'idle'))}
            {shown.length < g.recent.length && <li><button type="button" onClick={() => setUnfolded(p => (p.has(g.key) ? p : new Set(p).add(g.key)))} className={`w-full py-1 pl-[26px] pr-1.5 text-left font-mono text-[11px] text-[var(--ink-muted)] ${hoverRow}`}>{ko ? `더 보기 (+${g.recent.length - shown.length})` : `Show more (+${g.recent.length - shown.length})`}</button></li>}
            {g.archived.length > 0 && <li>
              <button type="button" aria-expanded={archOpen} onClick={() => (revArch ? setAutoFolded(toggleIn(archKey)) : setArchives(toggleIn(g.key)))} className={`flex w-full items-center gap-1.5 px-1.5 py-1 text-left text-[11.5px] text-[var(--ink-muted)] ${hoverRow}`}>
                <span className="flex w-2 shrink-0 justify-center"><Chev open={archOpen} size={11}/></span><Archive size={12} aria-hidden="true" className="shrink-0"/><span className="truncate">{ko ? '과거 아카이브' : 'Archive'}</span><span className="ml-auto font-mono-num text-[10.5px]">{g.archived.length}</span>
              </button>
              {archOpen && <ul className="space-y-px">{g.archived.map(r => renderRow(r, 'idle'))}</ul>}
            </li>}
          </ul>}
        </div>;
      })}</div>
    </section>
  </div>;
}
