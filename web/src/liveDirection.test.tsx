import * as React from 'react';
import type { ComponentProps } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import type { ChatItem } from './types';
import ChatItemRenderer, { closingSentence, durationLabel, sameActivityGroup } from './components/studio/ChatItemRenderer';
import { LiveDirection, liveDirection, newestReply, stepClock } from './components/studio/LiveDirection';

interface BunMatchers { toBe(expected: unknown): void; toEqual(expected: unknown): void; toMatchObject(expected: object): void; toContain(expected: unknown): void; not: BunMatchers; }
interface BunTestApi { test: (name: string, fn: () => void) => void; expect(actual: unknown): BunMatchers; spyOn(target: object, name: string): { mockImplementation(fn: (...args: never[]) => unknown): { mockRestore(): void } }; }
// A dynamic specifier keeps `tsc -b` green without `@types/bun`.
const bunTestModuleId: string = 'bun:test';
const { expect, spyOn, test } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

let clock = 0;
const at = (sec: number) => new Date(Date.UTC(2026, 0, 1) + sec * 1000).toISOString();
const make = (id: string, extra: Partial<ChatItem> = {}): ChatItem => ({ id, turn_id: 't', role: 'assistant', kind: 'command', text: '', status: 'completed', timestamp: at(clock++), ...extra });
const user = (id: string, extra: Partial<ChatItem> = {}) => make(id, { role: 'user', kind: 'message', text: 'ask', ...extra });
const say = (id: string, text: string, extra: Partial<ChatItem> = {}) => make(id, { kind: 'message', text, ...extra });
const think = (id: string, text: string, extra: Partial<ChatItem> = {}) => make(id, { kind: 'reasoning', text, ...extra });
const open = { status: 'in_progress' };
/** A live Claude call: `completed` as soon as it is sent. */
const claude = (id: string, name: string, input: object, done = true, extra: Partial<ChatItem> = {}) =>
  make(id, { kind: name === 'Agent' ? 'subagent' : 'tool_call', tool_name: name, metadata: { block: { type: 'tool_use', name, input }, ...(done && { tool_result: { type: 'tool_result' } }) }, ...extra } as Partial<ChatItem>);
/** `/usage` is answered by nocap. The agent never sees it. */
const asksNocap = (timestamp: string) => [user('local:x:user', { turn_id: undefined, text: '/usage', timestamp }), say('local:x:reply', '## Usage', { turn_id: undefined, timestamp })];
const look = (items: ChatItem[], extra: Partial<Parameters<typeof liveDirection>[0]> = {}) => liveDirection({ items, provider: 'antigravity', activeTurnId: 't', ko: false, ...extra });
const chat = (items: ChatItem[], props: Partial<ComponentProps<typeof ChatItemRenderer>> = {}) =>
  renderToStaticMarkup(<ChatItemRenderer items={items} provider="antigravity" ko streaming activeTurnId="t" {...props}/>);
const text = (html: string) => html.replace(/<[^>]*>/g, ' ').replace(/\s+/g, ' ');

