import { pickWorkspaceFolder } from '../workspaceFolder';
import { botPauseWarnings, gateDenyDetail, gateDenyLabel } from '../../botsI18n';
import {
  botCwdDiagnostic,
  botDraftSnapshot,
  botEnabledPatch,
  canRestoreBotDraft,
  dryRunDraftRequest,
  editorPauseTarget,
  formFromSeed,
  matchesWorkspacePath,
  offerBotUndo,
  restoreBotDraft,
} from './BotEditorModal';
import type { BotView } from './botsTypes';

interface BunTestApi {
  test(name: string, fn: () => void | Promise<void>): void;
  expect<T>(actual: T): { toEqual(expected: unknown): void };
}
const bunTestModuleId: string = 'bun:test';
const { test, expect } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

test('pausing an edit follows the running bot and new decisions without changing the seed', () => {
  const bot = { spec: { id: 'b', enabled: true }, status: 'running', pending_needs_you_count: 0 } as BotView;
  const seed = { mode: 'edit', bot } as const;
  const finished = { ...bot, status: 'needs_you' as const, pending_needs_you_count: 3 };
  const warnings = (live?: BotView) => botPauseWarnings(editorPauseTarget(seed, live, false)!, 'en');
  const running = 'The current run will finish, but its result will not reach Needs You. Check it in Runs.';
  const pending = '3 item(s) waiting for your decision will expire, so you can no longer merge or discard them here. The changes stay in their worktrees.';
  expect(warnings(bot)).toEqual([running]);
  expect(warnings(finished)).toEqual([pending]);
  expect(warnings({ ...finished, status: 'running' })).toEqual([pending, running]);
  expect(warnings({ ...bot, status: 'idle' })).toEqual([]);
  expect(warnings()).toEqual([running]);
  expect(editorPauseTarget(seed, finished, true)).toEqual(null);
  // Already paused from Android or Telegram: nothing is left to warn about.
  expect(editorPauseTarget(seed, { ...bot, spec: { ...bot.spec, enabled: false } }, false)).toEqual(null);
  expect(editorPauseTarget({ mode: 'create' }, finished, false)).toEqual(null);
  expect(editorPauseTarget({ mode: 'edit', bot: { ...bot, spec: { ...bot.spec, enabled: false } } }, finished, false)).toEqual(null);
});

test('only edit drafts wait for the first successful fleet load before Undo and its timer are available', () => {
  expect(canRestoreBotDraft('create', false)).toEqual(true);
  expect(canRestoreBotDraft('create', true)).toEqual(true);
  expect(canRestoreBotDraft('edit', false)).toEqual(false);
  expect(canRestoreBotDraft('edit', true)).toEqual(true);
});

test('a run notification leaves the draft recovery time available after the drawer closes', () => {
  for (const mode of ['create', 'edit'] as const) {
    expect(canRestoreBotDraft(mode, true, true)).toEqual(false);
    expect(canRestoreBotDraft(mode, true, false)).toEqual(true);
  }
});

test('Undo overlays only edited fields on the current scheduled bot for preview and save', () => {
  const bot = { spec: { id: 'b', name: 'old', enabled: false, cwd: '/old', prompt: 'original',
    schedule: { schedule: { kind: 'interval', every_mins: 60 }, timezone: 'local', catch_up_missed: false } } } as BotView;
  const seed = { mode: 'edit', bot } as const, base = formFromSeed(seed, false);
  const form = { ...base, prompt: '  edited\n', everyMins: '07', notifySuccess: true };
  const snapshot = botDraftSnapshot(seed, form, base, false)!;
  const current = { ...bot, spec: { ...bot.spec, name: 'current', enabled: true, cwd: '/new', prompt: 'changed elsewhere', timeout_secs: 90 } };
  const restored = restoreBotDraft(snapshot, [{ ...bot, spec: { ...bot.spec, id: 'other' } }, current]);
  expect(restored.bot).toEqual(current);
  expect(restored.draft).toEqual({ prompt: form.prompt, everyMins: '07', notifySuccess: true });
  const baseline = formFromSeed(restored, true), shown = { ...baseline, ...restored.draft };
  expect([shown.enabled, shown.name, shown.cwd, shown.timeoutSecs]).toEqual([true, 'current', '/new', '90']);
  expect(dryRunDraftRequest(shown, restored).enabled).toEqual(true);
  expect(botEnabledPatch(restored.bot!.spec.enabled, shown.enabled)).toEqual({});
  expect(botEnabledPatch(restored.bot!.spec.enabled, false)).toEqual({ enabled: false });
  const again = botDraftSnapshot(restored, shown, baseline, false)!;
  expect(restoreBotDraft(again, [bot])).toEqual({ ...seed, draft: restored.draft });
  expect(restoreBotDraft(snapshot, [])).toEqual({ ...seed, draft: form });
});

