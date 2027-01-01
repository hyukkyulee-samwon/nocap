import { ArrowUpRight, GitBranch } from 'lucide-react';
import { useEffect, useState } from 'react';
import { api } from '../../api';
import type { GitStatusInfo, HarnessThreadSummary, SessionSummary } from '../../types';
import type { ChatRow } from './SessionTree';

export interface WorkspaceWork {
  rows: ChatRow[];
  open: (pane: 'a' | 'b', row: ChatRow) => void;
}
interface Target {
  cwd?: string | null;
  thread?: HarnessThreadSummary;
  archive?: SessionSummary;
  git?: GitStatusInfo | null;
  isolated?: boolean;
}

// Match exact filesystems, never project names or a common repository. Git reports
// repo_root as the primary worktree even when cwd belongs to a linked checkout.
function pathKey(raw?: string | null) {
  const p = raw?.normalize('NFC').replace(/\/+$/, '') ?? '';
  return p.startsWith('/') && !p.split('/').includes('..') ? p.replace(/\/+/g, '/') : '';
}
const homePath = (raw: string) => /^~(?:\/(?!\/)|$)/.test(raw) && !raw.split('/').includes('..');
function checkouts(work: ChatRow[], git?: GitStatusInfo | null) {
  const primary = git?.is_git_repo ? pathKey(git.repo_root) : '';
  const listed = git?.is_git_repo ? git.worktrees.map(w => ({ root: pathKey(w.worktree_root || w.path), branch: w.branch })) : [];
  // A linked worktree can live inside the primary checkout.
  const roots = [...listed.map(w => w.root), primary].filter(Boolean).sort((a, b) => b.length - a.length);
  const containing = (cwd: string) => roots.find(r => cwd === r || cwd.startsWith(r + '/')) ?? '';
  const reports = new Map<string, string>();
  for (const { thread } of work) {
    const cwd = pathKey(thread?.cwd), root = pathKey(thread?.checkout_root);
    if (cwd && root) reports.set(cwd, reports.has(cwd) && reports.get(cwd) !== root ? '' : root);
  }
  function target(cwd: string) {
    // Git status is scoped to the typed path. It has already expanded ~/ and
    // resolved symlinks, whereas the user's text may have no matching prefix.
    if (!git?.is_git_repo) return reports.get(cwd) ?? '';
    if (!git.is_worktree && primary) return primary;
    const linked = listed.filter(w => w.root && w.root !== primary && git.branch && w.branch === git.branch);
    if (git.is_worktree && linked.length === 1) return linked[0].root;
    const match = containing(cwd);
    return (git.is_worktree && match === primary ? '' : match) || reports.get(cwd) || '';
  }
  return { target, reports, containing };
}

// Only the new-agent sheet supplies scoped Git status, after its input debounce.
// Ask the Mac about one unresolved alias, never probe other sessions' directories.
export async function canonicalConflictPath({ cwd, thread, archive, git, isolated }: Target, signal: AbortSignal,
  check = api.checkHarnessCwd): Promise<string> {
  if (isolated || thread || archive || !cwd || !git || signal.aborted) return '';
  const folder = pathKey(cwd);
  if (!homePath(cwd) && !(folder && git.is_worktree)) return '';
  if (checkouts([], git).target(folder)) return '';
  const result = await check(cwd, signal).catch(() => null);
  return !signal.aborted && result?.valid_for_bot ? pathKey(result.canonical_cwd) : '';
}
export const activeWork = (row: ChatRow) => row.state === 'streaming' || row.state === 'approval'
  || (row.session?.status === 'active' && !row.session.turn_completed);