test('the closing sentence says what comes next, without markup', () => {
  for (const [given, wanted] of [
    ['**Finding the file**\n\nIt is in two places. Reading the theme next.', 'Reading the theme next.'],
    ['버튼이 두 곳에 있습니다. 먼저 여백 값을 한 곳으로 모으겠습니다.', '먼저 여백 값을 한 곳으로 모으겠습니다.'],
    ['Checked `a.ts` and [the docs](https://example.com). Now running **all** tests.', 'Now running all tests.'],
    ['Tests pass on 3.12. Committing.', 'Committing.'],
    ['I will check these:\n- one\n- two\n\n```sh\nmake. Test\n```', 'I will check these:'],
    ['1. First one\n2. Second one', 'Second one'],
    ['| a | b |\n|---|---|\n## Title', undefined],
    ['See v1.2.3 e.g. here', 'See v1.2.3 e.g. here'],
    ['Now I check the page.\n::browser-complete{title="Checked the page"}', 'Now I check the page.'],
    ['*(Nothing is committed yet.)*', '(Nothing is committed yet.)'],
    ['Copying *all* of src/*.rs and *.md, 2 * 3 * 4 files.', 'Copying all of src/*.rs and *.md, 2 * 3 * 4 files.'],
  ] as const) expect(closingSentence(given)).toBe(wanted);
  expect(closingSentence('Read the file. Now I am loo', true)).toBe('Read the file.');
  expect(closingSentence('Still in the first sent', true)).toBe(undefined);
  expect(closingSentence('Read the file. Now I look around.', true)).toBe('Now I look around.');
  expect(closingSentence('Look:\n```\n' + 'run(this);\n'.repeat(900) + '```\nNow the tests run.')).toBe('Now the tests run.');
  // A short one brings the sentence before it along, as long as there is room. Hangul needs twice as much.
  const cause = '원인은 주문마다 고객을 따로 읽는 부분입니다.', next = '한 번에 읽도록 바꾸겠습니다.', plain = 'Tests pass on 3.12.';
  expect(closingSentence(`${cause} ${next}`, false, 120)).toBe(`${cause} ${next}`);
  expect(closingSentence(`${cause} ${next}`, false, 60)).toBe(next);
  expect(closingSentence(`Zero. ${plain} Committing.`, false, 120)).toBe(`${plain} Committing.`);
  expect(closingSentence(`${plain} Now I read the shared theme file to see its value.`, false, 120)).toBe('Now I read the shared theme file to see its value.');
});

test('durations use the language of the page', () => {
  expect([4.26, 59.7, 200, 3725].map(s => durationLabel(s, false))).toEqual(['4.3s', '1m 0s', '3m 20s', '1h 2m']);
  expect([4, 200, 3725].map(s => durationLabel(s, true))).toEqual(['4초', '3분 20초', '1시간 2분']);
});

test('the goal is what the agent said last, and holds still while it thinks on', () => {
  const start = [user('u'), think('a', 'Two places draw it. Searching the layouts next.', open)], said = 'Searching the layouts next to see which of the two values counts.';
  expect(look(start)).toMatchObject({ goal: undefined, state: 'thinking', about: 'Searching the layouts next.' });
  const ran = [user('u'), think('a', 'It is drawn in two places, with a different padding in each of them. Searching the layouts next to see which of the two values counts.'), make('c', { command: 'grep x', title: 'Search the layouts', ...open })];
  expect(look(ran)).toMatchObject({ goal: said, state: 'step', now: 'Running command', about: 'Search the layouts', code: undefined });
  const on = [...ran.slice(0, 2), { ...ran[2], status: 'completed' }];
  expect(look(on)).toMatchObject({ goal: said, state: 'thinking', about: 'just did: Search the layouts' });
  expect(look([...on, think('b', 'Found it. Fixing the pad', open)])).toMatchObject({ goal: said, about: 'Found it.' });
  expect(look([...on, think('b', 'Found it. Fixing it.')]).goal).toBe('Found it. Fixing it.');
  expect(look([...on, say('m', '여백을 한 곳으로 모으겠습니다.'), make('d', { command: 'make', ...open })])).toMatchObject({ goal: '여백을 한 곳으로 모으겠습니다.', about: undefined, code: 'make' });
});

test('a reply under way: a short one keeps the goal, a long or final one drops it', () => {
  const turn = [user('u'), think('a', 'Everything is known now. Writing the summary.', open)];
  expect(look([...turn, say('m', 'Short', open)])).toMatchObject({ state: 'writing', now: 'Writing', goal: 'Everything is known now. Writing the summary.' });
  expect(look([...turn, say('m', 'x'.repeat(700), open)]).goal).toBe(undefined);
  expect(look([user('u'), say('c', 'Looking first.'), say('m', 'Short', { status: 'inProgress', metadata: { phase: 'final_answer' } })], { provider: 'codex' }).goal).toBe(undefined);
  // The thought is not over until the next tool, but the reply changed later.
  expect(look([turn[0], { ...turn[1], timestamp: at(9e4) }, say('m', 'Short', open)]).state).toBe('thinking');
});

