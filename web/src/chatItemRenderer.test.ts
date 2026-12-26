import { createElement, type ComponentProps } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import type { ChatItem } from './types';
import ChatItemRenderer, { attachmentImageView, chatTree, cliSwitch, sameActivityGroup, sameItemNode } from './components/studio/ChatItemRenderer';

interface BunMatchers { toBe(expected: unknown): void; toEqual(expected: unknown): void; toContain(expected: unknown): void; not: BunMatchers; }
interface BunTestApi { describe(name: string, fn: () => void): void; test: (name: string, fn: () => void) => void; expect(actual: unknown): BunMatchers; }
// A dynamic specifier keeps `tsc -b` green without `@types/bun`.
const bunTestModuleId: string = 'bun:test';
const { describe, expect, test } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

const make = (id: string, extra: object = {}) => ({ id, timestamp: '2026-01-01T00:00:00Z', role: 'tool', kind: 'command', text: '', status: 'completed', turn_id: 't1', ...extra }) as ChatItem;
const agent = (id: string, extra: object = {}) => make(id, { kind: 'tool_call', tool_name: 'Agent', title: 'Agent ' + id, metadata: { tool_use_id: 'use-' + id }, ...extra });
const prompt = (id: string) => make(id, { kind: 'message', role: 'user', text: 'ask ' + id });
const change = (id: string, path: string) => make(id, { kind: 'file_change', diff: `--- a/${path}\n+++ b/${path}\n@@ -1 +1 @@\n-a\n+b\n` });
const cliChange = (from: unknown, to: unknown) => make('switch', { kind: 'artifact', title: 'cli_switch', text: `${from} → ${to}`, turn_id: undefined, metadata: { type: 'cli_switch', from, to } });
const html = (items: ChatItem[], props: Partial<ComponentProps<typeof ChatItemRenderer>> = {}) => renderToStaticMarkup(createElement(ChatItemRenderer, { items, provider: 'claude', ko: false, streaming: false, ...props }));
const separators = (markup: string) => Array.from(markup.matchAll(/<div role="separator" aria-label="([^"]*)".*?<\/div>/g), m => ({ label: m[1], text: m[0].replace(/<[^>]*>/g, '') }));
const count = (text: string, part: string) => text.split(part).length - 1;

test('images without a preview keep the file card and only unavailable images show the broken card', () => {
  const errors = new Map([['photo.heic', 'no-preview'], ['scan.tiff', 'no-preview'], ['gone.png', 'failed']] as const);
  expect(attachmentImageView('image', 'ok.png', errors)).toBe('image');
  expect(attachmentImageView('image', 'photo.heic', errors)).toBe('file');
  expect(attachmentImageView('image', 'scan.tiff', errors)).toBe('file');
  expect(attachmentImageView('image', 'gone.png', errors)).toBe('broken');
  expect(attachmentImageView('image', undefined, errors)).toBe('file');
  expect(attachmentImageView('document', 'notes.pdf', errors)).toBe('file');
});

describe('memo comparators', () => {
  const agents = Array.from({ length: 50 }, (_, i) => agent('s' + i, { status: 'in_progress' }));
  // Every agent owns an agent that owns a command, so the change is two levels down.
  const nested = agents.flatMap((_, i) => [agent('n' + i, { parent_tool_use_id: 'use-s' + i }), make('c' + i, { parent_tool_use_id: 'use-n' + i })]);
  const items = [...agents, ...nested], context = { provider: 'claude' as const, ko: false, streaming: true, activeTurnId: 't1' };
  const nodes = (all: ChatItem[]) => { const { roots, childMap } = chatTree(all); return roots.map(item => ({ item, bare: true, childrenMap: childMap, ...context })); };
  const before = nodes(items), unequal = (all: ChatItem[]) => nodes(all).flatMap((n, i) => (before[i] && sameItemNode(before[i], n) ? [] : [n.item.id]));
  const patch = (id: string, extra: object) => items.map(it => (it.id === id ? { ...it, ...extra } : it));

  test('one nested delta among 50 subagents changes one node', () => {
    expect(before.length).toBe(50);
    expect(unequal(items.slice())).toEqual([]);
    expect(unequal(patch('c17', { text: 'more' }))).toEqual(['s17']);
  });
  test('an added, removed or moved step changes only the nodes it touches', () => {
    expect(unequal([...items, make('new', { parent_tool_use_id: 'use-n9' })])).toEqual(['s9']);
    expect(unequal(items.filter(it => it.id !== 'c9'))).toEqual(['s9']);
    expect(unequal(patch('c9', { parent_tool_use_id: 'use-n10' }))).toEqual(['s9', 's10']);
  });
  test('every other prop counts', () => {
    const { childMap, roots } = chatTree(items), node = before[0], group = { items: roots, childrenMap: childMap, ...context };
    expect(sameActivityGroup(group, { ...group, childrenMap: chatTree(items.slice()).childMap, items: roots.slice() })).toBe(true);
    for (const other of [{ provider: 'codex' as const }, { ko: true }, { redacted: true }, { streaming: false }, { activeTurnId: 't2' }]) {
      expect(sameItemNode(node, { ...node, ...other })).toBe(false);
      expect(sameActivityGroup(group, { ...group, ...other })).toBe(false);
    }
    for (const other of [{ item: { ...node.item } }, { bare: false }, { lead: true }, { live: true }]) expect(sameItemNode(node, { ...node, ...other })).toBe(false);
    expect(sameActivityGroup(group, { ...group, items: roots.slice(1) })).toBe(false);
    expect(sameActivityGroup(group, { ...group, childrenMap: chatTree(patch('c17', { text: 'more' })).childMap })).toBe(false);
  });
});

