import { renderToStaticMarkup } from 'react-dom/server';
import { canonicalConflictPath, WorkspaceConflict, workspaceConflicts } from './components/studio/WorkspaceConflict';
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

const gitStatus = {
  is_git_repo: true, is_worktree: false, repo_root: root, branch: 'main', dirty_files: 0,
  worktrees: [{ path: root, branch: 'main', is_nocap_managed: false }, { path: wt, branch: 'topic', is_nocap_managed: true }],
};

test('typed home and symlink aliases require scoped Git evidence', () => {
  const base = live('base', root, root), linked = live('topic', wt, wt);
  const work = [base, linked];
  for (const cwd of ['~/shop', '/tmp/shop']) {
    expect(workspaceConflicts(work, { cwd })).toEqual([]);
    expect(workspaceConflicts(work, { cwd, git: gitStatus })).toEqual([base]);
    expect(workspaceConflicts(work, { cwd, git: { ...gitStatus, is_worktree: true, branch: 'topic' } })).toEqual([linked]);
    expect(workspaceConflicts(work, { cwd, git: { ...gitStatus, is_worktree: true, branch: null } })).toEqual([]);
    expect(workspaceConflicts(work, { cwd, git: gitStatus, isolated: true })).toEqual([]);
  }
  for (const cwd of ['', '/', 'shop', '~/../shop', '~other/shop', '/work/../shop']) {
    expect(workspaceConflicts(work, { cwd, git: gitStatus })).toEqual([]);
  }
});

test('alias lookup resolves non-Git homes and detached linked checkouts without probing session paths', async () => {
  const checked: string[] = [], signal = new AbortController().signal;
  const git = { ...gitStatus, is_git_repo: false, repo_root: null, worktrees: [] };
  const detached = { ...gitStatus, is_worktree: true, branch: null };
  const check = async (cwd: string) => {
    checked.push(cwd);
    return { valid_for_bot: true, is_git_repo: cwd !== '~/notes', canonical_cwd: cwd === '~/notes' ? '/Users/me/notes' : wt + '/src' };
  };
  const note = live('note', '/Users/me/notes'), linked = live('topic', wt, wt);
  const work = [note, linked, live('base', root, root)];
  const cwd = await canonicalConflictPath({ cwd: '~/notes', git }, signal, check);
  expect(workspaceConflicts(work, { cwd, git })).toEqual([note]);
  for (const raw of ['~/wt/src', '/tmp/wt-alias']) {
    const path = await canonicalConflictPath({ cwd: raw, git: detached }, signal, check);
    expect(workspaceConflicts(work, { cwd: path, git: detached })).toEqual([linked]);
  }
  for (const target of [{ git: gitStatus }, { git: undefined }, { git, isolated: true }, { git, thread: note.thread },
    { git, cwd: '~/../notes' }, { git, cwd: '~//notes' }, { git, cwd: '/some/project' }]) {
    expect(await canonicalConflictPath({ cwd: '~/notes', ...target }, signal, check)).toBe('');
  }
  expect(checked).toEqual(['~/notes', '~/wt/src', '/tmp/wt-alias']);
  const ctrl = new AbortController();
  const pending = canonicalConflictPath({ cwd: '~/notes', git }, ctrl.signal, check);
  ctrl.abort();
  expect(await pending).toBe('');
  expect(await canonicalConflictPath({ cwd: '~/notes', git }, signal, async () => ({
    valid_for_bot: false, canonical_cwd: '/Users/me/notes', is_git_repo: false,
  }))).toBe('');
});

test('a nested folder with unknown Git metadata is never described as sharing the checkout', () => {
  const nested = root + '/vendor/lib';
  const render = (row: ChatRow) => renderToStaticMarkup(<WorkspaceConflict ko privacy pane="a"
    work={{ rows: [row], open() {} }} cwd={root} git={gitStatus}/>);
  const markup = render(live('uncertain', nested));
  expect(markup).toContain('프로젝트 하위 폴더에서 진행 중');
  expect(markup).not.toContain('같은 작업 폴더');
  expect(markup).not.toContain(nested);
  expect(render(live('known', nested, root))).toContain('같은 작업 폴더');
  expect(render(live('independent', nested, nested))).toBe('');
});

test('older threads and active archives use the longest reported checkout, excluding nested worktrees', () => {
  const session = { id: 'native', provider: 'codex', status: 'active' } as SessionSummary;
  const archive = { ...live('archive', root + '/web'), thread: undefined, key: 'codex:native', state: 'running' as const, session };
  const old = live('old', root + '/docs'), linked = live('linked', wt + '/src');
  const work = [archive, old, linked, live('different', root + '-copy'), live('nested', root + '/lib/src', root + '/lib')];
  expect(workspaceConflicts(work, { cwd: root + '/api', git: gitStatus })).toEqual([archive, old]);
  expect(workspaceConflicts(work, { cwd: wt + '/tests', git: { ...gitStatus, is_worktree: true, branch: null } })).toEqual([linked]);
});

test('without Git status, exact same-folder peer reports must agree', () => {
  const src = root + '/src', old = live('old', src), report = live('peer', src, root);
  expect(workspaceConflicts([old, report], { cwd: root })).toEqual([old, report]);
  const conflicting = live('another', src, src);
  expect(workspaceConflicts([old, report, conflicting], { cwd: root })).toEqual([report]);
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
