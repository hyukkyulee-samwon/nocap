import * as React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { HttpError } from './api';
import PunchedTapeStrip from './components/studio/PunchedTapeStrip';
import { defaultSettingsFor } from './components/studio/ProviderControlsBar';
import SessionsView, {
  activeLocalIds, appendComposerText, archiveTurnRequest, branchOptions, buildProviderCredits, cliContinuation, composerSubmission, copyLatestReply, createPendingSideDrafts, exportSavedChat, exportStarted, latestReply, movedChatKey,
  applySideDraftResult, createSideDraftMemory, createSideSessionStore, createSideThreadStore, mergedText, pickedCliRequest, sidePanelAfter, takesOverTyping,
  createDeepLinkJump, destinationPane, failoverDismissed, isCliSessionDiverged, isThreadOf, linkedSessionThread, resolveSessionLink, takeBackQueued,
  migrateDraft, migrateSideSession, launchDraftKey, newChatPrompt, quotaOf, restoreSideDraft, searchResultCount, sessionCookOrder, sideContext, sideThreadIdsAfter, turnDiff, worktreeError,
} from './components/SessionsView';
import { createAttachmentStore, sidePromotion } from './components/studio/ComposerExtras';
import { createDiffDrafts } from './components/studio/DiffDrawer';
import { restoreDrafts } from './components/studio/promptQueue';
import { detectWorktree, managedWt } from './components/studio/SessionTree';
import * as harnessStream from './components/studio/useHarnessStream';
import { createCapabilityLoader } from './components/studio/useHarnessStream';
import { mergeVoiceTranscript } from './components/studio/voiceText';
import type { ApiCreditAccountSummary, ChatItem, HarnessThreadSummary, ProviderCapabilities, PublicAccount, SessionMessage, SessionSummary } from './types';

interface BunMatchers { toBe(expected: unknown): void; toEqual(expected: unknown): void; toThrow(message: string): void; }
interface BunTestApi {
  describe(name: string, fn: () => void): void;
  test(name: string, fn: () => void | Promise<void>): void;
  expect(actual: unknown): BunMatchers;
  setSystemTime(time?: number): void;
  spyOn(target: object, name: string): { mockImplementation(fn: (...args: any[]) => unknown): { mockRestore(): void } };
}
const bunTestModuleId: string = 'bun:test';
const { describe, expect, setSystemTime, spyOn, test } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(done => { resolve = done; });
  return { promise, resolve };
}

describe('capability probes', () => {
  test('only a local account change reloads fresh capabilities and rejects responses from the previous account', async () => {
    const a = { id: 'a', provider: 'codex' as const, is_active_local: true }, b = { ...a, id: 'b' }, other = { ...a, provider: 'claude' as const };
    const old = deferred<ProviderCapabilities[]>(), fresh = deferred<ProviderCapabilities[]>(), seen: ProviderCapabilities[][] = [];
    let calls = 0;
    const caps = createCapabilityLoader(() => (++calls === 1 ? old : fresh).promise, c => seen.push(c), () => {}, () => true);
    caps.hello([]); caps.setAccounts(activeLocalIds([])); caps.setAccounts(activeLocalIds([a, other]));
    caps.setAccounts(activeLocalIds([other, a, { ...b, is_active_local: false }]));
    expect(calls).toBe(0);
    const first = caps.refresh(true), generation = caps.generation;
    caps.setAccounts(activeLocalIds([b, other])); caps.refresh();
    expect(calls).toBe(2);
    const second = caps.refresh(true), models = [{ provider: 'codex' } as ProviderCapabilities];
    fresh.resolve(models); await second;
    old.resolve([]); await first; caps.hello([], generation);
    expect(seen).toEqual([[], models]);
    caps.setAccounts(activeLocalIds([other, b])); caps.refresh(); expect(calls).toBe(2);
    caps.setAccounts(activeLocalIds([{ ...other, id: 'next' }, b])); expect(calls).toBe(3);
  });

  test('hello and HTTP success each give five minutes of freshness, only manual refresh waits', async () => {
    const slow = deferred<ProviderCapabilities[]>(), now = Date.now();
    let calls = 0;
    const caps = createCapabilityLoader(() => { calls++; return slow.promise; }, () => {}, () => {}, () => true);
    try {
      setSystemTime(now); caps.hello([]);
      setSystemTime(now + 299_000); caps.refresh(); expect(calls).toBe(0);
      setSystemTime(now + 300_001);
      expect(caps.refresh()).toBe(undefined);
      expect(caps.refresh()).toBe(undefined);
      expect(calls).toBe(1);
      const manual = caps.refresh(true);
      expect(manual instanceof Promise).toBe(true);
      slow.resolve([]); await manual;
      caps.refresh(); expect(calls).toBe(1);
      await caps.refresh(true); expect(calls).toBe(2);
    } finally { setSystemTime(); }
  });

  test('a stale list stays visible and retries once after 30 seconds, even with two startup replies', async () => {
    const now = Date.now(), seen: ProviderCapabilities[][] = [];
    const stale = [{ provider: 'claude', models_stale: true } as ProviderCapabilities];
    const fresh = [{ provider: 'claude' } as ProviderCapabilities];
    let calls = 0;
    const caps = createCapabilityLoader(async () => ++calls < 3 ? stale : fresh, c => seen.push(c), () => {}, () => true);
    try {
      setSystemTime(now);
      const first = caps.refresh(true);
      caps.hello(stale); await first;
      expect(seen).toEqual([stale, stale]);
      setSystemTime(now + 29_999); caps.retry(); expect(calls).toBe(1);
      setSystemTime(now + 30_000); caps.retry(); caps.retry(); await Promise.resolve(); expect(calls).toBe(2);
      setSystemTime(now + 60_000); caps.retry(); expect(calls).toBe(2);
      // An old CLI that never supplies models must not keep all three CLIs running forever.
      setSystemTime(now + 330_000); caps.retry(); expect(calls).toBe(2);
      caps.refresh(); await Promise.resolve(); expect(seen.at(-1)).toBe(fresh);
      setSystemTime(now + 640_000); caps.retry(); expect(calls).toBe(3);
    } finally { setSystemTime(); }
  });

  test('a cached hello cannot cancel a newer live probe, and an older probe cannot overwrite hello', async () => {
    const older = [{ provider: 'codex', observed_at: '2026-12-20T12:00:00Z' } as ProviderCapabilities];
    const newer = [{ provider: 'codex', observed_at: '2026-12-20T12:01:00Z' } as ProviderCapabilities];
    for (const hello of [older, newer]) {
      const slow = deferred<ProviderCapabilities[]>(), seen: ProviderCapabilities[][] = [];
      const caps = createCapabilityLoader(() => slow.promise, c => seen.push(c), () => {}, () => true);
      const first = caps.refresh(true);
      caps.hello(hello);
      expect(seen[0]).toBe(hello);
      slow.resolve(hello === older ? newer : older); await first;
      expect(seen.at(-1)).toBe(newer);
      caps.hello(older);
      expect(seen.at(-1)).toBe(newer);
    }
  });

  test('a working socket suppresses probe failures and a successful load clears an offline error', async () => {
    let greeted = true, fail = true, error = '';
    const caps = createCapabilityLoader(async () => { if (fail) throw Error('probe failed'); return []; }, () => {}, e => { error = e; }, () => greeted);
    await caps.refresh(true); expect(error).toBe('');
    greeted = false; await caps.refresh(true); expect(error).toBe('Error: probe failed');
    fail = false; await caps.refresh(true); expect(error).toBe('');
  });

  test('a late request cannot overwrite hello or update a disposed stream', async () => {
    const slow = deferred<ProviderCapabilities[]>(), seen: ProviderCapabilities[][] = [], hello: ProviderCapabilities[] = [];
    const caps = createCapabilityLoader(() => slow.promise, c => seen.push(c), () => {}, () => true);
    const first = caps.refresh(true); caps.hello(hello);
    const second = caps.refresh(true); caps.dispose();
    slow.resolve([]); await Promise.all([first, second]);
    expect(seen.length).toBe(1); expect(seen[0]).toBe(hello);
  });
});

