import { botsApi, invalidateBotsCache } from './botsApi';

interface BunTestApi {
  test(name: string, fn: () => Promise<void>): void;
  expect(actual: unknown): { toEqual(expected: unknown): void };
}
const bunTestModuleId: string = 'bun:test';
const { test, expect } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

test('refresh after a bot deletion skips a poll started during the deletion', async () => {
  const original = globalThis.fetch;
  let pending!: (res: Response) => void, gets = 0;
  const poll = new Promise<Response>(resolve => { pending = resolve; });
  invalidateBotsCache();
  try {
    globalThis.fetch = async (_, init) => {
      if (init?.method === 'DELETE') return Response.json({ ok: true });
      return ++gets === 1 ? poll : Response.json({ bots: [] });
    };
    const deletion = botsApi.deleteBot('a');
    const old = botsApi.listBots();
    await deletion;
    const refreshed = botsApi.listBots();
    pending(Response.json({ bots: [{ spec: { id: 'a' } }] }));
    expect((await old).bots.length).toEqual(1);
    expect((await refreshed).bots).toEqual([]);
  } finally {
    globalThis.fetch = original;
    invalidateBotsCache();
  }
});

test('parallel bot GETs share failures, release the request and leave no unhandled rejection', async () => {
  const { process } = globalThis as typeof globalThis & { process: {
    on(event: 'unhandledRejection', fn: (reason: unknown) => void): void;
    off(event: 'unhandledRejection', fn: (reason: unknown) => void): void;
  } };
  const original = globalThis.fetch;
  const failure = new Error('offline');
  let calls = 0, unhandled = 0;
  const count = (reason: unknown) => { if (reason === failure) unhandled++; };
  invalidateBotsCache();
  process.on('unhandledRejection', count);
  try {
    globalThis.fetch = async () => { calls++; throw failure; };
    const results = await Promise.allSettled([botsApi.listBots(), botsApi.listBots()]);
    expect(results.map(r => r.status === 'rejected' && r.reason === failure)).toEqual([true, true]);
    expect(calls).toEqual(1);
    await botsApi.listBots().catch(() => {});
    expect(calls).toEqual(2);
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(unhandled).toEqual(0);
  } finally {
    globalThis.fetch = original;
    process.off('unhandledRejection', count);
    invalidateBotsCache();
  }
});
