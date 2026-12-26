import * as React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import type { AccountCardActions } from './components/AccountCard';
import type { BurnRecommendation, ProviderKind, PublicAccount, QuotaWindow, Session5hMode } from './types';

interface BunMatchers<T = unknown> {
  toBe(expected: T): void;
  toEqual(expected: unknown): void;
  toBeNull(): void;
  toBeGreaterThan(expected: number): void;
  not: BunMatchers<T>;
}
interface BunTestFn {
  (name: string, fn: () => void | Promise<void>): void;
  each<Row extends readonly unknown[]>(
    cases: readonly Row[],
  ): (name: string, fn: (...args: [...Row]) => void | Promise<void>) => void;
}
interface BunTestApi {
  describe(name: string, fn: () => void): void;
  test: BunTestFn;
  expect<T>(actual: T): BunMatchers<T>;
  beforeEach(fn: () => void): void;
  afterEach(fn: () => void): void;
  setSystemTime(time?: number | Date): void;
  mock: {
    module(id: string, factory: () => Record<string, unknown>): Promise<void> | void;
  };
}

// Dynamic specifier keeps `tsc -b` (`bun run build`) 100% green without requiring `@types/bun` in package.json.
const bunTestModuleId: string = 'bun:test';
const { afterEach, beforeEach, describe, expect, mock, setSystemTime, test } =
  (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

// AccountCard & Countdown subscribe to shared clocks via 2-arg `useSyncExternalStore`, which `react-dom/server`
// requires a `getServerSnapshot` fallback for during static SSR rendering in node/bun tests.
const reactActual = { ...React };
await mock.module('react', () => ({
  ...reactActual,
  useSyncExternalStore: <T>(
    subscribe: (onStoreChange: () => void) => () => void,
    getSnapshot: () => T,
    getServerSnapshot: () => T = getSnapshot,
  ): T => reactActual.useSyncExternalStore(subscribe, getSnapshot, getServerSnapshot),
}));

const { AccountCard, canStartTimer } = await import('./components/AccountCard');
const { accountQuota } = await import('./components/ThreeChannelMixer');
const {
  computeWindowPacePin,
  hasAccountWeeklyRoom,
  is5hSessionWindow,
  isAggregateWeeklyWindow,
  isScopedSecondaryWindow,
  isWeeklyOnlyManualPlan,
  isWindowResetElapsed,
  orderQuotaWindows,
  resolveSession5hMode,
  ticker,
} = await import('./utils');

test('a shared clock keeps its subscription across renders and refreshes on the first reader after a pause', async () => {
  const clock = ticker(10);
  let calls = 0;
  setSystemTime(1000);
  let tick!: () => void;
  const next = new Promise<void>(resolve => { tick = resolve; });
  const leave = clock.subscribe(() => { calls++; tick(); });
  try {
    expect(clock.getSnapshot()).toBe(1000);
    setSystemTime(2000);
    expect(ticker(10).subscribe).toBe(clock.subscribe);
    expect(ticker(10).getSnapshot).toBe(clock.getSnapshot);
    expect(ticker(20).subscribe).not.toBe(clock.subscribe);
    const second = clock.subscribe(() => calls++);
    expect(clock.getSnapshot()).toBe(1000);
    second(); await next;
    expect(clock.getSnapshot()).toBe(2000);
    expect(calls).toBe(1);
    leave();
    setSystemTime(90000);
    const resume = clock.subscribe(() => calls++);
    try { expect(clock.getSnapshot()).toBe(90000); } finally { resume(); }
  } finally { leave(); setSystemTime(); }
});

// ── Fixtures (matching real backend shapes from src/providers/{antigravity,codex,claude}.rs) ──
const SESSION = 5 * 3_600; // 18_000s
const DAY = 86_400;
const WEEK = 7 * DAY; // 604_800s
const NOW = Date.UTC(2026, 11, 25, 6, 0, 0);

const win = (
  id: string,
  label: string,
  window_seconds: number | null,
  remaining_percent: number | null = 80,
): QuotaWindow => ({
  id,
  label,
  window_seconds,
  remaining_percent,
  used_percent: remaining_percent === null ? null : 100 - remaining_percent,
  resets_at: null,
  extra_note: null,
});

const gemini5h = win('agy-0-1-gemini-session', 'Gemini Session (5h)', SESSION);
const gemini7d = win('agy-0-0-gemini-weekly', 'Gemini Weekly (7d)', WEEK);
const claude3p5h = win('agy-1-1-3p-session', 'Claude (3P) Session (5h)', SESSION);
const claude3p7d = win('agy-1-0-3p-weekly', 'Claude (3P) Weekly (7d)', WEEK);
const gptOss5h = win('agy-2-1-gpt-oss-session', 'GPT-OSS gpt-oss-session', SESSION);
const gptOss7d = win('agy-2-0-gpt-oss-weekly', 'GPT-OSS gpt-oss-weekly', WEEK);

const codex5h = win('codex-primary', 'Session (5h)', SESSION);
const codex7d = win('codex-secondary', 'Weekly (7d)', WEEK);
const spark5h = win('codex-add-0-p', 'Codex Spark Session', SESSION);
const spark7d = win('codex-add-0-s', 'Codex Spark Weekly', WEEK);
const extra5h = win('codex-add-1-p', 'Extra Session', SESSION);
const extra7d = win('codex-add-1-s', 'Extra Weekly', WEEK);

const claude5h = win('five_hour', 'Session (5h)', SESSION);
const claude7d = win('seven_day', 'Weekly (7d)', WEEK);
const opus7d = win('seven_day_opus', 'Opus Weekly', WEEK);
const sonnet7d = win('seven_day_sonnet', 'Sonnet Weekly', WEEK);
const oauth7d = win('seven_day_oauth_apps', 'OAuth Apps Weekly', WEEK);
const fable7d = win('claude-fable-weekly', 'Fable Weekly', WEEK);
const extraUsage = win('claude-extra-usage', 'Extra Usage ($12.00 left)', null);
const manualSession = win('manual-session', 'Manual Session (5h)', SESSION);

const ANTIGRAVITY = [gemini5h, gemini7d, claude3p5h, claude3p7d];
const CODEX = [codex5h, codex7d, spark5h, spark7d];

const BILLING: PublicAccount['billing'] = {
  renewal_day: null,
  next_renewal_date: null,
  monthly_cost: null,
  currency: null,
  plan_name: null,
  auto_renew: true,
};

const TOKEN_ESTIMATE: PublicAccount['token_estimate'] = {
  tier_label: 'Fixture',
  effective_monthly_usd: 0,
  price_inferred: false,
  weekly_capacity_tokens: 0,
  remaining_weekly_tokens: null,
  banked_reset_tokens: 0,
  total_available_tokens: null,
  remaining_weekly_value_usd: null,
  banked_reset_value_usd: 0,
  total_available_value_usd: null,
  expiring_banked_7d_count: 0,
  expiring_banked_7d_tokens: 0,
  expiring_banked_7d_value_usd: 0,
  daily_burn_target_usd: null,
  actual_7d_tokens: null,
  estimation_source: 'tier_baseline',
  burn_pace: null,
};

const makeAccount = (
  provider: ProviderKind,
  windows: QuotaWindow[],
  overrides: Partial<PublicAccount> = {},
): PublicAccount => ({
  id: `${provider}-fixture`,
  provider,
  provider_name: provider,
  source: 'o_auth',
  label: 'Fixture Account',
  email: null,
  plan: null,
  native_app_note: '',
  task_tags: [],
  billing: BILLING,
  next_renewal_iso: null,
  renewal_days_left: null,
  banked_resets: [],
  earliest_banked_expiry_hours: null,
  windows,
  extra_credits_balance: null,
  token_estimate: TOKEN_ESTIMATE,
  last_synced_at: null,
  last_error: null,
  has_credentials: true,
  enabled: true,
  burn_score: 0,
  burn_reasons: [],
  ...overrides,
});

const noop = (): void => {};
const actions: AccountCardActions = {
  onRefresh: noop,
  onEdit: noop,
  onToggleAutoRenew: noop,
  onDelete: noop,
  onActivate: noop,
  onOpenClaudeApp: noop,
  onProbeReset: noop,
  onOpenUsage: noop,
  onUseBankedReset: noop,
  onStart5hWindow: noop,
  onOpenPerks: noop,
  onOpenPerkUrl: noop,
  onLaunchApiSession: noop,
  onSetupApiKey: noop,
};

// ── Helpers ─────────────────────────────────────────────────────────────────
const ids = (windows: readonly QuotaWindow[]): string[] => windows.map(w => w.id);
const trail = (windows: readonly QuotaWindow[]): string => ids(windows).join(' > ');
const permutations = <T>(items: readonly T[]): T[][] =>
  items.length <= 1
    ? [items.slice()]
    : items.flatMap((item, i) =>
        permutations([...items.slice(0, i), ...items.slice(i + 1)]).map(rest => [item, ...rest]),
      );

const resetIn = (seconds: number): string => new Date(NOW + seconds * 1_000).toISOString();
const withReset = (
  w: QuotaWindow,
  secondsLeft: number,
  remaining_percent: number | null = w.remaining_percent,
): QuotaWindow => ({
  ...w,
  remaining_percent,
  used_percent: remaining_percent === null ? null : 100 - remaining_percent,
  resets_at: resetIn(secondsLeft),
});

type PairCase = readonly [string, QuotaWindow, QuotaWindow];
function expectSessionFirst(session: QuotaWindow, weekly: QuotaWindow): void {
  expect(ids(orderQuotaWindows([weekly, session]))).toEqual([session.id, weekly.id]);
  expect(ids(orderQuotaWindows([session, weekly]))).toEqual([session.id, weekly.id]);
}

interface RenderedRow {
  label: string;
  chip: string | null;
  pin: number | null;
}

/** Renders the real AccountCard component and extracts each displayed quota row's label, pace chip, and LED pin %. */
function renderRows(account: PublicAccount): RenderedRow[] {
  const html = renderToStaticMarkup(
    reactActual.createElement(AccountCard, {
      account,
      lang: 'ko',
      privacy: false,
      refreshing: false,
      actions,
    }),
  );
  const starts = account.windows
    .map(w => ({ label: w.label, start: html.indexOf(`>${w.label}</span>`) }))
    .filter(row => row.start >= 0)
    .sort((a, b) => a.start - b.start);
  return starts.map(({ label, start }, i) => {
    const slice = html.slice(start, starts[i + 1]?.start);
    const pinMatch = /class="pace-pin"[^>]*style="[^"]*left:\s*([\d.]+)%/.exec(slice);
    const chipMatch = />([+-][\d.]+% (?:여유|선행))<\/span>/.exec(slice);
    return {
      label,
      chip: chipMatch?.[1] ?? null,
      pin: pinMatch ? Number(pinMatch[1]) : null,
    };
  });
}