describe('composer attachments', () => {
  const image = { name: '사진.png', mime: 'image/png', size: 42, kind: 'image' } as const;
  const uploaded = { ...image, id: 'upload', path: '/files/a.png', name: 'image.png' };

  test('upload finishes after unsubscribe and migration, preserving the original preview', () => {
    const revoked: string[] = [], store = createAttachmentStore(url => revoked.push(url));
    let changes = 0;
    const unsubscribe = store.subscribe(() => { changes++; }), empty = store.read('a');
    const id = store.add('a', { ...image, preview: 'blob:a' }), before = store.read('a');
    unsubscribe(); store.migrate('a', 'live:a'); store.finish(id, uploaded);
    expect(changes).toBe(1); expect(store.read('a')).toBe(empty);
    expect(before[0].path).toBe(undefined);
    expect(store.read('live:a')).toEqual([{ ...image, id, preview: 'blob:a', path: uploaded.path, attachmentId: uploaded.id }]);
    expect(revoked).toEqual([]);
    expect(store.remove(id)).toBe(true); expect(store.remove(id)).toBe(false);
    expect(revoked).toEqual(['blob:a']);
  });

  test('old composer clears only sent ids after archive and live drafts merge', () => {
    const revoked: string[] = [], store = createAttachmentStore(url => revoked.push(url));
    const kept = store.add('live:a', image), sent = store.add('a', { ...image, path: uploaded.path, preview: 'blob:sent' });
    const other = store.add('b', image), otherSnapshot = store.read('b');
    const clear = store.clearSent;
    store.migrate('a', 'live:a'); store.migrate('a', 'live:a');
    const next = store.add('live:a', image);
    clear([sent]); clear([sent]);
    expect(store.read('a')).toEqual([]);
    expect(store.read('live:a').map(c => c.id)).toEqual([kept, next]);
    expect(store.read('b')).toBe(otherSnapshot); expect(otherSnapshot[0].id).toBe(other);
    expect(revoked).toEqual(['blob:sent']);
  });

  test('removing a pending chip prevents a late upload from resurrecting it', () => {
    const store = createAttachmentStore(), id = store.add('a', image);
    store.migrate('a', 'b'); store.remove(id); store.finish(id, uploaded);
    expect(store.read('a')).toEqual([]); expect(store.read('b')).toEqual([]);
  });

  test('parking a flattened draft keeps a newer chip with the same path', () => {
    const store = createAttachmentStore(), chip = { ...image, path: uploaded.path };
    const parked = store.add('a', chip), later = store.add('a', chip);
    store.clearSent([parked]); store.migrate('a', 'live:a');
    expect(store.read('a')).toEqual([]);
    expect(store.read('live:a').map(c => c.id)).toEqual([later]);
  });
});

describe('notification destinations', () => {
  const target = { kind: 'session', provider: 'codex', sessionId: 'rollout-1', resumeId: 'native-1' } as const;
  const archive = { provider: 'codex', id: 'rollout-1', resume_id: 'native-1', title: 'Shared name' } as SessionSummary;
  const other = { ...archive, provider: 'claude' as const };
  const duplicate = { ...archive, id: 'rollout-2', resume_id: 'native-2' };
  const known = (...sessions: SessionSummary[]) => new Map(sessions.map(s => [s.provider + ':' + s.id, s]));
  const absent = async () => { throw Error('session not found'); };
  test('the provider and exact archive id win over titles and resume aliases', async () => {
    const sessions = known(other, duplicate, { ...archive, id: 'old' }, archive);
    expect(await resolveSessionLink(target, sessions, absent)).toBe(archive);
    expect(await resolveSessionLink({ ...target, provider: 'claude' }, sessions, absent)).toBe(other);
  });
  test('a session outside the recent list loads by ID and verifies the returned identity', async () => {
    const sessions = known(other, duplicate);
    const calls: string[][] = [];
    const result = await resolveSessionLink(target, sessions, async (provider, id) => {
      calls.push([provider, id]); return { summary: archive };
    });
    expect(result).toBe(archive);
    expect(calls).toEqual([['codex', 'rollout-1']]);
    for (const summary of [other, duplicate]) {
      expect(await resolveSessionLink(target, sessions, async () => ({ summary }))).toBe(undefined);
    }
  });
  test('a moved archive can use its unique native ID but never an ambiguous alias', async () => {
    const moved = { ...archive, id: 'new' };
    expect(await resolveSessionLink(target, known(other, duplicate, moved), absent)).toBe(moved);
    expect(await resolveSessionLink(target, known(moved, { ...moved, id: 'fork' }), absent)).toBe(undefined);
    expect(await resolveSessionLink(target, known(other, duplicate), absent)).toBe(undefined);
  });
  test('the live session remains reachable when its file is gone without matching a disconnected fork', () => {
    const live = { provider: 'codex', thread_id: 'writer', native_resume_id: 'native-1' } as HarnessThreadSummary;
    const unrelated = [{ ...live, provider: 'claude' as const }, { ...live, thread_id: 'fork', detached_from_native: true }];
    expect(linkedSessionThread(target, undefined, unrelated)).toBe(undefined);
    expect(linkedSessionThread(target, undefined, [...unrelated, live])).toBe(live);
    expect(linkedSessionThread(target, undefined, [live, { ...live, thread_id: 'another' }])).toBe(undefined);
    expect(linkedSessionThread(target, archive, [live])).toBe(live);
  });
  test('an open secondary pane is focused even when narrow, but a closed split stays closed', () => {
    const panes = { primaryKey: 'claude:rollout-1', secondaryKey: 'codex:rollout-1', focus: 'a' as const, splitOpen: true };
    const links = new Map([['codex:rollout-1', { thread_id: 'writer' }]]);
    expect(destinationPane(panes, 'codex:rollout-1', links)).toBe('b');
    expect(destinationPane(panes, 'live:writer', links)).toBe('b');
    expect(destinationPane(panes, 'live:writer', new Map(), 'codex:rollout-1')).toBe('b');
    expect(destinationPane({ ...panes, splitOpen: false }, 'live:writer', links)).toBe('a');
    expect(destinationPane({ ...panes, focus: 'b' }, 'claude:rollout-1', links)).toBe('a');
  });
});

test('a deep link is handled once, only when its frame runs with a snapshot', () => {
  const frames = new Map<number, FrameRequestCallback>();
  let id = 0, jumps = 0;
  const run = createDeepLinkJump({
    requestAnimationFrame(fn) { frames.set(++id, fn); return id; },
    cancelAnimationFrame(key) { frames.delete(key); },
  });
  const jump = () => { jumps++; }, tick = () => { const due = [...frames.values()]; frames.clear(); for (const fn of due) fn(0); };
  run(1, false, jump);
  expect(frames.size).toBe(0);
  const cancel = run(1, true, jump);
  expect(frames.size).toBe(1);
  cancel?.(); tick();
  expect(jumps).toBe(0);
  run(1, true, jump); tick();
  expect(jumps).toBe(1);
  run(1, true, jump);
  expect(frames.size).toBe(0);
  run(2, true, jump); tick();
  expect(jumps).toBe(2);
});