export function workspaceConflicts(work: ChatRow[], { cwd, thread, archive, git, isolated }: Target, subfolders?: Set<string>): ChatRow[] {
  const raw = thread?.cwd ?? cwd ?? '', folder = pathKey(raw);
  if (isolated || (!folder && !homePath(raw))) return [];
  const checkout = checkouts(work, git);
  const root = pathKey(thread?.checkout_root) || checkout.target(folder);
  if (!folder && !root) return [];
  const seen = new Set<string>();
  function aliases(t?: HarnessThreadSummary, s?: SessionSummary) {
    return [...(t ? [t.thread_id, t.native_resume_id].filter(Boolean).map(id => t.provider + ':' + id) : []),
      ...(s ? [s.id, s.resume_id].filter(Boolean).map(id => s.provider + ':' + id) : [])];
  }
  for (const key of aliases(thread, archive)) seen.add(key);
  return work.filter(row => {
    if (!activeWork(row)) return false;
    const other = row.thread;
    const keys = aliases(other, row.session);
    if (keys.some(key => seen.has(key))) return false;
    const otherFolder = pathKey(other?.cwd ?? row.cwd);
    if (!otherFolder) return false;
    const reported = pathKey(other?.checkout_root) || checkout.reports.get(otherFolder);
    const otherRoot = reported ?? checkout.containing(otherFolder);
    if (folder !== otherFolder && (root || folder) !== (otherRoot || otherFolder)) return false;
    // A subdirectory without its own checkout metadata might be a nested clone.
    if (folder !== otherFolder && !reported && otherRoot && otherRoot !== otherFolder) subfolders?.add(row.key);
    for (const key of keys) seen.add(key);
    return true;
  });
}

export function WorkspaceConflict({ work, pane, ko, privacy, onLeave, ...target }: Target & {
  work: WorkspaceWork; pane: 'a' | 'b'; ko: boolean; privacy: boolean; onLeave?: () => void;
}) {
  const { git } = target;
  const cwd = work.rows.length && !target.isolated && !target.thread && !target.archive ? target.cwd : null;
  const [resolved, setResolved] = useState<{ raw: string; path: string; git: GitStatusInfo }>();
  useEffect(() => {
    setResolved(undefined);
    if (!cwd || !git) return;
    const ctrl = new AbortController();
    void canonicalConflictPath({ cwd, git }, ctrl.signal).then(path => {
      if (path && !ctrl.signal.aborted) setResolved({ raw: cwd, path, git });
    });
    return () => ctrl.abort();
  }, [cwd, git]);
  const subfolders = new Set<string>();
  const conflicts = workspaceConflicts(work.rows,
    resolved && resolved.raw === cwd && resolved.git === git ? { ...target, cwd: resolved.path } : target, subfolders);
  if (!conflicts.length) return null;
  const other = conflicts[0], count = conflicts.length;
  const label = subfolders.size === count ? (ko ? '프로젝트 하위 폴더에서 진행 중' : 'Working in a project subfolder')
    : subfolders.size ? (ko ? '프로젝트 폴더 및 하위 폴더에서 진행 중' : 'Working in this project folder and subfolders')
    : (ko ? '같은 작업 폴더에서 진행 중' : 'Working in this checkout');
  const open = (row: ChatRow) => { onLeave?.(); work.open(pane, row); };
  const title = (row: ChatRow) => privacy ? row.provider : row.title || row.provider;
  return <div className="mx-auto w-full max-w-4xl shrink-0 px-2 py-0.5">
    <div className="flex min-w-0 items-center gap-1.5 rounded-md bg-[var(--warn-bg)] px-2 text-[11.5px] text-[var(--warn-ink)]">
      <GitBranch aria-hidden="true" size={13} className="shrink-0"/>
      <span className="truncate">{label}{count > 1 && ' · ' + count}</span>
      {count === 1
        ? <button type="button" onClick={() => open(other)} className="ml-auto flex min-h-7 min-w-0 max-w-[55%] cursor-pointer items-center gap-1 rounded px-1 font-medium hover:underline">
            <span className="truncate">{title(other)}</span><ArrowUpRight size={13} className="shrink-0" aria-hidden="true"/>
          </button>
        : <select value="" aria-label={ko ? '다른 세션 열기' : 'Open other session'}
            className="ml-auto h-7 min-w-0 max-w-[48%] cursor-pointer truncate bg-transparent font-medium"
            onChange={e => { const selected = conflicts.find(r => r.key === e.target.value); if (selected) open(selected); }}>
            <option value="" disabled>{ko ? '세션 열기' : 'Open session'}</option>
            {conflicts.map((row, i) => <option key={row.key} value={row.key}>{i + 1}. {title(row)}</option>)}
          </select>}
    </div>
  </div>;
}