test('a card without a burn pace hides its workflow path in privacy mode', () => {
  const account = makeAccount('codex', []);
  account.token_estimate.total_available_tokens = 100;
  account.native_app_note = '/Users/owner/private-project';
  const render = (privacy: boolean) => renderToStaticMarkup(reactActual.createElement(AccountCard, {
    account, lang: 'en', privacy, refreshing: false, actions,
  }));
  expect(render(false).includes(account.native_app_note)).toBe(true);
  expect(render(true).includes(account.native_app_note)).toBe(false);
});

const rowLabels = (account: PublicAccount): string[] => renderRows(account).map(row => row.label);

// ── Test Suites ─────────────────────────────────────────────────────────────
describe('1. Gemini Session (5h) above Gemini Weekly (7d)', () => {
  const pairs: readonly PairCase[] = [
    ['real Antigravity provider IDs and labels', gemini5h, gemini7d],
    ['alternate gemini-5h bucket ID', win('agy-0-1-gemini-5h', 'Gemini Session (5h)', SESSION), gemini7d],
    ['agy-0-* IDs without bucket index', win('agy-0-gemini-session', 'Gemini Session (5h)', SESSION), win('agy-0-gemini-weekly', 'Gemini Weekly (7d)', WEEK)],
    ['IDs without agy prefix', win('gemini-5h', 'Gemini Session (5h)', SESSION), win('gemini-weekly', 'Gemini Weekly (7d)', WEEK)],
    ['display labels alone when window_seconds is null', win('agy-0-1-quota', 'Gemini Session (5h)', null), win('agy-0-0-quota', 'Gemini Weekly (7d)', null)],
    ['window_seconds alone with neutral labels', win('agy-0-1-quota', 'Gemini', SESSION), win('agy-0-0-quota', 'Gemini', WEEK)],
  ];
  test.each(pairs)('orders 5h before 7d for %s', (_name, session, weekly) => {
    expectSessionFirst(session, weekly);
  });
});