describe('chat header', () => {
  test('dismissing one failover leaves the next visible and persists across reopening', () => {
    const first = 'nocap:failover-dismissed:t:u:B:1', next = 'nocap:failover-dismissed:t:u:C:2';
    const read = (key: string) => key === first ? '1' : null;
    expect(failoverDismissed(first, first, () => null)).toBe(true);
    expect(failoverDismissed(next, first, read)).toBe(false);
    expect(failoverDismissed(first, '', read)).toBe(true);
    expect(failoverDismissed(next, '', () => { throw Error('blocked'); })).toBe(false);
  });

  test('automatic Codex credit defaults follow the pinned or soonest expiring account', () => {
    const accounts = ['a', 'b'].map(id => ({ id, label: id, enabled: true, provider: 'codex' } as PublicAccount));
    const summaries = accounts.map(({ id }, i) => ({ account_id: id, provider: 'codex', has_key: true, monthly_allowance_usd: 10, remaining_usd: 5,
      resets_monthly: true, days_until_expiry: 5 - i, verified_models: [i ? 'gpt-5' : 'gpt-5.4'] } as ApiCreditAccountSummary));
    const first = (codex?: string) => buildProviderCredits('codex', accounts, summaries, { codex }, false, false).first.verified;
    expect(first()).toEqual(['gpt-5']);
    expect(first('a')).toEqual(['gpt-5.4']);
  });

  test('dashboard rankings replace the connection snapshot without reordering the input', () => {
    const old = { account_id: 'a', provider: 'codex', label: 'A', rank: 1, session_remaining: 75 } as const;
    const current = { account_id: 'b', provider: 'claude', label: 'B', rank: 1, session_remaining: 64 } as const;
    const dashboard = [{ ...old, rank: 2, session_remaining: 3 }, current];
    expect(sessionCookOrder([], null)).toEqual([]);
    expect(sessionCookOrder([], [old])[0]).toBe(old);
    expect(sessionCookOrder(dashboard, [old])).toEqual([current, dashboard[0]]);
    expect(dashboard[0].rank).toBe(2);
  });

  test('the quota pill and tooltip drop each old reading at its reset', () => {
    const now = Date.UTC(2026, 11, 26), reset = new Date(now).toISOString(), later = new Date(now + 1000).toISOString();
    const five = { id: 'five_hour', label: '5h', window_seconds: 18000, remaining_percent: 8, used_percent: 92, resets_at: reset, extra_note: null };
    const week = { ...five, id: 'seven_day', label: 'Weekly', window_seconds: 604800, remaining_percent: 40, used_percent: 60, resets_at: later };
    const account = { provider: 'claude', enabled: true, session_5h_mode: 'capped', billing: { auto_renew: true }, windows: [five, week] } as PublicAccount;
    expect(quotaOf(account, false, now - 1)).toEqual({ head: '5h 8%', all: '5h 8% · Wk 40%', reset });
    const low = { ...week, remaining_percent: 5 };
    expect(quotaOf({ ...account, windows: [five, low] }, false, now - 1).head).toBe('Wk 5%');
    const sonnet = { ...low, id: 'seven_day_sonnet', label: 'Sonnet Weekly', remaining_percent: 0.4 };
    expect(quotaOf({ ...account, windows: [five, week, sonnet] }, false, now - 1, 1, 'sonnet').head).toBe('Wk <1%');
    expect(quotaOf({ ...account, windows: [five, week, sonnet] }, false, now - 1, 1, 'opus').head).toBe('5h 8%');
    expect(quotaOf(account, true, now)).toEqual({ head: '주간 40%', all: '주간 40%', reset: later });
    expect(quotaOf(account, false, now + 1000)).toEqual({ head: '', all: '', reset: undefined });
    const ag = { ...account, provider: 'antigravity' as const, windows: [
      { ...five, label: 'Gemini 5h', remaining_percent: 60 }, { ...week, label: 'Claude Weekly', remaining_percent: 0 },
    ] };
    expect(quotaOf(ag, false, now - 1, 5, 'claude-sonnet').head).toBe('Claude · Wk 0%');
    expect(quotaOf(ag, false, now - 1, 5).head).toBe('Gemini · 5h 60%');
    expect(account.windows.length).toBe(2);
  });

  test('merge uses only the actual nocap checkout and distinguishes a missing checkout from a missing route', () => {
    expect(managedWt('/repo/.claude/worktrees/feature')).toBe(null);
    expect(managedWt('/repo/.claude/worktrees/feature/src')).toBe(null);
    expect(managedWt('/repo/.nocap-worktrees/feature/src')).toBe('/repo/.nocap-worktrees/feature');
    expect(managedWt('/repo/.nocap-worktrees/feature/../other')).toBe(null);
    const missing = new HttpError(404, 'worktree_not_found');
    expect(worktreeError(missing, false, false)).toBe('Worktree not found.');
    expect(worktreeError(missing, true, true)).toBe('Worktree를 찾을 수 없습니다.');
    expect(worktreeError(new HttpError(404, 'HTTP 404'), false, false)).toBe('Needs a newer nocap backend.');
  });

  test('a failed merge is explained in plain words, with the files in conflict unless privacy hides them', () => {
    const conflict = new HttpError(409, 'merge_conflict: src/a.ts, b.md; merge aborted, main is unchanged');
    expect(worktreeError(conflict, true, false)).toBe('충돌이 있어 병합을 취소했습니다. 바뀐 내용은 없습니다. · src/a.ts, b.md');
    expect(worktreeError(conflict, false, true)).toBe('Merge canceled because of conflicts. Nothing was changed.');
    const stuck = new HttpError(409, 'merge_abort_failed');
    expect(worktreeError(stuck, false, true).includes('could not abort')).toBe(true);
    expect(worktreeError(stuck, true, false).includes('병합을 중단하지 못했습니다')).toBe(true);
    for (const ko of [false, true]) expect(worktreeError(new HttpError(409, 'merge_failed'), ko, false).includes('git status')).toBe(true);
    const named = new HttpError(409, 'merge_conflict: src/rate_limit.py; merge aborted, main is unchanged');
    expect(worktreeError(named, false, false)).toBe('Merge canceled because of conflicts. Nothing was changed. · src/rate_limit.py');
    const ignored = new HttpError(400, 'would_overwrite_ignored: 설정 [id].json, base_dirty.txt; nothing was merged');
    expect(worktreeError(ignored, true, false)).toBe('병합하지 않았습니다. 원본 폴더의 Git 무시 파일을 덮어쓰게 됩니다. 파일을 옮기거나 이름을 바꾼 뒤 다시 시도해 주세요. · 설정 [id].json, base_dirty.txt');
    expect(worktreeError(ignored, false, true)).toBe('Not merged: it would overwrite git-ignored files in your folder. Move or rename them, then retry.');
    const checkout = new Error('base_branch_not_checked_out: check out feature/test first');
    expect(worktreeError(checkout, false, false)).toBe('Check out feature/test first.');
    expect(worktreeError(checkout, true, false)).toBe('먼저 feature/test 브랜치를 체크아웃해 주세요.');
    expect(worktreeError(checkout, false, true)).toBe('Check out the base branch first.');
    expect(worktreeError(new Error('base_branch_unknown'), true, false)).toBe('이 작업이 시작된 브랜치를 알 수 없어 병합하지 않았습니다. 브랜치는 그대로 있으니 Git에서 직접 병합해 주세요.');
    expect(worktreeError(new Error('merge_signing_failed: could not sign the merge commit'), false, false)).toBe('Not merged: the merge commit could not be signed. Check your GPG setup, or merge in a terminal.');
    expect(worktreeError(new Error('worktree_dirty: commit or stash 2 change(s) in /repo first'), true, false)).toBe('Worktree의 변경 사항을 먼저 커밋하거나 스태시해 주세요.');
    expect(worktreeError(new Error('agy_acp_error_-32000'), true, false)).toBe('요청을 처리하지 못했습니다 (agy_acp_error_-32000)');
    expect(worktreeError(new Error('fatal: not_a_code here'), false, false)).toBe('fatal: not_a_code here');
    const merged = { merged_branch: 'feature', base_branch: 'main', message: 'main already contains feature' };
    expect([mergedText(merged, true), mergedText(merged, false)]).toEqual(['main에 이미 병합되어 있습니다.', 'main already contains feature']);
    expect(mergedText({ ...merged, message: 'Merge feature into main (abc1234)' }, true)).toBe('feature → main 병합을 마쳤습니다.');
  });

  test('the composer that replaces the one in use takes over the keyboard, but never from a dialog or another field', () => {
    const body = {} as Element, button = { matches: () => false } as unknown as Element, input = { matches: () => true } as unknown as Element;
    const typing = { pane: 'a' as const, at: [3, 3] as [number, number] };
    expect(takesOverTyping(typing, 'a', false, body, body)).toBe(true);
    expect(takesOverTyping(typing, 'a', false, null, body)).toBe(true);
    expect(takesOverTyping(typing, 'b', false, body, body)).toBe(false);
    expect(takesOverTyping(typing, 'a', true, body, body)).toBe(false);
    expect(takesOverTyping(typing, 'a', false, button, body)).toBe(false);
    expect(takesOverTyping({ ...typing, created: true }, 'a', false, button, body)).toBe(true);
    expect(takesOverTyping({ ...typing, created: true }, 'a', false, input, body)).toBe(false);
    expect(takesOverTyping(undefined, 'a', false, body, body)).toBe(false);
  });

  test('merge follows the innermost checkout while the project stays at the outer root', () => {
    const outer = '/repo/.nocap-worktrees/outer', claude = outer + '/.claude/worktrees/inner', nested = claude + '/.nocap-worktrees/nested';
    expect(managedWt(claude + '/src')).toBe(null);
    expect(managedWt(nested + '/src')).toBe(nested);
    expect(managedWt('/repo/.claude/worktrees/a/.nocap-worktrees/b')).toBe('/repo/.claude/worktrees/a/.nocap-worktrees/b');
    expect(managedWt(nested + '/./src')).toBe(null);
    expect(detectWorktree(nested + '/src')?.repoRoot).toBe('/repo');
  });
});

