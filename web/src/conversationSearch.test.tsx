import * as React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import type { ChatItem, SessionMessage } from './types';
import ChatItemRenderer, { ChatMessage, ConversationSearchContext, historyWindowLimit, historyWindowStart, PriorConversation, ReadingPlaceContext, Transcript } from './components/studio/ChatItemRenderer';
import { ConversationSearch, findHits, findViewportMatch, findWindowStart, scanSchedule } from './components/studio/sessionChrome';

interface BunMatchers { toBe(expected: unknown): void; toContain(expected: string): void; not: BunMatchers; }
interface BunTestApi {
  test(name: string, fn: () => void): void; expect(actual: unknown): BunMatchers;
  spyOn(target: object, name: string): { mockImplementation(fn: (...args: any[]) => unknown): { mockRestore(): void } };
}
const bunTestModuleId: string = 'bun:test';
const { expect, test, spyOn } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

function scanText(needle: string, ...blocks: { text: string[]; hidden?: boolean }[]) {
  const filter = { SHOW_ELEMENT: 1, SHOW_TEXT: 4, FILTER_REJECT: 2, FILTER_SKIP: 3, FILTER_ACCEPT: 1 };
  const doc = {
    createTreeWalker(_root: unknown, _mask: number, { acceptNode }: { acceptNode(node: object): number }) {
      const nodes = blocks.flatMap(({ text, hidden }) => {
        const block = { nodeName: 'DIV', nodeType: 1, closest: (): object => block, getAttribute: (k: string) => hidden && k === 'aria-hidden' ? 'true' : null };
        const action = acceptNode(block);
        if (action === filter.FILTER_REJECT) return [];
        const children: object[] = text.map(data => ({ data, nodeType: 3, parentElement: block }));
        return action === filter.FILTER_ACCEPT ? [block, ...children] : children;
      });
      return { nextNode: () => nodes.shift() };
    },
    createRange: () => ({
      startContainer: null as Text | null, startOffset: 0, endOffset: 0,
      setStart(n: Text, i: number) { this.startContainer = n; this.startOffset = i; },
      setEnd(_: Text, i: number) { this.endOffset = i; },
      getClientRects: () => [{}],
    }),
  };
  const saved = ['document', 'NodeFilter'].map(k => [k, Object.getOwnPropertyDescriptor(globalThis, k)] as const);
  try {
    Object.assign(globalThis, { document: doc, NodeFilter: filter });
    return findHits({} as HTMLElement, needle).hits.map(h => h.range);
  } finally {
    for (const [key, descriptor] of saved) if (descriptor) Object.defineProperty(globalThis, key, descriptor); else Reflect.deleteProperty(globalThis, key);
  }
}

test('Find maps normalized Korean and case changes back to the original text offsets', () => {
  const name = '한글'.normalize('NFD'), block = { text: ['📁' + name + '.TXT'] };
  const [match] = scanText('한글', block);
  expect(match?.startOffset).toBe(2);
  expect(match?.endOffset).toBe(2 + name.length);
  expect(scanText('txt', block)[0]?.startOffset).toBe(3 + name.length);
  expect(scanText('file', { text: ['İ FILE'] })[0]?.startOffset).toBe(2);
  expect(scanText('a', { text: ['가'.normalize('NFD') + 'Aİ'] })[0]?.startOffset).toBe(2);
});

test('Find joins inline text but skips collapsed activity and stops at block boundaries', () => {
  expect(scanText('answer', { text: ['ans', 'wer'] }).length).toBe(1);
  expect(scanText('answer', { text: ['answer'], hidden: true }).length).toBe(0);
  expect(scanText('answer', { text: ['ans'] }, { text: ['wer'] }).length).toBe(0);
});

test('Enter returns to the only match inside scrolled command output and ignores stale results', () => {
  const root = { getBoundingClientRect: () => ({ top: 0, bottom: 800 }) };
  const output = { scrollTop: 0, scrollLeft: 0, clientHeight: 100, clientWidth: 200, scrollHeight: 900, scrollWidth: 800,
    getBoundingClientRect: () => ({ top: 100, bottom: 200, left: 0, right: 200 }) };
  const range = { startContainer: { parentElement: { closest: () => output } }, getBoundingClientRect: () => ({
    top: 600 - output.scrollTop, bottom: 620 - output.scrollTop, left: 450 - output.scrollLeft, right: 470 - output.scrollLeft,
  }) };
  const enter = (query: string) => {
    const states = [query, { needle: 'match', hits: [{ range }], capped: false }, 0];
    const hook = spyOn(React, 'useState').mockImplementation(() => [states.shift(), () => {}]);
    function Capture() {
      const view = ConversationSearch({ scope: { current: root as HTMLElement }, ko: false, focusNonce: 1, onClose() {}, onExpand() {} });
      const input = React.Children.toArray(view.props.children).find(c => React.isValidElement(c) && c.type === 'input') as React.ReactElement<any>;
      input.props.onKeyDown({ key: 'Enter', nativeEvent: {}, preventDefault() {} });
      return null;
    }
    try { renderToStaticMarkup(<Capture/>); } finally { hook.mockRestore(); }
  };
  enter('new query');
  expect(output.scrollTop).toBe(0);
  enter('match');
  const rect = range.getBoundingClientRect();
  expect(rect.top >= 100 && rect.bottom <= 200 && rect.left >= 0 && rect.right <= 200).toBe(true);
});

