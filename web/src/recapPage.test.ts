import type { RecapPayload } from './types';

interface BunMatchers<T> {
  toBe(expected: T): void;
  toEqual(expected: unknown): void;
  toBeGreaterThan(expected: number): void;
}
interface BunTestApi {
  describe(name: string, fn: () => void): void;
  test(name: string, fn: () => void | Promise<void>): void;
  expect<T>(actual: T): BunMatchers<T>;
}
const bunTestModuleId: string = 'bun:test';
const { describe, expect, test } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;
const fsModuleId: string = 'node:fs';
const { readFileSync } = (await import(/* @vite-ignore */ fsModuleId)) as { readFileSync(path: URL, encoding: 'utf8'): string };
const page = readFileSync(new URL('../../docs/recap/index.html', import.meta.url), 'utf8');

function section(start: string, end: string) {
  const from = page.indexOf(start), to = page.indexOf(end, from + start.length);
  if (from < 0 || to < 0) throw new Error(`Missing recap page section ${start}`);
  return page.slice(from, to);
}

test('Recap follows the local year while old links and rolling periods retain their own scope', () => {
  class January extends Date { override getFullYear() { return 2027; } }
  const { landingSlides, SELF_SERVE_PROMPT, buildSlides } = new Function('Date', 'REPO_URL', 'EMBED', 'ART',
    `${section('const esc =', 'async function parseDroppedJsonlFiles(')} return { landingSlides, SELF_SERVE_PROMPT, buildSlides };`)(January, '', true, {});
  expect(landingSlides()[0].html.includes('2027')).toBe(true);
  expect(SELF_SERVE_PROMPT.includes('"year":2027')).toBe(true);
  expect(buildSlides({ range: 'year' })[0].tag).toBe('2027 RECAP');
  expect(buildSlides({ range: 'year', year: 2026 })[0].tag).toBe('2026 RECAP');
  expect(buildSlides({ to: '2026-12-31' })[0].tag).toBe('2026 RECAP');
  for (const range of ['30d', '90d', '365d', 'all']) {
    const cover = buildSlides({ range, year: 2027, from: '2026-12-31', to: '2027-01-01' })[0];
    const label = range === 'all' ? 'ALL-TIME' : range.toUpperCase();
    expect(cover.tag).toBe(label);
    expect(cover.html.includes(`class="year-chip">${label}<`)).toBe(true);
    expect(cover.html.includes('2026년 12월 31일 — 2027년 1월 1일')).toBe(true);
  }
});

test('every backdrop parses in the PNG renderer with at least two gradient stops', () => {
  const backdrops = new Function('ART', `${section('const BACKDROPS =', 'let currentData')} return BACKDROPS;`)({}) as Record<string, { scrim: string }>;
  const fillScrim = new Function('SNAP_W', 'SNAP_H', `${section('function fillScrim(', 'async function captureSlide(')} return fillScrim;`)(1080, 1920);
  expect(Object.keys(backdrops).length).toBeGreaterThan(0);
  for (const { scrim } of Object.values(backdrops)) {
    let stops = 0;
    fillScrim({ createLinearGradient: () => ({ addColorStop: () => { stops++; } }), fillRect() {} }, scrim);
    expect(stops).toBeGreaterThan(1);
  }
});

test('the share card discloses either short message when present', () => {
  const notice = new Function(`${section('function shareNotice(', 'function buildSlides(')} return shareNotice;`)();
  expect(page.includes('링크에는 집계된 통계 숫자만 담기며')).toBe(false);
  expect(page.includes('${shareNotice(D)}')).toBe(true);
  const suffix = '<br>어떠한 서버에도 데이터가 저장되지 않습니다.';
  for (const data of [{}, { quote: '', shortest: '' }]) {
    expect(notice(data)).toBe('링크에는 통계와 자주 쓴 단어만 담기며' + suffix);
  }
  for (const data of [{ shareIncludesMessages: true }, { quote: 'a' }, { shortest: 'b' }, { quote: 'a', shortest: 'b' }]) {
    expect(notice(data)).toBe('링크에는 통계와 자주 쓴 단어, 짧은 메시지가 담기며' + suffix);
  }
});