describe('2. Claude (3P) pair ordering and full Antigravity multi-pool layout', () => {
  const pairs: readonly PairCase[] = [
    ['real Antigravity 3P IDs and labels', claude3p5h, claude3p7d],
    ['alternate 3p-5h bucket ID', win('agy-1-1-3p-5h', 'Claude (3P) Session (5h)', SESSION), claude3p7d],
    ['IDs without agy prefix', win('3p-5h', 'Claude (3P) Session (5h)', SESSION), win('3p-weekly', 'Claude (3P) Weekly (7d)', WEEK)],
    ['display labels alone when window_seconds is null', win('agy-1-1-quota', 'Claude (3P) Session (5h)', null), win('agy-1-0-quota', 'Claude (3P) Weekly (7d)', null)],
    ['compact 3P display labels', win('pool-a', 'Claude 3P 5h', null), win('pool-b', 'Claude 3P 7d', null)],
  ];
  test.each(pairs)('orders Claude (3P) 5h above 7d for %s', (_name, session, weekly) => {
    expectSessionFirst(session, weekly);
  });

  test('orders legacy weekly-first Antigravity payload into Gemini 5h > Gemini 7d > Claude (3P) 5h > Claude (3P) 7d', () => {
    expect(orderQuotaWindows([gemini7d, gemini5h, claude3p7d, claude3p5h]).map(w => [w.id, w.label])).toEqual([
      ['agy-0-1-gemini-session', 'Gemini Session (5h)'],
      ['agy-0-0-gemini-weekly', 'Gemini Weekly (7d)'],
      ['agy-1-1-3p-session', 'Claude (3P) Session (5h)'],
      ['agy-1-0-3p-weekly', 'Claude (3P) Weekly (7d)'],
    ]);
  });

  test('keeps Gemini primary tier ahead of Claude (3P) even when API lists group 0 as 3P and group 1 as Gemini', () => {
    expect(ids(orderQuotaWindows([claude3p7d, gemini7d, claude3p5h, gemini5h]))).toEqual(ids(ANTIGRAVITY));
    const swappedGroups = [
      win('agy-0-0-3p-weekly', 'Claude (3P) Weekly (7d)', WEEK),
      win('agy-0-1-3p-session', 'Claude (3P) Session (5h)', SESSION),
      win('agy-1-0-gemini-weekly', 'Gemini Weekly (7d)', WEEK),
      win('agy-1-1-gemini-session', 'Gemini Session (5h)', SESSION),
    ];
    expect(ids(orderQuotaWindows(swappedGroups))).toEqual([
      'agy-1-1-gemini-session',
      'agy-1-0-gemini-weekly',
      'agy-0-1-3p-session',
      'agy-0-0-3p-weekly',
    ]);
  });

  test('groups multiple secondary families coherently in first-seen family order with 5h > 7d inside each family', () => {
    expect(ids(orderQuotaWindows([claude3p7d, gptOss7d, gemini7d, gptOss5h, claude3p5h, gemini5h]))).toEqual(
      ids([gemini5h, gemini7d, claude3p5h, claude3p7d, gptOss5h, gptOss7d]),
    );
    expect(ids(orderQuotaWindows([gptOss7d, claude3p7d, gemini7d, claude3p5h, gptOss5h, gemini5h]))).toEqual(
      ids([gemini5h, gemini7d, gptOss5h, gptOss7d, claude3p5h, claude3p7d]),
    );
  });

  test('treats unrecognised non-zero agy-N groups as secondary below primary Gemini', () => {
    const lab5h = win('agy-3-1-lab-session', 'Lab lab-session', SESSION);
    const lab7d = win('agy-3-0-lab-weekly', 'Lab lab-weekly', WEEK);
    expect(ids(orderQuotaWindows([lab7d, lab5h, gemini7d, gemini5h]))).toEqual(
      ids([gemini5h, gemini7d, lab5h, lab7d]),
    );
  });
});