describe('chat drafts', () => {
  test('taking a queued message back ends active dictation before restoring the draft', () => {
    const events: string[] = [], turn = { prompt: 'fix the login page' };
    const actions = { commit: () => events.push('commit'), write: (text: string) => events.push(text) };
    takeBackQueued({ turn }, { ...actions, listening: true });
    expect(events).toEqual(['commit', 'fix the login page']);
    events.length = 0;
    takeBackQueued({ turn, plan: true }, { ...actions, listening: false });
    expect(events).toEqual(['/plan fix the login page']);
  });

  test('only opening a different side chat replaces the panel when an archive becomes live', () => {
    const archive = sidePanelAfter(null, 'claude:a'), live = sidePanelAfter(archive, { from: 'claude:a', to: 'live:a' });
    expect(live).toEqual({ key: 'live:a', id: 'claude:a' });
    expect(sidePanelAfter(live, 'live:a')).toBe(live);
    expect(sidePanelAfter(live, { from: 'claude:a', to: 'live:a' })).toBe(live);
    expect(sidePanelAfter(live, { from: 'codex:other', to: 'live:a' })).toBe(live);
    expect(sidePanelAfter(live, { from: 'live:a', to: 'claude:a' })).toEqual(archive);
    expect(sidePanelAfter(live, 'live:b')).toEqual({ key: 'live:b', id: 'live:b' });
    expect(sidePanelAfter(live, key => key === 'live:a' ? null : key)).toBe(null);
  });

  test('hidden threads outlive the last reader and accept late creations, including after Sessions reopens', () => {
    const store = createSideThreadStore();
    let calls = 0;
    const leave = store.subscribe(() => calls++);
    store.remember('child'); leave();
    store.remember('late');
    expect(calls).toBe(1);
    expect([...store.read()]).toEqual(['child', 'late']);
    const close = store.subscribe(() => calls++);
    store.remember('after-return');
    store.setPanes('main', 'child');
    expect([...store.read()]).toEqual(['late', 'after-return']);
    expect(calls).toBe(3);
    close(); store.setPanes();
    expect(store.read().has('child')).toBe(false);
    store.remember('child'); expect(store.read().has('child')).toBe(true);
  });

  test('a replayed side thread is hidden unless it is currently open in a pane', () => {
    const store = createSideThreadStore(), listed = ['replayed', 'first', 'second'];
    store.setPanes('first', 'second');
    for (const id of listed) store.remember(id);
    expect([...store.read()]).toEqual(['replayed']);
    const before = store.read();
    store.remember('replayed');
    expect(store.read()).toBe(before);
    store.setPanes('replayed', null);
    store.remember('replayed');
    expect(store.read().size).toBe(0);
  });

  test('the next Sessions view recovers side text in memory alongside its own main drafts', () => {
    const memory = createSideDraftMemory(), main = { drafts: { 'live:a': 'next message' }, privateDrafts: {} };
    const state = memory.restore(main);
    const failed = restoreSideDraft({ ...state, sideDrafts: { 'live:a': 'started', 'live:b': 'other' } }, 'live:a', 'claude', 'question', true);
    memory.save(failed.sideDrafts);
    const reopened = memory.restore({ drafts: {}, privateDrafts: {} });
    expect(reopened).toEqual({ drafts: {}, privateDrafts: {}, sideDrafts: { 'live:a': 'started\n\nquestion', 'live:b': 'other' } });
    memory.save({ ...reopened.sideDrafts, 'live:a': '' });
    expect(memory.restore(main).sideDrafts['live:a']).toBe('');
    expect(createSideDraftMemory().restore(main).sideDrafts).toEqual({});
  });

  test('a late side reply and a child thread reach the next reader after Sessions closes', () => {
    const store = createSideSessionStore(), key = 'live:a', exchange = { question: 'question', response: 'reply' };
    let calls = 0;
    const leave = store.subscribe(() => calls++);
    store.patch(key, () => ({ provider: 'claude', asking: exchange.question }));
    const asking = store.read(); leave();
    store.patch(key, h => ({ exchanges: [...h.exchanges, exchange], notice: 'notice' }));
    store.patch(key, () => ({ asking: undefined }));
    store.patch('live:b', () => ({ provider: 'codex', threadId: 'child' }));
    expect(calls).toBe(1);
    expect(asking[key].asking).toBe('question');
    const close = store.subscribe(() => calls++);
    expect(store.read()[key]).toEqual({ provider: 'claude', exchanges: [exchange], notice: 'notice', asking: undefined });
    expect(store.read()['live:b'].threadId).toBe('child');
    store.patch('live:b', () => ({ threadId: 'next' }));
    expect(calls).toBe(2); close();
  });

  test('a busy question follows a key migration in the reopened view and releases the new key', () => {
    const pending = createPendingSideDrafts(), sessions = createSideSessionStore(), from = 'claude:past', to = 'live:a';
    const leave = pending.subscribe(() => {}), request = pending.track(from);
    sessions.patch(from, () => ({ asking: 'question' }));
    const initial = pending.keys(); leave();
    let calls = 0;
    const close = pending.subscribe(() => calls++);
    expect(pending.keys()).toBe(initial);
    expect(pending.keys().has(from)).toBe(true);
    pending.migrate(from, to); sessions.set(p => migrateSideSession(p, from, to));
    expect([...pending.keys()]).toEqual([to]);
    expect(sessions.read()[to].asking).toBe('question');
    sessions.patch(request.key, () => ({ asking: undefined, threadId: 'child' }));
    request.finish();
    expect(sessions.read()[to].threadId).toBe('child');
    expect(sessions.read()[from]).toBe(undefined);
    expect(pending.keys().size).toBe(0);
    expect(calls).toBe(2); close();
  });

  test('a successful side send clears only its unchanged field whether Sessions is open, closed or reopened', () => {
    for (const when of ['open', 'closed', 'reopened']) for (const edited of [false, true]) {
      const memory = createSideDraftMemory(), main = { drafts: { a: 'main' }, privateDrafts: {} }, sent = '  question  ';
      let state = memory.restore(main);
      const open = () => {
        state = memory.restore(main);
        return memory.connect(result => { state = applySideDraftResult(state, result); memory.save(state.sideDrafts); });
      };
      let leave = open();
      state = { ...state, sideDrafts: { a: edited ? 'next' : sent, b: 'other' } };
      memory.save(state.sideDrafts);
      if (when !== 'open') leave();
      if (when === 'reopened') leave = open();
      memory.finish({ key: 'a', sent });
      if (when === 'closed') { expect(state.sideDrafts.a).toBe(edited ? 'next' : sent); leave = open(); }
      expect(state.sideDrafts).toEqual({ a: edited ? 'next' : '', b: 'other' });
      expect(state.drafts).toBe(main.drafts);
      leave();
    }
  });

  test('a failure while Sessions is closed is restored once with the current CLI and privacy mark', () => {
    const memory = createSideDraftMemory();
    let state = memory.restore({ drafts: {}, privateDrafts: {} });
    memory.finish({ key: 'a', provider: 'claude', prompt: 'question', wasPrivate: true });
    const leave = memory.connect(result => { state = applySideDraftResult(state, result, 'codex'); });
    leave();
    const close = memory.connect(() => { throw Error('already restored'); });
    close();
    expect(state).toEqual({ drafts: { a: '/side question' }, privateDrafts: { a: true }, sideDrafts: {} });
  });

  test('a question that fails while Sessions is closed survives a reload and comes back only once', () => {
    const page = Object.getOwnPropertyDescriptor(globalThis, 'localStorage'), saved = new Map([['nocap-sessions-drafts-v1', JSON.stringify({ b: { text: 'next message' } })]]);
    Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: { getItem: (k: string) => saved.get(k) ?? null, setItem: (k: string, v: string) => { saved.set(k, v); } } });
    try {
      const memory = createSideDraftMemory(), failed = { provider: 'claude' as const, prompt: 'question', wasPrivate: true };
      memory.finish({ key: 'a', ...failed }); memory.finish({ key: 'b', ...failed });
      const reloaded = restoreDrafts();
      expect(reloaded).toEqual({ drafts: { b: 'next message', a: '/btw question' }, privateDrafts: { a: true, b: true } });
      let state = memory.restore(reloaded);
      memory.connect(result => { state = applySideDraftResult(state, result); })();
      expect(state).toEqual({ drafts: reloaded.drafts, privateDrafts: { a: true, b: true }, sideDrafts: { b: 'question' } });
    } finally { if (page) Object.defineProperty(globalThis, 'localStorage', page); else Reflect.deleteProperty(globalThis, 'localStorage'); }
  });

  test('side children stay hidden across replacement until opened in a pane, without hiding unrelated chats', () => {
    const first = sideThreadIdsAfter(new Set(), 'old', 'side');
    const replaced = sideThreadIdsAfter(first, 'new', 'side');
    expect([...replaced]).toEqual(['old', 'new']);
    expect(sideThreadIdsAfter(replaced, 'user-chat', 'pane')).toBe(replaced);
    expect([...sideThreadIdsAfter(replaced, 'old', 'pane')]).toEqual(['new']);
    expect([...first]).toEqual(['old']);
  });

  test('a provider change detaches the old fork or exchange history', () => {
    const saved = { threadId: 'child', provider: 'codex' as const, exchanges: [] };
    expect(sideContext(saved, 'codex', 'codex')).toBe(saved);
    expect(sideContext(saved, 'codex', 'claude').threadId).toBe(undefined);
    const switched = { ...saved, ...sideContext(saved, 'claude') };
    expect(switched.threadId).toBe(undefined);
    const answered = { ...switched, notice: 'first reply', exchanges: [{ question: 'first', response: 'reply' }] };
    expect(sideContext(answered, 'claude')).toBe(answered);
    expect(sideContext(answered, 'codex').exchanges).toEqual([]);
    expect(sideContext(answered, 'antigravity').notice).toBe(undefined);
    expect(answered.provider).toBe('claude');
  });

  test('promotion opens an existing child across CLIs but never replays an exchange to a different CLI', () => {
    const saved = { provider: 'claude' as const, exchanges: [{ question: 'first', response: 'one' }, { question: 'last', response: 'two' }] };
    expect(sidePromotion(saved, 'codex')).toBe(null);
    expect(sidePromotion(saved, 'antigravity')).toBe(null);
    expect(sidePromotion(saved, 'claude')).toEqual({ question: 'last' });
    expect(sidePromotion({ ...saved, threadId: 'child' }, 'codex')).toEqual({ threadId: 'child' });
    expect(sidePromotion({ threadId: 'fork', provider: 'codex', exchanges: [] }, 'claude')).toEqual({ threadId: 'fork' });
    expect(sidePromotion({ exchanges: [] }, 'claude')).toBe(null);
  });

  test('side drafts move with their chat and preserve text already in the destination', () => {
    const drafts = { 'claude:past': 'next question', 'live:a': 'existing', 'live:b': 'other pane' };
    const live = migrateDraft(drafts, 'claude:past', 'live:a');
    expect(live).toEqual({ 'live:a': 'existing\n\nnext question', 'live:b': 'other pane' });
    expect(migrateDraft(live, 'claude:past', 'live:a')).toBe(live);
    expect(migrateDraft(live, 'live:a', 'claude:past')).toEqual({ 'claude:past': 'existing\n\nnext question', 'live:b': 'other pane' });
  });

  test('pending side commands follow only their own draft migrations, including a return to the archive', () => {
    const pending = createPendingSideDrafts(), first = pending.track('claude:past'), other = pending.track('claude:other');
    pending.migrate('claude:past', 'live:open');
    expect(first.key).toBe('live:open');
    expect([...pending.keys()]).toEqual(['live:open', 'claude:other']);
    first.finish();
    const next = pending.track('live:open');
    pending.migrate('live:open', 'claude:past');
    expect(next.key).toBe('claude:past');
    expect(first.key).toBe('live:open');
    expect(other.key).toBe('claude:other');
    next.finish(); other.finish();
    expect(pending.keys().size).toBe(0);
  });

  test('a pending answer follows its session and leaves the other pane alone', () => {
    const pending = createPendingSideDrafts(), request = pending.track('claude:past');
    const side = { asking: 'question', exchanges: [{ question: 'earlier', response: 'answer' }] }, other = { threadId: 'child', exchanges: [] };
    const sessions = migrateSideSession({ 'claude:past': side, 'live:b': other }, 'claude:past', 'live:a');
    pending.migrate('claude:past', 'live:a');
    expect(sessions[request.key]).toBe(side);
    expect(sessions['claude:past']).toBe(undefined);
    expect(sessions['live:b']).toBe(other);
    expect(migrateSideSession(sessions, 'claude:past', 'live:a')).toBe(sessions);
    request.finish();
  });

  test('diff comments keep the row and text across pane changes and clear independently', () => {
    const drafts = createDiffDrafts(), saved = { row: { line: '+value', kind: 'add' as const, newLineNumber: 7 }, index: 2, id: 1, text: 'check this' };
    drafts.write('live:a', 'file.ts', saved);
    drafts.write('live:b', 'file.ts', { ...saved, text: 'other pane' });
    expect(drafts.read('live:a', 'other.ts')).toBe(undefined);
    expect(drafts.read('live:a', 'file.ts')).toEqual(saved);
    drafts.write('live:a', 'file.ts', null);
    expect(drafts.read('live:a', 'file.ts')).toBe(undefined);
    expect(drafts.read('live:b', 'file.ts')?.text).toBe('other pane');
    drafts.write('live:b', 'file.ts', { ...saved, text: '' });
    expect(drafts.read('live:b', 'file.ts')).toBe(undefined);
  });

  test('unfinished comments migrate by exact chat key and file, including a return to the archive', () => {
    const drafts = createDiffDrafts(), saved = { row: { line: '+a', kind: 'add' as const }, index: 1, id: 1, text: 'comment' };
    drafts.write('claude:a', 'one', saved);
    drafts.write('claude:a', 'two', { ...saved, text: 'another' });
    drafts.write('claude:aa', 'one', { ...saved, text: 'unrelated' });
    drafts.migrate('claude:a', 'live:b');
    expect(drafts.read('live:b', 'one')).toBe(saved);
    expect(drafts.read('live:b', 'two')?.text).toBe('another');
    expect(drafts.read('claude:a', 'one')).toBe(undefined);
    expect(drafts.read('claude:aa', 'one')?.text).toBe('unrelated');
    drafts.migrate('live:b', 'claude:a');
    expect(drafts.read('claude:a', 'one')).toBe(saved);
  });

  test('both composer insertions keep the published transcript, including the silent start', () => {
    expect(appendComposerText(mergeVoiceTranscript('Review', 'first words'), 'answer', 'side')).toBe('Review first words\n\nanswer');
    expect(appendComposerText(mergeVoiceTranscript('Review', ''), 'comment', 'diff')).toBe('Review\ncomment');
    expect(appendComposerText('  ', 'comment', 'diff')).toBe('comment');
  });

  test('ordinary and project launches keep separate drafts, handoffs and privacy use none', () => {
    expect(launchDraftKey(undefined, false, false)).toBe('default');
    expect(launchDraftKey('/work', false, false)).toBe('project:/work');
    expect(launchDraftKey('/work', true, false)).toBe(undefined);
    expect(launchDraftKey('/work', false, true)).toBe(undefined);
  });

  test('a new agent restores only an unseeded, non-private prompt and preserves whitespace', () => {
    const saved = '  unsent\n';
    expect(newChatPrompt(undefined, saved, false)).toBe(saved);
    expect(newChatPrompt('seed', saved, false)).toBe('seed');
    expect(newChatPrompt('', saved, false)).toBe('');
    expect(newChatPrompt(undefined, saved, true)).toBe('');
    expect(newChatPrompt(undefined, '', false)).toBe('');
  });
});

