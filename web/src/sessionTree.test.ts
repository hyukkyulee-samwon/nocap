import { createElement, type ComponentProps } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import type { CliSession, HarnessThreadSummary, ModelOption, ProviderCapabilities, ProviderKind, SessionSummary } from './types';
import ProviderControlsBar from './components/studio/ProviderControlsBar';
import {
  countChats,
  markRowsSeen,
  OrcaHerdrSidebar,
  reconcileSeenState,
  rowIdentityKeys,
  rowStamp,
  type ChatRow,
  type OrcaHerdrSidebarProps,
} from './components/studio/SessionTree';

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

  test('a detached cli_session renders a Branched pill and keeps both chats counted', () => {
    const branched: HarnessThreadSummary = {
      ...thread,
      thread_id: 't-branched',
      cli_sessions: [{ provider: 'antigravity', settings: { provider: 'antigravity' }, detached: true }],
    };
    const html = sidebar([row('live:t-branched', 0, { thread: branched, state: 'live' })]);
    expect(html.includes('>Branched</span>')).toBe(true);
    expect(html.includes('aria-label="CLI switch:')).toBe(false);
    const agySession = { provider: 'antigravity', id: 'ag-1', resume_id: 'ag-1', status: 'recent', updated_at: '2026-12-30T11:50:00Z' } as SessionSummary;
    expect(countChats([agySession], new Map(), [branched])).toEqual({ all: 2, antigravity: 1, claude: 1, codex: 0 });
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

describe('persistent unread tracker & Inbox triage', () => {
  const HOUR = 3_600_000;
  const NOW = Date.parse('2026-06-15T12:00:00Z');
  const makeSession = (provider: ProviderKind, id: string, time: number, message_count = 4, revision = 100): SessionSummary => ({
    id,
    resume_id: id,
    provider,
    provider_name: provider,
    title: id,
    project: 'app',
    cwd: '/work/app',
    last_user_message: 'hi',
    last_assistant_message: 'done',
    updated_at: new Date(time).toISOString(),
    revision,
    status: 'idle',
    message_count,
    model: null,
    native_app: provider,
  });
  const rowAt = (key: string, time: number, extra: Partial<ChatRow> = {}): ChatRow => ({
    key,
    provider: 'claude',
    title: key,
    project: 'app',
    cwd: '/work/app',
    updatedAt: new Date(time).toISOString(),
    time,
    state: 'idle',
    approvals: 0,
    ...extra,
  });
  const inboxMarkup = (html: string) => /<section aria-label="Inbox"[^>]*>([\s\S]*?)<\/section>/.exec(html)?.[1] ?? '';

  test('first-boot bootstrap waits for non-empty rows, keeps up to 8 recent (<12h) unseen chats unread, and marks visible and >12h historical chats seen', () => {
    const emptyBoot = reconcileSeenState(null, [], new Set(), new Set(), true, NOW);
    expect(emptyBoot.state.initializedAt).toBe(0);
    expect([...emptyBoot.unreadKeys]).toEqual([]);

    const openRow = rowAt('claude:open', NOW - 2 * 60_000, { session: makeSession('claude', 'open', NOW - 2 * 60_000) });
    const recentRows = Array.from({ length: 9 }, (_, i) => {
      const t = NOW - (i + 1) * 30 * 60_000; // 30m .. 4.5h ago (<12h)
      return rowAt(`agy:r${i}`, t, { provider: 'antigravity', session: makeSession('antigravity', `r${i}`, t) });
    });
    const oldRows = [
      rowAt('codex:old-13h', NOW - 13 * HOUR, { provider: 'codex', session: makeSession('codex', 'old-13h', NOW - 13 * HOUR) }),
      rowAt('claude:old-5d', NOW - 5 * DAY, { session: makeSession('claude', 'old-5d', NOW - 5 * DAY) }),
    ];

    const boot = reconcileSeenState(emptyBoot.state, [openRow, ...recentRows, ...oldRows], new Set(['claude:open']), new Set(), true, NOW);
    expect(boot.state.initializedAt).toBe(NOW);
    // Open visible row is marked seen; first 8 recent non-visible rows stay unread; 9th recent + >12h old rows are seeded into seen.
    expect([...boot.unreadKeys]).toEqual(recentRows.slice(0, 8).map(r => r.key));
    expect(boot.unreadKeys.has('claude:open')).toBe(false);
    expect(boot.unreadKeys.has('agy:r8')).toBe(false);
    expect(boot.unreadKeys.has('codex:old-13h')).toBe(false);
    expect(boot.unreadKeys.has('claude:old-5d')).toBe(false);
  });

  test('external Antigravity/Claude/Codex session transitioning running -> idle while not visible turns unread (done) and enters Inbox', () => {
    const t0 = NOW - 5 * 60_000;
    const open = rowAt('codex:open', t0, { provider: 'codex', session: makeSession('codex', 'open', t0) });
    const agyRunning = rowAt('antigravity:ext-1', t0, {
      provider: 'antigravity',
      title: 'AGY Feature Build',
      state: 'running',
      session: { ...makeSession('antigravity', 'ext-1', t0), status: 'active' },
    });

    // Seed initial seen state where open is visible and agyRunning is actively running.
    const step1 = reconcileSeenState({ initializedAt: t0, seen: { 'codex:open': rowStamp(open), 'antigravity:ext-1': rowStamp(agyRunning) } }, [open, agyRunning], new Set(['codex:open']), new Set(), true, t0);
    expect([...step1.nextBusyKeys]).toEqual(['antigravity:ext-1']);
    expect(step1.unreadKeys.has('antigravity:ext-1')).toBe(false);

    // Finish running -> idle WITHOUT updated_at jumping by >1s while user is still viewing codex:open.
    const agyFinished: ChatRow = {
      ...agyRunning,
      state: 'idle',
      session: { ...agyRunning.session!, status: 'idle' },
    };
    const step2 = reconcileSeenState(step1.state, [open, agyFinished], new Set(['codex:open']), step1.nextBusyKeys, true, t0 + 400);
    expect([...step2.nextBusyKeys]).toEqual([]);
    expect(step2.unreadKeys.has('antigravity:ext-1')).toBe(true);

    const html = sidebar([open, agyFinished], {
      unreadDoneIds: step2.unreadKeys,
      isSelected: r => r.key === 'codex:open',
      onMarkRead: noop,
      onMarkAllRead: noop,
    });
    const inbox = inboxMarkup(html);
    expect(inbox.includes('>AGY Feature Build</span>')).toBe(true);
    expect(inbox.includes('data-status="done"')).toBe(true);
    expect(inbox.includes('aria-label="Unread"')).toBe(true);
    expect(inbox.includes('font-medium text-[var(--ink)]">AGY Feature Build</span>')).toBe(true);
    expect(inbox.includes('aria-label="Mark as read"')).toBe(true);
    expect(inbox.includes('aria-label="Open in Antigravity"')).toBe(true);
  });

  test('new reply (updated_at or message_count) on an already-seen chat re-marks it unread until viewed, while server revision bumps do not', () => {
    const t0 = NOW - 10 * 60_000;
    const baseSess = makeSession('claude', 'chat-1', t0, 4, 100);
    const seenRow = rowAt('claude:chat-1', t0, { title: 'Claude Audit', session: baseSess });
    const init = reconcileSeenState({ initializedAt: t0, seen: {} }, [seenRow], new Set(['claude:chat-1']), new Set(), true, t0);
    expect(init.unreadKeys.has('claude:chat-1')).toBe(false);

    // Simulated server restart bumping SessionSummary.revision must NOT mark an unchanged chat unread.
    const serverRestartedRow = rowAt('claude:chat-1', t0, {
      title: 'Claude Audit',
      session: { ...baseSess, revision: 999_999_999 },
    });
    const afterRestart = reconcileSeenState(init.state, [serverRestartedRow], new Set(), new Set(), true, t0 + 5_000);
    expect(afterRestart.unreadKeys.has('claude:chat-1')).toBe(false);

    // New reply advancing message_count within the same second marks it unread and puts it back in Inbox.
    const sameSecReplyRow = rowAt('claude:chat-1', t0 + 300, {
      title: 'Claude Audit',
      session: { ...baseSess, updated_at: new Date(t0 + 300).toISOString(), message_count: 6 },
    });
    const afterMsgBump = reconcileSeenState(afterRestart.state, [sameSecReplyRow], new Set(), new Set(), true, t0 + 5_300);
    expect(afterMsgBump.unreadKeys.has('claude:chat-1')).toBe(true);
    expect(inboxMarkup(sidebar([sameSecReplyRow], { unreadDoneIds: afterMsgBump.unreadKeys })).includes('>Claude Audit</span>')).toBe(true);

    // Viewing the chat while document is hidden keeps it unread; bringing document visible clears it.
    const whileHidden = reconcileSeenState(afterMsgBump.state, [sameSecReplyRow], new Set(['claude:chat-1']), new Set(), false, t0 + 6_000);
    expect(whileHidden.unreadKeys.has('claude:chat-1')).toBe(true);
    const afterViewed = reconcileSeenState(whileHidden.state, [sameSecReplyRow], new Set(['claude:chat-1']), new Set(), true, t0 + 6_500);
    expect(afterViewed.unreadKeys.has('claude:chat-1')).toBe(false);
    expect(inboxMarkup(sidebar([sameSecReplyRow], { unreadDoneIds: afterViewed.unreadKeys }))).toBe('');

    // Subsequent updated_at advance (>1s) re-marks it unread again.
    const laterReplyRow = rowAt('claude:chat-1', t0 + 10_000, {
      title: 'Claude Audit',
      session: { ...baseSess, updated_at: new Date(t0 + 10_000).toISOString(), message_count: 6 },
    });
    const afterTimeBump = reconcileSeenState(afterViewed.state, [laterReplyRow], new Set(), new Set(), true, t0 + 10_000);
    expect(afterTimeBump.unreadKeys.has('claude:chat-1')).toBe(true);
  });

  test('markRowsSeen, Mark all read, provider Inbox filter, and Inbox triage priority (needs_you -> done -> working)', () => {
    const t0 = NOW - 60_000;
    const thread: HarnessThreadSummary = {
      thread_id: 'th-1',
      provider: 'codex',
      title: 'Codex Linked',
      status: 'idle',
      settings: { provider: 'codex' },
      pending_approval_count: 0,
      epoch: 'e1',
      last_seq: 3,
      last_completed_seq: 2,
      updated_at: new Date(t0).toISOString(),
      remote_shared: false,
    };
    const unreadCodex = rowAt('codex:s1', t0, {
      provider: 'codex',
      title: 'Codex Done',
      session: makeSession('codex', 's1', t0, 2),
      thread,
    });
    const unreadAgy = rowAt('antigravity:a1', t0 - 10_000, {
      provider: 'antigravity',
      title: 'AGY Done',
      session: makeSession('antigravity', 'a1', t0 - 10_000, 2),
    });
    const workingClaude = rowAt('claude:w1', t0 + 10_000, {
      provider: 'claude',
      title: 'Claude Working',
      state: 'running',
    });
    const approvalClaude = rowAt('claude:ap1', t0 - 20_000, {
      provider: 'claude',
      title: 'Claude Approval',
      state: 'approval',
      approvals: 1,
    });

    expect(rowIdentityKeys(unreadCodex)).toEqual(['codex:s1', 'live:th-1', 'th-1']);

    const initial = reconcileSeenState(
      { initializedAt: t0 - HOUR, seen: {}, completedUnseen: { 'codex:s1': t0, 'antigravity:a1': t0 } },
      [workingClaude, unreadCodex, unreadAgy, approvalClaude],
      new Set(),
      new Set(),
      true,
      t0,
    );
    expect([...initial.unreadKeys]).toEqual(['codex:s1', 'antigravity:a1']);

    // Verify Inbox renders Mark all read button and orders needs_you -> done -> working.
    const allHtml = sidebar([workingClaude, unreadCodex, unreadAgy, approvalClaude], {
      unreadDoneIds: initial.unreadKeys,
      onMarkAllRead: noop,
    });
    const inboxAll = inboxMarkup(allHtml);
    expect(inboxAll.includes('>Mark all read</span>')).toBe(true);
    const posNeedsYou = inboxAll.indexOf('>Claude Approval</span>');
    const posDone = inboxAll.indexOf('>Codex Done</span>');
    const posWorking = inboxAll.indexOf('>Claude Working</span>');
    expect(posNeedsYou >= 0 && posNeedsYou < posDone && posDone < posWorking).toBe(true);

    // Provider filter scopes Inbox items consistently with projects.
    const agyInbox = inboxMarkup(sidebar([workingClaude, unreadCodex, unreadAgy, approvalClaude], {
      unreadDoneIds: initial.unreadKeys,
      filter: 'antigravity',
      onMarkAllRead: noop,
    }));
    expect([agyInbox.includes('>AGY Done</span>'), agyInbox.includes('>Codex Done</span>'), agyInbox.includes('>Claude Approval</span>')]).toEqual([true, false, false]);

    // markRowsSeen clears unread state across all identity keys and removes done rows from Inbox.
    const marked = markRowsSeen(initial.state, [unreadCodex, unreadAgy], t0 + 1_000);
    expect(marked.completedUnseen).toBe(undefined);
    const afterMarkAll = reconcileSeenState(marked, [workingClaude, unreadCodex, unreadAgy, approvalClaude], new Set(), new Set(), true, t0 + 1_000);
    expect([...afterMarkAll.unreadKeys]).toEqual([]);

    const clearedInbox = inboxMarkup(sidebar([workingClaude, unreadCodex, unreadAgy, approvalClaude], {
      unreadDoneIds: afterMarkAll.unreadKeys,
      onMarkAllRead: noop,
    }));
    expect(clearedInbox.includes('>Mark all read</span>')).toBe(false);
    expect(clearedInbox.includes('>Codex Done</span>')).toBe(false);
    expect(clearedInbox.includes('>AGY Done</span>')).toBe(false);
    expect([clearedInbox.includes('>Claude Approval</span>'), clearedInbox.includes('>Claude Working</span>')]).toEqual([true, true]);

    // Pruning keeps the 600 highest-time entries once seen exceeds 650 keys.
    const bloatedSeen = Object.fromEntries(Array.from({ length: 660 }, (_, i) => [`k:${i}`, { time: i + 1, seq: 0, msgCount: 1 }]));
    const pruned = reconcileSeenState({ initializedAt: t0, seen: bloatedSeen }, [], new Set(), new Set(), true, t0);
    expect(Object.keys(pruned.state.seen).length).toBe(600);
    expect(Boolean(pruned.state.seen['k:659'])).toBe(true);
    expect(Boolean(pruned.state.seen['k:59'])).toBe(false);
  });
});

describe('session list views', () => {
  const rows = [
    row('quiet', 40_000),
    row('finished', 10_000, { provider: 'codex', cwd: '/repo/tools', project: 'tools' }),
    row('busy', 20_000, { state: 'running' }),
    row('blocked', 30_000, { state: 'approval', approvals: 1 }),
  ];
  const unreadDoneIds = new Set(['finished']);
  const titles = (html: string) => Array.from(html.matchAll(/>(quiet|finished|busy|blocked)<\/span>/g), m => m[1]);

  test('status shows every chat once in priority order with scoped read actions', () => {
    const props = { view: 'status' as const, unreadDoneIds, onMarkAllRead: noop };
    const html = sidebar(rows, props);
    expect(titles(html)).toEqual(['blocked', 'busy', 'finished', 'quiet']);
    expect(count(html, 'aria-label="Mark all read"')).toBe(1);
    expect(html.includes('aria-label="Inbox"')).toBe(false);
    const filtered = sidebar(rows, { ...props, filter: 'claude' });
    expect(titles(filtered)).toEqual(['blocked', 'busy', 'quiet']);
    expect(filtered.includes('Mark all read')).toBe(false);
    expect(filtered.includes('aria-label="Unread"')).toBe(false);
  });

  test('recent sorts across projects even when search ranked the input differently', () => {
    const html = sidebar(rows, { view: 'recent', searching: true, unreadDoneIds });
    expect(titles(html)).toEqual(['finished', 'busy', 'blocked', 'quiet']);
    expect(html.includes('>tools</span>')).toBe(true);
    expect(rows[0].key).toBe('quiet');
  });

  test('status and recent keep both open panes visible in a long private list', () => {
    const many = Array.from({ length: 500 }, (_, i) => row(String(i), i * 1000, { cwd: '/hidden/secret', project: 'secret' }));
    for (const view of ['recent', 'status'] as const) {
      const html = sidebar(many, { view, privacy: true, isSelected: r => r.key === '499', isSplit: r => r.key === '498' });
      expect(html.includes('secret')).toBe(false);
      expect(count(html, 'aria-current="true"')).toBe(1);
      expect(count(html, 'data-split="true"')).toBe(1);
      expect(count(html, '<li ')).toBe(32);
      expect(html.includes('Show more')).toBe(true);
    }
  });
});

describe('header session reveal', () => {
  test('targets the project row instead of its sticky inbox duplicate and distinguishes split panes', () => {
    const chats = [row('main', 0, { state: 'running' }), row('other', 0, { state: 'approval', approvals: 1 })];
    const html = sidebar(chats, { isSelected: r => r.key === 'main', isSplit: r => r.key === 'other' });
    expect(count(html, 'data-session-pane="a"')).toBe(1);
    expect(count(html, 'data-session-pane="b"')).toBe(1);
    expect(html.split('aria-label="Projects"')[0].includes('data-session-pane')).toBe(false);
  });

  test('a selected archived chat stays reachable in every view beyond the default page', () => {
    const chats = Array.from({ length: 51 }, (_, i) => row(String(i), i * DAY));
    for (const view of ['projects', 'status', 'recent'] as const) {
      const html = sidebar(chats, { view, isSelected: r => r.key === '50' });
      expect(count(html, 'data-session-pane="a"')).toBe(1);
    }
  });
});

import { localSearchFields, readSearchScope } from './sessionSearch';
describe('session search scope', () => {
  const entry = { title: 'Release', project: 'demo', cwd: '/dev/demo', last_user_message: 'Canary', last_assistant_message: 'Success' };
  test('starts with metadata only and remembers a valid choice', () => {
    for (const key of [null, '', 'obsolete', 'constructor']) {
      expect(localSearchFields(readSearchScope(key), entry)).toEqual(['Release', 'demo', '/dev/demo']);
    }
    expect(readSearchScope('user')).toBe('user');
  });
  test('isolates projects, titles, prompts and replies while waiting for archive matches', () => {
    expect(localSearchFields('project', entry)).toEqual(['demo', '/dev/demo']);
    expect(localSearchFields('title', entry)).toEqual(['Release']);
    expect(localSearchFields('user', entry)).toEqual(['Canary']);
    expect(localSearchFields('assistant', entry)).toEqual(['Success']);
    expect(localSearchFields('all', entry)).toEqual(['Release', 'demo', '/dev/demo', 'Canary', 'Success']);
  });
});
