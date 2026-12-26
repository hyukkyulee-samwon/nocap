interface BunTestApi {
  test(name: string, fn: () => Promise<void>): void;
  expect(actual: unknown): { toEqual(expected: unknown): void };
}
const bunTestModuleId: string = 'bun:test';
const { test, expect } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

declare const Bun: { file(path: URL): { text(): Promise<string> } };
const swift = await Bun.file(new URL('../../macos/NocapApp.swift', import.meta.url)).text();
const script = /case \.apiCredit\(let provider\):\s*let js = """([\s\S]*?)"""/.exec(swift)![1]
  .replaceAll('\\\\', '\\')
  .replace('\\(Self.sharedJS)', "const fetchJSON = lookup, pickEmail = () => '';");
const run = new Function('document', 'location', 'provider', 'expectedEmail', 'lookup', `return (async () => {${script}})()`);
const bodyText = 'Credit balance\n$0.00';
const api = { uuid: 'A', capabilities: ['api'] }, chat = { uuid: 'chat', capabilities: ['chat'] };
async function sync(orgs: { uuid: string; capabilities?: string[] }[]) {
  const paths: string[] = [];
  const result = await run({ readyState: 'complete', querySelectorAll: () => [], body: { innerText: bodyText } },
    { protocol: 'https:', pathname: '/settings/billing' }, 'claude', '', (path: string) => {
      if (path === '/api/account') return { email_address: 'owner@example.org' };
      if (path === '/api/organizations') return orgs;
      paths.push(path);
      return { balance: 50 };
    });
  return { paths, jsonPayload: result.jsonPayload, bodyText: result.bodyText, email: result.detectedEmail };
}

test('ambiguous Claude organizations leave the selected billing page as the only balance source', async () => {
  for (const orgs of [[api, { ...api, uuid: 'B' }], [api, { ...api, uuid: '' }], [chat, { uuid: 'B' }]]) {
    expect(await sync(orgs)).toEqual({ paths: [], jsonPayload: null, bodyText, email: 'owner@example.org' });
  }
});

test('Claude looks up the sole API organization or the only organization without capabilities', async () => {
  for (const orgs of [[chat, api], [{ uuid: 'A' }]]) {
    expect(await sync(orgs)).toEqual({
      paths: ['/api/organizations/A/prepaid/credits'], jsonPayload: { balance: 50 }, bodyText, email: 'owner@example.org',
    });
  }
});