describe('chat commands', () => {
  const settings = { provider: 'claude', model: 'sonnet', effort: 'high', permission_mode: 'plan' } as const;
  const archived = { provider: 'claude', id: 'past', settings: { provider: 'claude' } } as const;
  const live = { ...archived, id: 'thread', liveId: 'thread', settings };
  const wire = (value: unknown) => JSON.parse(JSON.stringify(value));

  test('native API attachments open an idle archive continuation and plain text starts the initial turn', () => {
    for (const provider of ['codex', 'antigravity'] as const) {
      const summary = { provider, id: 'archive', resume_id: 'native', cwd: '/repo' }, settings = { provider, api_credit_account_id: 'credit' };
      const base = { provider, cwd: '/repo', settings, continue_from: { provider, session_id: 'archive' } };
      expect(wire(archiveTurnRequest(summary, settings, 'question', true))).toEqual({ ...base, wait_for_prompt: true });
      expect(wire(archiveTurnRequest(summary, settings, '', true))).toEqual({ ...base, wait_for_prompt: true });
      expect(wire(archiveTurnRequest(summary, settings, 'question', false))).toEqual({ ...base, initial_prompt: 'question' });
      expect(wire(archiveTurnRequest(summary, { provider }, 'question', true))).toEqual({ provider, cwd: '/repo', settings: { provider }, resume_id: 'native' });
    }
  });

  test('only images on API credits defer the first turn when switching an archive to another CLI', () => {
    const image = { path: '/files/card.png' }, pdf = { path: '/files/file.pdf' };
    for (const [from, provider] of [['claude', 'codex'], ['claude', 'antigravity'], ['codex', 'claude']] as const) {
      const summary = { provider: from, id: 'past', cwd: '/repo' }, settings = { provider, api_credit_account_id: 'credit' };
      const base = { provider, cwd: '/repo', settings, continue_from: { provider: from, session_id: 'past' } };
      expect(pickedCliRequest(summary, settings, { prompt: '', attachments: [image] })).toEqual({ ...base, wait_for_prompt: true });
      expect(pickedCliRequest(summary, settings, { prompt: 'read', attachments: [pdf, image] })).toEqual({ ...base, wait_for_prompt: true });
      expect(pickedCliRequest(summary, settings, { prompt: 'read' })).toEqual({ ...base, initial_prompt: 'read' });
      expect(pickedCliRequest(summary, settings, { prompt: 'read', attachments: [pdf] })).toEqual({ ...base, initial_prompt: '[Attached document: /files/file.pdf]\nread' });
      expect(pickedCliRequest(summary, { provider }, { prompt: 'read', attachments: [image] })).toEqual({ ...base, settings: { provider }, initial_prompt: '[Attached image: /files/card.png]\nread' });
    }
  });

  test('among branch commands only forks request an idle continuation', () => {
    expect(wire(branchOptions('fork', live))).toEqual({ fork: true, settings, continue_from: { provider: 'claude', session_id: 'thread' }, wait_for_prompt: true });
    expect(wire(branchOptions('fork', archived))).toEqual({ fork: true, settings: defaultSettingsFor('claude'), continue_from: { provider: 'claude', session_id: 'past' }, wait_for_prompt: true });
    expect(wire(branchOptions('worktree', live))).toEqual({ settings, create_worktree: true });
    for (const name of ['new', 'clear'] as const) expect(wire(branchOptions(name, live))).toEqual({ settings });
  });

  test('only chosen settings for the source CLI carry over from an archive, otherwise defaulting to YOLO', () => {
    for (const name of ['new', 'clear', 'fork', 'worktree'] as const) {
      expect(branchOptions(name, archived, settings).settings).toBe(settings);
      expect(branchOptions(name, archived).settings).toEqual(defaultSettingsFor('claude'));
      expect(branchOptions(name, archived, { provider: 'codex' }).settings).toEqual(defaultSettingsFor('claude'));
    }
  });

  test('the empty Continue button sends nothing in the user\u2019s name', () => {
    for (const empty of ['', '  ']) expect(cliContinuation(empty, empty)).toEqual({ start: { wait_for_prompt: true } });
    expect(cliContinuation('  text  ', '  text  ')).toEqual({ start: { initial_prompt: 'text' }, sent: '  text  ' });
  });

  test('only main turns take staged files or consume their chip ids', () => {
    const files = { attachments: [{ path: '/files/file.pdf' }], sentIds: [7] };
    for (const slash of ['/btw', '/side']) {
      const command = { name: 'side' as const, argument: 'question' };
      expect(composerSubmission(command, slash + ' question', files)).toEqual({ command });
    }
    expect(composerSubmission(undefined, 'next', files)).toEqual({ turn: { prompt: 'next', attachments: files.attachments }, sentChipIds: [7] });
  });

  test('a failed private command uses the moved chat and current CLI, preserving both inputs', () => {
    const pending = createPendingSideDrafts(), request = pending.track('claude:past');
    const state = { drafts: {}, privateDrafts: {}, sideDrafts: { 'live:a': 'earlier' } };
    expect(restoreSideDraft(state, request.key, 'claude', 'question', false).drafts).toEqual({ 'claude:past': '/btw question' });
    pending.migrate('claude:past', 'live:a');
    expect(restoreSideDraft(state, request.key, 'codex', 'question', true)).toEqual({
      drafts: { 'live:a': '/side question' }, privateDrafts: { 'live:a': true }, sideDrafts: state.sideDrafts,
    });
    for (const text of ['new draft', '  ']) {
      const drafts = { 'live:a': text, 'live:b': 'other' };
      const next = restoreSideDraft({ ...state, drafts }, request.key, 'codex', 'question', true);
      expect(next.drafts).toBe(drafts);
      expect(next.privateDrafts).toEqual({ 'live:a': true });
      expect(next.sideDrafts).toEqual({ 'live:a': 'earlier\n\nquestion' });
      expect(restoreSideDraft(next, 'live:b', 'claude', 'another', false).sideDrafts['live:b']).toBe('another');
    }
    request.finish();
  });

  test('archived changes use the last turn with patches and preserve their order', () => {
    const item: ChatItem = { id: 'a', kind: 'diff', role: 'tool', turn_id: 'old', text: 'older patch', timestamp: '' };
    const items: ChatItem[] = [item, { ...item, id: 'b', kind: 'file_change', turn_id: 'new', diff: 'first patch' },
      { ...item, id: 'c', kind: 'tool_call', turn_id: 'new', metadata: { tool_use_result: { filePath: 'a.md', structuredPatch: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: ['-a', '+b'] }] } } }];
    expect(turnDiff({ items })).toBe('first patch\n--- a.md\n+++ a.md\n@@ -1,1 +1,1 @@\n-a\n+b');
    expect(turnDiff({ items, latest_diff: 'live patch' })).toBe('live patch');
    expect(turnDiff({ items: [] })).toBe('');
  });

  test('only eligible patches select the turn and count toward its diff, including a live edit in progress', () => {
    const edit: ChatItem = { id: 'retry', kind: 'file_change', role: 'tool', turn_id: 'one', status: 'completed', text: 'patch', timestamp: '' };
    const failed = { ...edit, id: 'failed', kind: 'tool_call' as const, status: 'failed', diff: 'patch' };
    const denied = { ...edit, id: 'denied', status: 'denied', text: 'other file' };
    expect(turnDiff({ items: [failed, edit] }, 'claude')).toBe('patch');
    expect(turnDiff({ items: [edit, denied] }, 'antigravity')).toBe('patch');
    expect(turnDiff({ items: [edit, { ...failed, turn_id: 'two' }] }, 'codex')).toBe('patch');
    for (const status of ['failed', 'stopped', 'skipped', 'denied']) expect(turnDiff({ items: [{ ...edit, status }] }, 'antigravity')).toBe('');
    expect(turnDiff({ thread: { provider: 'codex' }, items: [{ ...edit, status: 'running' }] })).toBe('patch');
  });

  test('export announces the start and names the file in both languages', () => {
    expect(exportStarted('chat', false)).toBe('Started exporting chat.md');
    expect(exportStarted('대화', true)).toBe('대화.md 내보내기를 시작했습니다.');
  });

  test('search count follows the provider selected in the sidebar', () => {
    const rows = [{ provider: 'claude' }, { provider: 'codex' }, { provider: 'claude' }] as const;
    expect(searchResultCount(rows, 'all')).toBe(3);
    expect(searchResultCount(rows, 'claude')).toBe(2);
    expect(searchResultCount(rows, 'antigravity')).toBe(0);
  });
});

