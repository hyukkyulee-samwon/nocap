import * as React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import type { ChatItem, HarnessThreadSummary } from './types';
import ChatItemRenderer, { ChatMessage, PlanCard } from './components/studio/ChatItemRenderer';
import RequestTrail from './components/studio/RequestTrail';

interface BunMatchers { toBe(expected: unknown): void; toEqual(expected: unknown): void; toContain(expected: string): void; not: BunMatchers; }
interface BunTestApi {
  describe(name: string, fn: () => void): void;
  test(name: string, fn: () => void | Promise<void>): void;
  expect(actual: unknown): BunMatchers;
  spyOn(target: object, name: string): { mockImplementation(fn: (...args: any[]) => unknown): { mockRestore(): void } };
}
// A dynamic specifier keeps `tsc -b` green without `@types/bun`.
const bunTestModuleId: string = 'bun:test';
const { describe, expect, spyOn, test } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

const make = (id: string, extra: Partial<ChatItem> = {}): ChatItem => ({
  id, turn_id: 't1', role: 'tool', kind: 'command', text: '', status: 'completed', timestamp: '2026-01-01T00:00:00Z', ...extra,
});
const userMsg = (id: string, text: string, timestamp = '2026-01-01T00:00:00Z') =>
  make(id, { role: 'user', kind: 'message', text, timestamp });
const assistantMsg = (id: string, text: string, timestamp = '2026-01-01T00:00:12Z') =>
  make(id, { role: 'assistant', kind: 'message', text, timestamp });

/** Lightweight stateful React tree runner so button clicks & aria-expanded toggles can be exercised without happy-dom/jsdom. */
function createInteractiveTree(render: () => React.ReactElement) {
  const states: unknown[] = [];
  const refs: { current: unknown }[] = [];
  const renderPass = () => {
    let stateIdx = 0;
    let refIdx = 0;
    const layouts: (() => void | (() => void))[] = [];
    const hooks = [
      spyOn(React, 'useState').mockImplementation((initial: unknown) => {
        const i = stateIdx++;
        if (!(i in states)) states[i] = typeof initial === 'function' ? (initial as () => unknown)() : initial;
        return [states[i], (update: unknown) => { states[i] = typeof update === 'function' ? (update as (prev: unknown) => unknown)(states[i]) : update; }];
      }),
      spyOn(React, 'useRef').mockImplementation((value: unknown) => (refs[refIdx++] ??= { current: value })),
      spyOn(React, 'useLayoutEffect').mockImplementation((effect: () => void | (() => void)) => { layouts.push(effect); }),
      spyOn(React, 'useEffect').mockImplementation(() => {}),
    ];
    const savedRaf = Object.getOwnPropertyDescriptor(globalThis, 'requestAnimationFrame');
    const savedCaf = Object.getOwnPropertyDescriptor(globalThis, 'cancelAnimationFrame');
    Object.defineProperty(globalThis, 'requestAnimationFrame', { configurable: true, value: () => 0 });
    Object.defineProperty(globalThis, 'cancelAnimationFrame', { configurable: true, value: () => {} });
    try {
      const markup = renderToStaticMarkup(render());
      for (const fn of layouts) fn();
      return markup;
    } finally {
      for (const h of hooks) h.mockRestore();
      if (savedRaf) Object.defineProperty(globalThis, 'requestAnimationFrame', savedRaf);
      else Reflect.deleteProperty(globalThis, 'requestAnimationFrame');
      if (savedCaf) Object.defineProperty(globalThis, 'cancelAnimationFrame', savedCaf);
      else Reflect.deleteProperty(globalThis, 'cancelAnimationFrame');
    }
  };
  return { renderPass, states };
}

