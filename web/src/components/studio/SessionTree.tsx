import { useState } from 'react';
import { ArrowUpRight, ChevronRight, Folder, FolderOpen, Plus } from 'lucide-react';
import type { HarnessThreadSummary, ProviderKind, SessionSummary } from '../../types';
import { ProviderMark, providerStyle } from './ProviderControlsBar';
import { formatRelativeTime, useStoredState } from './sessionChrome';

// The sidebar's conversation list. Each provider's own app files chats under
// projects, so the sidebar does too: Provider → Project → Conversations, with
// live harness threads and archived sessions as the same kind of row.

/** The order providers appear in throughout the sessions view. */
export const providerOrder: ProviderKind[] = ['antigravity', 'claude', 'codex'];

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
const projectName = (raw?: string | null) => (raw ?? '').normalize('NFC').trim();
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

interface RowActions {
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
        {row.state === 'approval' ? <span className="size-1.5 animate-pulse rounded-full bg-amber-500"/>
          : row.state === 'streaming' || row.state === 'running' ? <span className="size-1.5 animate-pulse rounded-full bg-emerald-500"/>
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
            {node.active && <span role="img" aria-label={ko ? '실행 중' : 'Running'} title={ko ? '실행 중' : 'Running'}
              className="size-1.5 shrink-0 animate-pulse rounded-full bg-emerald-500"/>}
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
                  {project.active && <span role="img" aria-label={ko ? '실행 중' : 'Running'} title={ko ? '실행 중' : 'Running'}
                    className="size-1.5 shrink-0 rounded-full bg-emerald-500"/>}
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

export function RecentList({ groups, ...row }: RowActions & { groups: RecentGroup[] }) {
  return <div className="space-y-3">
    {groups.map(group => <section key={group.label}>
      <h3 className={'flex items-center gap-1.5 px-2 pb-1 text-[11px] font-semibold ' + (group.running ? 'text-[var(--ok-ink)]' : 'text-[var(--ink-muted)]')}>
        {group.running && <span aria-hidden="true" className="size-1.5 animate-pulse rounded-full bg-emerald-500"/>}
        {group.label}
        <span className="font-mono-num text-[10px] font-normal opacity-70">{group.rows.length}</span>
      </h3>
      <ul>{group.rows.map(r => <ConversationRow key={r.key} row={r} showProvider {...row}/>)}</ul>
    </section>)}
  </div>;
}
