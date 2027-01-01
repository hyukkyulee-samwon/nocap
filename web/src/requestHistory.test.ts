import type { ChatItem, HarnessThreadSummary } from './types';
import { attentionFor, clearDelivery, historyFor, recordDelivery, turnHistory } from './components/studio/requestHistory';
import { createCommands } from './components/studio/useHarnessStream';

const bun: string = 'bun:test';
const { test, expect } = await import(/* @vite-ignore */ bun);
const thread = { thread_id: 'trail', active_turn_id: 'A', epoch: 'ep', status: 'running', pending_approval_count: 0 } as HarnessThreadSummary;
const msg = (id: string, text: string, turn_id = 'A'): ChatItem => ({ id, text, turn_id, kind: 'message', role: 'user', timestamp: '' });

test('trail is scoped to live or last recorded turn and excludes local, nested and command text', () => {
  const items = [msg('p','older','old'), msg('hist:1','history'), msg('local:1','local'), msg('id','/rename a'),
    msg('1','one'), { ...msg('child','subagent'), parent_tool_use_id: 'nested' }, msg('2','two')];
  for (const active of ['A', undefined]) expect(turnHistory(items, active, []).recorded.map(i => i.text)).toEqual(['one','two']);
  expect(turnHistory(items, 'B', []).recorded.length).toBe(0);
});

test('native echoes of repeated instructions consume one pending receipt each', () => {
  const t = { ...thread, thread_id: 'echo' };
  const before = [msg('one','again')];
  recordDelivery(t,'again','accepted',before);
  recordDelivery(t,'again','accepted',before);
  expect(turnHistory(before, 'A', historyFor(t)).missing.length).toBe(2);
  expect(turnHistory([...before,msg('two','again')], 'A', historyFor(t)).missing.length).toBe(1);
  expect(turnHistory([...before,msg('two','again'),msg('three','again')], undefined, historyFor(t)).missing.length).toBe(0);
  expect(turnHistory([msg('4','new','B')], undefined, historyFor(t)).missing.length).toBe(0);
});

test('attention is scoped to thread and epoch and pending decisions have priority', () => {
  recordDelivery(thread,'instruction','uncertain',[]);
  expect(attentionFor(thread)).toBe('uncertain');
  expect(attentionFor({...thread, pending_approval_count: 1})).toBe('approval');
  expect(attentionFor({...thread, epoch:'new'})).toBe(undefined);
  expect(attentionFor({...thread, thread_id:'other'})).toBe(undefined);
  clearDelivery(thread, historyFor(thread)[0]);
  const idle = {...thread, status: 'idle' as const, active_turn_id: undefined};
  expect(attentionFor(idle)).toBe(undefined);
  expect(attentionFor({...idle, interrupted_reason:'transport_closed'})).toBe('interrupted');
  expect(attentionFor({...idle, last_error:'already has an active writer'})).toBe('writer');
  expect(attentionFor({...idle, status:'error'})).toBe('error');
});

test('lost prompt replies wait for explicit retry with the same id', async () => {
  for (const route of [{steer:'running'}, {flattened:false}]) {
    const command = createCommands(), ids: string[] = [];
    await command('live:a', 'intent', async id => { ids.push(id); throw new TypeError('offline'); }, route).catch(() => {});
    expect(ids.length).toBe(1);
    await command('live:a', 'intent', async id => { ids.push(id); }, route);
    expect(ids).toEqual([ids[0], ids[0]]);
  }
});

test('an acknowledged path-leading message wins over an older transcript while waiting for the echo', () => {
  const t = { ...thread, thread_id: 'gap', active_turn_id: undefined };
  const old = msg('1', 'older', 'A'), path = '/Users/me/project 확인해 줘';
  recordDelivery(t, path, 'accepted', [old], 'B');
  const history = historyFor(t);
  expect(turnHistory([old], undefined, history).recorded).toHaveLength(0);
  expect(turnHistory([old], undefined, history).missing[0].text).toBe(path);
  const echo = msg('2', path, 'B');
  expect(turnHistory([old, echo], undefined, history)).toEqual({ recorded: [echo], missing: [] });
  expect(turnHistory([old, echo, msg('3', 'newer', 'C')], undefined, history).missing).toHaveLength(0);
});
