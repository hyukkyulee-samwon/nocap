import type { HarnessEvent, HarnessThreadSummary, ThreadSnapshot } from './types';
import { applyHarnessEvent, openThread, type StudioSnapshot } from './components/studio/useHarnessStream';

interface BunMatchers { toBe(expected: unknown): void; toEqual(expected: unknown): void; toBeGreaterThan(expected: number): void; not: BunMatchers; }
interface BunTestApi {
  describe(name: string, fn: () => void): void;
  test: { (name: string, fn: () => void): void; each<Row extends readonly unknown[]>(cases: readonly Row[]): (name: string, fn: (...args: [...Row]) => void) => void };
  expect(actual: unknown): BunMatchers;
  beforeAll(fn: () => void): void; afterAll(fn: () => void): void; beforeEach(fn: () => void): void; afterEach(fn: () => void): void;
}
// A dynamic specifier keeps `tsc -b` green without `@types/bun`.
const bunTestModuleId: string = 'bun:test';
const { afterAll, afterEach, beforeAll, beforeEach, describe, expect, test } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

type Payload = HarnessEvent['payload'];
const at = '2026-01-01T00:00:00Z';
const frames = new Map<number, FrameRequestCallback>();
let frameId = 0, clock = 0;
const frame = () => { const due = Array.from(frames.values()); frames.clear(); clock += 1000; for (const f of due) f(performance.now() + clock); };

const globals = globalThis as unknown as Record<string, unknown>, saved: Record<string, unknown> = {};
const fakes: Record<string, unknown> = {
  window: globalThis,
  requestAnimationFrame: (f: FrameRequestCallback) => { frames.set(++frameId, f); return frameId; },
  cancelAnimationFrame: (id: number) => { frames.delete(id); },
  fetch: () => new Promise(() => {}),
};
const opened: { dispose(): void }[] = [];
beforeAll(() => { for (const k in fakes) { saved[k] = globals[k]; globals[k] = fakes[k]; } });
afterAll(() => { for (const k in fakes) if (saved[k] === undefined) delete globals[k]; else globals[k] = saved[k]; });
beforeEach(() => frames.clear());
afterEach(() => { for (const s of opened.splice(0)) s.dispose(); frames.clear(); });

const thread = (extra: object = {}) => ({
  thread_id: 't', epoch: 'e', provider: 'claude', title: 'T', status: 'running', active_turn_id: 'u', last_seq: 0, updated_at: at,
  pending_approval_count: 0, remote_shared: false, settings: { provider: 'claude' }, ...extra,
}) as unknown as HarnessThreadSummary;
const item = (i: number, extra: object = {}) => ({ id: 'i' + i, turn_id: 'u', role: 'assistant', kind: 'message', text: 'x', status: 'in_progress', timestamp: at, ...extra });
const snapshot = (n = 3) => ({ thread: thread(), items: Array.from({ length: n }, (_, i) => item(i)), pending_approvals: [], latest_plan: [], epoch: 'e', seq: 0 }) as unknown as ThreadSnapshot;
const event = (seq: number, payload: unknown) => ({ v: 1, epoch: 'e', seq, thread_id: 't', turn_id: 'u', timestamp: at + seq, payload: payload as Payload }) as unknown as HarnessEvent;
const delta = (i: number, text: string) => ({ kind: 'text_delta', item_id: 'i' + i, delta: text });

function open(n = 3) {
  const commits: StudioSnapshot[] = [], remembered: { silent: boolean }[] = [], synced: boolean[] = [], blanks: number[] = [];
  const session = openThread('t', { current: { send() {}, ready: () => true, close() {} } }, {
    snapshot: v => { if (v) commits.push(v); else blanks.push(commits.length); }, synchronized: v => synced.push(v), error() {}, missing() {},
    remember: (_t, _reset, silent = false) => remembered.push({ silent }),
  });
  opened.push(session);
  session.snapshot(snapshot(n)); commits.length = remembered.length = 0;
  let seq = 0;
  return { session, commits, remembered, synced, blanks, send: (...payloads: unknown[]) => { for (const p of payloads) session.receive(event(++seq, p)); } };
}