test('a reply counts as said when a step follows it or nothing is added any more', () => {
  const turn = [user('u'), think('a', 'Looking at the server first.'), make('c', { command: 'make all', title: 'Build everything', ...open })];
  const waiting = say('m', 'The build runs in the background. When it is done I deploy it to the test server. Af', open), items = [...turn, waiting];
  // Antigravity waits for the command and never says that its message is complete.
  expect(look(items)).toMatchObject({ goal: 'Looking at the server first.', state: 'step', about: 'Build everything' });
  expect(look(items, { still: true })).toMatchObject({ goal: 'When it is done I deploy it to the test server.', state: 'step', about: 'Build everything' });
  expect(look([...turn, { ...waiting, text: 'Long. '.repeat(200) + 'When it is done I deploy it to the test server.' }], { still: true }).goal).toBe('When it is done I deploy it to the test server.');
  // On API credits and in the older Antigravity mode a reply stays open until the turn ends.
  const next = make('d', { command: 'psql', title: 'Drop the old table', ...open }), over = say('m', 'Found it. Now I delete the old table', open);
  expect(look([user('u'), say('k', 'First the list.', open), over, next])).toMatchObject({ goal: 'Found it. Now I delete the old table', state: 'step' });
  expect(look([user('u'), over, { ...next, status: 'completed' }])).toMatchObject({ state: 'thinking', about: 'just did: Drop the old table' });
});

test('a final answer of Codex is not where it is heading when it goes on after it', () => {
  const codex = (...items: ChatItem[]) => look([user('u'), ...items], { provider: 'codex' }), plan = say('a', 'I compare both hotels next.', { metadata: { phase: 'commentary' } });
  expect(codex(plan, say('f', 'Shall I book it?', { metadata: { phase: 'final_answer' } }), make('c', { command: 'curl', status: 'inProgress' })).goal).toBe('I compare both hotels next.');
});

test('Antigravity\'s own focus line wins over its thoughts, not over what it tells the user later', () => {
  const focus = make('f', { kind: 'artifact', title: 'focus', text: 'Fixing the button\nmore' }), later = think('b', 'Some detail. Reading a file.');
  expect(look([user('u'), focus, later]).goal).toBe('Fixing the button');
  expect(look([user('u'), focus, later, say('m', 'Now the tests.'), think('c', 'Hm. More.')]).goal).toBe('Hm. More.');
  // Updated in place, so its row can stand above the user's newer message. That one is over.
  expect(look([user('u'), focus, user('v')]).goal).toBe('Working on your message');
});

test('without words the current plan step is the goal', () => {
  const plan = [{ step: 'Read', status: 'completed' }, { step: 'Fix', status: 'inProgress' }, { step: 'Test', status: 'pending' }];
  expect(look([user('u')], { plan, provider: 'codex' })).toMatchObject({ goal: 'Fix', plan: { done: 1, current: 'Fix' } });
  expect(look([user('u')], { plan: plan.map(s => ({ ...s, status: 'completed' })) })).toMatchObject({ goal: undefined, plan: { done: 3, current: undefined } });
});

