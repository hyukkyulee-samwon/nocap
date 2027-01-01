import { api } from './api';

const moduleName: string = 'bun:test';
const { test, expect } = await import(moduleName);

test('snooze reads and changes only this chat with a checked server deadline', async () => {
  const original = globalThis.fetch;
  const calls: unknown[] = [];
  try {
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      calls.push([String(input), init?.method || 'GET', init?.body ? JSON.parse(String(init.body)) : null]);
      return Response.json({ until_ms: calls.length === 2 ? 800 : 0 });
    }) as typeof fetch;
    const id = 'one/branch';
    const first = await api.sessionSnooze(id);
    const change = { epoch: 'e', minutes: 60, expected_until_ms: first.until_ms };
    const updated = await api.sessionSnooze(id, change);
    const cancel = { epoch: 'e', minutes: 0, expected_until_ms: updated.until_ms };
    await api.sessionSnooze(id, cancel);
    const url = '/api/harness/threads/one%2Fbranch/snooze';
    expect(calls).toEqual([[url, 'GET', null], [url, 'POST', change], [url, 'POST', cancel]]);
    expect(updated.until_ms).toBe(800);
  } finally {
    globalThis.fetch = original;
  }
});
