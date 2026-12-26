import { followsLatest, scrollsUp } from './components/studio/paneScroll';

interface BunTestApi { describe(name: string, fn: () => void): void; test(name: string, fn: () => void): void; expect(actual: unknown): { toBe(expected: unknown): void } }
const bunTestModuleId: string = 'bun:test';
const { describe, expect, test } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

describe('following the latest message', () => {
  test('a line that arrives before the scroll event does not stop a live chat', () => {
    expect(followsLatest(true, true, 26, 1000, 1000)).toBe(true);
    expect(followsLatest(true, true, 26, 1000, 974)).toBe(true);
    expect(followsLatest(true, true, 120, 1000, 1000)).toBe(true);
  });
  test('scrolling up a little stops it, and only the bottom starts it again', () => {
    expect(followsLatest(true, true, 20, 980, 1000)).toBe(false);
    expect(followsLatest(false, true, 10, 990, 980)).toBe(false);
    expect(followsLatest(false, true, 0, 1000, 990)).toBe(true);
  });
  test('the first pixel of Page Up or the wheel counts, or the next streamed line pulls the view down again', () => {
    expect(followsLatest(true, true, 1, 1441, 1442, true)).toBe(false);
    expect(followsLatest(true, true, 1, 1441, 1442)).toBe(true);
    expect(followsLatest(false, true, 1, 1441, 1440, true)).toBe(true); // back down
    expect(followsLatest(true, true, 0, 1442, 1460, true)).toBe(true); // bounced back from past the end
    expect(followsLatest(true, false, 60, 940, 1000, true)).toBe(true); // a saved chat keeps its 80px
  });
  test('keys that go up', () => {
    const keys = ['PageUp', 'Home', 'ArrowUp', ' ', 'PageDown', 'End', 'Enter', 'Tab'], up = (shiftKey: boolean, inText = false) => keys.filter(key => scrollsUp({ key, shiftKey }, inText)).join();
    expect(up(false)).toBe('PageUp,Home,ArrowUp,Tab');
    expect(up(true)).toBe('PageUp,Home,ArrowUp, ,Tab');
    expect(up(true, true)).toBe('Tab');
  });
  test('a saved chat ignores its own jump but stops when the reader moves either way', () => {
    expect(followsLatest(true, false, 400, 1000, 1000)).toBe(true);
    expect(followsLatest(true, false, 400, 1200, 1000)).toBe(false);
    expect(followsLatest(true, false, 60, 940, 1000)).toBe(true);
  });
});
