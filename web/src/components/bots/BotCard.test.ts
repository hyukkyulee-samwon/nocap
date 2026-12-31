import * as React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { gateResultLabel } from '../../botsI18n';
import { BotCard, botMeterRemaining, dryRunCandidate } from './BotCard';
import { botIntervalSlots, simpleBotClock, formatScheduleSummary, defaultBotSchedule, defaultQuotaGatePolicy, type BotView, type DryRunResponse, type GateCandidateEval } from './botsTypes';

interface BunTestApi {
  test(name: string, fn: () => void): void;
  expect(actual: unknown): { toEqual(expected: unknown): void };
  spyOn(obj: typeof React, key: 'useSyncExternalStore'): {
    mockImplementation(fn: typeof React.useSyncExternalStore): { mockRestore(): void };
  };
}
const bunTestModuleId: string = 'bun:test';
const { test, expect, spyOn } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

const first = { account_id: 'other', label: 'Other', remaining_pct: 55, deny_reason: 'unknown_quota' } as GateCandidateEval;
const depleted = { account_id: 'id', label: 'Gate account', remaining_pct: 0, deny_reason: 'quota_depleted_or_banked_trap' } as GateCandidateEval;
const denied: DryRunResponse = {
  admitted: false, deny_reason: depleted.deny_reason, candidates: [first, depleted], evaluated_at: new Date().toISOString(), next_scheduled_runs: [],
};

test('denied snapshot prefers the selection, then the matching denial, then the first candidate', () => {
  expect(dryRunCandidate({ ...denied, selected_account_id: 'other' })).toEqual(first);
  expect(dryRunCandidate(denied)).toEqual(depleted);
  expect(dryRunCandidate({ ...denied, deny_reason: 'already_running' })).toEqual(first);
  expect(dryRunCandidate({ ...denied, candidates: [] })).toEqual(undefined);
  const pass = { ...first, admitted: true, deny_reason: null };
  expect(dryRunCandidate({ ...denied, admitted: true, candidates: [depleted, pass] })).toEqual(pass);
  // Schedule-level holds (e.g. outside_active_hours) show the admitted surplus account rather than an unrelated rejected first row.
  expect(dryRunCandidate({ ...denied, deny_reason: 'outside_active_hours', candidates: [depleted, pass] })).toEqual(pass);
});

const meter = (label: string, remaining_percent: number) => ({ label, id: label, remaining_percent,
  window_seconds: label.includes('5h') ? 18000 : 604800, used_percent: 100 - remaining_percent, resets_at: null, extra_note: null });
test('the reserve meter follows the pinned model on the new login', () => {
  const acc = { id: 'id', provider: 'claude' as const, source: 'o_auth' as const, label: 'Active', enabled: true, weeklyOnly: false,
    windows: [meter('Weekly', 80), meter('Sonnet Weekly', 0)] };
  expect(botMeterRemaining(acc, 'claude-sonnet-4')).toEqual(0);
  expect(botMeterRemaining(acc, 'opus')).toEqual(80);
  expect(botMeterRemaining({ ...acc, provider: 'codex', windows: [meter('Weekly', 80), meter('Spark 5h', 40), meter('Spark Weekly', 60)] }, 'gpt-codex-spark')).toEqual(60);
});

test('the live gauge stays at 90% while the denied snapshot shows the masked gate account and 0%', () => {
  const bot = {
    spec: { name: 'Bot', cwd: '.', provider: 'claude', model: 'opus', enabled: true, permission_mode: 'read_only',
      schedule: defaultBotSchedule(), gate: defaultQuotaGatePolicy() },
    status: 'idle', spend_today_usd: 0, runs_today: 0,
  } as BotView;
  const noop = () => {};
  const render = (privacy: boolean, dryRunResult = denied) => renderToStaticMarkup(React.createElement(BotCard, {
    bot, index: 0, lang: 'en', privacy, presentationMode: false, dryRunResult,
    accounts: [{ id: 'id', label: 'Live account', provider: 'claude', source: 'o_auth', enabled: true, weeklyOnly: false, windows: [meter('Weekly', 90)] }],
    onDryRun: noop, onRunNow: noop, onOpenRuns: noop, onEdit: noop, onToggleEnabled: noop, onDelete: noop, onOpenNeedsYou: noop,
  }));
  // Supply the server snapshot for the card's relative-time clock.
  const original = React.useSyncExternalStore;
  const clock = spyOn(React, 'useSyncExternalStore').mockImplementation((subscribe, read, server = read) => original(subscribe, read, server));
  try {
    expect(/>90%<.*BLOCKED BY GATE.*Gate account.*REM 0%</.test(render(false))).toEqual(true);
    expect(render(true).includes('Gate account')).toEqual(false);
    const low5h = { ...depleted, remaining_pct: 90, session_5h_remaining_pct: 3, deny_reason: 'session_5h_headroom_low' as const };
    expect(/Gate account.*>5H 3%</.test(render(false, { ...denied, deny_reason: low5h.deny_reason, candidates: [low5h] }))).toEqual(true);
    const stale = { ...denied, deny_reason: 'stale_quota' as const };
    expect(render(false, stale).includes('QUOTA RECHECK BEFORE RUN')).toEqual(true);
    expect(gateResultLabel(stale, 'ko')).toEqual('실행 전 쿼터 재확인');

    const failedBot = { ...bot, status: 'error' as const, last_error: 'CLI failed (exit 2): bad flag' };
    const renderErr = (privacy: boolean) => renderToStaticMarkup(React.createElement(BotCard, {
      bot: failedBot, index: 0, lang: 'ko', privacy, presentationMode: false, dryRunResult: null,
      accounts: [], onDryRun: noop, onRunNow: noop, onOpenRuns: noop, onEdit: noop, onToggleEnabled: noop, onDelete: noop, onOpenNeedsYou: noop,
    }));
    expect(renderErr(false).includes('최근 실행 실패: CLI failed (exit 2): bad flag')).toEqual(true);
    expect(renderErr(true).includes('bad flag')).toEqual(false);
  } finally {
    clock.mockRestore();
  }
});

test('schedule edits distinguish ordinary times and custom cron, and show the interval cap', () => {
  const schedule = { ...defaultBotSchedule(), active_hours: null, schedule: { kind: 'cron' as const, expr: '5 9 * * 1-5' } };
  expect(formatScheduleSummary(schedule, 'ko')).toEqual('평일 09:05');
  expect(simpleBotClock('0 0 * * *')?.time).toEqual('00:00');
  expect(simpleBotClock('0 */3 * * *')).toEqual(null);
  expect(simpleBotClock('60 25 * * *')).toEqual(null);
  expect(botIntervalSlots(15, null)).toEqual(96);
  expect(botIntervalSlots(15, { start_hour: 22, end_hour: 6 })).toEqual(32);
  expect(botIntervalSlots(30, { start_hour: 8, end_hour: 8 })).toEqual(48);
});