describe('chatTree', () => {
  const shape = (items: ChatItem[]) => { const { roots, childMap } = chatTree(items); return { roots: roots.map(r => r.id), children: Object.fromEntries(Array.from(childMap, ([id, list]) => [id, list.map(c => c.id)])) }; };

  test('nests by call id and by tool use id, in order', () => {
    expect(shape([agent('a'), make('x', { parent_tool_use_id: 'use-a' }), agent('b', { parent_tool_use_id: 'a' }), make('y', { parent_tool_use_id: 'use-b' }), make('z', { parent_tool_use_id: 'gone' })]))
      .toEqual({ roots: ['a', 'z'], children: { a: ['x', 'b'], b: ['y'] } });
  });
  test('items that are their own ancestor become roots and keep their other children', () => {
    const p = agent('p', { parent_tool_use_id: 'use-q' }), q = agent('q', { parent_tool_use_id: 'use-p' }), leaf = make('leaf', { parent_tool_use_id: 'use-q' });
    expect(shape([p, q, leaf])).toEqual({ roots: ['p', 'q'], children: { q: ['leaf'] } });
    expect(shape([leaf, q, p])).toEqual({ roots: ['q', 'p'], children: { q: ['leaf'] } });
    expect(shape([agent('self', { parent_tool_use_id: 'use-self' })])).toEqual({ roots: ['self'], children: {} });
    expect(shape([agent('a', { parent_tool_use_id: 'use-c' }), agent('b', { parent_tool_use_id: 'use-a' }), agent('c', { parent_tool_use_id: 'use-b' }), agent('d', { parent_tool_use_id: 'use-a' })]))
      .toEqual({ roots: ['a', 'b', 'c'], children: { a: ['d'] } });
    const markup = html([p, q]);
    expect(markup).toContain('Started 2 subagents');
  });
  test('a chain of 20000 calls is walked once', () => {
    const chain = Array.from({ length: 20_000 }, (_, i) => agent('k' + i, i ? { parent_tool_use_id: 'use-k' + (i - 1) } : {})), started = performance.now();
    expect(chatTree(chain.reverse()).roots.map(r => r.id)).toEqual(['k0']);
    expect(performance.now() - started < 2000).toBe(true);
  });
});

describe('CLI switch marker', () => {
  const chat = (marker: ChatItem) => [prompt('u1'), change('e1', 'src/A.ts'), marker, change('e2', 'src/B.ts')];

  test('separators are labelled with the text they show', () => {
    expect(separators(html(chat(cliChange('codex', 'claude'))))).toEqual([{ label: 'Claude continues from here', text: 'Claude continues from here' }]);
    expect(separators(html(chat(cliChange('codex', 'claude')), { ko: true }))).toEqual([{ label: '여기서부터 Claude', text: '여기서부터 Claude' }]);
    expect(separators(html([prompt('u1'), make('c', { kind: 'artifact', title: 'compact_boundary' })]))).toEqual([{ label: 'Conversation compacted', text: 'Conversation compacted' }]);
  });
  test('a switch with an unknown CLI still splits the changed files', () => {
    for (const [from, to] of [['codex', 'gemini'], ['gemini', 'claude'], ['gemini', 'gemini'], [undefined, undefined]]) {
      const markup = html(chat(cliChange(from, to)));
      expect(separators(markup)).toEqual([{ label: `${from} → ${to}`, text: `${from} → ${to}` }]);
      expect(count(markup, 'Changed files')).toBe(2);
    }
  });
  test('only a known `from` restyles what came before', () => {
    expect(cliSwitch(cliChange('codex', 'gemini'))).toEqual({ from: 'codex', to: undefined });
    expect(cliSwitch(prompt('u1'))).toBe(undefined);
    expect(count(html(chat(cliChange('codex', 'gemini'))), 'data-provider-skin="codex"')).toBe(2);
    expect(count(html(chat(cliChange('gemini', 'claude'))), 'data-provider-skin')).toBe(0);
  });
  test('switching away and back with nothing said shows nothing', () => {
    expect(separators(html(chat(cliChange('claude', 'claude'))))).toEqual([]);
  });
});