describe('Chat turns readability & Korean line-wrapping', () => {
  test('user bubble, assistant prose, and PlanCard enforce Korean keep-all wrapping and comfortable rhythm', () => {
    const items: ChatItem[] = [
      userMsg('u1', '한국어 줄바꿈과 폰트 가독성을 Antigravity 수준으로 개선해주세요.'),
      make('p1', {
        kind: 'plan',
        text: '대화창 타이포그래피와 단계 카드를 차분하게 정돈합니다.',
        plan_steps: [
          { step: '한국어 어절 단위 줄바꿈 적용', status: 'completed' },
          { step: '도구 실행 카드 시각적 소음 완화', status: 'in_progress' },
        ],
      }),
      assistantMsg('a1', '모든 대화 턴의 여백과 줄간격을 조정했습니다.'),
    ];
    const markup = renderToStaticMarkup(<ChatItemRenderer items={items} provider="antigravity" ko streaming={false}/>);

    // User bubble classes
    const userBubbleClass = markup.match(/class="([^"]*chat-user-bubble[^"]*)"/)?.[1] ?? '';
    expect(userBubbleClass).toContain('max-w-[82%]');
    expect(userBubbleClass).toContain('sm:max-w-[76%]');
    expect(userBubbleClass).toContain('rounded-[16px]');
    expect(userBubbleClass).toContain('rounded-br-[6px]');
    expect(userBubbleClass).toContain('px-4');
    expect(userBubbleClass).toContain('py-2.5');
    expect(userBubbleClass).toContain('[word-break:keep-all]');
    expect(userBubbleClass).toContain('[overflow-wrap:anywhere]');
    expect(userBubbleClass).toContain('text-[14.75px]');
    expect(userBubbleClass).toContain('leading-[1.68]');

    // Assistant prose classes
    const proseClass = markup.match(/class="([^"]*chat-prose[^"]*)"/)?.[1] ?? '';
    expect(proseClass).toContain('text-[14.75px]');
    expect(proseClass).toContain('leading-[1.76]');
    expect(proseClass).toContain('[word-break:keep-all]');
    expect(proseClass).toContain('[overflow-wrap:anywhere]');

    // AssistantRow lead header & turn spacing
    expect(markup).toContain('mb-2 flex items-center gap-2 text-[12px] font-semibold tracking-[-0.01em] text-[var(--ink-secondary)]');
    expect(markup).toContain('class="mt-8"');
    expect(markup).toContain('class="mt-3.5"');

    // PlanCard Korean keep-all & leading-[1.55] on both description and step items
    const planMarkup = renderToStaticMarkup(
      <PlanCard
        ko
        text="긴 한국어 계획 설명도 단어 중간이 잘리지 않고 자연스럽게 줄바꿈됩니다."
        steps={[{ step: '첫 번째 한국어 단계 항목 가독성 검증', status: 'completed' }]}
      />,
    );
    const descClass = planMarkup.match(/<p class="([^"]+)">긴 한국어/)?.[1] ?? '';
    expect(descClass).toContain('leading-[1.55]');
    expect(descClass).toContain('[word-break:keep-all]');
    expect(descClass).toContain('[overflow-wrap:anywhere]');

    const stepClass = planMarkup.match(/<span class="([^"]+)">첫 번째/)?.[1] ?? '';
    expect(stepClass).toContain('leading-[1.55]');
    expect(stepClass).toContain('[word-break:keep-all]');
    expect(stepClass).toContain('[overflow-wrap:anywhere]');
  });

  test('Worked for summary line uses softened muted styling', () => {
    const items: ChatItem[] = [
      userMsg('u1', '테스트 실행해줘', '2026-01-01T00:00:00Z'),
      make('c1', { command: 'bun test', timestamp: '2026-01-01T00:00:03Z' }),
      assistantMsg('a1', '테스트를 모두 통과했습니다.', '2026-01-01T00:00:15Z'),
    ];
    const markup = renderToStaticMarkup(<ChatItemRenderer items={items} provider="antigravity" ko streaming={false}/>);
    expect(markup).toContain('15초 동안 작업함');
    expect(markup).toContain('mt-1.5 text-[11px] text-[var(--ink-muted)]/80');
  });

  test('the instruction disclosure keeps all original messages in order without a second preview', () => {
    const thread = { thread_id: 'finished', title: 'Project', provider: 'codex', status: 'idle', epoch: 'a' } as HarnessThreadSummary;
    const items = Array.from({ length: 5 }, (_, i) => userMsg('u' + i, '원문 ' + (i + 1)));
    const tree = createInteractiveTree(() => <RequestTrail thread={thread} items={items} ko refresh={async () => {}}/>);
    const collapsed = tree.renderPass();
    expect(collapsed).toContain('보낸 지시 5');
    expect(collapsed).toContain('원문 5');
    expect(collapsed).not.toContain('원문 1');
    tree.states[0] = true;
    const expanded = tree.renderPass();
    expect(expanded).toContain('aria-expanded="true"');
    expect(expanded).toContain('codex · Project');
    expect(expanded.match(/원문 \d/g)).toEqual(items.map(i => i.text));
  });

  test('a single finished edit reveals its original path and patch when selected', () => {
    const edit = make('edit', { kind: 'file_change', title: 'app.ts', diff: '--- a/app.ts\n+++ b/app.ts\n@@ -1 +1 @@\n-old\n+new\n' });
    let selection: { id: string } | undefined;
    const tree = createInteractiveTree(() => <ChatItemRenderer items={[edit]} provider="codex" ko streaming={false} selection={selection}/>);
    const collapsed = tree.renderPass();
    expect(collapsed).not.toContain('app.ts');
    expect(collapsed).not.toContain('+new');
    selection = { id: edit.id };
    tree.renderPass();
    const expanded = tree.renderPass();
    expect(expanded).toContain('app.ts');
    expect(expanded).toContain('+new');
    expect(expanded).toContain('>+1<');
  });

  test('a running command still opens its output when the agent gave it no description', () => {
    const command = make('cmd', { command: 'bun test', text: 'Running tests', status: 'running' });
    const row = (item: ChatItem) => renderToStaticMarkup(<ChatItemRenderer items={[item]} provider="claude" ko streaming/>);
    expect(row(command)).toContain('aria-expanded="true"');
    expect(row({ ...command, title: 'Run the tests' })).toContain('aria-expanded="false"');
  });

  test('collapsed ActivityGroup renders calm low-noise bar when healthy and switches to bordered card when open or halted', () => {
    const stepA = make('s1', { command: 'ls -la', title: 'List workspace' });
    const stepB = make('s2', {
      kind: 'file_change',
      diff: '--- a/src/app.ts\n+++ b/src/app.ts\n@@ -1 +1,2 @@\n-old\n+new\n+line\n',
    });

    // 1. The collapsed bar shows the kinds of work, without line counts.
    let selection: { id: string } | undefined;
    const tree = createInteractiveTree(() => (
      <ChatItemRenderer items={[stepA, stepB]} provider="claude" ko={false} streaming={false} selection={selection}/>
    ));
    const collapsed = tree.renderPass();
    const sectionClass = collapsed.match(/<section class="([^"]+)">/)?.[1] ?? '';
    expect(sectionClass).toContain('border-transparent');
    expect(sectionClass).toContain('bg-[color-mix(in_srgb,var(--ink)_3%,transparent)]');
    expect(sectionClass).not.toContain('border-[var(--chat-card-border)]');

    expect(collapsed).toContain('aria-expanded="false"');
    expect(collapsed).toContain('aria-controls="');
    expect(collapsed).toContain('2 steps');
    expect(collapsed).toContain('1 command');
    expect(collapsed).toContain('1 edit');
    expect(collapsed).not.toContain('>+2<');
    expect(collapsed).not.toContain('>−1<');
    expect(collapsed).not.toContain('src/app.ts');

    // 2. Selecting a step inside ActivityGroup triggers useReveal -> setOpen(true), switching section to bordered card
    selection = { id: 's1' };
    tree.renderPass(); // runs useReveal layout effect -> setOpen(true)
    const expanded = tree.renderPass();
    const expandedSectionClass = expanded.match(/<section class="([^"]+)">/)?.[1] ?? '';
    expect(expandedSectionClass).toContain('border-[var(--chat-card-border)]');
    expect(expandedSectionClass).toContain('bg-[var(--chat-card-bg)]');
    expect(expanded).toContain('aria-expanded="true"');
    expect(expanded).toContain('aria-hidden="false"');
    expect(expanded).toContain('>+2<');
    expect(expanded).toContain('>−1<');

    // 3. Toggling open back to false collapses ActivityGroup back into the calm low-noise bar
    selection = undefined;
    tree.states[1] = false;
    const recollapsed = tree.renderPass();
    const recollapsedSectionClass = recollapsed.match(/<section class="([^"]+)">/)?.[1] ?? '';
    expect(recollapsedSectionClass).toContain('border-transparent');
    expect(recollapsedSectionClass).not.toContain('border-[var(--chat-card-border)]');
    expect(recollapsed).toContain('aria-expanded="false"');

    // 4. Halted (failed) collapsed ActivityGroup -> bordered card immediately so warnings stand out
    const haltedMarkup = renderToStaticMarkup(
      <ChatItemRenderer
        items={[userMsg('u1', '확인'), stepA, { ...stepB, status: 'failed' }]}
        provider="claude"
        ko={false}
        streaming={false}
      />,
    );
    const haltedSectionClass = haltedMarkup.match(/<section class="([^"]+)">/)?.[1] ?? '';
    expect(haltedSectionClass).toContain('border-[var(--chat-card-border)]');
    expect(haltedSectionClass).toContain('bg-[var(--chat-card-bg)]');
    expect(haltedMarkup).toContain('1 failed');
  });

  test('message footers keep Copy and timestamp mounted but hover-quiet, while Show all stays opacity-100 when clipped', () => {
    const shortHtml = renderToStaticMarkup(
      <ChatMessage role="assistant" text="짧은 한국어 답변입니다." provider="antigravity" timestamp="2026-01-01T00:00:10Z" ko streaming={false}/>,
    );
    // Footer, timestamp, and Copy button remain mounted in DOM for keyboard & screen readers
    expect(shortHtml).toContain('<footer');
    expect(shortHtml).toContain('>복사<');
    expect(shortHtml).toContain('opacity-0 group-hover:opacity-100 group-focus-within:opacity-100 [@media(hover:none)]:opacity-75');

    // Clipped long user prompt (> 4000 chars) keeps "Show all" button at opacity-100 and expands when toggled
    const longPrompt = '가나다라마바사 '.repeat(600) + '숨겨진끝문장';
    expect(longPrompt.length > 4000).toBe(true);
    const promptTree = createInteractiveTree(() => (
      <ChatMessage role="user" text={longPrompt} provider="antigravity" timestamp="2026-01-01T00:00:00Z" ko streaming={false}/>
    ));
    const clippedHtml = promptTree.renderPass();
    expect(clippedHtml).not.toContain('숨겨진끝문장');
    const showAllBtn = clippedHtml.match(/<button type="button" class="([^"]+)">전체 보기/)?.[1] ?? '';
    expect(showAllBtn).toContain('opacity-100');
    expect(showAllBtn).not.toContain('opacity-0');
    // Copy button is also still mounted alongside Show all
    expect(clippedHtml).toContain('>복사<');

    // Simulate clicking "Show all" (first useState in ChatMessage is `full`, initially false)
    expect(promptTree.states[0]).toBe(false);
    promptTree.states[0] = true;
    const expandedHtml = promptTree.renderPass();
    expect(expandedHtml).toContain('숨겨진끝문장');
    expect(expandedHtml).not.toContain('전체 보기');
  });
});