test('Undo keeps an explicit pause and does not restore a stale pinned account', () => {
  const bot = { spec: { id: 'b', enabled: true, account_id: 'gone', name: 'name', cwd: '.', prompt: 'original' } } as BotView;
  const seed = { mode: 'edit', bot } as const;
  const baseline = { ...formFromSeed(seed, true), accountId: '' };
  const snapshot = botDraftSnapshot(seed, { ...baseline, enabled: false }, baseline, false)!;
  const current = { ...bot, spec: { ...bot.spec, account_id: 'new' } };
  const restored = restoreBotDraft(snapshot, [current]);
  expect(restored.draft).toEqual({ enabled: false });
  expect(botEnabledPatch(current.spec.enabled, restored.draft?.enabled)).toEqual({ enabled: false });
  expect(editorPauseTarget(restored, current, false)).toEqual(current);
});

test('leaving during a save offers the full draft and toasts the error only after rejection', async () => {
  const seed = { mode: 'create' } as const, base = formFromSeed(seed, false);
  const draft = botDraftSnapshot(seed, { ...base, name: 'draft', everyMins: '07' }, base, false);
  const drafts: unknown[] = [], errors: unknown[] = [];
  const leave = (save: Promise<void>) => offerBotUndo(draft, save, value => drafts.push(value), err => errors.push(err));
  await leave(Promise.resolve());
  let fail!: (err: Error) => void;
  const result = leave(new Promise((_, reject) => { fail = reject; }));
  expect([drafts, errors]).toEqual([[], []]);
  const error = new Error('offline');
  fail(error);
  await result;
  expect([drafts, errors]).toEqual([[draft], [error]]);
});

test('only edit previews include the saved bot ID and leave the save payload intact', () => {
  const draft = { name: 'Renamed', cwd: '.', prompt: '' };
  const bot = { spec: { id: 'bot-1' } } as BotView;
  expect(dryRunDraftRequest(draft, { mode: 'edit', bot })).toEqual({ ...draft, bot_id: 'bot-1' });
  expect(dryRunDraftRequest(draft, { mode: 'create', bot })).toEqual({ name: 'Renamed', cwd: '.', prompt: '' });
});

test('stale quota explains the automatic check during a real run in both languages', () => {
  expect(gateDenyLabel('stale_quota', 'ko')).toEqual('쿼터 정보 오래됨');
  expect(gateDenyDetail('stale_quota', 'ko')).toEqual('저장된 쿼터 정보가 허용 시간보다 오래되었습니다. 실제 실행 시에는 먼저 쿼터를 새로고침한 뒤 다시 확인합니다.');
  expect(gateDenyLabel('stale_quota', 'en')).toEqual('Stale Quota Data');
  expect(gateDenyDetail('stale_quota', 'en')).toEqual('Saved quota data is older than the allowed age. A real run refreshes quota first, then checks again.');
});