describe('3. Codex Spark staying below primary Weekly (7d), and Extra Usage last', () => {
  test('orders Primary 5h > Primary Weekly (7d) > Codex Spark Session > Codex Spark Weekly', () => {
    expect(ids(orderQuotaWindows([spark7d, spark5h, codex7d, codex5h]))).toEqual(ids(CODEX));
    // Swapped codex-primary=604800s / codex-secondary=18000s still puts 5h above 7d and Spark below 7d
    const swappedPrimary = [
      spark7d,
      win('codex-primary', 'Weekly', WEEK),
      spark5h,
      win('codex-secondary', 'Session (5h)', SESSION),
    ];
    expect(orderQuotaWindows(swappedPrimary).map(w => w.label)).toEqual([
      'Session (5h)',
      'Weekly',
      'Codex Spark Session',
      'Codex Spark Weekly',
    ]);
  });

  test('never lets Codex Spark Session rise above primary Weekly (7d) on weekly-only Codex accounts', () => {
    const proWeekly = win('codex-primary', 'Weekly', WEEK);
    expect(ids(orderQuotaWindows([spark5h, proWeekly]))).toEqual([proWeekly.id, spark5h.id]);
    expect(ids(orderQuotaWindows([spark7d, spark5h, proWeekly]))).toEqual([proWeekly.id, spark5h.id, spark7d.id]);
  });

  test('isolates codex-add-* secondary limits by ID prefix even when label omits Spark', () => {
    expect(ids(orderQuotaWindows([extra7d, extra5h, codex7d, codex5h]))).toEqual(
      ids([codex5h, codex7d, extra5h, extra7d]),
    );
    expect(ids(orderQuotaWindows([spark7d, extra7d, codex7d, extra5h, spark5h, codex5h]))).toEqual(
      ids([codex5h, codex7d, spark5h, spark7d, extra5h, extra7d]),
    );
    expect(ids(orderQuotaWindows([extra7d, spark7d, codex7d, spark5h, extra5h, codex5h]))).toEqual(
      ids([codex5h, codex7d, extra5h, extra7d, spark5h, spark7d]),
    );
  });

  const secondaryTokens = [
    ['spark'],
    ['fable'],
    ['overage_included'],
    ['sonnet'],
    ['opus'],
    ['haiku'],
    ['oauth_apps'],
    ['cowork'],
    ['claude'],
    ['3p'],
    ['gpt-oss'],
  ] as const;
  test.each(secondaryTokens)('5h secondary window matching %s stays below primary Weekly (7d)', token => {
    for (const w of [win(token, 'Limit', SESSION), win('limit', token.toUpperCase(), SESSION)]) {
      expect(ids(orderQuotaWindows([w, codex7d]))).toEqual([codex7d.id, w.id]);
    }
  });

  const extraUsageCases: readonly (readonly [string, QuotaWindow])[] = [
    ['exact id', win('claude-extra-usage', 'Overage', null)],
    ['uppercase id', win('CLAUDE-EXTRA-USAGE', 'Overage', null)],
    ['label match', win('overage', 'Extra Usage ($3.50 left)', null)],
    ['label match even with 5h window_seconds', win('overage', 'extra usage', SESSION)],
  ];
  test.each(extraUsageCases)('places Extra Usage (%s) in tier 2 after all primary and secondary windows', (_kind, row) => {
    expect(ids(orderQuotaWindows([row, spark7d, spark5h, codex7d, codex5h]))).toEqual([...ids(CODEX), row.id]);
  });

  test('matches Claude + Spark mixed ordering parity with Rust sort_windows_for_display', () => {
    const mixed = [
      extraUsage,
      opus7d,
      claude7d,
      win('sp-wk', 'Codex Spark Weekly', WEEK),
      claude5h,
      sonnet7d,
      win('sp-5h', 'Codex Spark Session', SESSION),
    ];
    expect(orderQuotaWindows(mixed).map(w => w.label)).toEqual([
      'Session (5h)',
      'Weekly (7d)',
      'Opus Weekly',
      'Codex Spark Session',
      'Codex Spark Weekly',
      'Sonnet Weekly',
      'Extra Usage ($12.00 left)',
    ]);
  });
});

