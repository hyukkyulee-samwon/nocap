import { useMemo, useState, type MouseEvent } from 'react';
import { Archive, ArrowUpRight, ChevronRight, Columns2, Folder, FolderGit2, FolderOpen, Plus } from 'lucide-react';
import type { HarnessThreadSummary, ProviderKind, SessionSummary } from '../../types';
import { ProviderMark, providerStyle } from './ProviderControlsBar';
import { formatRelativeTime, StatusDot, useStoredState } from './sessionChrome';

// The sidebar's conversation list. `OrcaHerdrSidebar` is the project-first
// view: a status inbox on top, then Project → Conversations with all three
// providers side by side. `SessionTree` is the older Provider → Project →
// Conversations view. Live harness threads and archived sessions are the same
// kind of row in both.

/** The order providers appear in throughout the sessions view. */
export const providerOrder: ProviderKind[] = ['antigravity', 'claude', 'codex'];
/** The order of the project-first sidebar's filter and provider lists. */
export const workspaceProviders: ProviderKind[] = ['codex', 'claude', 'antigravity'];

export type RowState = 'approval' | 'streaming' | 'running' | 'live' | 'idle';

export interface ChatRow {
  /** The selection key: `provider:id` for an archive, `live:thread_id` for a thread without one. */
  key: string;
  provider: ProviderKind;
  title: string;
  /** NFC-normalized project name; empty for the General bucket. */
  project: string;
  cwd: string | null;
  updatedAt: string;
  time: number;
  state: RowState;
  approvals: number;
  session?: SessionSummary;
  /** The live thread behind this row: the session's linked one, or the row itself. */
  thread?: HarnessThreadSummary;
}

export interface ProjectNode {
  id: string;
  name: string;
  /** A real directory to start a new chat in, when the project has one. */
  cwd: string | null;
  rows: ChatRow[];
  latest: number;
  active: boolean;
  approvals: number;
  selected: boolean;
  /** Open until the reader says otherwise: recent, busy, or holding the open chat. */
  defaultOpen: boolean;
}

export interface ProviderNode {
  provider: ProviderKind;
  projects: ProjectNode[];
  count: number;
  active: boolean;
  approvals: number;
  selected: boolean;
}

