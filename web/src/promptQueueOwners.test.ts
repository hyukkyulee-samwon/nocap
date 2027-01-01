const moduleName: string = 'bun:test';
const { test, expect } = await import(moduleName);
type Queue = typeof import('./components/studio/promptQueue');
const key = 'nocap-sessions-drafts-v1';
const chat = 'live:one';
const entry = (prompt: string) => ({ turn: { prompt }, after: { epoch: 'epoch', seq: 1 } });

async function restore(page: Queue) {
  for (;;) {
    try { return page.restoreDrafts(); }
    catch (wait) {
      if (!(wait instanceof Promise)) throw wait;
      await wait;
    }
  }
}

test('two windows can queue the same chat independently and only abandoned owners become private drafts', async () => {
  const storage = new Map<string, string>();
  const held = new Set<string>();
  const locks = {
    request(name: string, callback: () => Promise<void>) { held.add(name); return callback(); },
    query() { return Promise.resolve({ held: [...held].map(name => ({ name })) }); },
  };
  const old = ['navigator', 'localStorage'].map(name => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const);
  const create = async (id: string): Promise<Queue> => {
    const module = './components/studio/promptQueue.tsx?owner=' + id;
    return import(module);
  };
  try {
    Object.defineProperty(globalThis, 'navigator', { configurable: true, value: { locks } });
    Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: {
      get length() { return storage.size; },
      key(index: number) { return [...storage.keys()][index] ?? null; },
      getItem(k: string) { return storage.get(k) ?? null; },
      setItem(k: string, v: string) { storage.set(k, v); },
      removeItem(k: string) { storage.delete(k); },
    } });
    const a = await create('a'), b = await create('b');
    const [first, second] = [...held];
    expect(held.size).toBe(2);
    a.enqueueTurn(chat, entry('first'));
    b.enqueueTurn(chat, entry('second'));
    a.enqueueTurn(chat, entry('another'));
    expect((await restore(await create('observer'))).drafts).toEqual({});
    held.delete(first);
    const reopened = await create('reopened');
    expect(await restore(reopened)).toEqual({ drafts: { [chat]: 'first\n\nanother' }, privateDrafts: { [chat]: true } });
    expect(reopened.readQueues()).toEqual({});
    expect(storage.get(key + ':queue:' + second.slice('nocap-queue:'.length))).toBe(JSON.stringify({ [chat]: 'second' }));
    a.removeQueued(a.readQueues()[chat][0].id);
    held.delete(second);
    const lost = await restore(await create('after-both'));
    expect(lost.drafts[chat].split('\n\n').sort()).toEqual(['another', 'second']);
    b.removeQueued(b.readQueues()[chat][0].id);
    storage.set(key, JSON.stringify({ [chat]: { queued: 'legacy', owner: 'gone', text: 'typed', private: false } }));
    expect(await restore(await create('legacy'))).toEqual({
      drafts: { [chat]: 'legacy\n\nanother\n\ntyped' }, privateDrafts: { [chat]: true },
    });
  } finally {
    for (const [name, descriptor] of old) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor); else Reflect.deleteProperty(globalThis, name);
    }
  }
});
export {};