test('a live Claude call runs until its result arrives, except one on its own servers', () => {
  const run = (...items: ChatItem[]) => look([user('u'), ...items], { provider: 'claude' });
  expect(run(claude('b', 'Bash', { command: 'make test', description: 'Run the tests' }, false))).toMatchObject({ state: 'step', now: 'Running command', about: 'Run the tests' });
  expect(run(claude('b', 'Bash', { command: 'make test', description: 'Run the tests' }))).toMatchObject({ state: 'thinking', about: 'just did: Run the tests' });
  expect(run(claude('r', 'Read', { file_path: '/a.ts' }, false), claude('g', 'Grep', { pattern: 'x' }, false))).toMatchObject({ now: 'Searching', code: 'x', about: '+1 more' });
  expect(run(make('w', { kind: 'tool_call', tool_name: 'WebSearch', metadata: { block: { type: 'server_tool_use' } } })).state).toBe('thinking');
  expect(run(claude('g', 'Grep', { pattern: 'order_list', path: '/tmp/shop/server/api' }, false)).code).toBe('order_list · …/server/api');
  expect(run(claude('r', 'Read', { file_path: '/tmp/shop/server/api/orders.py' }, false)).code).toBe('…/api/orders.py');
  expect(run(claude('m', 'mcp__shop__orders', {}, false))).toMatchObject({ now: 'Using tool', code: 'mcp__shop__orders' });
  // While it is written an item has no status, and its input is still empty.
  expect(run(make('e', { kind: 'tool_call', tool_name: 'Edit', status: undefined, metadata: { type: 'tool_use' } }))).toMatchObject({ state: 'step', now: 'Editing file' });
  expect(run(think('t', '', { status: undefined }))).toMatchObject({ state: 'thinking', about: undefined });
  // In a session that runs outside nocap the title of an edit is its file.
  expect(run(make('f', { kind: 'file_change', title: 'api/orders.py', ...open }))).toMatchObject({ now: 'Editing file', code: 'api/orders.py' });
});

test('subagents are counted, and their own steps are not the main agent\'s', () => {
  const agents = [claude('x', 'Agent', { description: 'Measure' }, false), claude('y', 'Agent', { description: 'Compare' }, false)];
  const child = make('c', { command: 'curl', parent_tool_use_id: 'x', ...open }), mate = say('h', 'From a teammate.', { metadata: { agent_id: 'a1' } });
  expect(look([user('u'), ...agents, child, mate], { provider: 'claude' })).toMatchObject({ now: '2 agents working', about: 'Measure · Compare', goal: undefined });
  expect(look([user('u'), agents[0], child], { provider: 'claude' })).toMatchObject({ now: 'Agent working', about: 'Measure' });
  expect(look([user('u'), make('w', { kind: 'subagent', tool_name: 'wait', status: 'inProgress' })], { provider: 'codex' })).toMatchObject({ now: 'Agent working', about: undefined, code: undefined });
});

test('a message sent during the turn is acknowledged, and older words no longer count', () => {
  const before = [user('u'), say('m', 'Deleting the folder now.'), make('c', { command: 'sleep 60', status: 'inProgress' })], steer = user('v');
  // Codex adds the message when it reads it. Until then only the page knows about it.
  expect(look(before, { provider: 'codex', unread: true })).toMatchObject({ goal: 'Your message counts once the current step is done', state: 'step', code: 'sleep 60' });
  expect(look([...before, steer], { provider: 'codex' })).toMatchObject({ goal: 'Working on your message', state: 'step', code: 'sleep 60' });
  // A reply that it cuts off stays open for good.
  const cut = [user('u'), say('f', 'It is fine as it', { status: 'inProgress', metadata: { phase: 'final_answer' } }), steer];
  expect(look(cut, { provider: 'codex' })).toMatchObject({ goal: 'Working on your message', state: 'thinking' });
  expect(look([...cut, say('n', 'I look for the total.'), make('d')], { provider: 'codex' })).toMatchObject({ goal: 'I look for the total.', state: 'thinking' });
  // Antigravity stops that step, whatever its row still says.
  expect(look([...before, steer])).toMatchObject({ goal: 'Working on your message', state: 'thinking' });
  expect(look([...before, steer, think('t', 'Hm', open)]).goal).toBe('Working on your message');
  expect(look([...before, steer, think('t', 'Only explaining it then.'), make('d', open)]).goal).toBe('Only explaining it then.');
  // The plan from before is what the user corrected. One updated since counts, although its card stands above the message.
  const card = make('plan', { kind: 'plan' }), plan = [{ step: 'Delete it', status: 'in_progress' }], next = user('w'), busy = make('e', open);
  expect(look([before[0], card, next, busy], { plan }).goal).toBe('Working on your message');
  expect(look([before[0], { ...card, timestamp: at(9e5) }, next, busy], { plan }).goal).toBe('Delete it');
});