test('an open Codex chat follows its row when an edit starts a new file', () => {
  const uuid = (n: number) => '0199aaaa-bbbb-7ccc-8ddd-eeeeffff000' + n, thread = uuid(1);
  const parts = ['rollout-1-' + thread, `rollout-2-${thread}_${uuid(2)}`, `rollout-3-${thread}_${uuid(3)}`], newest = 'codex:' + parts[2];
  const list = [{ provider: 'claude', id: 'other', resume_id: 'other' }, { provider: 'codex', id: parts[2], resume_id: thread }] as const;
  expect(parts.map(id => movedChatKey('codex:' + id, list))).toEqual([newest, newest, undefined]);
  expect(movedChatKey('codex:' + parts[1], [{ provider: 'codex', id: 'another', resume_id: uuid(2) }, ...list])).toBe(newest);
  for (const key of [null, 'live:' + thread, 'claude:gone', 'codex:rollout-1-' + uuid(4)]) expect(movedChatKey(key, list)).toBe(undefined);
});

describe('saved Markdown exports', () => {
  const session = { provider: 'codex', provider_name: 'Codex', id: 'old', title: 'Saved chat' } as const;
  const messages: SessionMessage[] = Array.from({ length: 100 }, (_, i) => ({ role: 'user', text: 'message ' + i, timestamp: null, model: null }));
  const loaded = messages.slice(-80);
  const items: ChatItem[] = [{ id: 'first', kind: 'message', role: 'user', text: 'message 0', timestamp: '', metadata: { attachments: [{ name: 'photo.png', kind: 'image' }] } }];
  test('a 20,000-row export matches repeated prompts and attachment-only rows without rescanning the archive', async () => {
    const rows = Array.from({ length: 20_000 }, (_, i) => ({ ...messages[0], text: i % 2 ? '계속' : String(i) }));
    const rich: ChatItem[] = rows.map((m, i) => ({ ...items[0], id: String(i), text: m.text, metadata: undefined }));
    rich.at(-1)!.metadata = items[0].metadata;
    rich.splice(-1, 0, { ...items[0], text: '', metadata: { attachments: [{ name: 'file.pdf' }] } });
    let reads = 0, output = '';
    const counted = new Proxy(rows, { get(target, key, receiver) {
      if (++reads > rows.length * 12) throw Error('Repeated full archive scans');
      return Reflect.get(target, key, receiver);
    } });
    await exportSavedChat('export', session, [], false, () => false, async () => ({ messages: counted, items: rich }), (_, md) => { output = md; });
    expect(output.trim().endsWith('19998\n\n## User\n\n[Attached document: file.pdf]\n\n## User\n\n계속\n[Attached image: photo.png]')).toBe(true);
  });
  for (const action of ['export', 'download', 'copy'] as const) {
    test(action + ' requests all messages and preserves early attachments', async () => {
      const archive = deferred<{ messages: SessionMessage[]; items: ChatItem[] }>(), events: string[] = [];
      let markdown = '';
      const done = exportSavedChat(action, session, loaded, false, () => false, (provider, id, full) => {
        events.push([provider, id, full].join('/')); return archive.promise;
      }, (_, md) => { markdown = md; }, async md => { events.push('write'); markdown = await md; });
      expect(events).toEqual(action === 'copy' ? ['codex/old/true', 'write'] : ['codex/old/true']);
      archive.resolve({ messages, items }); await done;
      expect(markdown.includes('message 0\n[Attached image: photo.png]')).toBe(true);
      expect(markdown.includes('message 99')).toBe(true);
    });
    test(action + ' reports the number of messages available offline', async () => {
      for (const ko of [false, true]) {
        let markdown = '';
        const notice = await exportSavedChat(action, session, loaded, ko, () => false, async () => { throw Error('offline'); },
          (_, md) => { markdown = md; }, async md => { markdown = await md; });
        expect(markdown.includes('message 20')).toBe(true);
        expect(markdown.includes('message 0')).toBe(false);
        expect(notice).toBe(action === 'copy'
          ? ko ? '마지막 80개 메시지만 복사했습니다.' : 'Only the last 80 messages were copied.'
          : ko ? '마지막 80개 메시지만 저장했습니다.' : 'Only the last 80 messages were saved.');
      }
    });
  }
  test('privacy mode blocks the slash command and redacts both buttons', async () => {
    const results: string[] = [];
    for (const action of ['export', 'download', 'copy'] as const) {
      await exportSavedChat(action, session, loaded, false, () => true, async () => ({ messages, items }),
        (_, md) => results.push(md), async md => { results.push(await md); }).catch((e: Error) => { results.push(e.message); });
    }
    expect(results[0]).toBe('Turn off privacy mode and try again.');
    expect(results.length).toBe(3);
    for (const md of results.slice(1)) {
      expect(md.includes('redacted in privacy mode')).toBe(true);
      expect(/message 0|Saved chat|photo.png/.test(md)).toBe(false);
    }
  });
});