const file = (name: string, ...rows: unknown[]) => ({
  name, lastModified: Date.UTC(2026, 5, 15), text: async () => rows.map(row => JSON.stringify(row)).join('\n'),
});
const reader = section('/* BEGIN droppedJsonlPayload */', '/* END droppedJsonlPayload */');
const count = new Function(`${reader} return droppedJsonlPayload;`)() as (files: ReturnType<typeof file>[]) => Promise<RecapPayload | null>;
const meta = (payload: object) => ({ type: 'session_meta', payload });
const item = (type: string) => ({ type: 'response_item', payload: { type } });
const response = (text: string) => ({ type: 'response_item', payload: { id: 'msg', type: 'message', role: 'user', content: [{ type: 'input_text', text }] } });
const event = (message: string) => ({ type: 'event_msg', payload: { type: 'user_message', message } });
const usage = (total_tokens: number, output_tokens: number, last_token_usage?: object) => ({
  type: 'event_msg', payload: { type: 'token_count', info: { total_token_usage: { total_tokens, output_tokens }, last_token_usage } },
});

describe('browser-local recap logs', () => {
  test('large imports count the whole selection', async () => {
    const logs = Array.from({ length: 401 }, (_, i) => file(`rollout-${i}.jsonl`, usage(10, 1)));
    const data = (await count(logs))!;
    expect([data.sessions, data.tokens, data.out_tokens]).toEqual([401, 4010, 401]);
  });

  test('multi-year imports display the most recent 14 periods', () => {
    const timeline = new Function('esc', 'posNum', `${section('function parseTimeline(', 'function shareNotice(')} return parseTimeline;`)(String, Number);
    const periods = Array.from({ length: 15 }, (_, i) => [String(i + 1), 1, 0, 0]);
    expect(timeline(periods).map((p: { label: string }) => p.label)).toEqual(periods.slice(1).map(p => p[0]));
  });

  test('Codex counts card replies and quoted answers once without the questions', async () => {
    const call = { ...item('function_call'), payload: { type: 'function_call', call_id: 'c', name: 'request_user_input',
      arguments: JSON.stringify({ questions: [{ id: 'q', question: 'Which?' }, { id: 's', question: 'PIN?', isSecret: true }] }) } };
    const reply = { ...item('function_call_output'), payload: { type: 'function_call_output', call_id: 'c',
      output: JSON.stringify({ answers: { q: { answers: ['blue'] }, s: { answers: ['hidden'] } } }) } };
    const block = '<send_user_message_question_reply>[{"question":"Why?","answer":"ok"},{"question":"PIN?","answer":"hidden","is_secret":true}]</send_user_message_question_reply>';
    const data = (await count([file('chat.jsonl', call, reply, reply, response(block), event(block))]))!;
    expect([data.messages, data.tools, data.shortest, data.words]).toEqual([2, 1, 'ok', [['blue', 1], ['ok', 1]]]);
  });

  test('a Codex fork replaying a card cannot count the same answer twice across files', async () => {
    const call = { type: 'response_item', payload: { type: 'function_call', call_id: 'c', name: 'request_user_input',
      arguments: { questions: [{ id: 'q', question: 'Which?' }] } } };
    const reply = { type: 'response_item', payload: { type: 'function_call_output', call_id: 'c',
      output: { answers: { q: { answers: ['blue'] } } } } };
    const parent = file('parent.jsonl', meta({ id: 'a' }), call, reply);
    const child = file('child.jsonl', meta({ id: 'b', forked_from_id: 'a' }), call, reply, event('continue'));
    const data = (await count([parent, child]))!;
    expect([data.sessions, data.tools, data.messages, data.words]).toEqual([2, 1, 2, [['blue', 1], ['continue', 1]]]);
  });

  test('Claude counts typed text beside results and queued human prompts once', async () => {
    const queued = { type: 'attachment', uuid: 'q', attachment: { type: 'queued_command', commandMode: 'prompt',
      origin: { kind: 'human' }, prompt: [{ type: 'text', text: 'go' }] } };
    const user = { type: 'user', message: { content: [{ type: 'tool_result', content: 'hidden' }, { type: 'text', text: 'retry' }] } };
    const data = (await count([file('main.jsonl', user, queued, queued, { ...queued, uuid: 'peer', attachment: {
      ...queued.attachment, origin: { kind: 'peer' } } })]))!;
    expect([data.sessions, data.messages, data.shortest, data.words]).toEqual([1, 2, 'go', [['retry', 1], ['go', 1]]]);
  });

  test('a provider with only tool calls stays visible', () => {
    const providers = new Function('PROVIDERS', 'pName', 'pColor', 'posNum',
      `${section('function parseProviders(', 'function parseTimeline(')} return parseProviders;`)({ codex: true }, String, String, Number);
    expect(providers([['codex', 0, 0, 0, 3, 0]])[0]?.tools).toBe(3);
  });

  test('a tool-only provider has zero token share in the portfolio and summary', async () => {
    const build = new Function('EMBED', 'ART', `${section('const esc =', 'const SELF_SERVE_PROMPT =')} return buildSlides;`)(true, {});
    const data = await count([file('rollout.jsonl', usage(100, 10)),
      file('transcript.jsonl', { type: 'PLANNER_RESPONSE', tool_calls: [{}] })]);
    const html = build(data).map((slide: { html: string }) => slide.html).join('');
    expect(html.includes('<div class="p-pct">0%</div>')).toBe(true);
    expect(html.includes('Antigravity 0%</b>')).toBe(true);
    expect(html.includes('Codex 100%</b>')).toBe(true);
  });

  test('a day with only tool calls counts toward the streak', async () => {
    const call = { ...item('function_call'), timestamp: '2026-06-14T12:00:00Z' };
    const data = (await count([file('chat.jsonl', call, { ...response('next'), timestamp: '2026-06-15T12:00:00Z' })]))!;
    expect([data.tools, data.days, data.streak]).toEqual([1, 2, 2]);
  });

  test('old forks drop the copied counters, but keep activity after the last one in the same second', async () => {
    const timed = (ms: number, row: object) => ({ timestamp: new Date(Date.UTC(2026, 5, 15, 2, 15, 24, ms)).toISOString(), ...row });
    const header = (n: number) => timed(84, meta({ forked_from_id: 'p', parent_thread_id: 'p', subagent_history_start_ordinal: n }));
    for (const fallback of [false, true]) {
      const counter = (ms: number, total: number, last: number) => {
        const amounts = (n: number) => ({ total_tokens: n, output_tokens: n / 10 });
        return timed(ms, fallback ? { type: 'token_usage_record', payload: {
          thread_token_usage: amounts(total), last_token_usage: amounts(last),
        } } : usage(total, total / 10, amounts(last)));
      };
      const a = file('old.jsonl', header(8), timed(86, event('old')), counter(86, 200, 200), timed(86, item('function_call')),
        counter(86, 300, 100), timed(120, event('new')), timed(130, item('function_call')), counter(10084, 330, 30));
      const b = file('copy.jsonl', header(5), timed(84, event('old')), counter(84, 480000, 14000),
        timed(84, item('function_call')), counter(84, 500000, 20000));
      expect(await count([b])).toBe(null);
      const data = (await count([a, b]))!;
      expect(data.providers).toEqual([['codex', 30, 1, 1, 1, 0]]);
      expect([data.out_tokens, data.shortest]).toEqual([3, 'new']);

      const fresh = file('modern.jsonl', timed(84, meta({ forked_from_id: 'p' })), timed(86, meta({ id: 'p' })),
        timed(120, response('fresh')), counter(1084, 80, 80));
      const base = file('ref.jsonl', timed(84, meta({ history_base: { thread_id: 'p' } })), timed(150, event('base')),
        counter(10084, 950, 350));
      const modern = (await count([fresh, base]))!;
      expect([modern.sessions, modern.messages, modern.tokens, modern.out_tokens]).toEqual([2, 2, 430, 43]);
      const boundary = file('boundary.jsonl', timed(84, item('reasoning')), timed(110, meta({ parent_thread_id: 'p' })),
        counter(1083, 1000, 20), timed(1083, event('again')), timed(1084, response('again')), counter(1084, 1100, 10));
      const d = (await count([boundary]))!;
      expect([d.messages, d.tokens]).toEqual([1, 100]);
    }
  });

  test('Codex counts async replies and matched card outputs once without the question', async () => {
    const reply = '<send_user_message_question_reply>[{"question":"Target?","answer":"blue"}]</send_user_message_question_reply>';
    const call = { type: 'response_item', payload: { type: 'function_call', name: 'request_user_input', call_id: 'q',
      arguments: JSON.stringify({ questions: [{ id: 'a', question: 'When?' }] }) } };
    const result = (call_id: string) => ({ type: 'response_item', payload: { type: 'function_call_output', call_id,
      output: JSON.stringify({ answers: { a: { answers: ['Soon', 'user_note: noon'] } } }) } });
    const d = (await count([file('cards.jsonl', event(reply), response(reply), call, result('other'), result('q'), result('q'))]))!;
    expect([d.messages, d.tools]).toEqual([2, 1]);
    expect(d.words).toEqual([['blue', 1], ['Soon', 1], ['noon', 1]]);

    const parent = file('main.jsonl', meta({ id: 'parent' }), call, result('q'));
    const fork = file('fork.jsonl', meta({ id: 'child', forked_from_id: 'parent' }), call, result('q'), event('next'));
    for (const logs of [[parent, fork], [fork, parent], [file('partial.jsonl', call), fork]]) {
      const combined = (await count(logs))!;
      expect([combined.messages, combined.tools]).toEqual([2, 1]);
      expect(combined.words.find(([word]) => word === 'Soon')).toEqual(['Soon', 1]);
    }
  });

  test('a copied primary counter still takes precedence over fallback usage and bad dates never imply a copy', async () => {
    const at = { timestamp: '2026-06-15T02:15:24.084Z' };
    const header = meta({ parent_thread_id: 'p' });
    const first = usage(100, 10, { total_tokens: 30, output_tokens: 3 });
    const fallback = { type: 'token_usage_record', payload: { thread_token_usage: { total_tokens: 200 } } };
    expect(await count([file('both.jsonl', { ...at, ...header }, { ...at, ...first }, fallback)])).toBe(null);
    const bad = (await count([file('bad.jsonl', { timestamp: 'invalid', ...header }, { timestamp: 'invalid', ...first })]))!;
    expect([bad.tokens, bad.out_tokens]).toEqual([30, 3]);
  });

  test('Antigravity avoids parsing large result bodies after planner calls but keeps token telemetry', async () => {
    let largeParses = 0;
    const read = new Function('JSON', `${reader} return droppedJsonlPayload;`)({
      parse(line: string) {
        if (line.length > 100_000) largeParses++;
        return JSON.parse(line);
      },
    }) as typeof count;
    const result = { type: 'GENERIC', source: 'MODEL', content: 'output\\n'.repeat(20_000) };
    const data = (await read([file('transcript.jsonl', { type: 'PLANNER_RESPONSE', tool_calls: [{}] },
      result, result, { ...result, output_tokens: 17 })]))!;
    expect([data.tools, data.tokens]).toEqual([1, 17]);
    expect(largeParses).toBe(1);
  });

  test('queued Claude prompts and Antigravity tool results match the app', async () => {
    const queued = (kind: string) => ({ type: 'attachment', uuid: kind, attachment: {
      type: 'queued_command', commandMode: 'prompt', origin: { kind }, prompt: [{ type: 'text', text: 'queued' }],
    } });
    const d = (await count([file('claude.jsonl', queued('human'), queued('human'), queued('agent')),
      file('transcript.jsonl', { type: 'GENERIC', source: 'MODEL' }, { type: 'GENERIC', source: 'OTHER' },
        { type: 'PLANNER_RESPONSE', output_tokens: 10, tool_calls: [{}] })]))!;
    expect(d.providers).toEqual([['antigravity', 10, 0, 0, 1, 0], ['claude', 0, 1, 1, 0, 0]]);
    expect(d.shortest).toBe('queued');
    const old = (await count([file('transcript.jsonl', { type: 'GENERIC', source: 'MODEL' }, { type: 'GENERIC', source: 'OTHER' })]))!;
    expect(old.tools).toBe(1);
  });

  test('Codex counts the session, user response, actual output and call without its result', async () => {
    const data = (await count([file('rollout.jsonl', meta({ id: 'session' }), response('fix bug'),
      item('function_call'), item('function_call_output'), usage(1000, 5))]))!;
    expect(data.providers).toEqual([['codex', 1000, 1, 1, 1, 0]]);
    expect([data.sessions, data.messages, data.tools, data.out_tokens]).toEqual([1, 1, 1, 5]);
    expect(data.shortest).toBe('fix bug');
  });

  test('only adjacent, unpaired Codex user rows in opposite forms mirror each other', async () => {
    const r = response('repeat'), e = event('repeat');
    for (const [forms, turns] of [['re', 1], ['er', 1], ['rr', 2], ['ee', 2], ['ree', 2], ['err', 2], ['rer', 2], ['ere', 2], ['rere', 2], ['reer', 2]] as const) {
      const data = (await count([file('old.jsonl', ...[...forms].map(f => f === 'r' ? r : e))]))!;
      expect([data.sessions, data.messages, data.longest]).toEqual([1, turns, turns]);
    }
    const data = (await count([file('old.jsonl', r, item('function_call'), e, event('different'), r)]))!;
    expect(data.messages).toBe(3);
    const reply = { type: 'response_item', payload: { type: 'message', role: 'assistant' } }, said = { type: 'event_msg', payload: { type: 'agent_message' } };
    for (const [between, turns] of [[reply, 2], [said, 2], [item('reasoning'), 1], [response('<environment_context>x</environment_context>'), 1]] as const) {
      expect((await count([file('old.jsonl', r, between, e)]))!.messages).toBe(turns);
    }
    const literal = (await count([file('literal.jsonl', response('tool_result'), event('GENERIC'))]))!;
    expect(literal.messages).toBe(2);
  });

  test('only non-null markers in the first Codex header subtract inherited totals and output', async () => {
    const first = usage(300000, 30000, { total_tokens: 50000, output_tokens: 5000 });
    const next = usage(360000, 38000);
    for (const marker of [{ history_base: {} }, { forked_from_id: 'a' }, { parent_thread_id: 'b' }, { subagent_history_start_ordinal: 0 }]) {
      const data = (await count([file('fork.jsonl', meta(marker), first, first, next)]))!;
      expect([data.tokens, data.out_tokens]).toEqual([110000, 13000]);
    }
    const unknown = (await count([file('fork.jsonl', meta({ forked_from_id: 'a' }), usage(300000, 30000), next)]))!;
    expect([unknown.tokens, unknown.out_tokens]).toEqual([360000, 38000]);
    const full = (await count([file('main.jsonl', meta({ id: 'main', history_base: null }), meta({ id: 'other', history_base: {} }), first, next)]))!;
    expect([full.sessions, full.tokens, full.out_tokens]).toEqual([1, 360000, 38000]);
    const parts = (await count([file('one.jsonl', meta({ id: 'chat' }), response('first')),
      file('two.jsonl', meta({ id: 'chat' }), meta({ id: 'other' }), response('second'))]))!;
    expect([parts.sessions, parts.messages, parts.longest]).toEqual([1, 2, 2]);
  });

  test('calls that a fork repeats and blocks that Codex inserts itself do not count', async () => {
    const call = { type: 'response_item', payload: { type: 'function_call', call_id: 'call' } };
    const skill = response('<skill>\n<name>nocap</name>\nUse the CLI.\n</skill>');
    const data = (await count([file('a.jsonl', meta({ id: 'a' }), response('hello'), skill, call),
      file('b.jsonl', meta({ id: 'b', forked_from_id: 'a' }), call, response('go on'))]))!;
    expect(data.providers).toEqual([['codex', 0, 2, 2, 1, 0]]);
    expect(data.words).toEqual([['hello', 1], ['go', 1], ['on', 1]]);
  });

  test('Codex automation counts only tokens and the five exact call types', async () => {
    const calls = ['custom_tool_call', 'function_call', 'local_shell_call', 'web_search_call', 'mcp_tool_call'];
    for (const header of [{ source: 'exec' }, { source: 'SubAgent' }, { source: { subagent: {} } }, { originator: 'codex_exec' }, { thread_source: 'subagent' }]) {
      const data = (await count([file('worker.jsonl', meta(header), response('hidden'), event('hidden'), usage(100, 7),
        ...calls.map(item), ...calls.map(c => item(c + '_output')), item('other_tool_call'))]))!;
      expect(data.providers).toEqual([['codex', 100, 0, 0, 5, 0]]);
      expect([data.out_tokens, data.longest]).toEqual([7, 0]);
    }
  });

  test('Claude uses the largest answer revision and unique tool and user ids across files', async () => {
    const user = { type: 'user', sessionId: 'chat', uuid: 'u', message: { content: 'hello' } };
    const answer = (output_tokens: number) => ({ type: 'assistant', sessionId: 'chat', message: {
      id: 'answer', model: 'claude', content: [{ type: 'tool_use', id: 'call' }],
      usage: { input_tokens: 1000, output_tokens, cache_read_input_tokens: 5000, cache_creation_input_tokens: 20 },
    } });
    const data = (await count([file('one.jsonl', user, answer(200)), file('two.jsonl', user, answer(500),
      { ...user, uuid: 'c', isCompactSummary: true }, { ...user, uuid: 'm', isMeta: true }, { ...user, uuid: 's', isSidechain: true })]))!;
    expect(data.providers).toEqual([['claude', 6520, 1, 1, 1, 0]]);
    expect([data.tokens, data.out_tokens, data.longest]).toEqual([6520, 500, 1]);
    expect(data.models).toEqual([['claude', 6520]]);
    expect(data.words).toEqual([['hello', 1]]);
  });

  test('Claude UUID filenames override sessionId and subagents contribute usage without chats', async () => {
    const user = { type: 'user', sessionId: 'shared', message: { content: 'hello' } };
    const answer = { type: 'assistant', message: { usage: { output_tokens: 7 } } };
    const nested = { ...file('agent.jsonl', user, answer), webkitRelativePath: 'chat/subagents/agent.jsonl' };
    const data = (await count([file('12345678-abcd-4123-8123-123456789abc.jsonl', user), file('main.jsonl', user),
      nested, file('side.jsonl', { ...user, isSidechain: true }, { ...answer, isSidechain: true })]))!;
    expect(data.providers).toEqual([['claude', 14, 2, 2, 0, 0]]);
  });

  test('injected rows do not count and Antigravity needs a human message for a chat', async () => {
    const ignored = ['# AGENTS.md instructions for /repo', '[Request interrupted by user]', 'Base directory for this skill: /repo',
      'The following is a <SYSTEM_MESSAGE>status</SYSTEM_MESSAGE>'];
    expect(await count([file('ignored.jsonl', ...ignored.map(event))])).toBe(null);
    const input = (content: string) => ({ type: 'USER_INPUT', source: 'USER_EXPLICIT', content });
    const data = (await count([file('agent.jsonl', ...ignored.map(input), { type: 'PLANNER_RESPONSE', output_tokens: 20 }),
      file('main.jsonl', input('hello'))]))!;
    expect(data.providers).toEqual([['antigravity', 20, 1, 1, 0, 0]]);
    expect(data.longest).toBe(1);
    const same = (await count([file('transcript.jsonl', input('one'), input('two')), file('transcript.jsonl', input('three'))]))!;
    expect([same.sessions, same.messages, same.longest]).toEqual([2, 3, 2]);
  });
});