test('Claude has read a message once it answers to results that came after it', () => {
  const by = (id: string, item: ChatItem, done = true): ChatItem => ({ ...item, metadata: { message: { id }, block: { type: item.kind === 'tool_call' ? 'tool_use' : 'text' }, ...(item.kind === 'tool_call' && done && { tool_result: {} }) } });
  const goal = (...items: ChatItem[]) => look(items, { provider: 'claude' }).goal, waits = 'Your message counts once the current step is done', reads = 'Working on your message';
  const call = (id: string, sec: number) => make(id, { kind: 'tool_call', tool_name: 'Bash', timestamp: at(sec) }), words = (id: string, text: string) => say(id, text, { timestamp: at(1e6 + 12) });
  const ask = user('u', { timestamp: at(1e6) }), steer = user('v', { timestamp: at(1e6 + 10) });
  // Sent while the first response was written: the rest of it, and the step it starts, know nothing of the message.
  const first = by('r1', think('t', '', { timestamp: at(1e6 + 5) })), late = by('r1', words('w', 'Deploying it now.'));
  expect(look([ask, { ...first, status: undefined, metadata: {} }, steer], { provider: 'claude' })).toMatchObject({ goal: waits, state: 'thinking' });
  expect(goal(ask, first, steer, late, by('r1', call('c', 1e6 + 12), false))).toBe(waits);
  expect(goal(ask, first, steer, late, by('r1', call('c', 1e6 + 250)), by('r1', call('d', 1e6 + 12), false))).toBe(waits);
  // A call runs as soon as it is written. When it is done, the same response can still go on.
  expect(goal(ask, first, steer, late, by('r1', call('c', 1e6 + 250)))).toBe(waits);
  // With the last result of a response that has ended Claude has the message, also before its next word.
  const ended = (item: ChatItem): ChatItem => ({ ...item, metadata: { ...(item.metadata as object), response_ended: true } });
  expect(look([ask, first, steer, late, ended(by('r1', call('c', 1e6 + 250)))], { provider: 'claude' })).toMatchObject({ goal: reads, state: 'thinking' });
  expect(goal(ask, first, steer, late, by('r1', call('c', 1e6 + 12), false), ended(by('r1', call('d', 1e6 + 250))))).toBe(waits);
  expect(goal(ask, first, steer, late, by('r1', call('c', 1e6 + 250)), by('r2', call('d', 1e6 + 260), false))).toBe(reads);
  expect(goal(ask, first, steer, late, by('r1', call('c', 1e6 + 250)), by('r2', words('x', 'Taking it back.')))).toBe('Taking it back.');
  // Sent while a step ran: the next response has the message.
  expect(goal(ask, by('r1', call('c', 1e6 + 5), false), steer)).toBe(waits);
  expect(goal(ask, by('r1', call('c', 1e6 + 20)), steer, by('r2', call('d', 1e6 + 30), false))).toBe(reads);
  // Its answer counts from its first word on.
  const answer = say('x', 'Taking it', { status: undefined, metadata: { type: 'text', message: { id: 'r2' } }, timestamp: at(1e6 + 30) });
  expect(look([ask, by('r1', call('c', 1e6 + 20)), steer, answer], { provider: 'claude' })).toMatchObject({ goal: reads, state: 'writing' });
  // Sent when the results were on their way already: the response to them does not.
  expect(goal(ask, by('r1', call('c', 1e6 + 5)), steer)).toBe(waits);
  expect(goal(ask, by('r1', call('c', 1e6 + 5)), steer, by('r2', call('d', 1e6 + 30), false))).toBe(waits);
  expect(goal(ask, by('r1', call('c', 1e6 + 5)), steer, by('r2', call('d', 1e6 + 30)))).toBe(waits);
  expect(goal(ask, by('r1', call('c', 1e6 + 5)), steer, ended(by('r2', call('d', 1e6 + 30))))).toBe(reads);
  expect(goal(ask, by('r1', call('c', 1e6 + 5)), steer, by('r2', call('d', 1e6 + 30)), by('r3', call('e', 1e6 + 40), false))).toBe(reads);
});