describe('copy latest reply', () => {
  const assistant: SessionMessage = { role: 'assistant', text: 'answer', timestamp: null, model: null };
  const messages: SessionMessage[] = [assistant, { ...assistant, text: '  ' }, { ...assistant, role: 'user', text: 'next question' }];
  class Item {
    readonly types = ['text/plain'];
    readonly presentationStyle = 'unspecified';
    static supports(type: string) { return type === 'text/plain'; }
    constructor(private data: ConstructorParameters<typeof ClipboardItem>[0]) {}
    async getType(type: string) {
      const blob = await this.data[type];
      if (!(blob instanceof Blob)) throw Error('Expected a blob');
      return blob;
    }
  }

  test('write starts synchronously while the archive is still loading', async () => {
    const archive = deferred<SessionMessage[]>(), events: string[] = [];
    const copied = copyLatestReply(archive.promise, false, {
      async write([item]) { events.push('write'); const blob = await item.getType('text/plain'); events.push(blob.type.split(';')[0], await blob.text()); },
      async writeText() { events.push('fallback'); },
    }, Item);
    expect(events).toEqual(['write']);
    archive.resolve(messages); await copied;
    expect(events).toEqual(['write', 'text/plain', 'answer']);
  });

  test('falls back to writeText when the promised item is unsupported', async () => {
    let copied = '';
    await copyLatestReply(Promise.resolve(messages), false, {
      async write() { throw Error('unsupported'); }, async writeText(text) { copied = text; },
    }, Item);
    expect(copied).toBe('answer');
    expect(() => latestReply([], true)).toThrow('복사할 답변이 아직 없습니다.');
  });

  test('privacy enabled while the clipboard is rejecting an item also blocks the fallback', async () => {
    let privateNow = false, copied = '';
    const copying = copyLatestReply(Promise.resolve(messages), false, {
      async write([item]) { await item.getType('text/plain'); privateNow = true; throw Error('unsupported'); },
      async writeText(text) { copied = text; },
    }, Item, () => { if (privateNow) throw Error('hidden'); });
    expect(await copying.catch((e: Error) => e.message)).toBe('hidden');
    expect(copied).toBe('');
  });
});

describe('pane execution bar vs sidebar compact tape', () => {
  const items: ChatItem[] = [
    { id: '1', role: 'tool', kind: 'file_change', status: 'completed', diff: '--- a/a.ts\n+++ b/a.ts\n@@ -1 +1 @@\n-x\n+y\n', text: '', timestamp: '' },
    { id: '2', role: 'tool', kind: 'command', status: 'running', text: '', timestamp: '' },
  ];
  const approvals = [{ approval_id: 'ap-1', thread_id: 't', provider: 'codex' as const, kind: 'command_execution' as const, title: 'Run test', options: [], revision: 1, created_at: '' }];

  test('full pane mode renders a slim perforation-free bar with lowercase summary, micro-pills and prominent signal approval', () => {
    const html = renderToStaticMarkup(React.createElement(PunchedTapeStrip, {
      items,
      approvals,
      status: 'running',
      onSelectItem: () => {},
    }));
    expect(html.includes('radial-gradient')).toBe(false);
    expect(html.includes('aria-label="Execution tape · 2 STEPS · 1 FILE"')).toBe(true);
    expect(html.includes('>2 steps · 1 file<')).toBe(true);
    expect(html.includes('bg-[var(--chat-canvas)]')).toBe(true);
    expect(html.includes('border-transparent bg-transparent')).toBe(true);
    expect(html.includes('aria-current="step"')).toBe(true);
    expect(html.includes('border-[var(--signal)]')).toBe(true);
  });

  test('compact sidebar mode preserves sprocket-hole perforations', () => {
    const html = renderToStaticMarkup(React.createElement(PunchedTapeStrip, {
      compact: true,
      items,
      status: 'running',
      onSelectItem: () => {},
    }));
    expect(html.includes('radial-gradient')).toBe(true);
    expect(html.includes('aria-current="step"')).toBe(true);
  });

  test('SessionsView panes and sidebar do not mount Execution tape UI in live, archive, or presentation modes', () => {
    const liveThread: HarnessThreadSummary = {
      thread_id: 't1',
      provider: 'antigravity',
      settings: { provider: 'antigravity' },
      title: 'Clean Antigravity Session',
      cwd: '/repo',
      status: 'running',
      active_turn_id: 'turn-1',
      epoch: 'e1',
      last_seq: 2,
      updated_at: '2026-12-30T05:00:00Z',
      pending_approval_count: 1,
      remote_shared: false,
    };
    const archivedSession: SessionSummary = {
      id: 'arch-1',
      resume_id: 'arch-1',
      provider: 'antigravity',
      provider_name: 'Antigravity',
      title: 'Archived Antigravity Session',
      project: 'nocap',
      cwd: '/repo',
      last_user_message: 'hi',
      last_assistant_message: 'hello',
      updated_at: '2026-12-30T05:00:00Z',
      status: 'active',
      message_count: 2,
      model: 'gemini-3-pro',
      native_app: 'Antigravity',
      is_background_worker: false,
    };
    const savedGlobals = ['window', 'localStorage'].map(k => [k, Object.getOwnPropertyDescriptor(globalThis, k)] as const);
    let selectedKey = 'live:t1';
    Object.assign(globalThis, {
      window: { innerWidth: 1440 },
      localStorage: {
        getItem: (k: string) => (k === 'nocap-sessions-selected' ? selectedKey : null),
        setItem() {},
        removeItem() {},
      },
    });
    const syncSpy = spyOn(React, 'useSyncExternalStore').mockImplementation((_, read) => read());
    const streamSpy = spyOn(harnessStream, 'useHarnessStream').mockImplementation(() => ({
      connected: true,
      connectionError: '',
      indexLoaded: true,
      capabilities: [],
      threads: [liveThread],
      snapshotsById: {
        t1: {
          thread: liveThread,
          epoch: 'e1',
          seq: 2,
          items: [
            ...items,
            { id: '3', role: 'assistant', kind: 'message', text: 'Antigravity clean reply', timestamp: '' },
          ],
          pending_approvals: approvals,
          latest_plan: [],
        },
      },
      synchronizedById: { t1: true },
      errorsById: {},
      cookOrder: null,
      watchedTranscript: {
        provider: 'antigravity',
        id: 'arch-1',
        title: 'Archived Antigravity Session',
        status: 'active',
        updated_at: '2026-12-30T05:00:00Z',
        revision: 1,
        turn_completed: false,
        active_run: false,
        items: [
          ...items,
          { id: '4', role: 'assistant', kind: 'message', text: 'Archived clean reply', timestamp: '' },
        ],
        latest_plan: [],
      },
      watchEnded: false,
      unreadDoneIds: new Set<string>(),
      markRead() {},
      remember() {},
      refresh: async () => {},
    }));
    const stateSpy = spyOn(React, 'useState').mockImplementation((initial: unknown) => {
      const val = typeof initial === 'function' ? (initial as () => unknown)() : initial;
      if (Array.isArray(val) && val.length === 0) return [[archivedSession], () => {}];
      if (val === true) return [false, () => {}]; // loading -> false so sidebar renders active rows
      return [val, () => {}];
    });
    try {
      const noop = () => {};
      for (const lang of ['en', 'ko'] as const) {
        for (const [key, presentationMode] of [['live:t1', false], ['antigravity:arch-1', false], ['live:t1', true]] as const) {
          selectedKey = key;
          const html = renderToStaticMarkup(React.createElement(SessionsView, {
            lang,
            privacy: false,
            presentationMode,
            privacyRef: { current: false },
            accounts: [],
            recommendations: [],
            navigation: null,
            onToast: noop,
            onActivateClaude: noop,
            onActivateCodex: noop,
            onActivateAntigravity: noop,
            onNavigated: noop,
            onOpenRelay: noop,
            onOpenPairing: noop,
          }));
          expect(html.includes('Execution tape')).toBe(false);
          expect(html.includes('Execution tapes')).toBe(false);
          expect(html.includes('실행 테이프')).toBe(false);
          if (presentationMode) {
            expect(html.includes('AGENT 01')).toBe(true);
          } else if (key === 'live:t1') {
            expect(html.includes('Antigravity clean reply')).toBe(true);
          } else {
            expect(html.includes('Archived clean reply')).toBe(true);
          }
        }
      }
    } finally {
      stateSpy.mockRestore();
      streamSpy.mockRestore();
      syncSpy.mockRestore();
      for (const [k, d] of savedGlobals) {
        if (d) Object.defineProperty(globalThis, k, d);
        else Reflect.deleteProperty(globalThis, k);
      }
    }
  });

  test('unedited archived chats and new chat launches default to YOLO settings instead of bare CLI default', () => {
    const savedGlobals = ['window', 'localStorage'].map(k => [k, Object.getOwnPropertyDescriptor(globalThis, k)] as const);
    let selectedKey = '';
    Object.assign(globalThis, {
      window: { innerWidth: 1440 },
      localStorage: {
        getItem: (k: string) => (k === 'nocap-sessions-selected' ? selectedKey : null),
        setItem() {},
        removeItem() {},
      },
    });
    const syncSpy = spyOn(React, 'useSyncExternalStore').mockImplementation((_, read) => read());
    const caps: ProviderCapabilities[] = (['codex', 'claude', 'antigravity'] as const).map(provider => ({
      provider,
      available: true,
      surface: provider === 'codex' ? 'codex_app_server' : provider === 'claude' ? 'claude_stream_json' : 'agy_acp',
      supports_streaming: true,
      supports_interrupt: true,
      supports_approvals: true,
      supports_live_settings: true,
      supports_steer: true,
      slash_commands: [],
      permission_modes: [],
      approval_policies: [],
      sandbox_modes: [],
      models: [],
      observed_at: '',
    }));
    const sessions: SessionSummary[] = (['codex', 'claude', 'antigravity'] as const).map(provider => ({
      id: `${provider}-1`,
      resume_id: `${provider}-1`,
      provider,
      provider_name: provider,
      title: `${provider} saved session`,
      project: 'nocap',
      cwd: '/repo',
      last_user_message: 'hello',
      last_assistant_message: 'world',
      updated_at: '2026-12-30T06:00:00Z',
      status: 'idle',
      message_count: 2,
      model: provider === 'codex' ? 'gpt-5.4' : provider === 'claude' ? 'claude-opus-4-6' : 'gemini-3-pro',
      native_app: provider,
      is_background_worker: false,
    }));
    const streamSpy = spyOn(harnessStream, 'useHarnessStream').mockImplementation(() => ({
      connected: true,
      connectionError: '',
      indexLoaded: true,
      capabilities: caps,
      threads: [],
      snapshotsById: {},
      synchronizedById: {},
      errorsById: {},
      cookOrder: null,
      watchedTranscript: null,
      watchEnded: false,
      unreadDoneIds: new Set<string>(),
      markRead() {},
      remember() {},
      refresh: async () => {},
    }));
    let seededNewChat = false;
    const stateSpy = spyOn(React, 'useState').mockImplementation((initial: unknown) => {
      const val = typeof initial === 'function' ? (initial as () => unknown)() : initial;
      if (Array.isArray(val) && val.length === 0) return [sessions, () => {}];
      if (val === true) return [false, () => {}];
      if (seededNewChat && val === null) {
        seededNewChat = false;
        return [{ provider: 'claude' as const }, () => {}];
      }
      return [val, () => {}];
    });
    try {
      const noop = () => {};
      for (const s of sessions) {
        const expected = defaultSettingsFor(s.provider);
        expect(expected.model).toBe(undefined);
        expect(archiveTurnRequest(s, expected, 'continue', false).settings).toEqual(expected);
        expect(pickedCliRequest(s, expected, { prompt: 'continue' }).settings).toEqual(expected);

        selectedKey = `${s.provider}:${s.id}`;
        for (const lang of ['en', 'ko'] as const) {
          const html = renderToStaticMarkup(React.createElement(SessionsView, {
            lang,
            privacy: false,
            presentationMode: false,
            privacyRef: { current: false },
            accounts: [],
            recommendations: [],
            navigation: null,
            onToast: noop,
            onActivateClaude: noop,
            onActivateCodex: noop,
            onActivateAntigravity: noop,
            onNavigated: noop,
            onOpenRelay: noop,
            onOpenPairing: noop,
          }));
          // The composer controls on an archived chat must select active YOLO mode, never the empty 'CLI default' / 'CLI 기본값' option.
          expect(html.includes('value="" selected="">CLI default<')).toBe(false);
          expect(html.includes('value="" selected="">CLI 기본값<')).toBe(false);
          if (s.provider === 'codex') {
            expect(html.includes('value="danger-full-access" selected=""')).toBe(true);
            expect(html.includes('value="never" selected=""')).toBe(true);
          } else if (s.provider === 'claude') {
            expect(html.includes('value="bypassPermissions" selected=""')).toBe(true);
          } else {
            expect(html.includes('value="auto" selected=""')).toBe(true);
          }
        }
      }

      // NewChatModal without explicit seed.settings also selects YOLO (never empty CLI default).
      selectedKey = 'claude:claude-1';
      seededNewChat = true;
      const modalHtml = renderToStaticMarkup(React.createElement(SessionsView, {
        lang: 'ko',
        privacy: false,
        presentationMode: false,
        privacyRef: { current: false },
        accounts: [],
        recommendations: [],
        navigation: null,
        onToast: noop,
        onActivateClaude: noop,
        onActivateCodex: noop,
        onActivateAntigravity: noop,
        onNavigated: noop,
        onOpenRelay: noop,
        onOpenPairing: noop,
      }));
      expect(modalHtml.includes('새 에이전트')).toBe(true);
      expect(modalHtml.includes('value="" selected="">CLI 기본값<')).toBe(false);
      expect(modalHtml.includes('value="bypassPermissions" selected=""')).toBe(true);
    } finally {
      stateSpy.mockRestore();
      streamSpy.mockRestore();
      syncSpy.mockRestore();
      for (const [k, d] of savedGlobals) {
        if (d) Object.defineProperty(globalThis, k, d);
        else Reflect.deleteProperty(globalThis, k);
      }
    }
  });
});

