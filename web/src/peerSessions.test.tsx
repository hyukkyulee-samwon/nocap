import * as React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { PeerSessions, peerMatches } from './components/studio/PeerSessions';
const bunTest: string = 'bun:test';
const { test, expect, spyOn } = await import(bunTest);

test('peer toolbar opens an isolated reader and has no invitations or private content in markup', () => {
  const button = renderToStaticMarkup(<PeerSessions ko className="bar"/>);
  expect(button).toContain('다른 컴퓨터 세션');
  expect(button).not.toContain('input');
  expect(button).not.toContain('nocap://');
});

test('shared chat search merges computers by time without leaking stale rows or conflating thread ids', () => {
  const chat = { thread_id: 'same', provider: 'codex', title: 'Search me', status: 'running' as const, updated_at: '2026-01-02' };
  const hosts = [
    { id: 'one', host: 'one.tail.ts.net', rows: [chat] },
    { id: 'two', host: 'two.tail.ts.net', rows: [{...chat, title: 'Review', updated_at: '2026-01-03', status: 'needs_approval' as const}] },
    { id: 'three', host: 'stale.tail.ts.net', rows: [chat], offline: true },
  ];
  const ids = (query: string) => peerMatches(hosts, query).map(m => m.peer.id);
  expect(ids('')).toEqual(['two', 'one']);
  expect(ids('승인')).toEqual(['two']);
  expect(ids('one.tail')).toEqual(['one']);
  expect(ids(' Codex ')).toEqual(['two', 'one']);
  expect(ids('review')).toEqual(['two']);
  expect(ids('stale')).toEqual([]);
});

const hosts = [{ id: 'a', host: 'fast.example' }, { id: 'b', host: 'slow.example' }];
const row = { thread_id: 'session', provider: 'codex', title: 'Original title', status: 'running', updated_at: '2026-01-02' };
const history = (text: string) => Response.json([{ role: 'assistant', text }]);
const tick = () => new Promise<void>(resolve => setTimeout(resolve, 0));

