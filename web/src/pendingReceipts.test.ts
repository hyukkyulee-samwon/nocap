import { api, HttpError } from './api';
import { createCommands } from './components/studio/useHarnessStream';
import { finishReceipt, pendingFor } from './components/studio/pendingReceipts';
import { attentionFor, confirmDelivery } from './components/studio/requestHistory';
import type { HarnessThreadSummary } from './types';

const bun: string = 'bun:test';
const { test, expect } = await import(/* @vite-ignore */ bun);

async function browser(id: string, work: (saved: Map<string, string>) => Promise<void>) {
  const globals = ['localStorage', 'window'].map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  const query = api.turnReceipt;
  const saved = new Map<string, string>();
  try {
    Object.assign(globalThis, { window: {}, localStorage: {
      get length() { return saved.size; },
      key(i: number) { return Array.from(saved.keys())[i]; },
      getItem(key: string) { return saved.get(key) ?? null; },
      setItem(key: string, text: string) { saved.set(key, text); },
      removeItem(key: string) { saved.delete(key); },
    } });
    await work(saved);
  } finally {
    for (const entry of pendingFor(id)) finishReceipt(entry.id, true);
    api.turnReceipt = query;
    for (const [key, desc] of globals) {
      if (desc) Object.defineProperty(globalThis, key, desc);
      else Reflect.deleteProperty(globalThis, key);
    }
  }
}

const prompt = 'private text from the draft';
const lost = async (id: string, error: Error = new TypeError('offline')) => {
  const command = createCommands();
  const intent = ['turn', id, prompt, undefined];
  await expect(command('queue:1', intent, async () => { throw error; }, { steer: 'old' })).rejects.toThrow(error.message);
  return command.receiptId('queue:1', intent)!;
};

test('restored prompt is read-only against an absent, outdated, or inconclusive server, even when the route changes', () =>
  browser('guard', async saved => {
    const id = await lost('guard');
    expect(saved.size).toBe(1);
    expect([...saved.values()][0]).not.toContain(prompt);
    const lookups: string[] = [];
    let sends = 0;
    const intent = ['turn', 'guard', prompt, []];
    for (const status of ['unknown', 'unconfirmed', 'offline', 'old'] as const) {
      const command = createCommands();
      api.turnReceipt = async (thread, cmd) => {
        lookups.push(thread + '/' + cmd);
        if (status === 'old') throw new HttpError(404, 'missing endpoint');
        if (status === 'offline') throw new TypeError('offline');
        return { status };
      };
      await expect(command('live:guard', intent, async () => { sends++; }, { flattened: false })).rejects.toThrow('command_unconfirmed');
      expect(command.receiptId('live:guard', intent)).toBe(id);
      expect(command.previous('live:guard', intent)).toEqual({ steer: 'old' });
      expect(pendingFor('guard').map(e => e.id)).toEqual([id]);
    }
    expect(lookups).toEqual(Array(4).fill('guard/' + id));
    expect(sends).toBe(0);
  }));

test('accepted receipt settles a restored draft without dispatch, even on the same route', () =>
  browser('accepted', async saved => {
    const id = await lost('accepted');
    const thread = { thread_id: 'accepted', epoch: 'new', status: 'idle' } as HarnessThreadSummary;
    expect(attentionFor(thread)).toBe('uncertain');
    confirmDelivery(thread, id, 'accepted');
    expect(attentionFor(thread)).toBeUndefined();
    expect(saved.size).toBe(1);
    api.turnReceipt = async () => ({ status: 'accepted', turn_id: 'old' });
    let sends = 0;
    const reply = await createCommands()('live:accepted', ['turn', 'accepted', prompt],
      async () => { sends++; return { ok: true }; }, { steer: 'old' });
    expect(reply).toEqual({ ok: true, thread_id: 'accepted', turn_id: 'old' });
    expect(sends).toBe(0);
    expect(saved.size).toBe(0);
  }));

test('only rejection or explicit dismissal unlocks a fresh command for the same intent', () =>
  browser('clear', async saved => {
    for (const dismiss of [false, true]) {
      const id = await lost('clear', new HttpError(400, 'transport closed'));
      expect(pendingFor('clear')).toHaveLength(1);
      api.turnReceipt = async () => ({ status: dismiss ? 'unknown' : 'rejected' });
      if (dismiss) finishReceipt(id, true);
      const sends: string[] = [];
      await createCommands()('live:clear', ['turn', 'clear', prompt], async cmd => { sends.push(cmd); }, { flattened: false });
      expect(sends.length).toBe(1);
      expect(sends[0]).not.toBe(id);
      expect(saved.size).toBe(0);
    }
  }));

test('private mode keeps check and unlock controls available without showing prompt or title', () =>
  browser('private-thread', async () => {
    const { createElement } = await import('react');
    const { renderToStaticMarkup } = await import('react-dom/server');
    const { default: RequestTrail } = await import('./components/studio/RequestTrail');
    const { recordDelivery, historyFor, clearDelivery } = await import('./components/studio/requestHistory');
    const thread = { thread_id: 'private-thread', epoch: 'epoch', title: 'hidden title' } as HarnessThreadSummary;
    const id = await lost(thread.thread_id);
    recordDelivery(thread, prompt, 'uncertain', [], undefined, id);
    const markup = renderToStaticMarkup(createElement(RequestTrail, {
      thread, ko: false, privacy: true, refresh: async () => {}, items: [],
    }));
    expect(markup).toContain('Check history');
    expect(markup).toContain('Allow resend after review');
    for (const value of [prompt, thread.thread_id, thread.title, id]) expect(markup).not.toContain(value);
    clearDelivery(thread, historyFor(thread)[0]);
  }));