describe('external divergence linking', () => {
  test('isCliSessionDiverged and isThreadOf release externally moved or detached sessions', () => {
    const agySummary = (overrides: Partial<SessionSummary> = {}): SessionSummary => ({
      provider: 'antigravity', id: 'ag-1', resume_id: 'ag-1', title: 'Sim', status: 'recent', turn_completed: true,
      updated_at: '2026-12-30T09:16:45Z', message_count: 10, provider_name: 'Antigravity', native_app: 'Antigravity',
      cli_resumable: true, is_background_worker: false, project: null, cwd: '/repo', last_user_message: null,
      last_assistant_message: null, model: null, ...overrides,
    });
    const baseCli = {
      provider: 'antigravity' as const, native_resume_id: 'ag-1', settings: { provider: 'antigravity' as const },
      last_seen_at: '2026-12-30T09:16:41Z', last_seen_message_count: 10,
    };
    const liveThread: HarnessThreadSummary = {
      thread_id: 't1', provider: 'claude', title: 'Sim', status: 'running', settings: { provider: 'claude' },
      pending_approval_count: 0, epoch: 'e', last_seq: 1, updated_at: '2026-12-30T11:50:00Z', remote_shared: false,
      cli_sessions: [baseCli],
    };

    expect(isCliSessionDiverged(baseCli, agySummary())).toBe(false);
    expect(isThreadOf(liveThread, agySummary())).toBe(true);

    // Moved timestamp past grace window
    expect(isCliSessionDiverged(baseCli, agySummary({ updated_at: '2026-12-30T11:50:03Z' }))).toBe(true);
    expect(isThreadOf(liveThread, agySummary({ updated_at: '2026-12-30T11:50:03Z' }))).toBe(false);

    // Active externally
    expect(isCliSessionDiverged(baseCli, agySummary({ status: 'active', turn_completed: false }))).toBe(true);
    expect(isThreadOf(liveThread, agySummary({ status: 'active', turn_completed: false }))).toBe(false);

    // Message count grew
    expect(isCliSessionDiverged(baseCli, agySummary({ message_count: 11 }))).toBe(true);

    // Explicitly detached
    const detachedThread: HarnessThreadSummary = { ...liveThread, cli_sessions: [{ ...baseCli, detached: true }] };
    expect(isThreadOf(detachedThread, agySummary())).toBe(false);
    const detachedCurrent: HarnessThreadSummary = {
      ...liveThread, thread_id: 'ag-1', provider: 'antigravity', native_resume_id: undefined, detached_from_native: true, cli_sessions: [],
    };
    expect(isThreadOf(detachedCurrent, agySummary())).toBe(false);
    const relinkedCurrent: HarnessThreadSummary = { ...detachedCurrent, native_resume_id: 'ag-new' };
    expect(isThreadOf(relinkedCurrent, agySummary())).toBe(false);
    expect(isThreadOf(relinkedCurrent, agySummary({ id: 'ag-new', resume_id: 'ag-new' }))).toBe(true);
  });
});
