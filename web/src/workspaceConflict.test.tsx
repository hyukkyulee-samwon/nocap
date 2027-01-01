import { renderToStaticMarkup } from 'react-dom/server';
import { WorkspaceConflict, workspaceConflicts } from './components/studio/WorkspaceConflict';
import type { ChatRow } from './components/studio/SessionTree';
import type { GitStatusInfo, HarnessThreadSummary, SessionSummary } from './types';

const bun: string = 'bun:test';
const { test, expect } = await import(/* @vite-ignore */ bun);

const root = '/work/shop', wt = root + '/.nocap-worktrees/topic';
const live = (id: string, cwd = root, checkout_root?: string): ChatRow => ({
  key: 'live:' + id, provider: 'codex', cwd, state: 'streaming', title: 'Hidden title', project: 'shop',
  updatedAt: '', time: 0, approvals: 0, thread: { thread_id: id, provider: 'codex', cwd, checkout_root } as HarnessThreadSummary,
});

test('same checkout, other folder, approval, linked archive alias, unrelated checkout and worktree', () => {
  const current = live('me', root + '/src', root);
  const busy = live('other', root + '/tests/', root);
  const tasks = [current, busy, { ...busy, key: 'codex:linked' }, live('wt', wt, wt), live('another', '/other/shop'),
    { ...live('idle', root), state: 'live' as const }, { ...live('waiting', root), state: 'approval' as const }];
  expect(workspaceConflicts(tasks, { thread: current.thread }).map(r => r.key)).toEqual(['live:other', 'live:waiting']);
  expect(workspaceConflicts(tasks, { cwd: root, isolated: true })).toEqual([]);
});

test('a new agent in a linked checkout considers its own files, not the parent repo', () => {
  const work = [live('base', root, root), live('topic', wt + '/tests', wt)];
  const git = { is_git_repo: true, is_worktree: true, repo_root: root, worktrees: [{ path: root }, { path: wt }] } as GitStatusInfo;
  expect(workspaceConflicts(work, { cwd: wt + '/sub', git }).map(r => r.key)).toEqual(['live:topic']);
  expect(workspaceConflicts(work, { cwd: root + '/other', git: { ...git, is_worktree: false } }).map(r => r.key)).toEqual(['live:base']);
});

test('fallback matches an exact normalized path on older servers and excludes stale or nested roots', () => {
  const item = live('old', '/work/Café');
  expect(workspaceConflicts([item], { cwd: '/work/Café//'.normalize('NFD') })).toEqual([item]);
  for (const cwd of ['', '/', 'relative', '/work/café', '/work/Café-copy', '/work/Café/submodule']) {
    expect(workspaceConflicts([item], { cwd })).toEqual([]);
  }
  const session = { id: 'native', provider: 'codex', status: 'active' } as SessionSummary;
  const archive = { ...item, thread: undefined, key: 'codex:native', state: 'running' as const, session };
  expect(workspaceConflicts([archive], { cwd: item.cwd })).toHaveLength(1);
  expect(workspaceConflicts([archive], { cwd: item.cwd, archive: session })).toEqual([]);
  expect(workspaceConflicts([archive], { thread: { ...item.thread!, native_resume_id: 'native' } })).toEqual([]);
  const resumed = { ...item, thread: { ...item.thread!, native_resume_id: 'native' } };
  expect(workspaceConflicts([resumed], { cwd: item.cwd, archive: session })).toEqual([]);
  expect(workspaceConflicts([resumed, archive], { cwd: item.cwd })).toEqual([resumed]);
  expect(workspaceConflicts([{ ...archive, session: { ...session, turn_completed: true } }], { cwd: item.cwd })).toEqual([]);
});

test('private warning offers navigation without rendering the title or the full path', () => {
  const markup = renderToStaticMarkup(<WorkspaceConflict ko privacy pane="a" work={{ rows: [live('one')], open() {} }} cwd={root}/>);
  expect(markup).toContain('같은 작업 폴더');
  expect(markup).toContain('type="button"');
  expect(markup).not.toContain('Hidden title');
  expect(markup).not.toContain('/work/');
});