describe('4. Weekly-only mode detection and AccountCard row filtering', () => {
  const explicitModes: readonly (readonly [Session5hMode])[] = [['weekly_only'], ['capped'], ['unknown']];
  test.each(explicitModes)('explicit session_5h_mode=%s overrides plan and windows', mode => {
    const account = makeAccount('claude', [claude5h, claude7d], { plan: 'Claude Ultra', session_5h_mode: mode });
    expect(resolveSession5hMode(account)).toBe(mode);
  });

  const inferredCases: readonly (readonly [string, Session5hMode, PublicAccount])[] = [
    ['Claude Ultra plan', 'weekly_only', makeAccount('claude', [claude7d], { plan: 'Claude Ultra' })],
    ['Claude Ultra billing.plan_name', 'weekly_only', makeAccount('claude', [claude7d], { billing: { ...BILLING, plan_name: 'Ultra' } })],
    ['Claude Ultra with manual-session row', 'weekly_only', makeAccount('claude', [manualSession, claude7d], { plan: 'Ultra' })],
    ['Claude Ultra when API emits live five_hour', 'capped', makeAccount('claude', [claude5h, claude7d], { plan: 'Ultra' })],
    ['Claude Max 20x without five_hour', 'unknown', makeAccount('claude', [claude7d], { plan: 'Max 20x' })],
    ['Codex Pro with primary weekly only', 'weekly_only', makeAccount('codex', [codex7d], { plan: 'pro' })],
    ['Codex Pro weekly plus Codex Spark 5h & 7d', 'weekly_only', makeAccount('codex', [codex7d, spark5h, spark7d])],
    ['Codex Plus with primary 5h + 7d', 'capped', makeAccount('codex', CODEX)],
    ['Antigravity with weeklies only', 'unknown', makeAccount('antigravity', [gemini7d, claude3p7d])],
  ];
  test.each(inferredCases)('resolveSession5hMode(%s) -> %s', (_name, expected, account) => {
    expect(resolveSession5hMode(account)).toBe(expected);
  });

  const fullCodexRows = [extraUsage, spark7d, manualSession, codex7d, spark5h, codex5h];
  test('weekly_only AccountCard filters out manual-session and primary 5h while preserving weekly, Spark, and Extra Usage', () => {
    expect(rowLabels(makeAccount('codex', fullCodexRows, { session_5h_mode: 'weekly_only' }))).toEqual([
      'Weekly (7d)',
      'Codex Spark Session',
      'Codex Spark Weekly',
      'Extra Usage ($12.00 left)',
    ]);
  });

  test.each([['capped'], ['unknown']] as const)('mode=%s preserves all rows in canonical display order', mode => {
    expect(rowLabels(makeAccount('codex', fullCodexRows, { session_5h_mode: mode }))).toEqual([
      'Manual Session (5h)',
      'Session (5h)',
      'Weekly (7d)',
      'Codex Spark Session',
      'Codex Spark Weekly',
      'Extra Usage ($12.00 left)',
    ]);
  });

  test('drops manual-session by ID even if its label and window_seconds lack 5h shape', () => {
    const rows = [win('manual-session', 'Custom Row', null), codex7d];
    expect(rowLabels(makeAccount('codex', rows, { session_5h_mode: 'weekly_only' }))).toEqual(['Weekly (7d)']);
  });

  test('weekly_only Antigravity keeps both Gemini Weekly (7d) and Claude (3P) Weekly (7d) in order', () => {
    expect(
      rowLabels(makeAccount('antigravity', [claude3p7d, claude3p5h, gemini7d, gemini5h], { session_5h_mode: 'weekly_only' })),
    ).toEqual(['Gemini Weekly (7d)', 'Claude (3P) Weekly (7d)']);
  });

  test('inferred Claude Ultra renders Weekly (7d) above Fable Weekly and hides manual-session', () => {
    expect(rowLabels(makeAccount('claude', [fable7d, manualSession, claude7d], { plan: 'Claude Ultra' }))).toEqual([
      'Weekly (7d)',
      'Fable Weekly',
    ]);
  });

  const manualPlans: readonly (readonly [ProviderKind, string, boolean])[] = [
    ['claude', 'Ultra', true],
    ['claude', 'Claude Ultra', true],
    ['claude', 'ULTRA 20x', true],
    ['claude', 'Max 20x', false],
    ['claude', 'Pro', false],
    ['codex', 'Pro', true],
    ['codex', 'Pro Max', true],
    ['codex', 'ChatGPT Pro', true],
    ['codex', 'ChatGPT Pro Max', true],
    ['codex', 'Codex Pro Max', true],
    ['codex', '  pro max  ', true],
    ['codex', 'Plus', false],
    ['codex', 'ChatGPT Plus', false],
    ['codex', 'Enterprise Pro', false],
    ['antigravity', 'Google AI Ultra', false],
    ['antigravity', 'Pro', false],
  ];
  test.each(manualPlans)('isWeeklyOnlyManualPlan(%s, %s) === %s', (provider, plan, expected) => {
    expect(isWeeklyOnlyManualPlan(provider, plan)).toBe(expected);
  });
});

