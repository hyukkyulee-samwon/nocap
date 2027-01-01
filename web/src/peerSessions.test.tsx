import { renderToStaticMarkup } from 'react-dom/server';
import { PeerSessions, peerMatches } from './components/studio/PeerSessions';
const bunTest: string = 'bun:test';
const { test, expect } = await import(bunTest);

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
