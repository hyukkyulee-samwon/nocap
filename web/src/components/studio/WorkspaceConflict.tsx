import { ArrowUpRight, GitBranch } from 'lucide-react';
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
function checkout(cwd: string, git?: GitStatusInfo | null) {
  if (!git?.is_git_repo) return '';
  const roots = git.worktrees.map(w => pathKey(w.worktree_root || w.path));
  if (!git.is_worktree) roots.push(pathKey(git.repo_root));
  return roots.filter(r => r && (cwd === r || cwd.startsWith(r + '/'))).sort((a, b) => b.length - a.length)[0] ?? '';
}
export const activeWork = (row: ChatRow) => row.state === 'streaming' || row.state === 'approval'
  || (row.session?.status === 'active' && !row.session.turn_completed);

export function workspaceConflicts(work: ChatRow[], { cwd, thread, archive, git, isolated }: Target): ChatRow[] {
  const folder = pathKey(thread?.cwd ?? cwd);
  if (isolated || !folder) return [];
  const root = pathKey(thread?.checkout_root) || checkout(folder, git)
    || pathKey(work.find(r => r.thread?.checkout_root && pathKey(r.thread.cwd) === folder)?.thread?.checkout_root);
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
    const otherRoot = pathKey(other?.checkout_root);
    if (folder !== otherFolder && (root || folder) !== (otherRoot || otherFolder)) return false;
    for (const key of keys) seen.add(key);
    return true;
  });
}

export function WorkspaceConflict({ work, pane, ko, privacy, onLeave, ...target }: Target & {
  work: WorkspaceWork; pane: 'a' | 'b'; ko: boolean; privacy: boolean; onLeave?: () => void;
}) {
  const conflicts = workspaceConflicts(work.rows, target);
  if (!conflicts.length) return null;
  const other = conflicts[0], count = conflicts.length;
  const label = ko ? '같은 작업 폴더에서 진행 중' : 'Working in this checkout';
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