test('only the running turn counts, and its time starts with the user\'s message', () => {
  const old = [user('o', { turn_id: 'old' }), say('p', 'Old plan.', { turn_id: 'old' }), make('q', { turn_id: 'old', ...open })], ask = user('u');
  expect(look([...old, ask])).toMatchObject({ goal: undefined, state: 'thinking', about: undefined, since: Date.parse(ask.timestamp) });
  expect(look(old)).toMatchObject({ goal: undefined, since: undefined });
  expect(look([...old, ask], { activeTurnId: undefined }).since).toBe(Date.parse(ask.timestamp));
  // The beginning of a long turn is not loaded.
  expect(look([make('a'), make('b')]).since).toBe(undefined);
  expect(look([...old, make('a'), make('b')]).since === undefined).toBe(false);
  const moved = make('s', { kind: 'artifact', title: 'cli_switch', metadata: { type: 'cli_switch', from: 'claude', to: 'antigravity' } });
  expect(look([ask, say('m', 'From the other CLI.'), moved]).goal).toBe(undefined);
});

test('what nocap answers by itself says nothing about the agent', () => {
  const before = [user('u'), say('m', 'Deleting the folder now.'), make('c', { command: 'sleep 60', ...open })], busy = { goal: 'Deleting the folder now.', state: 'step', code: 'sleep 60' };
  for (const provider of ['antigravity', 'claude', 'codex'] as const) for (const activeTurnId of ['t', undefined])
    expect(look([...before, ...asksNocap(at(clock++))], { provider, activeTurnId })).toMatchObject(busy);
});

test('stopping comes before any step, and a watched session says what it does', () => {
  expect(look([user('u'), make('c', { command: 'rm x', ...open })], { stopping: true, ko: true })).toMatchObject({ state: 'stopping', now: '중단하는 중' });
  expect(look([user('u')], { activity: 'Editing a.ts' }).about).toBe('Editing a.ts');
});

test('the strip shows direction, step and plan, and in privacy mode no words at all', () => {
  const hook = spyOn(React, 'useSyncExternalStore').mockImplementation(((_: unknown, read: () => unknown) => read()) as never);
  try {
    const items = [user('u'), say('m', '여백을 한 곳으로 모으겠습니다.'), make('c', { command: 'secret-command', title: '화면 테스트', ...open })];
    const strip = (privacy: boolean, waiting = false) => renderToStaticMarkup(<LiveDirection items={items} provider="antigravity" activeTurnId="t" ko privacy={privacy} waiting={waiting ? at(0) : undefined} width="w" plan={[{ step: '첫 단계', status: 'completed' }, { step: '둘째 단계', status: 'in_progress' }]}/>);
    for (const part of ['여백을 한 곳으로 모으겠습니다.', '명령 실행 중', '화면 테스트', '1/2', '둘째 단계']) expect(strip(false)).toContain(part);
    expect(strip(true)).toContain('명령 실행 중');
    for (const part of ['여백', '화면 테스트', 'secret-command', '단계']) expect(strip(true)).not.toContain(part);
    // An approval card needs the room and says the same.
    expect(strip(false, true)).toBe('');
  } finally { hook.mockRestore(); }
});

test('what a subagent or nocap says does not make the reply that is being written count as said', () => {
  const reply = say('m', 'Comparing the two', open);
  expect(newestReply([user('u'), reply, say('a', 'Measured.', { parent_tool_use_id: 'x' }), say('b', 'Done.', { metadata: { agent_id: 'a1' } }), ...asksNocap(at(clock++)), make('c')])).toBe(reply);
});

