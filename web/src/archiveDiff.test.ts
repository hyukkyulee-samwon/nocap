import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import patches from '../../tests/codex_archive_patches.json';
import { panelSize } from './components/studio/RightPanelResize';
import { turnDiff } from './components/SessionsView';
import { DiffPanel, diffStat } from './components/studio/DiffDrawer';
import type { ChatItem } from './types';

interface BunTestApi {
  test(name: string, fn: () => void): void;
  expect(actual: unknown): { toBe(expected: unknown): void; toEqual(expected: unknown): void };
}
const bunTestModuleId: string = 'bun:test';
const { test, expect } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

test('separate live Codex patches keep their own files and comment rows', () => {
  const change = (path: string, diff: string, kind: string): ChatItem => ({
    id: path, turn_id: 'edit', kind: 'file_change', role: 'tool', text: '', timestamp: '', status: 'completed', diff,
    metadata: { type: 'fileChange', changes: [{ path, kind: { type: kind }, diff }] },
  });
  const first = change('one.ts', '@@ -8 +8 @@\n-old\n+new', 'update');
  const second = change('two.ts', 'first line\n', 'add');
  const diff = turnDiff({ items: [first, second] });
  const html = renderToStaticMarkup(createElement(DiffPanel, { diff, ko: false, onClose() {}, onCommentLine() {} }));
  const files = html.match(/<section\b[\s\S]*?<\/section>/g) ?? [];
  expect(files.map(s => s.match(/<bdi>(.*?)<\/bdi>/)?.[1])).toEqual(['one.ts', 'two.ts']);
  expect(files.map(s => s.match(/aria-label="Comment on this line"/g)?.length)).toEqual([2, 1]);
  const complete = change('one.ts', '--- a/one.ts\n+++ b/one.ts\n' + first.diff, 'update');
  expect(turnDiff({ items: [complete] })).toBe(complete.diff);
});

test('an Antigravity write and subsequent edit share one file in the drawer', () => {
  const write: ChatItem = { id: 'write', kind: 'file_change', role: 'tool', text: '', timestamp: '', title: '/repo/a',
    tool_name: 'write_file', diff: '--- /dev/null\n+++ b/repo/a\n@@ -0,0 +1 @@\n+old' };
  const edit = { ...write, id: 'edit', tool_name: 'edit_file', diff: '--- a/repo/a\n+++ b/repo/a\n@@ -1 +1 @@\n-old\n+new' };
  const diff = turnDiff({ items: [write, edit] }, 'antigravity');
  const html = renderToStaticMarkup(createElement(DiffPanel, { diff, ko: false, onClose() {}, onCommentLine() {} }));
  expect(html.match(/<section\b/g)?.length).toBe(1);
  expect(html.includes('<bdi>repo/a</bdi>')).toBe(true);
  // Archived Codex items use the basename as title, even in a directory literally named b.
  const archive = { ...write, tool_name: 'apply_patch', title: 'a', metadata: { changes: [{ path: 'b/a' }] }, diff: '--- /dev/null\n+++ b/a\n+old' };
  expect(turnDiff({ items: [archive] })).toBe(archive.diff);
});

test('a Claude file creation without structured hunks remains reviewable as plain content', () => {
  const write: ChatItem = { id: 'write', kind: 'tool_call', role: 'tool', text: 'Written', tool_name: 'Write', timestamp: '',
    metadata: { tool_use_result: { type: 'create', filePath: '/repo/list.md', content: '+ one\n+ two\n', structuredPatch: [] } } };
  const diff = turnDiff({ items: [write] }, 'claude');
  const html = renderToStaticMarkup(createElement(DiffPanel, { diff, ko: false, onClose() {}, onCommentLine() {} }));
  expect(html.includes('<bdi>/repo/list.md</bdi>')).toBe(true);
  expect(html.includes('++ one')).toBe(true);
  expect(html.match(/aria-label="Comment on this line"/g)?.length).toBe(2);
});

test('archive diff keeps the next file and its comment rows separate after a one-sided Codex edit', () => {
  const items = patches.map(({ diff }, i): ChatItem => ({
    id: String(i), turn_id: 'edit', kind: 'file_change', role: 'assistant', tool_name: 'apply_patch', text: '', timestamp: '', diff,
  }));
  const diff = turnDiff({ items });
  expect(diffStat(diff)).toEqual({ added: 2, removed: 1, lines: 9 });
  const html = renderToStaticMarkup(createElement(DiffPanel, { diff, ko: false, onClose() {}, onCommentLine() {} }));
  expect(html.match(/<aside\b[^>]*\bdata-diff-panel\b[^>]*>/)?.[0].includes('tabindex="-1"')).toBe(true);
  const files = html.match(/<section\b[\s\S]*?<\/section>/g) ?? [];
  expect(files.map(s => s.match(/<bdi>(.*?)<\/bdi>/)?.[1])).toEqual(['a.txt', 'c.txt']);
  expect(files.map(s => s.match(/aria-label="Comment on this line"/g)?.length)).toEqual([1, 2]);
  expect(files[1].includes('+new')).toBe(true);
  expect(html.includes('data-line=')).toBe(false);
});

test('right panels can grow past 440px and reserve space for the main composer', () => {
  expect(panelSize('diff', 1600, 1296, 900)).toEqual({ width: 900, min: 280, max: 976, overlay: false });
  expect(panelSize('side', 1600, 1296, 1400).width).toBe(976);
  expect(panelSize('side', 1600, 1296, 10).width).toBe(300);
  expect(panelSize('diff', 1600, 1296, null).width).toBe(376);
  expect(panelSize('split', 1200, 1200, null).width).toBe(600);
  expect(panelSize('split', 640, 640, 700).width).toBe(320);
});

test('narrow right panels overlay the chat without overwriting the saved width', () => {
  for (const panel of ['diff', 'side'] as const) {
    const saved = 840;
    const narrow = panelSize(panel, 780, 476, saved);
    expect([narrow.overlay, narrow.width]).toEqual([true, 756]);
    expect(panelSize(panel, 1600, 1296, saved).width).toBe(saved);
    expect(panelSize(panel, 1280, 960, Number.NaN)).toEqual(panelSize(panel, 1280, 960, null));
  }
});