describe('5. Pace-pin computation and "+X% 여유" / "-X% 선행" row alignment', () => {
  beforeEach(() => {
    setSystemTime(NOW);
  });
  afterEach(() => {
    setSystemTime();
  });

  test.each([
    ['gemini5h', gemini5h],
    ['claude3p5h', claude3p5h],
    ['codex5h', codex5h],
    ['claude5h', claude5h],
    ['spark5h', spark5h],
    ['extra5h', extra5h],
    ['manualSession', manualSession],
  ] as const)('computeWindowPacePin returns null on 5h window %s', (_name, w) => {
    expect(computeWindowPacePin(withReset(w, SESSION / 2))).toBeNull();
  });

  test.each([
    ['spark7d', spark7d],
    ['fable7d', fable7d],
    ['opus7d', opus7d],
    ['sonnet7d', sonnet7d],
    ['oauth7d', oauth7d],
    ['cowork7d', win('claude-cowork-weekly', 'Cowork Weekly', WEEK)],
    ['overage7d', win('seven_day_overage_included', 'Weekly', WEEK)],
  ] as const)('computeWindowPacePin returns null on scoped secondary weekly %s', (_name, w) => {
    expect(isScopedSecondaryWindow(w)).toBe(true);
    expect(computeWindowPacePin(withReset(w, WEEK / 2))).toBeNull();
  });

  const pinBoundaries: readonly (readonly [number, number])[] = [
    [1, 0.5],
    [3_023, 0.5],
    [3_025, 1],
    [DAY, 14],
    [WEEK / 4, 25],
    [WEEK / 2, 50],
    [6 * DAY, 86],
    [601_775, 99],
    [601_777, 99.5],
    [WEEK - 1, 99.5],
  ];
  test.each(pinBoundaries)('clamps and rounds 7d pace pin at %ds remaining to %d%%', (secondsLeft, expected) => {
    for (const w of [codex7d, claude7d, gemini7d, claude3p7d]) {
      expect(computeWindowPacePin(withReset(w, secondsLeft))).toBe(expected);
    }
  });

  test('returns null when resets_at is missing, malformed, elapsed, or >= full cycle', () => {
    expect(computeWindowPacePin(undefined)).toBeNull();
    for (const resets_at of [null, '', 'invalid-iso', resetIn(0), resetIn(-60), resetIn(WEEK), resetIn(WEEK + 60)]) {
      expect(computeWindowPacePin({ ...codex7d, resets_at })).toBeNull();
    }
    // Fallbacks to 7*86400 cycle when window_seconds is null or < 86400 on a weekly-labeled window
    expect(computeWindowPacePin(withReset(win('wk-null', 'Weekly', null), WEEK / 2))).toBe(50);
    expect(computeWindowPacePin(withReset(win('wk-short', 'Weekly', 43_200), WEEK / 2))).toBe(50);
  });

  test('Codex AccountCard attaches "+30% 여유" and pacePin=50 strictly to Weekly (7d) across all 24 permutations', () => {
    const windows = [
      withReset(codex5h, SESSION / 2, 95),
      withReset(codex7d, WEEK / 2, 80),
      withReset(spark5h, SESSION / 2, 95),
      withReset(spark7d, WEEK / 2, 90),
    ];
    const expected: RenderedRow[] = [
      { label: 'Session (5h)', chip: null, pin: null },
      { label: 'Weekly (7d)', chip: '+30% 여유', pin: 50 },
      { label: 'Codex Spark Session', chip: null, pin: null },
      { label: 'Codex Spark Weekly', chip: null, pin: null },
    ];
    for (const order of permutations(windows)) {
      expect({ input: trail(order), rows: renderRows(makeAccount('codex', order)) }).toEqual({
        input: trail(order),
        rows: expected,
      });
    }
  });

  test('Antigravity AccountCard aligns each pool 7d pace chip (+X% 여유 / -X% 선행) beneath its own 5h session row across all 24 permutations', () => {
    const windows = [
      withReset(gemini5h, SESSION / 2, 95),
      withReset(gemini7d, WEEK / 2, 80), // pct 80 vs pin 50 -> +30% 여유
      withReset(claude3p5h, SESSION / 2, 92),
      withReset(claude3p7d, WEEK / 4, 10), // pct 10 vs pin 25 -> -15% 선행
    ];
    const expected: RenderedRow[] = [
      { label: 'Gemini Session (5h)', chip: null, pin: null },
      { label: 'Gemini Weekly (7d)', chip: '+30% 여유', pin: 50 },
      { label: 'Claude (3P) Session (5h)', chip: null, pin: null },
      { label: 'Claude (3P) Weekly (7d)', chip: '-15% 선행', pin: 25 },
    ];
    for (const order of permutations(windows)) {
      expect({ input: trail(order), rows: renderRows(makeAccount('antigravity', order)) }).toEqual({
        input: trail(order),
        rows: expected,
      });
    }
  });

  test('Claude AccountCard pins only Weekly (7d) and neither Session (5h) above nor Fable Weekly below', () => {
    const windows = [
      withReset(fable7d, WEEK / 2, 90),
      withReset(claude7d, WEEK / 4, 60),
      withReset(claude5h, SESSION / 2, 95),
    ];
    expect(renderRows(makeAccount('claude', windows))).toEqual([
      { label: 'Session (5h)', chip: null, pin: null },
      { label: 'Weekly (7d)', chip: '+35% 여유', pin: 25 },
      { label: 'Fable Weekly', chip: null, pin: null },
    ]);
  });

  const chipThresholds: readonly (readonly [number | null, string | null])[] = [
    [100, '+50% 여유'],
    [58, '+8% 여유'],
    [57.5, '+8% 여유'],
    [57.4, null],
    [57, null],
    [50, null],
    [43, null],
    [42, '-8% 선행'],
    [0, '-50% 선행'],
    [null, null],
  ];
  test.each(chipThresholds)('at pacePin=50%%, remaining_percent=%s renders chip=%s', (remaining, chip) => {
    expect(renderRows(makeAccount('codex', [withReset(codex7d, WEEK / 2, remaining)]))).toEqual([
      { label: 'Weekly (7d)', chip, pin: 50 },
    ]);
  });
});