const quiet = [
  ['token_usage_updated', { kind: 'token_usage_updated', usage: { input_tokens: 1 } }],
  ['rate_limit_updated', { kind: 'rate_limit_updated', rate_limit: {} }],
  ['diff_updated', { kind: 'diff_updated', diff: 'd' }],
] as const;
const immediate = [
  ['turn_started', { kind: 'turn_started', turn_id: 'u' }],
  ['approval_opened', { kind: 'approval_opened', approval: { approval_id: 'a', turn_id: 'u' } }],
  ['approval_resolved', { kind: 'approval_resolved', approval_id: 'a' }],
  ['thread_updated', { kind: 'thread_updated', thread: thread() }],
] as const;
const writes = [
  ['text_delta', delta(0, 'NEW')],
  ['item_upserted', { kind: 'item_upserted', item: item(0, { text: 'NEW' }) }],
  ['turn_completed', { kind: 'turn_completed', turn_id: 'u', status: 'completed' }],
] as const;

describe('openThread: a committed items array is never written again', () => {
  const pairs = [...quiet, ...immediate].flatMap(([first, a]) => writes.map(([second, b]) => [first, second, a, b] as const));
  test.each(pairs)('%s, then %s', (_first, _second, a, b) => {
    const { commits, send } = open();
    send(delta(1, '!')); frame();
    const before = commits[commits.length - 1], items = before.items, copy = structuredClone(items);
    send(a, b); frame();
    const after = commits[commits.length - 1];
    expect(after.items === items).toBe(false);
    expect(after.items[0] === items[0]).toBe(false);
    expect(items).toEqual(copy);
    expect(after.items[2] === items[2]).toBe(_second !== 'turn_completed');
  });

  test('the snapshot the server sent is left alone as well', () => {
    const { session, send } = open(), sent = { ...snapshot(), seq: 5 }, copy = structuredClone(sent.items);
    session.snapshot(sent);
    send(...Array.from({ length: 5 }, () => delta(0, 'old'))); // replayed: already part of the snapshot
    session.receive(event(6, quiet[0][1])); session.receive(event(7, delta(0, 'NEW'))); frame();
    expect(sent.items).toEqual(copy);
  });

  test('many deltas to one item in a frame copy the array once', () => {
    const { commits, send } = open();
    send(quiet[0][1], delta(0, 'a'), delta(0, 'b'), delta(1, 'c')); frame();
    expect(commits.length).toBe(1);
    expect(commits[0].items.map(it => it.text)).toEqual(['xab', 'xc', 'x']);
  });
});

