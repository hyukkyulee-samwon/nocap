import { modalEscapeAction } from './components/modalShared';

interface BunTestApi { test(name: string, fn: () => void): void; expect(actual: unknown): { toBe(expected: unknown): void }; }
const bunTestModuleId: string = 'bun:test';
const { expect, test } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

const escape = { key: 'Escape', defaultPrevented: false, isComposing: false, keyCode: 27, repeat: false };

test('WebKit Escape just after compositionend is consumed for 35 ms', () => {
  expect(modalEscapeAction(escape, 100, 100)).toBe('consume');
  expect(modalEscapeAction(escape, 100, 134.9)).toBe('consume');
  expect(modalEscapeAction(escape, 100, 135)).toBe('dismiss');
  expect(modalEscapeAction(escape, -Infinity, 0)).toBe('dismiss');
});

test('active IME, unrelated keys, handled events and repeats cannot dismiss a modal', () => {
  expect(modalEscapeAction({ ...escape, isComposing: true }, -Infinity, 50)).toBe('ignore');
  expect(modalEscapeAction({ ...escape, keyCode: 229 }, -Infinity, 50)).toBe('ignore');
  expect(modalEscapeAction({ ...escape, key: 'Enter' }, 50, 51)).toBe('ignore');
  expect(modalEscapeAction({ ...escape, defaultPrevented: true }, 50, 51)).toBe('ignore');
  expect(modalEscapeAction({ ...escape, repeat: true }, 50, 90)).toBe('consume');
});