describe('6. Idempotence and deterministic canonical ordering across all 24 permutations (4!) and 120 permutations (5!)', () => {
  const permSuites: readonly (readonly [string, QuotaWindow[]])[] = [
    ['Antigravity 4-window (Gemini 5h/7d + Claude 3P 5h/7d)', ANTIGRAVITY],
    ['Codex 4-window (Primary 5h/7d + Codex Spark 5h/7d)', CODEX],
  ];

  test.each(permSuites)('%s converges to identical canonical order and is idempotent across all 24 permutations', (_name, canonical) => {
    const all24 = permutations(canonical);
    expect(all24.length).toBe(24);
    expect(new Set(all24.map(trail)).size).toBe(24);
    for (const perm of all24) {
      const once = orderQuotaWindows(perm);
      const twice = orderQuotaWindows(once);
      expect({ input: trail(perm), once }).toEqual({ input: trail(perm), once: canonical });
      expect(twice).toEqual(once);
    }
  });

  test('two secondary families without primary: preserves first-seen family across all 24 permutations and is idempotent', () => {
    const claude3p = [claude3p5h, claude3p7d];
    const gptOss = [gptOss5h, gptOss7d];
    const all24 = permutations([...claude3p, ...gptOss]);
    expect(all24.length).toBe(24);
    for (const perm of all24) {
      const once = orderQuotaWindows(perm);
      const expected = claude3p.includes(perm[0]) ? [...claude3p, ...gptOss] : [...gptOss, ...claude3p];
      expect(once).toEqual(expected);
      expect(orderQuotaWindows(once)).toEqual(once);
    }
  });

  test('Codex 4-window + Extra Usage converges to canonical 5-window order across all 120 (5!) permutations', () => {
    const canonical5 = [...CODEX, extraUsage];
    const all120 = permutations(canonical5);
    expect(all120.length).toBe(120);
    for (const perm of all120) {
      const once = orderQuotaWindows(perm);
      expect(once).toEqual(canonical5);
      expect(orderQuotaWindows(once)).toEqual(once);
    }
  });
});