test('the time a step waited for the user is not its own', () => {
  const clock = {}, asked = at(300), sec = (step: string | undefined, since: number, now: number, waiting?: string) => {
    const runs = stepClock(clock, step ? { id: step, since: Date.parse(at(since)) } : undefined, waiting, Date.parse(at(now)));
    return runs && [runs.id, (Date.parse(at(now)) - runs.since) / 1000];
  };
  expect(sec('build', 0, 200)).toEqual(['build', 200]);
  // Its output moves the time of the item.
  expect(sec('build', 250, 260)).toEqual(['build', 260]);
  // Something beside it asks. Afterwards it goes on where it stood, also a second time.
  expect(sec('test', 300, 301, asked)).toBe(undefined);
  expect(sec('build', 250, 400)).toEqual(['build', 300]);
  expect(sec('build', 250, 410, at(410))).toBe(undefined);
  expect(sec('build', 250, 470)).toEqual(['build', 310]);
  // The step that asked begins with the answer, however late the chat was opened. So does one that starts a moment later.
  expect(sec('test', 500, 900, at(500))).toBe(undefined);
  expect(sec('test', 500, 1000)).toEqual(['test', 0]);
  expect(sec(undefined, 0, 1010, at(1005))).toBe(undefined);
  expect(sec(undefined, 0, 1020)).toBe(undefined);
  expect(sec('next', 1050, 1050)).toEqual(['next', 0]);
  expect(sec('next', 1050, 1060)).toEqual(['next', 10]);
});

test('steps between two actions are not "done" while the turn runs', () => {
  const steps = [user('u'), think('t', 'Hm. Searching the layouts.'), make('a', { command: 'ls', title: 'List files' }), make('b', { command: 'cat a', title: 'Read a' })];
  const live = text(chat(steps)), done = text(chat(steps, { streaming: false }));
  expect(live).toContain('2개 단계');
  expect(live).not.toContain('완료');
  for (const title of ['List files', 'Read a']) expect(live).toContain(title);
  expect(done).toContain('2개 단계 완료');
  expect(done).not.toContain('List files');
  // An earlier group of the same turn is quiet, and only the newest lists its steps.
  const both = text(chat([...steps, say('m', 'Next.'), make('c', { title: 'Build it' }), make('d', { title: 'Test it' })]));
  expect(both).not.toContain('완료');
  expect(both).not.toContain('List files');
  expect(both).toContain('Build it');
});

test('the parts of a group add up to its steps', () => {
  const agent = (id: string) => claude(id, 'Agent', { description: 'Measure' }), group = (...items: ChatItem[]) => text(chat([user('u'), ...items], { provider: 'claude', streaming: false }));
  expect(group(claude('a', 'Bash', { command: 'ls' }), claude('b', 'Edit', { file_path: '/a.ts' }), agent('x'), agent('y'))).toContain('4개 단계 완료 · 명령 1회 · 수정 1개 · 에이전트 2개');
  expect(group(agent('x'), agent('y'))).not.toContain('· 에이전트');
});

test('only the agents that still work are counted as working', () => {
  const agent = (id: string, done: boolean) => claude(id, 'Agent', { description: 'Measure' }, done), group = (...items: ChatItem[]) => text(chat([user('u'), ...items], { provider: 'claude' }));
  expect(group(agent('x', true), agent('y', true), agent('z', false))).toContain('에이전트 1개 작업 중');
  expect(group(agent('x', false), agent('y', false))).toContain('에이전트 2개 작업 중');
  // The step of one that has its result already tells that it works on. Of those in the background nobody knows when they end.
  const step = make('c', { command: 'curl', parent_tool_use_id: 'x', ...open });
  expect(group(agent('x', true), agent('y', true), step)).toContain('에이전트 1개 작업 중');
  const launched = ['x', 'y', 'z'].map(id => { const it = agent(id, true); return { ...it, metadata: { ...(it.metadata as object), tool_use_result: { status: 'async_launched' } } } as ChatItem; });
  for (const items of [launched, [...launched, step]]) expect(group(...items)).toContain('에이전트 3개 실행');
});