test('random batches end where one event at a time ends, provider switches included', () => {
  let state = 0x2f6e2b1;
  const random = (n: number) => { state = (Math.imul(state, 1664525) + 1013904223) >>> 0; return (state >>> 8) % n; };
  const pick = (n: number): unknown => [
    () => delta(random(5), `d${n}`), () => delta(random(5), `D${n}`),
    () => ({ kind: 'command_output_delta', item_id: 'c' + random(2), delta: `o${n}` }), () => ({ kind: 'reasoning_delta', item_id: 'r' + random(2), delta: `r${n}` }),
    () => ({ kind: 'item_upserted', item: item(random(6), { text: 'u' + n }) }), () => ({ kind: 'token_usage_updated', usage: { n } }), () => ({ kind: 'rate_limit_updated', rate_limit: { n } }),
    () => ({ kind: 'diff_updated', diff: 'd' + n }), () => ({ kind: 'plan_updated', steps: [{ step: 's', status: 'running' }] }), () => ({ kind: 'error', code: 'c', message: 'm' + n }),
    () => ({ kind: 'turn_started', turn_id: 'u' }), () => ({ kind: 'turn_completed', turn_id: 'u', status: random(2) ? 'completed' : 'failed' }),
    () => ({ kind: 'approval_opened', approval: { approval_id: 'a' + random(3), turn_id: 'u' } }), () => ({ kind: 'approval_resolved', approval_id: 'a' + random(3) }),
    () => { const provider = random(2) ? 'codex' : 'claude'; return { kind: 'thread_updated', thread: thread({ provider, settings: { provider } }) }; },
  ][random(15)]();
  for (let run = 0; run < 300; run++) {
    const { session, commits } = open(), kept: { items: StudioSnapshot['items']; copy: string }[] = [];
    const keep = () => { while (kept.length < commits.length) { const { items } = commits[kept.length]; kept.push({ items, copy: JSON.stringify(items) }); } };
    let expected: StudioSnapshot = snapshot();
    const events = Array.from({ length: 40 }, (_, i) => event(i + 1, pick(i)));
    for (const ev of events) expected = applyHarnessEvent(expected, structuredClone(ev));
    // Neighbours may arrive swapped, and any event may arrive twice.
    for (let i = 0; i + 1 < events.length; i++) if (!random(6)) { [events[i], events[i + 1]] = [events[i + 1], events[i]]; i++; }
    for (const ev of events) { session.receive(structuredClone(ev)); if (!random(5)) session.receive(structuredClone(ev)); keep(); if (!random(4)) { frame(); keep(); } }
    frame(); keep();
    expect(commits[commits.length - 1]).toEqual(expected);
    expect(kept.filter(k => JSON.stringify(k.items) !== k.copy).length).toBe(0);
    expect(kept.filter((k, i) => i > 0 && k.items === kept[i - 1].items && k.copy !== kept[i - 1].copy).length).toBe(0);
    session.dispose();
  }
});

describe('openThread: when a frame is committed', () => {
  test('a disconnect shows the text that was still waiting for its frame', () => {
    const { session, commits, synced, send } = open();
    send(delta(0, ' tail'));
    expect(commits.length).toBe(0);
    session.disconnected();
    expect(commits.map(c => c.items[0].text)).toEqual(['x tail']);
    expect(synced[synced.length - 1]).toBe(false);
    expect(frames.size).toBe(0);
    session.disconnected(); frame();
    expect(commits.length).toBe(1);
  });

  test('an immediate event commits the deltas before it as well', () => {
    const { commits, send } = open();
    send(delta(0, '1'), delta(0, '2'), { kind: 'turn_completed', turn_id: 'u', status: 'completed' });
    expect(commits.map(c => [c.items[0].text, c.items[0].status, c.thread.status])).toEqual([['x12', 'completed', 'idle']]);
    expect(frames.size).toBe(0);
  });

  test('50 upserts in a frame make one commit', () => {
    const { commits, remembered, send } = open(50);
    send(...Array.from({ length: 50 }, (_, i) => ({ kind: 'item_upserted', item: item(i, { text: 'n' }) }))); frame();
    expect(commits.length).toBe(1);
    // Loud on purpose: the sidebar takes its time label and order from this.
    expect(remembered).toEqual([{ silent: false }]);
  });

  test('nothing is committed after dispose', () => {
    const { session, commits, send } = open();
    send(delta(0, '1')); session.dispose();
    expect(frames.size).toBe(0);
    send(delta(0, '2')); session.disconnected(); frame();
    expect(commits.length).toBe(0);
  });

  test('an expired history starts over from the next snapshot', () => {
    const { session, commits, blanks, send } = open();
    send(delta(0, 'old')); session.expired('e2'); frame();
    expect([commits.length, blanks.length]).toEqual([0, 1]);
    const next = { ...snapshot(), epoch: 'e2', thread: thread({ epoch: 'e2' }) }, copy = structuredClone(next.items);
    session.snapshot(next); session.receive({ ...event(1, quiet[0][1]), epoch: 'e2' }); session.receive({ ...event(2, delta(0, 'new')), epoch: 'e2' }); frame();
    expect(commits[commits.length - 1].items[0].text).toBe('xnew');
    expect(next.items).toEqual(copy);
  });
});
