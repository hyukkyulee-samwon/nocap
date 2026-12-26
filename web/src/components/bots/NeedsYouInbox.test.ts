import * as React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { decisionNotes, NeedsYouInbox, needsYouExpiryLabel, needsYouHighlightAction, pendingDecisionNotes } from './NeedsYouInbox';
import type { NeedsYouItem } from './botsTypes';

interface BunTestApi {
  test(name: string, fn: () => void): void;
  expect(actual: unknown): { toEqual(expected: unknown): void };
  spyOn(obj: typeof React, key: 'useSyncExternalStore'): {
    mockImplementation(fn: typeof React.useSyncExternalStore): { mockRestore(): void };
  };
}
const bunTestModuleId: string = 'bun:test';
const { test, expect, spyOn } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

test('only worktree decisions warn that changes will be deleted at expiry', () => {
  const item = { worktree_path: '/worktree' };
  expect(needsYouExpiryLabel(item, 'ko')).toEqual('변경 사항 자동 삭제까지');
  expect(needsYouExpiryLabel(item, 'en')).toEqual('Changes deleted in');
  expect(needsYouExpiryLabel({}, 'ko')).toEqual('만료까지');
  expect(needsYouExpiryLabel({ worktree_path: null }, 'en')).toEqual('Expires in');
});

test('answering stays on pending until a new open of the same decision reveals it in history once', () => {
  const badge = { id: 'A', seq: 1 }, fromRuns = { id: 'A', seq: 2 };
  expect(needsYouHighlightAction(badge, false, null, null)).toEqual('reveal');
  expect(needsYouHighlightAction(badge, true, null, badge.seq)).toEqual(null);
  expect(needsYouHighlightAction(fromRuns, true, null, badge.seq)).toEqual('widen');
  expect(needsYouHighlightAction(fromRuns, true, fromRuns.seq, badge.seq)).toEqual(null);
  expect(needsYouHighlightAction(fromRuns, false, fromRuns.seq, badge.seq)).toEqual('reveal');
  expect(needsYouHighlightAction(fromRuns, false, fromRuns.seq, fromRuns.seq)).toEqual(null);
  expect(needsYouHighlightAction(fromRuns, true, fromRuns.seq, fromRuns.seq)).toEqual(null);
});

test('notes survive leaving the inbox by decision ID and clear on answer, removal or erasure', () => {
  const a = { id: 'A', status: 'pending' } as NeedsYouItem, b = { ...a, id: 'B' };
  const leave = decisionNotes.subscribe(() => {});
  decisionNotes.write(a.id, '  확인 중 ');
  decisionNotes.write(b.id, 'second');
  leave();
  try {
    decisionNotes.prune([a, b]);
    const notes = decisionNotes.read();
    expect([...notes]).toEqual([['A', '  확인 중 '], ['B', 'second']]);
    expect([...pendingDecisionNotes(notes, [b])]).toEqual([['B', 'second']]);
    decisionNotes.prune([{ ...a, status: 'resolved' }, b]);
    expect([...decisionNotes.read()]).toEqual([['B', 'second']]);
    decisionNotes.write(b.id, '');
    expect(decisionNotes.read().size).toEqual(0);
  } finally {
    decisionNotes.prune([]);
  }
});

test('a note kept from before the privacy mask went on comes back as dots, not as text', () => {
  const item = {
    id: 'A', bot_id: 'bot', bot_name: 'Bot', provider: 'claude', status: 'pending', title: 'Title', summary: '',
    suggested_actions: [], created_at: new Date().toISOString(),
  } as unknown as NeedsYouItem;
  const noop = () => {};
  const field = (privacy: boolean, presentationMode = false) => /<input[^>]*>/.exec(renderToStaticMarkup(React.createElement(NeedsYouInbox, {
    items: [item], filter: 'pending', loading: false, lang: 'en', privacy, presentationMode,
    onFilterChange: noop, onRefresh: noop, onRespond: async () => {},
  })))?.[0].match(/ value="([^"]*)"/)?.[1];
  // Supply the server snapshot for the card's relative-time clock.
  const original = React.useSyncExternalStore;
  const clock = spyOn(React, 'useSyncExternalStore').mockImplementation((subscribe, read, server = read) => original(subscribe, read, server));
  try {
    expect([field(false), field(true)]).toEqual(['', '']);
    decisionNotes.write(item.id, 'Atlas Corp approved');
    expect(field(false)).toEqual('Atlas Corp approved');
    expect(field(true)).toEqual('••••••');
    expect(field(true, true)).toEqual('');
    expect(decisionNotes.read().get(item.id)).toEqual('Atlas Corp approved');
  } finally {
    clock.mockRestore();
    decisionNotes.prune([]);
  }
});
