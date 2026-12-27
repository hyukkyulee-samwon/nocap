import { createElement, type ComponentProps } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import type { CliSession, HarnessThreadSummary, ModelOption, ProviderCapabilities, ProviderKind } from './types';
import ProviderControlsBar from './components/studio/ProviderControlsBar';
import { countChats, OrcaHerdrSidebar, type ChatRow, type OrcaHerdrSidebarProps } from './components/studio/SessionTree';

interface BunMatchers { toBe(expected: unknown): void; toEqual(expected: unknown): void; }
interface BunTestApi { describe(name: string, fn: () => void): void; test: (name: string, fn: () => void) => void; expect(actual: unknown): BunMatchers; }
// A dynamic specifier keeps `tsc -b` green without `@types/bun`.
const bunTestModuleId: string = 'bun:test';
const { describe, expect, test } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

const DAY = 86_400_000;
const noop = () => {};
const count = (text: string, part: string) => text.split(part).length - 1;

const row = (key: string, ageMs: number, extra: Partial<ChatRow> = {}): ChatRow => {
  const time = Date.now() - ageMs;
  return { key, provider: 'claude', title: key, project: 'app', cwd: '/work/app', updatedAt: new Date(time).toISOString(), time, state: 'idle', approvals: 0, ...extra };
};
const sidebar = (rows: ChatRow[], props: Partial<OrcaHerdrSidebarProps> = {}) => renderToStaticMarkup(createElement(OrcaHerdrSidebar, {
  rows, ko: false, privacy: false, isSelected: () => false, onOpen: noop, onOpenNative: noop, onNewChat: noop, ...props,
}));

describe('CLI relay icons', () => {
  const visit = (provider: ProviderKind, id: string): CliSession => ({ provider, native_resume_id: id, settings: { provider } });
  const thread: HarnessThreadSummary = {
    thread_id: 't1', provider: 'claude', title: 'Relayed', status: 'idle', settings: { provider: 'claude' }, pending_approval_count: 0, epoch: 'e', last_seq: 0,
    updated_at: '2026-01-01T00:00:00Z', remote_shared: false, cli_sessions: [visit('codex', 'c1'), visit('antigravity', 'a1'), visit('codex', 'c2')],
  };

  test('a CLI visited twice shows once, at its last visit', () => {
    const [, label, icons] = /<span role="img" aria-label="CLI switch: ([^"]*)"[^>]*>(.*?)<\/span>/.exec(sidebar([row('live:t1', 0, { thread, state: 'live' })])) ?? [];
    expect(label).toBe('Codex → Claude (earlier: Antigravity)');
    expect(Array.from((icons ?? '').matchAll(/<svg[^>]*aria-label="([^"]*)"/g), m => m[1])).toEqual(['Antigravity', 'OpenAI Codex']);
  });

  test('a search-only archive link does not subtract the live chat from the landing page', () => {
    const live = { ...thread, cli_sessions: [], native_resume_id: 'older' };
    const links = new Map([['claude:older', live]]);
    expect(countChats([], links, [live]).claude).toBe(1);
  });
});

describe('the chat in the split pane stays visible', () => {
  const recent = Array.from({ length: 8 }, (_, i) => row(`recent-${i}`, (i + 1) * 60_000)), rows = [...recent, row('old', 20 * DAY)];
  const shows = (html: string, title: string) => html.includes(`>${title}</span>`);

  test('without a split, old and overflowing chats are folded away', () => {
    const html = sidebar(rows);
    expect([shows(html, 'recent-0'), shows(html, 'recent-7'), shows(html, 'old')]).toEqual([true, false, false]);
  });
  test('a 20-day-old split chat is shown from the archive', () => {
    const html = sidebar(rows, { isSplit: r => r.key === 'old' });
    expect(shows(html, 'old')).toBe(true);
    expect(count(html, 'aria-label="Open in split pane"')).toBe(1);
  });
  test('a split chat past the row limit is shown', () => {
    expect(shows(sidebar(rows, { isSplit: r => r.key === 'recent-7' }), 'recent-7')).toBe(true);
  });
  test('no "Show more" when both panes already reveal every row', () => {
    const html = sidebar(rows, { isSelected: r => r.key === 'recent-6', isSplit: r => r.key === 'recent-7' });
    expect([shows(html, 'recent-6'), shows(html, 'recent-7'), count(html, 'Show more')]).toEqual([true, true, 0]);
  });
});

describe('model picker', () => {
  const model = (id: string, display_name: string, is_default = false): ModelOption => ({ id, display_name, supported_efforts: [], service_tiers: [], is_default });
  const cap: ProviderCapabilities = {
    provider: 'claude', available: true, surface: 'claude_stream_json', supports_streaming: true, supports_steer: true, supports_interrupt: true, supports_approvals: true,
    supports_live_settings: true, models: [model('opus', 'Opus 5.6', true), model('sonnet', 'Sonnet 5.6')], permission_modes: [], approval_policies: [], sandbox_modes: [],
    slash_commands: [], observed_at: '2026-01-01T00:00:00Z',
  };
  const picker = (props: Partial<ComponentProps<typeof ProviderControlsBar>> = {}) => renderToStaticMarkup(createElement(ProviderControlsBar, { settings: { provider: 'claude' }, cap, ko: false, onChange: noop, ...props }));

  test('the default and the same model pinned read differently', () => {
    const html = picker();
    expect(count(html, '>Opus 5.6</option>')).toBe(1);
    expect(count(html, '>Opus 5.6 (default)</option>')).toBe(1);
  });
  test('a pinned model that is running is not called the default', () => {
    const html = picker({ settings: { provider: 'claude', model: 'sonnet' }, runningModel: 'claude-sonnet-5-6' });
    expect(count(html, '>Sonnet 5.6</option>')).toBe(1);
    expect(count(html, '>Sonnet 5.6 (default)</option>')).toBe(0);
    expect(count(html, '>Opus 5.6 (default)</option>')).toBe(1);
  });
});