// Exercise the dialog's effect, refresh timer and buttons without a real peer or pairing data.
async function withReader(reply: (path: string) => Response | Promise<Response>, run: (reader: {
  render: () => string; select: () => void; poll: () => void; paths: string[];
}) => Promise<void>) {
  const globals = ['window', 'document'].map(k => [k, Object.getOwnPropertyDescriptor(globalThis, k)] as const);
  const state: unknown[] = [true]; // The toolbar is open.
  const paths: string[] = [];
  let index = 0, poll!: () => void, choose!: () => void, cleanup: (() => void) | undefined;
  let previous: unknown[] | undefined;
  Object.assign(globalThis, {
    window: { setTimeout(fn: () => void, ms: number) { expect(ms).toBe(30_000); poll = fn; } },
    document: { hidden: false, addEventListener() {}, removeEventListener() {} },
  });
  const hooks = [
    spyOn(globalThis, 'fetch').mockImplementation((url: string) => {
      const path = url.replace(/^\/api\/peers\//, '');
      paths.push(path);
      return Promise.resolve(reply(path));
    }),
    spyOn(React, 'useState').mockImplementation((initial: unknown) => {
      const i = index++;
      if (!(i in state)) state[i] = initial;
      return [state[i], (next: unknown) => { state[i] = typeof next === 'function' ? next(state[i]) : next; }];
    }),
    spyOn(React, 'useEffect').mockImplementation((effect: () => () => void, deps: unknown[]) => {
      if (previous && deps.every((v, i) => v === previous![i])) return;
      previous = deps;
      cleanup?.();
      cleanup = effect();
    }),
  ];
  function Capture() {
    const toolbar = PeerSessions({ ko: false, className: 'bar' });
    const dialog = React.Children.toArray(toolbar.props.children)[1] as React.ReactElement<any>;
    const view = (dialog.type as (props: unknown) => React.ReactElement<any>)(dialog.props);
    function visit(children: React.ReactNode) {
      React.Children.forEach(children, child => {
        if (!React.isValidElement<{ children?: React.ReactNode }>(child)) return;
        const nested = child.props.children;
        if (child.type === 'li' && React.isValidElement<{ onClick: () => void }>(nested)) choose = nested.props.onClick;
        else visit(nested);
      });
    }
    visit(view.props.children);
    return <>{view.props.children}</>;
  }
  const render = () => { index = 0; return renderToStaticMarkup(<Capture/>); };
  try {
    render(); await tick();
    await run({ render, select() { choose(); render(); }, poll() { poll(); render(); }, paths });
  } finally {
    cleanup?.();
    for (const hook of hooks) hook.mockRestore();
    for (const [name, descriptor] of globals) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
}

test('a sleeping peer never delays another computer or its renamed transcript', async () => {
  let title = row.title, late!: (response: Response) => void;
  await withReader(path => {
    if (path === 'hosts') return Response.json(hosts);
    if (path === 'b/threads') return new Promise(resolve => { late = resolve; });
    if (path === 'a/threads') return Response.json([{ ...row, title }]);
    return history('Live transcript');
  }, async ({ render, select, poll, paths }) => {
    expect(render()).toContain(row.title);
    select(); await tick();
    expect(render()).toContain('Live transcript');
    expect(paths.filter(p => p === 'b/threads')).toHaveLength(1);
    title = 'New title';
    poll(); await tick();
    expect(render()).toContain('New title</h2>');
    expect(paths.filter(p => p === 'a/threads/session')).toHaveLength(2);
    late(new Response(null, { status: 410 })); await tick();
    expect(render()).not.toContain('Pair it again');
  });
});

for (const endpoint of ['a/threads', 'a/threads/session']) {
  test('a transient outage retains selection and revocation preserves pairing advice at ' + endpoint, async () => {
    let error = 0, revokedOnServer = false;
    await withReader(path => {
      if (path === 'hosts') return Response.json(revokedOnServer ? [] : hosts.slice(0, 1));
      if (path === endpoint && error) {
        revokedOnServer = error === 410;
        return new Response(null, { status: error });
      }
      return path === 'a/threads' ? Response.json([row]) : history('Private transcript');
    }, async ({ render, select, poll }) => {
      render(); select(); await tick();
      expect(render()).toContain('Private transcript');
      error = 502; poll(); await tick();
      const offline = render();
      expect(offline).toContain('Offline');
      expect(offline).not.toContain('Private transcript');
      expect(offline).toContain('aria-label="Back"');
      error = 0; poll(); await tick();
      expect(render()).toContain('Private transcript');
      error = 410; poll(); await tick();
      expect(revokedOnServer).toBe(true);
      render(); await tick();
      const revoked = render();
      expect(revoked).toContain('Pair it again');
      expect(revoked).not.toContain('aria-label="Back"');
      expect(revoked).not.toContain('Private transcript');
    });
  });
}

test('unsharing a chat clears its transcript without dropping the paired computer', async () => {
  let shared = true;
  await withReader(path => {
    if (path === 'hosts') return Response.json(hosts.slice(0, 1));
    if (path === 'a/threads') return Response.json(shared ? [row] : []);
    return history('Old message');
  }, async ({ render, select, poll, paths }) => {
    render(); select(); await tick();
    expect(render()).toContain('Old message');
    shared = false; poll(); await tick(); render(); await tick();
    const list = render();
    expect(list).toContain('no longer shared');
    expect(list).toContain(hosts[0].host);
    expect(list).not.toContain('Old message');
    expect(paths.filter(p => p === 'a/threads/session')).toHaveLength(1);
  });
});

test('a renamed transcript keeps its latest heading during list, transcript or hosts outages', async () => {
  let title = row.title, offline = '';
  await withReader(path => {
    if (path === offline) return new Response(null, { status: 502 });
    if (path === 'hosts') return Response.json(hosts.slice(0, 1));
    return path === 'a/threads' ? Response.json([{ ...row, title }]) : history('Shared text');
  }, async ({ render, select, poll }) => {
    render(); select(); await tick();
    expect(render()).toContain('Original title</h2>');
    title = 'Renamed';
    poll(); await tick();
    expect(render()).toContain('Renamed</h2>');
    for (offline of ['a/threads', 'a/threads/session', 'hosts']) {
      poll(); await tick();
      const markup = render();
      expect(markup).toContain('Offline');
      expect(markup).toContain('Renamed</h2>');
      expect(markup).not.toContain('Shared text');
    }
    offline = ''; title = 'Reconnected';
    poll(); await tick();
    expect(render()).toContain('Reconnected</h2>');
    expect(render()).toContain('Shared text');
  });
});