export function stripMarkdownPreview(raw: string): string {
  return raw
    .replace(/```[\s\S]*?```/g, ' [code] ')
    .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
    .replace(/[*_`#>~]+/g, '')
    .replace(/\s+/g, ' ')
    .trim();
}

// macOS hands back decomposed Hangul in paths; composed and decomposed forms
// of one folder name must land in one project.
export const projectName = (raw?: string | null) => (raw ?? '').normalize('NFC').trim();
const baseName = (cwd?: string | null) => cwd?.split('/').filter(Boolean).pop() ?? '';
const isScratch = (cwd?: string | null) => !!cwd && cwd.includes('/scratch-workspaces/');
const isBusy = (state: RowState) => state === 'approval' || state === 'streaming' || state === 'running';

function threadState(thread: HarnessThreadSummary): { state: RowState; approvals: number } {
  const approvals = thread.pending_approval_count || (thread.status === 'needs_approval' ? 1 : 0);
  if (approvals) return { state: 'approval', approvals };
  const turning = !!thread.active_turn_id || thread.status === 'running' || thread.status === 'stopping';
  return { state: turning ? 'streaming' : 'live', approvals: 0 };
}

/** One row per conversation: archived sessions (carrying their live thread, if any), then unlinked live threads. */
export function toRows(sessions: SessionSummary[], linked: Map<string, HarnessThreadSummary>, threads: HarnessThreadSummary[]): ChatRow[] {
  const cwdProjectByProvider = new Map<string, string>();
  const rows: ChatRow[] = sessions.map(session => {
    const key = `${session.provider}:${session.id}`;
    const thread = linked.get(key);
    const live = thread ? threadState(thread) : undefined;
    const own = Date.parse(session.updated_at) || 0;
    const threadTime = thread ? Date.parse(thread.updated_at) || 0 : 0;
    const resolvedProject = projectName(session.project) || (isScratch(session.cwd) ? '' : projectName(baseName(session.cwd)));
    if (session.cwd && resolvedProject) {
      const normCwd = session.cwd.normalize('NFC').replace(/\/+$/, '');
      if (normCwd) cwdProjectByProvider.set(`${session.provider}:${normCwd}`, resolvedProject);
    }
    return {
      key, provider: session.provider, session, thread,
      updatedAt: thread && threadTime > own ? thread.updated_at : session.updated_at, time: Math.max(own, threadTime),
      title: stripMarkdownPreview(session.title),
      project: resolvedProject,
      cwd: session.cwd,
      state: live && live.state !== 'live' ? live.state : session.status === 'active' ? 'running' : live ? 'live' : 'idle',
      approvals: live?.approvals ?? 0,
    };
  });
  for (const thread of threads) {
    // Inherit renamed project labels from sessions sharing the same provider + workspace folder.
    const normCwd = thread.cwd ? thread.cwd.normalize('NFC').replace(/\/+$/, '') : '';
    const project = (normCwd && cwdProjectByProvider.get(`${thread.provider}:${normCwd}`))
      || (isScratch(thread.cwd) ? (thread.provider === 'claude' ? 'Claude Scratch' : '') : projectName(baseName(thread.cwd)));
    rows.push({
      key: 'live:' + thread.thread_id, provider: thread.provider, thread, project, cwd: thread.cwd ?? null,
      title: thread.title, updatedAt: thread.updated_at, time: Date.parse(thread.updated_at) || 0, ...threadState(thread),
    });
  }
  return rows.sort((a, b) => b.time - a.time);
}

/**
 * Conversations per provider for the filter pills: every archived session,
 * plus each live thread that no session row already stands for.
 */
export function countChats(sessions: SessionSummary[], linked: Map<string, HarnessThreadSummary>, threads: HarnessThreadSummary[]) {
  const counts: Record<'all' | ProviderKind, number> = { all: 0, antigravity: 0, claude: 0, codex: 0 };
  const paired = new Set(Array.from(linked.values(), thread => thread.thread_id));
  for (const session of sessions) counts[session.provider]++;
  for (const thread of threads) if (!paired.has(thread.thread_id)) counts[thread.provider]++;
  counts.all = counts.antigravity + counts.claude + counts.codex;
  return counts;
}

// ── Status model ───────────────────────────────────────────────────────────

/** The four things a chat can be asking of the reader, most urgent first. */
export type AgentStatus = 'needs_you' | 'working' | 'done' | 'idle';

const statusRank: Record<AgentStatus, number> = { needs_you: 0, working: 1, done: 2, idle: 3 };

/**
 * `unreadDoneIds` holds chats that finished a turn the reader has not looked at
 * yet, by row key; a live thread's id is accepted too.
 */
export function classifyRowStatus(row: ChatRow, unreadDoneIds?: Set<string>): AgentStatus {
  if (row.state === 'approval') return 'needs_you';
  if (row.state === 'running' || row.state === 'streaming') return 'working';
  if (unreadDoneIds && (unreadDoneIds.has(row.key) || (!!row.thread && unreadDoneIds.has(row.thread.thread_id)))) return 'done';
  return 'idle';
}

export interface WorktreeRef {
  /** The worktree's directory name. */
  slug: string;
  /** The repository the worktree was cut from. */
  repoRoot: string;
}

const WORKTREE_PATH = /^(.*?)\/(?:\.nocap-worktrees|\.claude\/worktrees)\/([^/]+)/;

/** The Git worktree a chat runs in, when its cwd sits under `.nocap-worktrees/` or `.claude/worktrees/`. */
export function detectWorktree(cwd?: string | null): WorktreeRef | null {
  const match = cwd ? WORKTREE_PATH.exec(cwd.normalize('NFC')) : null;
  return match ? { slug: match[2], repoRoot: match[1] } : null;
}

/** The sidebar pill for a worktree chat: `🌿 <slug>`. */
export function worktreeBadge(cwd?: string | null): string | null {
  const worktree = detectWorktree(cwd);
  return worktree ? '🌿 ' + worktree.slug : null;
}

/** The name the General bucket goes by in `ProjectWorkspaceGroup.name`. */
export const GENERAL_PROJECT = '기타';
const GENERAL_KEY = 'project:';

export interface ProjectWorkspaceGroup {
  key: string;
  name: string;
  /** A real directory to start a new chat in, when the project has one. */
  cwd: string | null;
  /** The most urgent status among the project's chats. */
  status: AgentStatus;
  /** Chats that are working or waiting on the reader. */
  activeCount: number;
  needsYouCount: number;
  providers: ProviderKind[];
  /** Newest first. */
  rows: ChatRow[];
}

const trimSlashes = (path: string) => path.normalize('NFC').replace(/\/+$/, '');

/**
 * Every provider's chats under the project they share, most urgent project
 * first and then the most recently active. A chat in a worktree files under
 * the repository it was cut from. `rows` arrive newest first.
 */
export function buildProjectGroups(rows: ChatRow[], unreadDoneIds?: Set<string>): ProjectWorkspaceGroup[] {
  // A repository may carry a renamed project label; its worktrees inherit it.
  const nameByRoot = new Map<string, string>();
  for (const row of rows) {
    if (!row.cwd || !row.project || isScratch(row.cwd) || detectWorktree(row.cwd)) continue;
    const root = trimSlashes(row.cwd);
    if (!nameByRoot.has(root)) nameByRoot.set(root, row.project);
  }
  const groups = new Map<string, ProjectWorkspaceGroup & { latest: number }>();
  for (const row of rows) {
    const worktree = detectWorktree(row.cwd);
    const root = worktree ? trimSlashes(worktree.repoRoot) : null;
    const name = root ? nameByRoot.get(root) ?? (projectName(baseName(root)) || row.project) : row.project;
    const key = GENERAL_KEY + name;
    let group = groups.get(key);
    if (!group) {
      group = { key, name: name || GENERAL_PROJECT, cwd: null, status: 'idle', activeCount: 0, needsYouCount: 0,
        providers: [], rows: [], latest: row.time };
      groups.set(key, group);
    }
    const status = classifyRowStatus(row, unreadDoneIds);
    group.rows.push(row);
    group.latest = Math.max(group.latest, row.time);
    group.cwd ??= root ?? (row.cwd && !isScratch(row.cwd) ? row.cwd : null);
    if (statusRank[status] < statusRank[group.status]) group.status = status;
    if (status === 'needs_you') group.needsYouCount++;
    if (status === 'needs_you' || status === 'working') group.activeCount++;
    if (!group.providers.includes(row.provider)) group.providers.push(row.provider);
  }
  return Array.from(groups.values())
    .sort((a, b) => statusRank[a.status] - statusRank[b.status] || b.latest - a.latest)
    .map(({ latest: _latest, ...group }) => ({
      ...group, providers: workspaceProviders.filter(provider => group.providers.includes(provider)),
    }));
}

export interface InboxRows { needsYou: ChatRow[]; working: ChatRow[]; done: ChatRow[]; }

/** The chats worth a glance right now, each list in the order `rows` arrived. */
export function extractInboxRows(rows: ChatRow[], unreadDoneIds?: Set<string>): InboxRows {
  const inbox: InboxRows = { needsYou: [], working: [], done: [] };
  for (const row of rows) {
    const status = classifyRowStatus(row, unreadDoneIds);
    if (status === 'needs_you') inbox.needsYou.push(row);
    else if (status === 'working') inbox.working.push(row);
    else if (status === 'done') inbox.done.push(row);
  }
  return inbox;
}

/** Conversations a project shows before "show more". */
const WORKSPACE_ROWS_SHOWN = 6;
const ARCHIVE_AFTER_MS = 14 * 86_400_000;

/**
 * A long project keeps its recent and busy chats in view and tucks idle ones
 * older than two weeks into an archive. Short projects, and projects with
 * nothing recent, are left whole.
 */
export function splitArchive(group: ProjectWorkspaceGroup, unreadDoneIds?: Set<string>, now = Date.now()) {
  if (group.rows.length <= WORKSPACE_ROWS_SHOWN) return { recent: group.rows, archived: [] as ChatRow[] };
  const recent: ChatRow[] = [];
  const archived: ChatRow[] = [];
  for (const row of group.rows) {
    const old = now - row.time > ARCHIVE_AFTER_MS && row.state === 'idle' && classifyRowStatus(row, unreadDoneIds) === 'idle';
    (old ? archived : recent).push(row);
  }
  return recent.length ? { recent, archived } : { recent: group.rows, archived: [] as ChatRow[] };
}

/** How many of a provider's most recent projects start out open. */
const OPEN_BY_DEFAULT = 3;

export function buildTree(rows: ChatRow[], order: ProviderKind[], isSelected: (row: ChatRow) => boolean): ProviderNode[] {
  return order.map(provider => {
    const byName = new Map<string, ProjectNode>();
    for (const row of rows) {
      if (row.provider !== provider) continue;
      let node = byName.get(row.project);
      if (!node) {
        node = { id: provider + '/' + row.project, name: row.project, cwd: null, rows: [], latest: row.time,
          active: false, approvals: 0, selected: false, defaultOpen: false };
        byName.set(row.project, node);
      }
      node.rows.push(row);
      node.cwd ??= row.cwd && !isScratch(row.cwd) ? row.cwd : null;
      node.active ||= isBusy(row.state);
      node.approvals += row.approvals;
      node.selected ||= isSelected(row);
    }
    // Busy projects lead; General trails the named ones; otherwise newest first.
    const projects = Array.from(byName.values()).sort((a, b) =>
      Number(b.active) - Number(a.active) || Number(!a.name) - Number(!b.name) || b.latest - a.latest);
    projects.forEach((node, rank) => { node.defaultOpen = rank < OPEN_BY_DEFAULT || node.active || node.selected; });
    return {
      provider, projects,
      count: projects.reduce((sum, node) => sum + node.rows.length, 0),
      active: projects.some(node => node.active),
      approvals: projects.reduce((sum, node) => sum + node.approvals, 0),
      selected: projects.some(node => node.selected),
    };
  });
}

export interface RecentGroup { label: string; running: boolean; rows: ChatRow[]; }

function dayBucket(time: number, ko: boolean): string {
  const now = new Date();
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  if (time >= today) return ko ? '오늘' : 'Today';
  if (time >= today - 86_400_000) return ko ? '어제' : 'Yesterday';
  if (time >= today - 7 * 86_400_000) return ko ? '지난 7일' : 'Previous 7 days';
  return ko ? '이전' : 'Earlier';
}

/** The flat view: what is running now, then everything else by day. `rows` arrive newest first. */
export function buildRecent(rows: ChatRow[], ko: boolean): RecentGroup[] {
  const running = rows.filter(row => isBusy(row.state));
  const groups: RecentGroup[] = running.length ? [{ label: ko ? '실행 중' : 'Running', running: true, rows: running }] : [];
  for (const row of rows) {
    if (isBusy(row.state)) continue;
    const label = dayBucket(row.time, ko);
    const last = groups[groups.length - 1];
    if (last && !last.running && last.label === label) last.rows.push(row);
    else groups.push({ label, running: false, rows: [row] });
  }
  return groups;
}

// ── Collapse state ─────────────────────────────────────────────────────────

const isProvider = (value: unknown): value is ProviderKind => value === 'antigravity' || value === 'claude' || value === 'codex';

function readProviders(raw: string | null): ProviderKind[] {
  const parsed: unknown = raw ? JSON.parse(raw) : [];
  return Array.isArray(parsed) ? parsed.filter(isProvider) : [];
}

function readProjects(raw: string | null): Record<string, boolean> {
  const parsed: unknown = raw ? JSON.parse(raw) : {};
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
  return Object.fromEntries(Object.entries(parsed).filter(([, collapsed]) => typeof collapsed === 'boolean'));
}

/**
 * Which providers and projects are folded. A project is stored only once the
 * reader has clicked it (true = folded, false = opened); until then it follows
 * its smart default.
 */
export function useTreeCollapse() {
  const [providers, setProviders] = useStoredState('nocap-sessions-collapsed-providers', readProviders, JSON.stringify);
  const [projects, setProjects] = useStoredState('nocap-sessions-collapsed-projects', readProjects, JSON.stringify);
  // Projects whose "show more" was used. Held here, above the tree, so the
  // list stays unfolded while the Recent view takes the tree's place.
  const [unfolded, setUnfolded] = useState<ReadonlySet<string>>(() => new Set());
  return {
    providers, projects, unfolded,
    showAll: (id: string) => setUnfolded(prev => prev.has(id) ? prev : new Set(prev).add(id)),
    toggleProvider: (provider: ProviderKind) =>
      setProviders(prev => prev.includes(provider) ? prev.filter(p => p !== provider) : [...prev, provider]),
    setProject: (id: string, collapsed: boolean) => setProjects(prev => ({ ...prev, [id]: collapsed })),
    /** Fold or unfold every listed project. Unfolding opens the providers too. */
    setAll: (ids: string[], collapsed: boolean) => {
      setProjects(prev => ({ ...prev, ...Object.fromEntries(ids.map(id => [id, collapsed])) }));
      if (!collapsed) setProviders([]);
    },
  };
}

export type TreeCollapse = ReturnType<typeof useTreeCollapse>;

export const isProjectOpen = (node: ProjectNode, collapse: TreeCollapse, searching: boolean) =>
  searching || !(collapse.projects[node.id] ?? !node.defaultOpen);

// ── Rows ───────────────────────────────────────────────────────────────────

export function ClaudeProfilePill({ session, privacy, ko, variant = 'header' }: {
  session: SessionSummary; privacy: boolean; ko: boolean; variant?: 'header' | 'row';
}) {
  const label = session.profile_label?.trim();
  if (session.provider !== 'claude' || !label) return null;
  const display = privacy ? (ko ? '전용 프로필' : 'Isolated profile') : label;
  return <span title={display} className={'min-w-0 truncate rounded-full border border-[var(--border)] bg-[var(--surface-subtle)] text-[var(--ink-secondary)] ' +
    (variant === 'row' ? 'max-w-[38%] shrink-0 px-1.5 text-[10px] font-normal leading-4' : 'block w-fit max-w-48 px-2 py-0.5 text-[11.5px]')}>{display}</span>;
}

export interface RowActions {
  ko: boolean;
  privacy: boolean;
  isSelected: (row: ChatRow) => boolean;
  onOpen: (row: ChatRow) => void;
  onOpenNative: (session: SessionSummary) => void;
}

const stateLabel: Record<RowState, [string, string]> = {
  approval: ['Needs approval', '승인 필요'], streaming: ['Streaming', '스트리밍 중'], running: ['Running', '실행 중'],
  live: ['Live chat', '라이브 대화'], idle: ['', ''],
};

const revealOnHover = 'opacity-0 transition-opacity focus-visible:opacity-100 [@media(hover:none)]:opacity-100 ';

function ConversationRow({ row, showProvider, ko, privacy, isSelected, onOpen, onOpenNative }: RowActions & {
  row: ChatRow; showProvider?: boolean;
}) {
  const name = providerStyle[row.provider].short;
  const title = privacy ? (ko ? `${name} 대화` : `${name} chat`) : row.title || (ko ? '새 대화' : 'New chat');
  const state = stateLabel[row.state][ko ? 1 : 0];
  const session = row.session;
  return <li className="group/row relative">
    <button type="button" aria-current={isSelected(row) ? 'true' : undefined} onClick={() => onOpen(row)} title={privacy ? undefined : title}
      className="flex w-full cursor-pointer items-center gap-1.5 rounded-lg py-[5px] pl-1.5 pr-1.5 text-left text-[12.5px] leading-snug text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] aria-[current=true]:bg-[color-mix(in_srgb,var(--ink)_9%,transparent)] aria-[current=true]:font-medium aria-[current=true]:text-[var(--ink)]">
      {showProvider && <ProviderMark provider={row.provider} size={13} className="text-[var(--ink)]"/>}
      {/* A fixed slot, so titles line up whether or not a chat is busy. */}
      <span className="flex w-1.5 shrink-0 justify-center" title={state || undefined} role={state ? 'img' : undefined} aria-label={state || undefined}>
        {isBusy(row.state) ? <StatusDot status={classifyRowStatus(row)} decorative/>
          : row.state === 'live' ? <span className="size-1.5 rounded-full border border-[var(--ink-muted)]"/> : null}
      </span>
      <span className="min-w-0 flex-1 truncate">{title}</span>
      {session && <ClaudeProfilePill session={session} privacy={privacy} ko={ko} variant="row"/>}
      {row.state === 'approval' && <span className="shrink-0 rounded-full bg-[var(--warn-bg)] px-1.5 text-[9.5px] font-semibold leading-4 text-[var(--warn-ink)]">
        {ko ? '승인' : 'Approve'}{row.approvals > 1 ? ` ${row.approvals}` : ''}
      </span>}
      <time dateTime={row.updatedAt} className={'shrink-0 font-mono-num text-[10.5px] font-normal text-[var(--ink-muted)] ' +
        (session ? 'group-focus-within/row:invisible group-hover/row:invisible' : '')}>{formatRelativeTime(row.updatedAt, ko)}</time>
    </button>
    {/* Takes the timestamp's place on hover. */}
    {session && <button type="button" onClick={() => onOpenNative(session)}
      title={ko ? `${name} 앱에서 열기` : `Open in ${name}`} aria-label={ko ? `${name} 앱에서 열기` : `Open in ${name}`}
      className={revealOnHover + 'absolute right-1 top-1/2 -translate-y-1/2 cursor-pointer rounded-md p-0.5 text-[var(--ink-muted)] hover:bg-[var(--surface)] hover:text-[var(--ink)] group-hover/row:opacity-100'}>
      <ArrowUpRight size={14}/>
    </button>}
  </li>;
}

/** Conversations a project shows before "show more". */
const ROWS_SHOWN = 8;
const quickAdd = revealOnHover + 'mr-0.5 shrink-0 cursor-pointer rounded-md p-1 text-[var(--ink-muted)] hover:bg-[var(--surface)] hover:text-[var(--ink)] ';

export function SessionTree({ tree, collapse, searching, onNewChat, ...row }: RowActions & {
  tree: ProviderNode[]; collapse: TreeCollapse;
  /** A query is typed: every match is unfolded and shown in full. */
  searching: boolean;
  onNewChat: (provider: ProviderKind, cwd?: string | null) => void;
}) {
  const { ko, privacy, isSelected } = row;
  return <div className="space-y-1.5">
    {tree.map(node => {
      if (searching && !node.count) return null;
      const name = providerStyle[node.provider].short;
      const open = searching || !collapse.providers.includes(node.provider);
      const fresh = ko ? `${name} 새 대화` : `New ${name} chat`;
      return <section key={node.provider} aria-label={name}>
        <div className="group/prov sticky top-0 z-10 flex items-center rounded-lg bg-[var(--bg)] transition-colors hover:bg-[var(--surface-hover)]">
          <button type="button" aria-expanded={open} onClick={() => collapse.toggleProvider(node.provider)}
            className="flex min-w-0 flex-1 cursor-pointer items-center gap-1.5 rounded-lg py-1.5 pl-1 pr-1.5 text-left">
            <ChevronRight size={13} aria-hidden="true" className={'shrink-0 text-[var(--ink-muted)] transition-transform ' + (open ? 'rotate-90' : '')}/>
            <ProviderMark provider={node.provider} size={15} className="text-[var(--ink)]"/>
            <span className={'truncate text-[12.5px] text-[var(--ink)] ' + (node.selected && !open ? 'font-bold' : 'font-semibold')}>{name}</span>
            {node.active && <StatusDot status="working" ko={ko}/>}
            {node.approvals > 0 && <span title={ko ? '승인 필요' : 'Needs approval'}
              className="shrink-0 rounded-full bg-[var(--warn-bg)] px-1.5 text-[9.5px] font-semibold leading-4 text-[var(--warn-ink)]">
              {ko ? '승인' : 'Approve'} {node.approvals}
            </span>}
            <span className="ml-auto shrink-0 pl-1 font-mono-num text-[10.5px] text-[var(--ink-muted)]">{node.count}</span>
          </button>
          <button type="button" onClick={() => onNewChat(node.provider)} title={fresh} aria-label={fresh}
            className={quickAdd + 'group-hover/prov:opacity-100'}><Plus size={14}/></button>
        </div>

        {open && <div className="pb-1">
          {!node.count && <p className="py-1.5 pl-[26px] text-[11.5px] text-[var(--ink-muted)]">{ko ? '대화 없음' : 'No chats yet'}</p>}
          {node.projects.map(project => {
            const shown = isProjectOpen(project, collapse, searching);
            const general = !project.name;
            const label = general ? (ko ? '일반' : 'General') : privacy ? 'workspace' : project.name;
            const all = searching || collapse.unfolded.has(project.id) || project.rows.length <= ROWS_SHOWN + 1;
            // The open chat stays in view even when it sits below the fold.
            const rows = all ? project.rows : project.rows.filter((r, i) => i < ROWS_SHOWN || isSelected(r));
            const add = ko ? `${label}에서 ${name} 새 대화` : `New ${name} chat in ${label}`;
            const Icon = shown ? FolderOpen : Folder;
            return <div key={project.id}>
              <div className="group/proj flex items-center rounded-lg transition-colors hover:bg-[var(--surface-hover)]">
                <button type="button" aria-expanded={shown} onClick={() => collapse.setProject(project.id, shown)}
                  title={general || privacy ? undefined : project.cwd ?? project.name}
                  className="flex min-w-0 flex-1 cursor-pointer items-center gap-1.5 rounded-lg py-1 pl-[22px] pr-1.5 text-left">
                  <Icon size={13} aria-hidden="true" className="shrink-0 text-[var(--ink-muted)]"/>
                  <span className={'truncate text-[12px] ' + (project.selected && !shown ? 'font-semibold text-[var(--ink)]' : 'font-medium text-[var(--ink-secondary)]')}>{label}</span>
                  {project.active && <StatusDot status="working" ko={ko}/>}
                  <span className="ml-auto shrink-0 pl-1 font-mono-num text-[10.5px] text-[var(--ink-muted)]">{project.rows.length}</span>
                </button>
                <button type="button" onClick={() => onNewChat(node.provider, project.cwd)} title={add} aria-label={add}
                  className={quickAdd + 'group-hover/proj:opacity-100'}><Plus size={13}/></button>
              </div>
              {shown && <ul className="mb-1 ml-[28px] border-l border-[var(--border)] pl-1">
                {rows.map(r => <ConversationRow key={r.key} row={r} {...row}/>)}
                {!all && <li>
                  <button type="button" onClick={() => collapse.showAll(project.id)}
                    className="w-full cursor-pointer rounded-lg py-1 pl-[18px] pr-1.5 text-left text-[11.5px] text-[var(--ink-muted)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]">
                    {ko ? `${project.rows.length - rows.length}개 더 보기` : `Show ${project.rows.length - rows.length} more`}
                  </button>
                </li>}
              </ul>}
            </div>;
          })}
        </div>}
      </section>;
    })}
  </div>;
}

// ── Project-first sidebar ──────────────────────────────────────────────────

export type ProviderFilter = 'all' | ProviderKind;

export interface OrcaHerdrSidebarProps extends RowActions {
  /** Every conversation, newest first, already narrowed by the search query. */
  rows: ChatRow[];
  /** Chats that finished a turn the reader has not opened yet. */
  unreadDoneIds?: Set<string>;
  /** A query is typed: every match is unfolded and shown in full. */
  searching?: boolean;
  /** Controlled provider filter. Left out, the sidebar keeps its own. */
  filter?: ProviderFilter;
  onFilterChange?: (filter: ProviderFilter) => void;
  /** Opens a chat in split pane B. Left out, the split affordances are not drawn. */
  onOpenSplit?: (row: ChatRow) => void;
  /** The chat currently in pane B. */
  isSplit?: (row: ChatRow) => boolean;
  onNewChat: (provider: ProviderKind, cwd?: string | null) => void;
  /** Who a project's `+` starts a chat with, normally cook order #1. Defaults to the project's latest provider. */
  newChatProvider?: ProviderKind;
}

const filterLabel: Record<ProviderFilter, [string, string]> = {
  all: ['All', '전체'], codex: ['Codex', 'Codex'], claude: ['Claude', 'Claude'], antigravity: ['AGY', 'AGY'],
};
const readFilter = (raw: string | null): ProviderFilter => isProvider(raw) ? raw : 'all';
const sectionLabel = 'text-[10.5px] font-semibold uppercase tracking-[0.07em] text-[var(--ink-muted)]';
const pill = 'shrink-0 truncate rounded-[5px] border border-[var(--border)] px-1 text-[10px] font-normal leading-4 text-[var(--ink-muted)]';
const rowButton = 'flex w-full cursor-pointer items-center gap-1.5 rounded-md py-[5px] pl-1.5 pr-1.5 text-left text-[12.5px] leading-snug text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] aria-[current=true]:bg-[color-mix(in_srgb,var(--ink)_8%,transparent)] aria-[current=true]:font-medium aria-[current=true]:text-[var(--ink)]';
const rowAction = 'cursor-pointer rounded p-0.5 text-[var(--ink-muted)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]';

const isDesktopOnly = (row: ChatRow) => row.provider === 'antigravity' && !row.thread && row.session?.cli_resumable === false;

function WorkspaceRow({ row, status, projectLabel, inbox, ko, privacy, isSelected, isSplit, onOpen, onOpenSplit, onOpenNative }: RowActions & {
  row: ChatRow; status: AgentStatus;
  /** Set in the inbox, where a row is shown away from its project. */
  projectLabel?: string; inbox?: boolean;
  isSplit?: (row: ChatRow) => boolean; onOpenSplit?: (row: ChatRow) => void;
}) {
  const name = providerStyle[row.provider].short;
  const title = privacy ? (ko ? `${name} 대화` : `${name} chat`) : row.title || (ko ? '새 대화' : 'New chat');
  const worktree = detectWorktree(row.cwd);
  const session = inbox ? undefined : row.session;
  const split = ko ? '분할 창에서 열기 (⌥+클릭)' : 'Open in split pane (⌥+Click)';
  const native = ko ? `${name} 앱에서 열기` : `Open in ${name}`;
  const actions = !!onOpenSplit || !!session;
  const open = (event: MouseEvent) => (event.altKey && onOpenSplit ? onOpenSplit : onOpen)(row);
  return <li className="group/row relative">
    <button type="button" aria-current={isSelected(row) ? 'true' : undefined} data-split={isSplit?.(row) || undefined}
      onClick={open} title={privacy ? undefined : title}
      className={rowButton + ' data-[split]:text-[var(--ink)]'}>
      <span className="flex w-2 shrink-0 justify-center"><StatusDot status={status} ko={ko}/></span>
      <ProviderMark provider={row.provider} size={13} className="text-[var(--ink)]"/>
      <span className="min-w-0 flex-1 truncate">{title}</span>
      {projectLabel && <span className={pill + ' max-w-[34%]'}>{projectLabel}</span>}
      {!inbox && worktree && <span title={privacy ? undefined : worktree.slug} className={pill + ' max-w-[38%]'}>
        🌿 {privacy ? 'worktree' : worktree.slug}
      </span>}
      {!inbox && isDesktopOnly(row) && <span className={pill} title={ko ? 'Antigravity 앱 전용 대화' : 'Lives in the Antigravity app'}>
        {ko ? 'Mac 앱' : 'Mac app'}
      </span>}
      {session && <ClaudeProfilePill session={session} privacy={privacy} ko={ko} variant="row"/>}
      {row.approvals > 1 && <span className="shrink-0 font-mono-num text-[10px] font-semibold text-[var(--warn-ink)]">{row.approvals}</span>}
      {isSplit?.(row) && <Columns2 size={11} aria-label={ko ? '분할 창에 열림' : 'Open in split pane'} className="shrink-0 text-[var(--ink-muted)]"/>}
      <time dateTime={row.updatedAt} className={'shrink-0 font-mono-num text-[10.5px] font-normal text-[var(--ink-muted)] ' +
        (actions ? 'group-focus-within/row:invisible group-hover/row:invisible' : '')}>{formatRelativeTime(row.updatedAt, ko)}</time>
    </button>
    {/* Takes the timestamp's place on hover. */}
    {actions && <span className={revealOnHover + 'absolute right-1 top-1/2 flex -translate-y-1/2 items-center gap-px rounded-md bg-[var(--bg)] group-focus-within/row:opacity-100 group-hover/row:opacity-100'}>
      {onOpenSplit && <button type="button" onClick={() => onOpenSplit(row)} title={split} aria-label={split} className={rowAction}>
        <Columns2 size={13}/>
      </button>}
      {session && <button type="button" onClick={() => onOpenNative(session)} title={native} aria-label={native} className={rowAction}>
        <ArrowUpRight size={13}/>
      </button>}
    </span>}
  </li>;
}

/** How many of the leading projects start out open. */
const WORKSPACES_OPEN_BY_DEFAULT = 4;
const addTo = (id: string) => (prev: ReadonlySet<string>) => prev.has(id) ? prev : new Set(prev).add(id);
const toggleIn = (id: string) => (prev: ReadonlySet<string>) => {
  const next = new Set(prev);
  if (!next.delete(id)) next.add(id);
  return next;
};

/**
 * The project-first sidebar. Zone 1 is the inbox: every chat that needs the
 * reader, is working, or just finished, whatever its project. Zone 2 is the
 * tree: projects, each holding its Codex, Claude and Antigravity chats together.
 */
export function OrcaHerdrSidebar({ rows, unreadDoneIds, searching = false, filter, onFilterChange, onOpenSplit, isSplit, onNewChat,
  newChatProvider, ...actions }: OrcaHerdrSidebarProps) {
  const { ko, privacy, isSelected } = actions;
  const [ownFilter, setOwnFilter] = useStoredState<ProviderFilter>('nocap-sessions-workspace-filter', readFilter, String);
  const [folded, setFolded] = useStoredState('nocap-sessions-collapsed-workspaces', readProjects, JSON.stringify);
  const [inboxOpen, setInboxOpen] = useState(true);
  const [unfolded, setUnfolded] = useState<ReadonlySet<string>>(() => new Set());
  const [archives, setArchives] = useState<ReadonlySet<string>>(() => new Set());
  const active = filter ?? ownFilter;
  const setFilter = (next: ProviderFilter) => { setOwnFilter(next); onFilterChange?.(next); };

  const counts = useMemo(() => {
    const totals: Record<ProviderFilter, number> = { all: rows.length, codex: 0, claude: 0, antigravity: 0 };
    for (const row of rows) totals[row.provider]++;
    return totals;
  }, [rows]);
  const inbox = useMemo(() => extractInboxRows(rows, unreadDoneIds), [rows, unreadDoneIds]);
  const groups = useMemo(() => buildProjectGroups(active === 'all' ? rows : rows.filter(row => row.provider === active), unreadDoneIds),
    [rows, active, unreadDoneIds]);

  const label = (group: ProjectWorkspaceGroup) => group.key === GENERAL_KEY ? (ko ? '기타' : 'General') : privacy ? 'workspace' : group.name;
  const projectOf = useMemo(() => {
    const names = new Map<string, ProjectWorkspaceGroup>();
    for (const group of buildProjectGroups(rows)) for (const row of group.rows) names.set(row.key, group);
    return names;
  }, [rows]);
  const rowProps = { ...actions, isSplit, onOpenSplit };
  const inboxTotal = inbox.needsYou.length + inbox.working.length + inbox.done.length;
  const inboxSections: [AgentStatus, ChatRow[]][] = [['needs_you', inbox.needsYou], ['working', inbox.working], ['done', inbox.done]];

  return <div className="space-y-3">
    {/* Zone 1: the status inbox. */}
    {inboxTotal > 0 && <section aria-label={ko ? '인박스' : 'Inbox'} className="sticky top-0 z-10 -mx-2 border-b border-[var(--border)] bg-[var(--bg)] px-2 pb-1.5">
      <button type="button" aria-expanded={inboxOpen} onClick={() => setInboxOpen(open => !open)}
        className="flex w-full cursor-pointer items-center gap-1.5 rounded-md px-1.5 py-1.5 text-left">
        <span className={sectionLabel}>{ko ? '인박스' : 'Inbox'} · <span className="font-mono-num">{inboxTotal}</span></span>
        <span className="ml-auto flex items-center gap-2">
          {inboxSections.map(([status, list]) => list.length > 0 && <span key={status} className="inline-flex items-center gap-1 font-mono-num text-[10.5px] text-[var(--ink-secondary)]">
            <StatusDot status={status} ko={ko} still/>{list.length}
          </span>)}
        </span>
        <ChevronRight size={12} aria-hidden="true" className={'shrink-0 text-[var(--ink-muted)] transition-transform ' + (inboxOpen ? 'rotate-90' : '')}/>
      </button>
      {inboxOpen && <ul className="max-h-56 overflow-y-auto">
        {inboxSections.flatMap(([status, list]) => list.map(row => {
          const group = projectOf.get(row.key);
          return <WorkspaceRow key={row.key} row={row} status={status} inbox projectLabel={group ? label(group) : undefined} {...rowProps}/>;
        }))}
      </ul>}
    </section>}

    {/* Zone 2: the project-first tree. */}
    <section aria-label={ko ? '프로젝트' : 'Projects'}>
      <div role="group" aria-label={ko ? '제공자 필터' : 'Provider filter'}
        className="mb-2 flex items-center gap-px rounded-lg border border-[var(--border)] p-0.5">
        {(['all', ...workspaceProviders] as ProviderFilter[]).map(id => <button key={id} type="button" aria-pressed={active === id} onClick={() => setFilter(id)}
          className="flex min-w-0 flex-1 cursor-pointer items-center justify-center gap-1 rounded-md px-1 py-1 text-[11.5px] font-medium text-[var(--ink-muted)] transition-colors hover:text-[var(--ink)] aria-pressed:bg-[color-mix(in_srgb,var(--ink)_8%,transparent)] aria-pressed:text-[var(--ink)]">
          <span className="truncate">{filterLabel[id][ko ? 1 : 0]}</span>
          <span className="font-mono-num text-[10px] font-normal opacity-70">{counts[id]}</span>
        </button>)}
      </div>

      {!groups.length && <p className="py-8 text-center text-[11.5px] text-[var(--ink-muted)]">
        {searching ? (ko ? '검색 결과가 없습니다.' : 'No chats match your search.') : (ko ? '대화 없음' : 'No chats yet')}
      </p>}
      <div className="space-y-0.5">
        {groups.map((group, rank) => {
          const name = label(group);
          const holdsSelected = group.rows.some(isSelected);
          const defaultOpen = rank < WORKSPACES_OPEN_BY_DEFAULT || group.status !== 'idle' || holdsSelected;
          const open = searching || !(folded[group.key] ?? !defaultOpen);
          const { recent, archived } = splitArchive(group, unreadDoneIds);
          const all = searching || unfolded.has(group.key) || recent.length <= WORKSPACE_ROWS_SHOWN + 1;
          // The open chat stays in view even when it sits below the fold.
          const shown = all ? recent : recent.filter((row, i) => i < WORKSPACE_ROWS_SHOWN || isSelected(row));
          const archiveOpen = searching || archives.has(group.key) || archived.some(isSelected);
          const provider = newChatProvider ?? group.rows[0].provider;
          const add = ko ? `${name}에서 ${providerStyle[provider].short} 새 대화` : `New ${providerStyle[provider].short} chat in ${name}`;
          return <div key={group.key}>
            <div className="group/proj flex items-center rounded-md transition-colors hover:bg-[var(--surface-hover)]">
              <button type="button" aria-expanded={open} onClick={() => setFolded(prev => ({ ...prev, [group.key]: open }))}
                title={group.key === GENERAL_KEY || privacy ? undefined : group.cwd ?? group.name}
                className="flex min-w-0 flex-1 cursor-pointer items-center gap-1.5 rounded-md py-1.5 pl-1 pr-1 text-left">
                <ChevronRight size={12} aria-hidden="true" className={'shrink-0 text-[var(--ink-muted)] transition-transform ' + (open ? 'rotate-90' : '')}/>
                <FolderGit2 size={14} aria-hidden="true" className="shrink-0 text-[var(--ink-muted)]"/>
                <span className={'truncate text-[12.5px] text-[var(--ink)] ' + (holdsSelected && !open ? 'font-semibold' : 'font-medium')}>{name}</span>
                {group.status !== 'idle' && <StatusDot status={group.status} ko={ko}/>}
                {group.needsYouCount > 1 && <span className="shrink-0 font-mono-num text-[10px] font-semibold text-[var(--warn-ink)]">{group.needsYouCount}</span>}
                <span className="ml-auto shrink-0 pl-1 font-mono-num text-[10.5px] text-[var(--ink-muted)]">{group.rows.length}</span>
              </button>
              <button type="button" onClick={() => onNewChat(provider, group.cwd)} title={add} aria-label={add}
                className="mr-0.5 shrink-0 cursor-pointer rounded p-1 text-[var(--ink-muted)] opacity-60 transition hover:bg-[var(--surface)] hover:text-[var(--ink)] hover:opacity-100 focus-visible:opacity-100 group-hover/proj:opacity-100">
                <Plus size={13}/>
              </button>
            </div>
            {open && <ul className="mb-1.5 ml-[11px] border-l border-[var(--border)] pl-1.5">
              {shown.map(row => <WorkspaceRow key={row.key} row={row} status={classifyRowStatus(row, unreadDoneIds)} {...rowProps}/>)}
              {!all && <li>
                <button type="button" onClick={() => setUnfolded(addTo(group.key))}
                  className="w-full cursor-pointer rounded-md py-1 pl-[26px] pr-1.5 text-left text-[11.5px] text-[var(--ink-muted)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]">
                  {ko ? `더 보기 (+${recent.length - shown.length})` : `Show more (+${recent.length - shown.length})`}
                </button>
              </li>}
              {archived.length > 0 && <li>
                <button type="button" aria-expanded={archiveOpen} onClick={() => setArchives(toggleIn(group.key))}
                  className="flex w-full cursor-pointer items-center gap-1.5 rounded-md py-1 pl-1.5 pr-1.5 text-left text-[11.5px] text-[var(--ink-muted)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]">
                  <span className="flex w-2 shrink-0 justify-center">
                    <ChevronRight size={11} aria-hidden="true" className={'transition-transform ' + (archiveOpen ? 'rotate-90' : '')}/>
                  </span>
                  <Archive size={12} aria-hidden="true" className="shrink-0"/>
                  <span className="truncate">{ko ? '과거 아카이브' : 'Archive'}</span>
                  <span className="ml-auto font-mono-num text-[10.5px]">{archived.length}</span>
                </button>
                {archiveOpen && <ul>
                  {archived.map(row => <WorkspaceRow key={row.key} row={row} status="idle" {...rowProps}/>)}
                </ul>}
              </li>}
            </ul>}
          </div>;
        })}
      </div>
    </section>
  </div>;
}

export function RecentList({ groups, ...row }: RowActions & { groups: RecentGroup[] }) {
  return <div className="space-y-3">
    {groups.map(group => <section key={group.label}>
      <h3 className={'flex items-center gap-1.5 px-2 pb-1 text-[11px] font-semibold ' + (group.running ? 'text-[var(--ink)]' : 'text-[var(--ink-muted)]')}>
        {group.running && <StatusDot status="working" decorative/>}
        {group.label}
        <span className="font-mono-num text-[10px] font-normal opacity-70">{group.rows.length}</span>
      </h3>
      <ul>{group.rows.map(r => <ConversationRow key={r.key} row={r} showProvider {...row}/>)}</ul>
    </section>)}
  </div>;
}
