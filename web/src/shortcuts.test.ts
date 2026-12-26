import { shortcutOf } from './shortcuts';

interface BunTestApi {
  test(name: string, fn: () => void): void;
  expect(actual: unknown): { toBe(expected: unknown): void };
}
const { test, expect } = (await import('bun:test' as string)) as unknown as BunTestApi;

type Press = Parameters<typeof shortcutOf>[0];
const press = (key: string, code: string, mods: Partial<Press> = {}): Press =>
  ({ key, code, metaKey: false, ctrlKey: false, altKey: false, shiftKey: false, ...mods });
const cmd = { metaKey: true }, ctrl = { ctrlKey: true };

test('⌘K is the same shortcut on a Latin layout, a Hangul layout and mid-composition', () => {
  expect(shortcutOf(press('k', 'KeyK', cmd), true)).toBe('k');
  expect(shortcutOf(press('K', 'KeyK', cmd), true)).toBe('k'); // Caps Lock
  expect(shortcutOf(press('ㅏ', 'KeyK', cmd), true)).toBe('k');
  expect(shortcutOf(press('Process', 'KeyK', cmd), true)).toBe('k');
});

test('shifted letters and punctuation keep working on a Hangul layout', () => {
  expect(shortcutOf(press('ㄹ', 'KeyF', { ...cmd, shiftKey: true }), true)).toBe('shift+f');
  expect(shortcutOf(press('F', 'KeyF', { ...cmd, shiftKey: true }), true)).toBe('shift+f');
  expect(shortcutOf(press('₩', 'Backslash', cmd), true)).toBe('\\');
  expect(shortcutOf(press(',', 'Comma', cmd), true)).toBe(',');
});

test('a layout that moves letters goes by the typed letter, not the physical key', () => {
  expect(shortcutOf(press('k', 'KeyV', cmd), true)).toBe('k'); // Dvorak
});

test('on a Mac only ⌘ counts: Ctrl edits text and ⌃⌘F is full screen', () => {
  expect(shortcutOf(press('k', 'KeyK', ctrl), true)).toBe('');
  expect(shortcutOf(press('f', 'KeyF', { ...cmd, ...ctrl }), true)).toBe('');
  expect(shortcutOf(press('˚', 'KeyK', { ...cmd, altKey: true }), true)).toBe('');
});

test('elsewhere only Ctrl counts', () => {
  expect(shortcutOf(press('k', 'KeyK', ctrl), false)).toBe('k');
  expect(shortcutOf(press('k', 'KeyK', cmd), false)).toBe('');
});

test('plain typing and bare modifiers are never shortcuts', () => {
  expect(shortcutOf(press('k', 'KeyK'), true)).toBe('');
  expect(shortcutOf(press('Meta', 'MetaLeft', cmd), true)).toBe('');
  expect(shortcutOf(press('Enter', 'Enter', cmd), true)).toBe('');
});
