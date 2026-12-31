import { buildBotRunFixPrompt, formatBotRunCostBadge } from './BotRunsDrawer';
import { botLinkTargets, botWorktreeError, inboxItems } from './BotsView';
import { maskBotPath } from './botsTypes';

interface BunTestApi {
  test(name: string, fn: () => void): void;
  expect(actual: unknown): { toBe(expected: unknown): void; toEqual(expected: unknown): void };
}
const bunTestModuleId: string = 'bun:test';
const { test, expect } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

test('a bot link replaces the open run drawer and only a bot ID opens another', () => {
  const review = botLinkTargets({ tab: 'needs_you', seq: 1, targetId: 'decision-1' });
  expect(review.runs).toBe(null);
  expect(review.decision).toBe('decision-1');
  expect(botLinkTargets({ tab: 'bots', seq: 2 }).runs).toBe(null);
  const other = botLinkTargets({ tab: 'bots', seq: 3, targetId: 'bot-2' });
  expect(other.runs).toBe('bot-2');
  expect(other.decision).toBe(null);
});

test('switching to Pending hides resolved decisions while the next poll is outstanding', () => {
  const items = (['resolved', 'pending', 'expired', 'dismissed', 'pending'] as const).map((status, id) => ({ id, status }));
  expect(inboxItems(items, 'pending').map(item => item.id)).toEqual([1, 4]);
  expect(inboxItems(items, 'all').map(item => item.id)).toEqual([0, 1, 2, 3, 4]);
});

test('private bot workspaces and run worktrees hide the last folder too', () => {
  for (const path of ['/tmp/demo-app', '/tmp/demo-app/.nocap-worktrees/private-branch/']) {
    expect(maskBotPath(path, true)).toBe('workspace');
    expect(maskBotPath(path, false)).toBe(path);
    expect(maskBotPath(path, true, true)).toBe('~/workspace/project');
  }
});

test('each worktree merge refusal has a local explanation in both languages', () => {
  for (const code of [
    'worktree_not_found', 'tampered_worktree_gitfile', 'worktree_inspection_failed', 'worktree_dirty',
    'not_a_nocap_worktree', 'base_dirty', 'worktree_autocommit_failed', 'worktree_sensitive_only', 'worktree_sensitive_commit',
    'base_branch_not_checked_out', 'base_branch_unknown', 'invalid_base_branch', 'merge_failed',
    'would_overwrite_ignored', 'merge_conflict', 'merge_signing_failed', 'merge_abort_failed', 'git_unavailable',
    'cwd_not_found', 'not_a_git_repo', 'git_repo_has_no_commits', 'worktree_create_failed',
  ]) {
    for (const raw of [code, code + ': private details']) {
      const ko = botWorktreeError(raw, 'ko', false) ?? '', en = botWorktreeError(raw, 'en', false) ?? '';
      expect(/[가-힣]/.test(ko) && !ko.includes(code)).toBe(true);
      expect(/[a-z]/i.test(en) && !en.includes(code) && !/[가-힣]/.test(en)).toBe(true);
      expect(ko.includes('private details') || en.includes('private details')).toBe(false);
    }
  }
  expect(botWorktreeError('git symbolic-ref exited with code 1', 'en', true)).toBe('Not merged: a Git command failed. Check git status and retry.');
  expect(botWorktreeError('unrelated: merge_failed', 'ko', false)).toBe(undefined);
  // The runner deletes the branch of a tampered worktree too, so nobody should be sent to look for it.
  expect(botWorktreeError('tampered_worktree_gitfile: worktree .git metadata was modified and quarantined', 'en', false))
    .toBe('Not merged: the worktree’s Git metadata had been changed, so nocap deleted the worktree and its branch.');
});

test('only show branch and file names outside privacy mode', () => {
  const checkout = 'base_branch_not_checked_out: check out feature/test first';
  expect(botWorktreeError(checkout, 'en', false)).toBe('Check out feature/test first.');
  expect(botWorktreeError(checkout, 'ko', false)).toBe('먼저 feature/test 브랜치를 체크아웃해 주세요.');
  expect(botWorktreeError(checkout, 'ko', true)).toBe('기준 브랜치를 먼저 체크아웃해 주세요.');
  expect(botWorktreeError('base_branch_not_checked_out: check out [path] first', 'en', false)).toBe('Check out the base branch first.');
  const masked = 'would_overwrite_ignored: local.json, [path] nothing was merged';
  expect(botWorktreeError(masked, 'en', false)).toBe(botWorktreeError(masked, 'en', true) + ' · local.json, [path]');
  for (const raw of ['would_overwrite_ignored: 내 설정.json; nothing was merged', 'merge_conflict: 내 설정.json; merge aborted, main is unchanged']) {
    for (const lang of ['ko', 'en'] as const) {
      const hidden = botWorktreeError(raw, lang, true) ?? '';
      expect(hidden.includes('내 설정') || hidden.includes('main')).toBe(false);
      expect(botWorktreeError(raw, lang, false)).toBe(hidden + ' · 내 설정.json');
    }
  }
});

test('buildBotRunFixPrompt seeds a localized fix instruction and bounds oversized outputs', () => {
  const koPrompt = buildBotRunFixPrompt('의존성 감사', '## High\n- H-1 bug', 'ko');
  expect(koPrompt.includes('[의존성 감사]') && koPrompt.includes('H-1 bug')).toBe(true);
  const enHuge = buildBotRunFixPrompt('Audit', 'A'.repeat(30_000), 'en');
  expect(enHuge.includes('[Audit]') && enHuge.endsWith('[…truncated]')).toBe(true);
});

test('formatBotRunCostBadge distinguishes zero-charge subscription API-equivalent value from real API credit', () => {
  const subKo = formatBotRunCostBadge(0.087, false, 'ko');
  expect(subKo.label).toBe('API 환산 ~$0.087');
  expect(subKo.title.includes('$0')).toBe(true);
  const credKo = formatBotRunCostBadge(0.087, true, 'ko');
  expect(credKo.label).toBe('크레딧 $0.087');
  const subEn = formatBotRunCostBadge(0.087, false, 'en');
  expect(subEn.label).toBe('API equiv. ~$0.087');
});