test('pickWorkspaceFolder uses native WKWebView bridge when present and HTTP fallback otherwise', async () => {
  const nativeCalls: unknown[] = [];
  const nativeHost = {
    __nocapNativePickFolder: true,
    webkit: {
      messageHandlers: {
        nocapPickFolder: {
          postMessage: async (msg: { initialCwd?: string; prompt?: string }) => {
            nativeCalls.push(msg);
            return { picked: '  /Users/example/repo  ', cancelled: false };
          },
        },
      },
    },
  };
  const viaNative = await pickWorkspaceFolder({ initialCwd: '/Users/example', prompt: 'Pick' }, nativeHost, async () => {
    throw new Error('fallback should not run');
  });
  expect(viaNative).toEqual({ picked: '/Users/example/repo', cancelled: false });
  expect(nativeCalls).toEqual([{ initialCwd: '/Users/example', prompt: 'Pick' }]);

  const viaHttp = await pickWorkspaceFolder({ initialCwd: '~/work' }, undefined, async body => ({
    picked: body?.initial_cwd === '~/work' ? '/Users/example/work' : null,
    cancelled: false,
  }));
  expect(viaHttp).toEqual({ picked: '/Users/example/work', cancelled: false });
});

test('a stuck legacy folder sheet falls back once, but cancellation and permission errors never reopen it', async () => {
  const requests: unknown[] = [];
  const pick = (error?: string) => pickWorkspaceFolder({ initialCwd: '/work', prompt: 'Pick' }, {
    __nocapNativePickFolder: true,
    webkit: { messageHandlers: { nocapPickFolder: { postMessage: async () => {
      if (error) throw new Error(error);
      return { picked: null, cancelled: true };
    } } } },
  }, async body => {
    requests.push(body);
    return { picked: '/work/chosen', cancelled: false };
  });
  expect(await pick('picker_busy')).toEqual({ picked: '/work/chosen', cancelled: false });
  expect(await pick()).toEqual({ picked: null, cancelled: true });
  expect(await pick('not_allowed').catch(err => err.message)).toEqual('not_allowed');
  expect(requests).toEqual([{ initial_cwd: '/work', prompt: 'Pick' }]);
});

test('matchesWorkspacePath and botCwdDiagnostic cover Git, non-Git worktree warnings, and TCC folder guards', () => {
  const ws = { cwd: '/Users/example/Documents/my-app', display_path: '~/Documents/my-app' };
  expect(matchesWorkspacePath('/Users/example/Documents/my-app/', ws)).toEqual(true);
  expect(matchesWorkspacePath('~/Documents/my-app', ws)).toEqual(true);
  expect(matchesWorkspacePath('/Users/example/Documents/other', ws)).toEqual(false);

  const gitOk = botCwdDiagnostic(
    '/Users/example/Documents/my-app',
    { valid_for_bot: true, is_git_repo: true, has_commits: true, branch: 'main', display_path: '~/Documents/my-app' },
    'worktree_write',
    'ko',
  );
  expect([gitOk?.tone, gitOk?.blocking, gitOk?.branch]).toEqual(['ok', false, 'main']);

  const nonGitWorktree = botCwdDiagnostic(
    '/Users/example/Documents/notes',
    { valid_for_bot: true, is_git_repo: false, display_path: '~/Documents/notes' },
    'worktree_write',
    'ko',
  );
  expect([nonGitWorktree?.tone, nonGitWorktree?.blocking]).toEqual(['warn', true]);

  const nonGitReadOnly = botCwdDiagnostic(
    '/Users/example/Documents/notes',
    { valid_for_bot: true, is_git_repo: false, display_path: '~/Documents/notes' },
    'read_only',
    'en',
  );
  expect([nonGitReadOnly?.tone, nonGitReadOnly?.blocking]).toEqual(['ok', false]);

  const tccErr = botCwdDiagnostic(
    '/Users/example/Documents',
    { valid_for_bot: false, error_code: 'tcc_top_level', is_git_repo: false },
    'read_only',
    'ko',
  );
  expect([tccErr?.tone, tccErr?.blocking]).toEqual(['danger', true]);
});