describe('7. window_seconds edge cases (null, 0, negative, boundaries, duplicates), immutability, and pool-room invariants', () => {
  const cadenceBoundaries: readonly (readonly [number | null, boolean, boolean])[] = [
    [null, false, false],
    [-1, true, false],
    [0, true, false],
    [1, true, false],
    [21_600, true, false],
    [21_601, false, false],
    [43_200, false, false],
    [86_399, false, false],
    [86_400, false, true],
    [604_800, false, true],
  ];
  test.each(cadenceBoundaries)(
    'neutral QuotaWindow with window_seconds=%s -> [is5h=%s, isWeekly=%s]',
    (seconds, exp5h, expWeekly) => {
      const w = win('quota', 'Quota', seconds);
      expect([is5hSessionWindow(w), isAggregateWeeklyWindow(w)]).toEqual([exp5h, expWeekly]);
    },
  );

  test('sorts all cadence ranks deterministically within a family: <=21600s (0) < midrange (1) < >=86400s (2) < unknown null (3)', () => {
    const spark = (suffix: string, seconds: number | null, label = 'Codex Spark'): QuotaWindow =>
      win(`codex-add-0-${suffix}`, label, seconds);
    const input = [
      spark('unknown', null),
      spark('named-7d', null, 'Codex Spark Weekly'),
      spark('604800', WEEK),
      spark('86400', 86_400),
      spark('86399', 86_399),
      spark('21601', 21_601),
      spark('named-5h', null, 'Codex Spark Session'),
      spark('21600', 21_600),
      spark('zero', 0),
      spark('negative', -1),
    ];
    expect(ids(orderQuotaWindows(input)).map(id => id.replace('codex-add-0-', ''))).toEqual([
      'named-5h',
      '21600',
      'zero',
      'negative',
      '86399',
      '21601',
      'named-7d',
      '604800',
      '86400',
      'unknown',
    ]);
  });

  test('midrange (12h) window sorts after primary 5h and primary 7d, and numeric window_seconds outranks contradicting labels', () => {
    const halfDay = win('half-day', 'Midrange', 43_200);
    expect(ids(orderQuotaWindows([halfDay, codex7d, codex5h]))).toEqual(ids([codex5h, codex7d, halfDay]));
    expectSessionFirst(win('short', 'Weekly (7d)', SESSION), win('long', 'Session (5h)', WEEK));
    expectSessionFirst(win('five_hour', 'Limit A', null), win('seven_day', 'Limit B', null));
  });

  test('pairs bare "Session" / "Weekly" labels via LEADING_ID_CADENCE_RE and preserves relative tie order for identical cadences', () => {
    const bare5h = win('five_hour_opus', 'Session', SESSION);
    const bare7d = win('seven_day_opus', 'Weekly', WEEK);
    expect(ids(orderQuotaWindows([bare7d, fable7d, bare5h]))).toEqual(ids([bare5h, bare7d, fable7d]));

    const a5 = win('s-a', 'Session (5h)', SESSION);
    const b5 = win('s-b', 'Session (5h)', SESSION);
    const a7 = win('w-a', 'Weekly (7d)', WEEK);
    const b7 = win('w-b', 'Weekly (7d)', WEEK);
    expect(ids(orderQuotaWindows([a7, a5, b7, b5]))).toEqual(ids([a5, b5, a7, b7]));
    expect(ids(orderQuotaWindows([b7, b5, a7, a5]))).toEqual(ids([b5, a5, b7, a7]));
  });

  test('returns defensive shallow clones on empty/singleton arrays and never mutates frozen inputs', () => {
    for (const single of [[], [codex7d], [spark5h], [extraUsage]] as QuotaWindow[][]) {
      const out = orderQuotaWindows(single);
      expect(out).toEqual(single);
      expect(out).not.toBe(single);
    }
    const frozen = Object.freeze([claude3p7d, gemini7d, claude3p5h, gemini5h].map(w => Object.freeze({ ...w })));
    const ordered = orderQuotaWindows(frozen);
    expect(ordered.map(w => frozen.indexOf(w))).toEqual([3, 1, 2, 0]);
  });

  test('Antigravity pool isolation: hasAccountWeeklyRoom, canStartTimer, and ThreeChannelMixer accountQuota stay pool-consistent across all 24 orders', () => {
    const gem5Idle = { ...gemini5h, remaining_percent: 100, resets_at: null };
    const gem7Zero = { ...gemini7d, remaining_percent: 0, resets_at: resetIn(DAY) };
    const c3p5Idle = { ...claude3p5h, remaining_percent: 100, resets_at: null };
    const c3p7Room = { ...claude3p7d, remaining_percent: 75, resets_at: resetIn(DAY) };

    for (const perm of permutations([gem5Idle, gem7Zero, c3p5Idle, c3p7Room])) {
      const acc = makeAccount('antigravity', perm);
      expect(hasAccountWeeklyRoom(acc, gem5Idle, NOW)).toBe(false);
      expect(hasAccountWeeklyRoom(acc, c3p5Idle, NOW)).toBe(true);
      expect(canStartTimer(acc, gem5Idle, NOW)).toBe(false);
      expect(canStartTimer(acc, c3p5Idle, NOW)).toBe(true);

      // Once Gemini Weekly's reset time has elapsed, pre-reset 0% no longer blocks Gemini 5h
      const futureMs = NOW + 2 * DAY * 1_000;
      expect(isWindowResetElapsed(gem7Zero, futureMs)).toBe(true);
      expect(hasAccountWeeklyRoom(acc, gem5Idle, futureMs)).toBe(true);

      // ThreeChannelMixer pairs Claude (3P) (100% / 75%) instead of depleted Gemini (100% / 0%)
      const quota = accountQuota(acc, undefined as BurnRecommendation | undefined);
      expect([quota.five.pct, quota.week.pct]).toEqual([100, 75]);
    }

    // Also verifies Gemini 5h=0%, Gemini 7d=70% switches mixer pool to Claude (3P) (90% / 65%) across all 24 orders
    const gem5Zero = { ...gemini5h, remaining_percent: 0, resets_at: resetIn(3_600) };
    const gem7Room = { ...gemini7d, remaining_percent: 70, resets_at: resetIn(DAY) };
    const c3p5Active = { ...claude3p5h, remaining_percent: 90, resets_at: resetIn(3_600) };
    const c3p7Active = { ...claude3p7d, remaining_percent: 65, resets_at: resetIn(DAY) };
    for (const perm of permutations([gem5Zero, gem7Room, c3p5Active, c3p7Active])) {
      const quota = accountQuota(makeAccount('antigravity', perm));
      expect([quota.five.pct, quota.week.pct]).toEqual([90, 65]);
    }
  });
});