test('a call that never got its result is not called done', () => {
  const calls = [user('u'), claude('a', 'Bash', { command: 'ls', description: 'List files' }), claude('b', 'Bash', { command: 'sleep 60', description: 'Wait' }, false)];
  const html = text(chat(calls, { provider: 'claude', streaming: false }));
  expect(html).toContain('2개 단계');
  expect(html).not.toContain('완료');
});

test('rows show what the agent calls the step, and a thought its last sentence', () => {
  const row = (item: ChatItem, provider: 'claude' | 'codex' | 'antigravity' = 'antigravity', ko = true) => text(chat([item], { streaming: false, provider, ko }));
  expect(row(make('a', { command: 'python3 -c \n1+1', title: 'Parse the log' }))).toContain('Parse the log');
  expect(row(make('a', { command: 'python3 -c \n1+1' }))).toContain('python3 -c 1+1');
  expect(row(make('a', { command: 'ls', title: 'run_command', tool_name: 'run_command' }))).toContain('ls');
  expect(row(claude('b', 'Bash', { command: 'make', description: 'Build it' }), 'claude')).toContain('Build it');
  expect(row(make('c', { command: `/bin/zsh -lc "rg \\$a src"` }), 'codex')).toContain(' rg $a src ');
  expect(row(make('c', { command: 'sed -n 1,9p a.ts', metadata: { commandActions: [{ type: 'read', name: 'a.ts', path: '/a.ts' }] } }), 'codex')).toContain('파일 읽기');
  expect(row(think('t', 'It is in two places. Reading the theme next.'))).toContain('Reading the theme next.');
});

test('a finished turn tells how long the work took, once and at its end', () => {
  const ask = user('u', { timestamp: at(0) }), step = make('a', { timestamp: at(30) }), end = say('m', 'Done.', { timestamp: at(500) }), said = '8분 20초 동안 작업함';
  const times = (items: ChatItem[], streaming = false) => text(chat(items, { streaming })).split('동안 작업함').length - 1;
  expect(text(chat([ask, step, end], { streaming: false }))).toContain(said);
  expect(times([ask, step, end], true)).toBe(0);
  expect(times([ask, end])).toBe(0);
  // Nobody knows when a stopped turn ended, and a later notice is not its end.
  expect(times([ask, step])).toBe(0);
  expect(times([ask, step, { ...end, status: 'interrupted' }])).toBe(0);
  expect(times([ask, step, end, think('t', '', { status: 'interrupted' })])).toBe(0);
  // In a chat without turn ids nobody knows which turn such a thought belongs to.
  const older = [ask, step, end, user('w', { timestamp: at(60) }), think('t', '')].map(it => ({ ...it, turn_id: undefined }));
  expect(times(older)).toBe(1);
  expect(times([ask, step, end, make('w', { kind: 'error', text: 'Heads up', turn_id: undefined, timestamp: at(9999) })])).toBe(0);
  // Compacted, steered, or asked for something that nocap answers by itself, on the way.
  const note = say('n', 'Half of it is done.', { timestamp: at(40) }), more = make('b', { timestamp: at(60) });
  for (const cut of [[make('k', { kind: 'artifact', title: 'compact_boundary', timestamp: at(50) })], [user('v', { timestamp: at(50) })], asksNocap(at(50))]) {
    const items = [ask, step, note, ...cut, more, end];
    expect(times(items)).toBe(1);
    expect(text(chat(items, { streaming: false })).split('Done.')[1]).toContain(said);
  }
});

test('becoming the newest group draws a group again', () => {
  const group = { items: [make('a'), make('b')], childrenMap: new Map(), provider: 'claude' as const, ko: false, streaming: true };
  expect(sameActivityGroup(group, { ...group, current: false })).toBe(true);
  expect(sameActivityGroup(group, { ...group, current: true })).toBe(false);
});
