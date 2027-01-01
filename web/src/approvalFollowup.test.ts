import { approvalGate, confirmFollowup, declineChoice, isQueueKey } from './components/studio/approvalFollowup';
import { enqueueTurn, bindQueuedTurn, readQueues, removeQueued, queueBaseline, queueCanSteer, queueReleased } from './components/studio/promptQueue';
import type { ApprovalRequest, ApprovalResolution, HarnessThreadSummary } from './types';

const moduleName: string = 'bun:test';
const { test, expect } = await import(moduleName);

const thread: HarnessThreadSummary = {
  thread_id: 'branch', epoch: 'e', active_turn_id: 'now', last_seq: 4, last_completed_seq: 1, updated_at: '',
  provider: 'claude', settings: { provider: 'claude' }, title: 'Branch', status: 'needs_approval', remote_shared: false, pending_approval_count: 1,
};
const request: ApprovalRequest = {
  thread_id: 'branch', turn_id: 'now', provider: 'claude', kind: 'tool_use', title: 'Tool', created_at: '',
  approval_id: 'one', revision: 7, options: [{ id: 'deny', style: 'danger', label: 'Deny' }],
};
const gate = approvalGate(thread, [request])!;
const current = { thread, pending_approvals: [request] };
const mockApi = (snapshot = current, ok = true) => {
  const calls: Array<[string, ApprovalResolution]> = [];
  return { calls, getHarnessThread: async () => snapshot,
    resolveHarnessApproval: async (id: string, response: ApprovalResolution) => { calls.push([id, response]); return { ok }; } };
};

test('keeping approval queues without answering and declining waits for the exact revision', async () => {
  const api = mockApi();
  expect(await confirmFollowup(gate, false, api)).toBe(true);
  expect(api.calls).toEqual([]);
  expect(await confirmFollowup(gate, true, api)).toBe(true);
  expect(api.calls).toEqual([['one', { decision: 'deny', revision: 7 }]]);
  expect(await confirmFollowup(gate, true, mockApi(current, false))).toBe(false);
});

test('do not reserve or resolve after another device answers, replaces or moves the approval', async () => {
  for (const snapshot of [
    { thread, pending_approvals: [] },
    { thread, pending_approvals: [{ ...request, revision: 8 }] },
    { thread, pending_approvals: [request, { ...request, approval_id: 'two' }] },
    ...[{ thread_id: 'parent' }, { active_turn_id: 'other' }, { epoch: 'new' }, { last_completed_seq: 2 }]
      .map(change => ({ ...current, thread: { ...thread, ...change } })),
  ]) {
    const api = mockApi(snapshot);
    expect(await confirmFollowup(gate, true, api)).toBe(false);
    expect(await confirmFollowup(gate, false, api)).toBe(false);
    expect(api.calls).toEqual([]);
  }
});

test('decline never chooses a persistent denial, cancellation or multiple requests', () => {
  for (const id of ['reject_always', 'cancel', 'allow']) {
    expect(declineChoice({ thread, requests: [{ ...request, options: [{ id, label: 'Deny', style: 'danger' }] }] })).toBeUndefined();
  }
  expect(declineChoice({ thread, requests: [request, request] })).toBeUndefined();
  expect(declineChoice({ thread, requests: [] })).toBeUndefined();
});

test('pending approvals block automatic steering and forced dispatch, normal completion releases the reservation', () => {
  const head = { id: 1, turn: { prompt: 'Follow-up' }, after: queueBaseline(thread) };
  expect(queueCanSteer({ ...head, awaitingTurn: true }, thread)).toBe(false);
  expect(queueReleased({ ...head, forced: true }, thread)).toBe(false);
  const idle = { ...thread, active_turn_id: undefined, status: 'idle' as const, pending_approval_count: 0 };
  expect(queueReleased(head, idle)).toBe(false);
  const completed = { ...idle, last_completed_seq: 2, last_completed_turn_id: 'now' };
  expect(queueReleased(head, { ...idle, last_completed_seq: 2 })).toBe(false);
  expect(queueReleased(head, { ...completed, last_completed_turn_id: 'other' })).toBe(false);
  expect(queueReleased(head, completed)).toBe(true);
  expect(queueReleased(head, { ...completed, status: 'error' })).toBe(false);
  expect(queueReleased(head, { ...completed, epoch: 'another' })).toBe(false);
});

test('only Option+Enter is the explicit follow-up shortcut', () => {
  const key = { key: 'Enter', altKey: true, metaKey: false, ctrlKey: false, shiftKey: false };
  expect(isQueueKey(key)).toBe(true);
  for (const mod of [{ altKey: false }, { shiftKey: true }, { ctrlKey: true }, { metaKey: true }]) {
    expect(isQueueKey({ ...key, ...mod })).toBe(false);
  }
});

test('approval pins late IDs before steering or waiting for completion on another device', () => {
  const key = 'live:awaiting';
  const running = { ...thread, status: 'running' as const, pending_approval_count: 0 };
  for (const interrupted of [false, true]) {
    enqueueTurn(key, { turn: { prompt: 'only for now' }, awaitingTurn: true, after: queueBaseline({ ...running, active_turn_id: undefined }) });
    bindQueuedTurn(key, interrupted ? { ...running, status: 'idle', active_turn_id: undefined } : thread);
    const head = readQueues()[key][0];
    expect(queueCanSteer(head, running)).toBe(!interrupted);
    expect(queueCanSteer(head, { ...running, active_turn_id: 'other' })).toBe(false);
    expect(queueReleased(head, { ...running, status: 'idle', active_turn_id: undefined, last_completed_seq: 2, last_completed_turn_id: 'other' })).toBe(false);
    removeQueued(head.id);
  }
});

test('forcing one message after interruption does not steer its siblings into the newly started turn', () => {
  const key = 'live:rebound';
  for (const prompt of ['one', 'two']) enqueueTurn(key, { turn: { prompt }, awaitingTurn: true, after: queueBaseline(thread) });
  const [one, two] = readQueues()[key];
  const next = { ...thread, status: 'running' as const, active_turn_id: 'next', pending_approval_count: 0 };
  removeQueued(one.id, queueBaseline(next));
  const sibling = readQueues()[key][0];
  expect(queueCanSteer(sibling, next)).toBe(false);
  expect(queueReleased(sibling, { ...next, status: 'idle', active_turn_id: undefined, last_completed_seq: 7, last_completed_turn_id: 'next' })).toBe(true);
  removeQueued(two.id);
});