test('reloading storage preserves unresolved receipts past old expiration and capacity thresholds', () =>
  browser('old', async saved => {
    const id = await lost('old');
    const raw = JSON.parse(saved.get('nocap-receipt-v1:' + id)!);
    for (let i = 0; i < 70; i++) {
      const key = i ? 'other-' + i : id;
      saved.set('nocap-receipt-v1:' + key, JSON.stringify({ ...raw, id: key, at: Date.now() - 8 * 86400000 }));
    }
    const modulePath = './components/studio/pendingReceipts.ts?reload-test';
    const restored = await import(/* @vite-ignore */ modulePath);
    expect(restored.pendingFor('old')).toHaveLength(70);
    const lookup = await restored.matchingReceipt('old', JSON.stringify(['turn', 'old', prompt, null]));
    expect(lookup.previous.id).toBe(id);
  }));

test('accepted delivery survives another window dismissing its receipt and an idempotent retry', () =>
  browser('seen', async () => {
    const { recordDelivery, historyFor, turnHistory } = await import('./components/studio/requestHistory');
    const thread = { thread_id: 'seen', epoch: 'X', active_turn_id: 'old' } as HarnessThreadSummary;
    const id = await lost('seen');
    const item = { id: 'echo', turn_id: 'old', text: prompt, kind: 'message' as const, role: 'user' as const, timestamp: '' };
    recordDelivery(thread, prompt, 'uncertain', [], 'old', id);
    confirmDelivery(thread, id, 'accepted', 'old');
    expect(turnHistory([item], 'old', historyFor(thread)).missing).toHaveLength(0);
    finishReceipt(id, true);
    expect(attentionFor(thread)).toBeUndefined();
    recordDelivery(thread, prompt, 'accepted', [item], 'old', id);
    expect(turnHistory([item], 'old', historyFor(thread))).toEqual({ recorded: [item], missing: [] });
  }));

test('in-flight sends in another window guard retries without displaying a delivery failure', () =>
  browser('sibling', async saved => {
    let onStorage: (event: Partial<StorageEvent>) => void = () => {};
    window.addEventListener = ((event: string, fn: typeof onStorage) => { if (event === 'storage') onStorage = fn; }) as typeof window.addEventListener;
    const path = './components/studio/pendingReceipts.ts?sibling-test';
    const sibling = await import(/* @vite-ignore */ path);
    const intent = JSON.stringify(['turn','sibling',prompt,null]);
    const match = await sibling.matchingReceipt('sibling', intent);
    const r = { id: 'other-window', thread: 'sibling', digest: match.digest, at: Date.now(), route: { steer: 'old' } };
    const key = 'nocap-receipt-v1:' + r.id;
    const emit = (sending: boolean) => {
      const newValue = JSON.stringify({ ...r, sending });
      saved.set(key, newValue);
      onStorage({ key, newValue, storageArea: localStorage });
    };
    emit(true);
    expect(sibling.pendingFor('sibling')).toHaveLength(0);
    expect(match.previous.id).toBe(r.id);
    emit(false);
    expect(sibling.pendingFor('sibling')).toHaveLength(1);
    sibling.finishReceipt(r.id, true);
  }));

test('reloading or retrying a lookup after an echo never counts the server receipt as a second send', () =>
  browser('restored-echo', async () => {
    const { recordDelivery, historyFor, turnHistory } = await import('./components/studio/requestHistory');
    const id = await lost('restored-echo');
    const thread = { thread_id: 'restored-echo', epoch: 'before', active_turn_id: 'old' } as HarnessThreadSummary;
    const item = { id: 'echo', turn_id: 'old', text: prompt, kind: 'message' as const, role: 'user' as const, timestamp: '' };
    recordDelivery(thread, prompt, 'uncertain', [], 'old', id);
    recordDelivery(thread, prompt, 'uncertain', [item], 'old', id);
    confirmDelivery(thread, id, 'accepted');
    expect(turnHistory([item], 'old', historyFor(thread)).missing).toHaveLength(0);
    const restored = { ...thread, epoch: 'reloaded' };
    const { receiptFor } = await import('./components/studio/pendingReceipts');
    receiptFor(id)!.restored = true;
    // The first post-reload lookup is unavailable, although its echo is already in the transcript.
    recordDelivery(restored, prompt, 'uncertain', [item], 'old', id);
    api.turnReceipt = async () => ({ status: 'accepted' });
    let replay: { id: string; turn?: string } | undefined;
    await createCommands()('new-window', ['turn', thread.thread_id, prompt], async () => { throw Error('unexpected send'); },
      { flattened: false }, (id, turn) => { replay = { id, turn }; });
    expect(replay).toEqual({ id, turn: 'old' });
    recordDelivery(restored, prompt, 'accepted', [item], replay?.turn, replay?.id);
    expect(turnHistory([item], 'old', historyFor(restored))).toEqual({ recorded: [item], missing: [] });
  }));