test('Find scans during a continuous stream, debounces a single change and cancels pending work', () => {
  let now = 0, next = 0, scans = 0;
  const timers = new Map<number, { at: number; run: () => void }>();
  const advanceTo = (end: number) => {
    for (const [id, timer] of timers) if (timer.at <= end) { timers.delete(id); now = timer.at; timer.run(); }
    now = end;
  };
  const clock = {
    window: { setTimeout(run: () => void, delay: number) { timers.set(++next, { at: now + delay, run }); return next; } },
    clearTimeout: (id: number) => timers.delete(id), performance: { now: () => now },
  };
  const saved = Object.keys(clock).map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  try {
    for (const [key, value] of Object.entries(clock)) Object.defineProperty(globalThis, key, { configurable: true, value });
    const schedule = scanSchedule(() => { scans++; });
    for (let t = 40; t <= 2300; t += 40) {
      advanceTo(t); schedule.changed();
      if (t === 80) expect(scans).toBe(0);
      if (t === 120 || t === 400) expect(scans).toBe(1);
    }
    advanceTo(2300);
    expect(scans === 2 || scans === 3).toBe(true);
    advanceTo(3500);
    const before = scans;
    schedule.changed(); advanceTo(3659); expect(scans).toBe(before);
    advanceTo(3660); expect(scans).toBe(before + 1);
    advanceTo(4800); expect(scans).toBe(before + 1);
    schedule.changed(); schedule.stop(); advanceTo(6000); expect(scans).toBe(before + 1);
  } finally {
    for (const [key, descriptor] of saved) if (descriptor) Object.defineProperty(globalThis, key, descriptor); else Reflect.deleteProperty(globalThis, key);
  }
});

test('Find keeps small result sets intact and centres capped matches on the viewport', () => {
  expect(findWindowStart(0, 0)).toBe(0);
  expect(findWindowStart(42, 41)).toBe(0);
  expect(findWindowStart(500, 499)).toBe(0);
  expect(findWindowStart(2000, 0)).toBe(0);
  expect(findWindowStart(2000, 1000)).toBe(750);
  expect(findWindowStart(2000, 1999)).toBe(1500);
  expect(findWindowStart(2000, 2050)).toBe(1500);
});

test('Find probes the first visible match at or below the top, skipping hidden ranges', () => {
  const bottoms = [10, 20, undefined, 30, undefined, undefined, 40, 50];
  const at = (top: number) => findViewportMatch(bottoms.length, top, i => bottoms[i]);
  expect(at(0)).toBe(0);
  expect(at(30)).toBe(3);
  expect(at(31)).toBe(6);
  expect(at(51)).toBe(bottoms.length);
  expect(findViewportMatch(8, 0, () => undefined)).toBe(8);
  let probes = 0;
  expect(findViewportMatch(100_000, 98_000, i => { probes++; return i; })).toBe(98_000);
  expect(probes <= 17).toBe(true);
});

function historyPanes(length: number) {
  const messages: SessionMessage[] = Array.from({ length }, (_, i) => ({ role: 'user', text: 'message-' + i, timestamp: null, model: null }));
  const items: ChatItem[] = messages.map(({ role, text }) => ({ id: text, role, text, kind: 'message', timestamp: '' }));
  const props = { provider: 'codex' as const, ko: false };
  return [<Transcript {...props} messages={messages}/>, <PriorConversation {...props} messages={messages}/>, <ChatItemRenderer {...props} items={items}/>];
}

test('Find expands the active pane across the history window, including prior messages', () => {
  for (const pane of historyPanes(82)) {
    const normal = renderToStaticMarkup(pane);
    expect(normal).not.toContain('message-0');
    expect(normal).toContain('message-81');
    const expanded = renderToStaticMarkup(<ConversationSearchContext.Provider value={true}>{pane}</ConversationSearchContext.Provider>);
    expect(expanded).toContain('message-0');
    expect(expanded).not.toContain('Show earlier');
  }
});

test('Find follows new rows until cleared and preserves manual expansion and tape selection', () => {
  const expanded = historyWindowLimit(80, 130, true);
  expect(expanded).toBe(130);
  expect(historyWindowLimit(expanded, 131, true)).toBe(131);
  expect(historyWindowLimit(expanded, 131, false)).toBe(130);
  expect(historyWindowLimit(160, 100, true)).toBe(160);
  expect(historyWindowLimit(80, 130, false, 10)).toBe(120);
});

test('history holds the first mounted row while reading but can still expand for earlier rows, Find and the tape', () => {
  expect(historyWindowStart(80, 101, false, -1, 20)).toBe(20);
  expect(historyWindowStart(80, 101, false)).toBe(21);
  expect(historyWindowStart(160, 101, false, -1, 20)).toBe(0);
  expect(historyWindowStart(80, 300, true, -1, 220)).toBe(0);
  expect(historyWindowStart(80, 300, false, 5, 220)).toBe(5);
});

test('a pane above the end still offers Show earlier on first render', () => {
  for (const pane of historyPanes(100)) {
    const html = renderToStaticMarkup(<ReadingPlaceContext.Provider value={{ following: () => false, keep: update => update() }}>{pane}</ReadingPlaceContext.Provider>);
    expect(html).toContain('Show earlier (20 of 20)');
  }
});

test('Find includes clipped prompts and replies without exposing redacted text', () => {
  for (const role of ['user', 'assistant'] as const) {
    const text = 'x'.repeat(role === 'user' ? 4000 : 16000) + '끝부분';
    const render = (searching: boolean, redacted = false) => renderToStaticMarkup(<ConversationSearchContext.Provider value={searching}>
      <ChatMessage role={role} text={text} provider="codex" ko={false} redacted={redacted}/>
    </ConversationSearchContext.Provider>);
    expect(render(false)).not.toContain('끝부분');
    expect(render(true)).toContain('끝부분');
    expect(render(true, true)).not.toContain('끝부분');
  }
});
