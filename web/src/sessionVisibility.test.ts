import { isViewedCompletion, ViewedSessionHistory } from './sessionVisibility';

interface BunTestApi {
  test(name: string, fn: () => void): void;
  expect(actual: boolean): { toBe(expected: boolean): void };
}
const bunTestModuleId: string = 'bun:test';
const { expect, test } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

const open = new Set(['live:a', 'live:b', 'claude:original']);
const done = { title: '✅ Claude Code 응답 완료', action: 'open_thread:a' };

test('poll after focus returns only suppresses completions from the focused intervals', () => {
  const history = new ViewedSessionHistory();
  history.record(open, 10);
  history.record(new Set(), 20);
  history.record(open, 30);
  expect(isViewedCompletion(done, history.at(15))).toBe(true);
  expect(isViewedCompletion(done, history.at(25))).toBe(false);
  expect(isViewedCompletion(done, history.at(35))).toBe(true);
  expect(isViewedCompletion({ ...done, created_at_ms: '25' })).toBe(false);
});

test('foreground completions match either visible pane, never a background window or an approval', () => {
  expect(isViewedCompletion(done, open, true)).toBe(true);
  expect(isViewedCompletion({ ...done, action: 'open_thread:b' }, open, true)).toBe(true);
  expect(isViewedCompletion({ ...done, action: 'open_thread:c' }, open, true)).toBe(false);
  expect(isViewedCompletion(done, open, false)).toBe(false);
  expect(isViewedCompletion({ ...done, title: '🔐 Claude Code 승인 필요' }, open, true)).toBe(false);
});

test('saved chats match by provider and session or native resume ID', () => {
  const item = { title: '✅ Claude Code 작업 완료', action: 'open_session_chat' };
  expect(isViewedCompletion({ ...item, session_target: { provider: 'claude', session_id: 'original' } }, open, true)).toBe(true);
  expect(isViewedCompletion({ ...item, session_target: { provider: 'codex', session_id: 'original' } }, open, true)).toBe(false);
  expect(isViewedCompletion({ ...item, session_target: { provider: 'claude', session_id: 'archive', resume_id: 'original' } }, open, true)).toBe(true);
});
