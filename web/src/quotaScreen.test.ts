import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { analyticsRefreshDue, analyticsUpdate, DashboardRefreshWarning, demoCardClickAllowed, latestAutomaticSwitch, needsAccountSetup, reconcileDashboard, toastMessage } from './App';
import { affectsDashboard, api, invalidateDashboard } from './api';
import { codexManualCode, oauthCompletion, writeSignInUrl } from './components/AddAccountModal';
import { reportRange, utilizationKpi } from './components/AlertsStrip';
import AnalyticsPanel from './components/AnalyticsPanel';
import EditAccountModal, { accountPatch, billingSyncUpdate, canAddResetOnEnter, editedPlan, withManualReset } from './components/EditAccountModal';
import { promoPayload, resetBanners, watchlist } from './components/NewsPanel';
import { accountQuota, projectQuota } from './components/ThreeChannelMixer';
import { availabilityTape, buildTimeline, notificationMasker } from './components/TimelineStrip';
import type { BurnRecommendation, DashboardResponse, PublicAccount, QuotaWindow, UsageAnalytics } from './types';

interface BunMatchers { toBe(expected: unknown): void; toEqual(expected: unknown): void; }
interface BunTestApi {
  describe(name: string, fn: () => void): void;
  test(name: string, fn: () => void | Promise<void>): void;
  expect(actual: unknown): BunMatchers;
}
const bunTestModuleId: string = 'bun:test';
const { describe, expect, test } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

const report: UsageAnalytics = {
  range: '90d', period_days: 90, generated_at: '2026-12-26T00:00:00Z', billed_months: 3,
  monthly_subscription_usd: 20, period_subscription_usd: 60, total_utilized_usd: 45, overall_utilization_pct: 75,
  total_tokens_30d: 12, total_sessions_30d: 1, api_equivalent_usd_30d: 3, remote_tokens_30d: 0, remote_api_usd_30d: 0,
  roi_multiplier: null, net_savings_usd: 0, by_provider: [], top_projects: [], top_models: [], daily_14d: [],
  chart_buckets: [{ key: '2026-12-20', label: '12/20', api_usd: 3, tokens: 12, granularity: 'week' }],
};

describe('report periods', () => {
  test('the KPI uses the report cost and range, including zero usage and measuring accounts', () => {
    expect(utilizationKpi(report, 'en')).toEqual({ label: '90d Quota Utilization', value: '75%', sub: '$45 of $60 used' });
    expect(utilizationKpi({ ...report, total_utilized_usd: 1234.6, period_subscription_usd: 2000.1 }, 'en')?.sub)
      .toBe('$1,235 of $2,000 used');
    expect(utilizationKpi({ ...report, range: '365d', total_utilized_usd: 0, overall_utilization_pct: 0 }, 'ko'))
      .toEqual({ label: '최근 1년 본전 달성률', value: '0%', sub: '$60 중 $0 활용' });
    expect(utilizationKpi({ ...report, range: 'all', period_subscription_usd: undefined }, 'en')?.sub).toBe('$45 used');
    expect(utilizationKpi({ ...report, overall_utilization_pct: null }, 'ko')).toBe(null);
    expect(reportRange(undefined)).toBe('30d');
    expect(reportRange('all')).toBe('all');
  });

  test('a pending switch keeps the displayed report title, chart and weekly unit', () => {
    const render = (range: '30d' | '90d') => renderToStaticMarkup(createElement(AnalyticsPanel, {
      analytics: report, range, onChangeRange: () => {}, lang: 'en', privacy: false,
    }));
    const pending = render('30d');
    expect(pending.includes('aria-busy="true"')).toBe(true);
    expect(pending.includes('90d Subscription Value')).toBe(true);
    expect(pending.includes('13W WEEKLY')).toBe(true);
    expect(pending.includes('$3.00/w')).toBe(true);
    expect(pending.includes('14D DAILY')).toBe(false);
    expect(render('90d').includes('aria-busy="true"')).toBe(false);
  });

  test('only the latest request can commit a report or roll back a user selection', () => {
    const state = { analyticsSeq: 3, analyticsRange: '90d', analyticsRollback: '30d' } as const;
    expect(analyticsUpdate(state, 1, report)).toBe(null);
    expect(analyticsUpdate(state, 2)).toBe(null);
    expect(analyticsUpdate(state, 3, report)).toEqual({ range: '90d', report });
    expect(analyticsUpdate(state, 3)).toEqual({ range: '30d', report: null });
    expect(analyticsUpdate(state, 3, { ...report, range: '365d' })).toEqual({ range: '30d', report: null });
    expect(analyticsUpdate({ ...state, analyticsRollback: null }, 3)).toBe(null);
  });
});

const account: PublicAccount = {
  id: 'a', provider: 'codex', provider_name: 'Codex', source: 'manual', plan: 'Pro', session_5h_mode: 'weekly_only',
  label: 'private@company.test', email: 'private@company.test', enabled: true, task_tags: [], native_app_note: '',
  billing: { renewal_day: 4, next_renewal_date: '2027-01-04', auto_renew: true, monthly_cost: 200, currency: 'USD', plan_name: 'Pro' },
  next_renewal_iso: null, renewal_days_left: null, banked_resets: [], earliest_banked_expiry_hours: null, windows: [],
  extra_credits_balance: null, last_synced_at: null, last_error: null, has_credentials: false, burn_score: 0, burn_reasons: [],
  token_estimate: {
    tier_label: 'Pro', effective_monthly_usd: 200, price_inferred: false, weekly_capacity_tokens: 0, remaining_weekly_tokens: null,
    banked_reset_tokens: 0, total_available_tokens: null, remaining_weekly_value_usd: null, banked_reset_value_usd: 0,
    total_available_value_usd: null, expiring_banked_7d_count: 0, expiring_banked_7d_tokens: 0, expiring_banked_7d_value_usd: 0,
    daily_burn_target_usd: null, actual_7d_tokens: null, estimation_source: 'tier_baseline', burn_pace: null,
  },
};

test('a successful dashboard poll recovers failed or pre-discovery Usage without reloading unchanged history', () => {
  const poll = { accounts: [account], generated_at: '2026-12-26T15:01:00Z' };
  const state = { analyticsReport: null as UsageAnalytics | null, analyticsPending: false, analyticsRetryAt: 0 };
  const due = () => analyticsRefreshDue(state, poll, 1000);
  expect(due()).toBe(true);
  state.analyticsPending = true;
  expect(due()).toBe(false);
  state.analyticsPending = false;
  state.analyticsRetryAt = 2000;
  expect(due()).toBe(false);
  state.analyticsRetryAt = 0;
  state.analyticsReport = { ...report, by_account: undefined };
  expect(due()).toBe(false); // older reports omit the breakdown
  state.analyticsRetryAt = 900;
  expect(due()).toBe(true); // retry a failed refresh of an existing report
  state.analyticsRetryAt = 0;
  state.analyticsReport.by_account = [];
  expect(due()).toBe(true);
  state.analyticsReport.by_account = [{ account_id: account.id, label: account.label, tier_label: 'Pro' }] as NonNullable<UsageAnalytics['by_account']>;
  expect(due()).toBe(false); // already Dec 27 in Seoul, still Dec 26 UTC
  poll.accounts = [{ ...account, last_synced_at: '2026-12-26T15:00:00Z' }];
  expect(due()).toBe(true);
  poll.accounts = [account];
  poll.generated_at = '2026-12-27T00:00:00Z';
  expect(due()).toBe(true);
  poll.accounts = [];
  state.analyticsReport.generated_at = poll.generated_at;
  expect(analyticsRefreshDue(state, { ...poll, account_store_unavailable: true }, 1000)).toBe(false);
  expect(due()).toBe(true);
  state.analyticsReport.by_account[0].tier_label = 'Archived';
  expect(due()).toBe(false);
});

describe('automatic account switching', () => {
  test('only the newest automatic event is shown, even after a later manual switch', () => {
    const event = { provider: 'claude' as const, timestamp: '2026-12-27T09:00:00Z', outcome: 'skipped' };
    const manual = { ...event, outcome: 'switched', reason: 'manual', from_label: 'Manual' };
    const recent = { ...event, reason: 'auto_failover: no_backup', from_account_id: 'secret-id', from_label: 'Work', to_label: null };
    const status = { enabled_providers: [], recent_events: [manual, recent, { ...manual, reason: 'auto_failover' }] };
    expect(latestAutomaticSwitch(status, false)).toEqual({ ...event, reason: recent.reason, from_label: 'Work', to_label: null });
    expect(latestAutomaticSwitch(status, true)).toEqual({ ...event, reason: recent.reason });
    expect(latestAutomaticSwitch({ ...status, recent_events: [{ ...recent, reason: 'auto_failover: private details', outcome: 'failed' }] }, true))
      .toEqual({ ...event, outcome: 'failed' });
    expect(latestAutomaticSwitch({ ...status, recent_events: [manual] }, false)).toBe(undefined);
    expect(latestAutomaticSwitch({ ...status, recent_events: [{ ...recent, outcome: 'switched', verified: false }] }, true))
      .toEqual({ ...event, outcome: 'failed' });
    expect(latestAutomaticSwitch(null, false)).toBe(undefined);
  });
});

describe('mixer and timeline resets', () => {
  test('the renewal stays on the card’s local calendar day through midnight', () => {
    const acc = { ...account, next_renewal_iso: '2026-12-31', renewal_days_left: 0 };
    const renewal = { id: 'ren', account_id: acc.id, account_label: acc.label, provider: acc.provider,
      kind: 'renewal', at: '2026-12-31T12:00:00Z', title: 'Renewal', detail: '', urgent: true, days_from_now: 0 };
    const timeline = (now: number) => buildTimeline([renewal], [acc], now, 7, 'deadline', 'en', false, false).items;
    const midnight = new Date(2027, 0, 1).getTime();
    expect(timeline(midnight - 1).map(item => [item.at, item.day])).toEqual([['2026-12-31', 'D-0']]);
    expect(timeline(midnight)).toEqual([]);
  });

  const now = Date.parse('2026-12-26T10:00:00Z');
  const meter = (label: string, pct: number, mins: number | null): QuotaWindow => ({
    id: label, label, remaining_percent: pct, used_percent: 100 - pct, extra_note: null,
    window_seconds: label.includes('5h') ? 18000 : 604800, resets_at: mins === null ? null : new Date(now + 60000 * mins).toISOString(),
  });

  test('a stale weekly zero refills at the boundary even without a new dashboard', () => {
    for (const mins of [-1, 0, 1, null]) {
      const acc = { ...account, windows: [meter('Weekly', 0, mins)] };
      const quota = accountQuota(acc, { weekly_remaining: 100 } as BurnRecommendation, now);
      const expected = mins != null && mins <= 0 ? 100 : 0;
      expect(projectQuota(quota, now, now)).toEqual({ five: null, week: expected, available: expected, closed: false });
      const lane = availabilityTape([acc], now, 15)[0];
      expect(lane.current).toEqual({ available: expected, resets: [] });
      expect(lane.steps[0]).toEqual({ available: mins == null ? 0 : 100, resets: mins === 1 ? ['7D'] : [] });
    }
  });

  test('a login that stopped working is never shown as refilled, a rate limit or an outage still is', () => {
    const refilled = (last_error: string | null, at = now) => {
      const acc = { ...account, last_error, windows: [meter('Weekly', 0, at > now ? 30 : -1)] };
      return [projectQuota(accountQuota(acc, undefined, now), now, at).available, availabilityTape([acc], now, 60)[0].steps.at(-1)?.available];
    };
    for (const error of ['HTTP 401 Unauthorized', '토큰 갱신 실패 (HTTP 403)']) {
      expect(refilled(error)).toEqual([0, 0]);
      expect(refilled(error, now + 3600000)).toEqual([0, 0]);
    }
    for (const error of [null, 'HTTP 429 refresh later', 'OAuth refresh failed (HTTP 503)', 'refresh timed out']) expect(refilled(error)).toEqual([100, 100]);
    const gemini = { ...account, provider: 'antigravity' as const, last_error: 'HTTP 401', session_5h_mode: 'capped' as const, windows: [
      meter('Gemini 5h', 0, -1), meter('Gemini Weekly', 0, -1), meter('Claude 5h', 90, null), meter('Claude Weekly', 41, 30),
    ] };
    expect(projectQuota(accountQuota(gemini, undefined, now), now, now).available).toBe(41);
  });

  test('a 5h refill still respects the weekly cap and subscription cutoff', () => {
    const acc = { ...account, session_5h_mode: 'capped' as const, windows: [meter('5h', 0, -5), meter('Weekly', 58, 60)],
      billing: { ...account.billing, auto_renew: false }, next_renewal_iso: new Date(now + 60000).toISOString() };
    const quota = accountQuota(acc, undefined, now);
    expect(projectQuota(quota, now, now)).toEqual({ five: 100, week: 58, available: 58, closed: false });
    expect(projectQuota(quota, now, now + 60000).available).toBe(0);
  });

  test('Antigravity selects one pool at the displayed threshold without borrowing missing windows', () => {
    const week = meter('Claude Weekly', 60, 20);
    const select = (pct: number, threshold = 5) => accountQuota({ ...account, provider: 'antigravity', session_5h_mode: 'capped',
      windows: [meter('Gemini 5h', 80, 5), meter('Gemini 5h', pct, 5), week] }, { session_remaining: 80 } as BurnRecommendation, now, threshold);
    expect(select(5.49).pool).toBe('Claude');
    expect(select(5.49).five.pct).toBe(null);
    expect(select(5.5).pool).toBe('Gemini');
    expect(select(5.5).five.pct).toBe(5.5);
    expect(select(5.5).week.pct).toBe(null);
    expect(select(0, 0).pool).toBe('Claude');
    expect(select(0.3, 0).pool).toBe('Gemini');
    const pending = { ...account, provider: 'antigravity' as const, session_5h_mode: 'capped' as const,
      windows: [meter('Gemini 5h', 0, -1), meter('Gemini Weekly', 85, 5), week] };
    expect(accountQuota(pending, undefined, now, 5).pool).toBe('Claude');
    const gemini = { ...meter('Gemini Pro', 4, null), window_seconds: null };
    const claude = { ...meter('Claude Sonnet', 23, null), window_seconds: null };
    const sparse = (windows: QuotaWindow[]) => accountQuota({ ...pending, windows }, undefined, now, 5);
    expect(sparse([gemini, claude]).five.pct).toBe(23);
    expect(sparse([gemini, claude, meter('Gemini 5h', 70, 5)]).five.pct).toBe(70);
    const split = accountQuota({ ...account, provider: 'antigravity', session_5h_mode: 'capped',
      windows: [meter('Gemini 5h', 4, null), week] }, undefined, now, 5);
    expect([split.pool, split.five.pct, split.week.pct]).toEqual(['Claude', null, 60]);
    expect(availabilityTape([{ ...account, provider: 'antigravity', session_5h_mode: 'capped',
      windows: [meter('Gemini 5h', 4, null), week] }], now, 15, 5)[2].current.available).toBe(60);
  });

  test('Antigravity switches back to the refilled Gemini pool without mixing its windows with Claude', () => {
    const acc = { ...account, provider: 'antigravity' as const, session_5h_mode: 'capped' as const, windows: [
      meter('Gemini 5h', 0, 0), meter('Gemini Weekly', 0, -1), meter('Claude 5h', 90, null), meter('Claude Weekly', 41, 30),
    ] };
    for (const clock of [now - 1, now]) {
      const expected = clock < now ? 41 : 100;
      expect(projectQuota(accountQuota(acc, undefined, clock), clock, clock).available).toBe(expected);
      expect(availabilityTape([acc], clock, 15)[2].current.available).toBe(expected);
    }
  });
});

describe('quota forms and messages', () => {
  test('manual Codex sign-in requires the entire callback URL even on an error page', () => {
    const session = { provider: 'codex', workflow: 'manual_code' } as const;
    for (const lang of ['ko', 'en'] as const) {
      const copy = codexManualCode(session, lang);
      expect(copy?.hint.includes('http://localhost:1455/auth/callback?…')).toBe(true);
      expect(copy?.hint.includes(lang === 'ko' ? '오류 화면이 떠도' : 'even if the page shows an error')).toBe(true);
      expect(copy?.placeholder).toBe(lang === 'ko' ? '주소창의 전체 주소 붙여넣기' : 'Paste the entire callback URL');
      expect(codexManualCode({ ...session, workflow: 'browser_callback' }, lang)).toBe(null);
      expect(codexManualCode({ ...session, provider: 'claude' }, lang)).toBe(null);
    }
  });

  test('OAuth completion closes only on its own tab, including a tab change during the delay', () => {
    for (const status of [null, 'waiting', 'failed'] as const) {
      expect(oauthCompletion(status, 'oauth')).toBe(null);
      expect(oauthCompletion(status, 'manual')).toBe(null);
    }
    expect((['oauth', 'manual', 'local', 'oauth'] as const).map(tab => oauthCompletion('completed', tab)))
      .toEqual(['close', 'notice', 'notice', 'close']);
  });

  test('privacy keeps labels and workflow paths out of the editor until explicitly revealed', () => {
    const note = '/Users/owner/private-project';
    const reset = 'reset-owner@example.org';
    const apiReset = { id: 'api', label: 'Reset /Users/owner/Private Project', expires_at: null, source: 'claude_api' };
    const render = (privacy: boolean) => renderToStaticMarkup(createElement(EditAccountModal, {
      account: { ...account, source: 'local_auto', native_app_note: note, banked_resets: withManualReset([apiReset], reset, '', 'id')! },
      browsers: [], lang: 'en', privacy, onClose: () => {}, onSaved: () => {},
    }));
    const masked = render(true);
    expect(masked.includes(account.label)).toBe(false);
    expect(masked.includes(note)).toBe(false);
    expect(masked.includes(reset)).toBe(false);
    expect(masked.includes('Private Project')).toBe(false);
    expect(render(false).includes(apiReset.label)).toBe(true);
    expect(render(false).includes(reset)).toBe(true);
    expect(render(false).includes(note)).toBe(true);
    expect(masked.includes('Reveal &amp; edit')).toBe(true);
    expect(render(false).includes(`value="${account.label}"`)).toBe(true);
  });

  test('live alerts, timeline entries and toasts hide home paths as well as account names', () => {
    const mask = notificationMasker(['Work']);
    for (const path of ['/Users/owner/Private Project/private-project', '/home/owner/private-project']) {
      const message = mask('Work · Could not write ' + path + ' · Retry');
      expect(message.includes('Work')).toBe(false);
      expect(message.includes('owner')).toBe(false);
      expect(message.includes('private-project')).toBe(false);
      expect(message.includes('Could not write')).toBe(true);
      expect(message.includes('Retry')).toBe(true);
    }
  });

  test('the enabled checkbox explains automatic use only for accounts with a login', () => {
    for (const lang of ['ko', 'en'] as const) for (const has_credentials of [true, false]) {
      const html = renderToStaticMarkup(createElement(EditAccountModal, { account: { ...account, has_credentials },
        browsers: [], lang, privacy: false, onClose() {}, onSaved() {} }));
      expect(html.includes(lang === 'ko' ? '계정 자동 전환을 켜면' : 'Automatic switching can use this account')).toBe(has_credentials);
    }
  });

  test('custom weekly capacity preserves zero and exact token counts in the editor', () => {
    for (const tokens of [0, 1_234_567]) {
      const html = renderToStaticMarkup(createElement(EditAccountModal, {
        account: { ...account, billing: { ...account.billing, custom_weekly_tokens: tokens } },
        browsers: [], lang: 'en', privacy: false, onClose: () => {}, onSaved: () => {},
      }));
      const input = html.match(/<input[^>]*placeholder="e\.g\. 18 [^>]*>/)?.[0] ?? '';
      expect(input.includes(`value="${tokens / 1_000_000_000}"`)).toBe(true);
      expect(input.includes('step="any"')).toBe(true);
    }
  });

  test('automatic pricing leaves a newly detected Google plan out of the editor patch', () => {
    for (const plan of [null, 'Google AI Pro']) {
      const opened = { ...account, provider: 'antigravity' as const, plan, billing: { ...account.billing, monthly_cost: null, plan_name: null } };
      const edit = editedPlan(opened, false, plan ?? '');
      expect(JSON.stringify({ plan: edit.plan })).toBe('{}');
      expect(edit.planName).toBe(null);
      expect(editedPlan(opened, true, ' Google AI Ultra ').plan).toBe('Google AI Ultra');
      expect(editedPlan(opened, true, '').plan).toBe('');
    }
  });

  test('manual downgrades update both plan fields and immediately allow a 5h override', () => {
    for (const [provider, plan, next] of [['claude', 'Ultra', 'Pro'], ['codex', 'Pro', 'Plus']] as const) {
      const acc = { ...account, provider, plan, billing: { ...account.billing, plan_name: plan } };
      expect(editedPlan(acc, true, plan).hideSessionOverride).toBe(true);
      expect(editedPlan(acc, true, ` ${next} `)).toEqual({ plan: next, planName: next, hideSessionOverride: false });
      expect(editedPlan({ ...acc, source: 'o_auth' }, true, next)).toEqual({ plan: undefined, planName: next, hideSessionOverride: true });
      // Saved by a version that changed only billing.plan_name: the next save repairs it.
      expect(editedPlan({ ...acc, billing: { ...acc.billing, plan_name: next } }, true, next)).toEqual({ plan: next, planName: next, hideSessionOverride: false });
    }
  });

  test('an unchanged manual plan follows the server mode even when the name check does not know the plan', () => {
    const max = { ...account, provider: 'claude' as const, plan: 'Max 20x', billing: { ...account.billing, plan_name: 'Max 20x' } };
    expect(editedPlan(max, true, 'Max 20x').hideSessionOverride).toBe(true);
    expect(editedPlan(max, true, 'Max 5x').hideSessionOverride).toBe(false);
    expect(editedPlan(max, true, 'Ultra').hideSessionOverride).toBe(true);
    expect(editedPlan({ ...account, session_5h_mode: 'capped' }, true, 'Pro').hideSessionOverride).toBe(false);
  });

  test('a changed manual plan hides the 5h field exactly when the server would drop its value', () => {
    const window = (label: string, window_seconds: number): QuotaWindow => ({ id: label, label, window_seconds, remaining_percent: 50, used_percent: 50, resets_at: null, extra_note: null });
    const week = window('Weekly', 604800), five = window('Session (5h)', 18000);
    const hidden = (provider: 'claude' | 'codex', from: string, to: string, windows: QuotaWindow[]) =>
      editedPlan({ ...account, provider, plan: from, windows, session_5h_mode: undefined, billing: { ...account.billing, plan_name: from } }, true, to).hideSessionOverride;
    for (const name of ['Max 20x', 'max 20×', 'Max $200']) {
      expect(hidden('claude', 'Ultra', name, [week])).toBe(true);
      expect(hidden('claude', 'Pro', name, [five, week])).toBe(false);
      expect(hidden('claude', 'Pro', name, [])).toBe(false);
    }
    expect(hidden('claude', 'Pro', 'Ultra', [five, week])).toBe(true);
    for (const name of ['Pro', 'Pro 20x', 'ChatGPT Pro', 'ProMax']) expect(hidden('codex', 'Plus', name, [week])).toBe(true);
    for (const name of ['Plus', 'Pro Plus', 'Business']) expect(hidden('codex', 'Pro', name, [week])).toBe(false);
    expect(hidden('codex', 'Plus', 'Pro', [five, week])).toBe(false);
  });

  test('an unrelated edit cannot undo a merge or replace synced billing and resets', () => {
    const opened = { ...account, source: 'local_auto' as const, task_tags: ['writing'] };
    const edits = {
      label: 'Renamed', enabled: true, task_tags: ['writing'], native_app_note: '', preferred_browser: 'default',
      manual_banked_resets: [], billing: {
        renewal_day: 4, next_renewal_date: '2027-01-04', monthly_cost: 200, currency: 'USD', plan_name: 'Pro',
        custom_weekly_tokens: null, country: null, extra_credits_is_prepaid: false,
        manual_promo_credits_usd: null, manual_promo_credits_expires_at: null,
      },
    };
    expect(accountPatch(opened, opened.billing, edits)).toEqual({ label: 'Renamed' });
    const priced = { ...edits.billing, monthly_cost: 300 };
    expect(accountPatch(opened, opened.billing, { billing: priced })).toEqual({ billing: { monthly_cost: 300 } });
    const cleared = { ...edits.billing, monthly_cost: null, next_renewal_date: null, country: 'KR' };
    expect(accountPatch(opened, opened.billing, { billing: cleared })).toEqual({
      billing: { monthly_cost: null, next_renewal_date: null, country: 'KR' },
    });
    const inferred = { ...opened, billing: { ...opened.billing, plan_name: null, currency: null } };
    expect(accountPatch(inferred, inferred.billing, edits)).toEqual({ label: 'Renamed' });
    expect(accountPatch(account, account.billing, { plan: 'Pro' })).toEqual({});
    expect(accountPatch(account, account.billing, { plan: 'Plus' })).toEqual({ plan: 'Plus' });
    const changed = {
      enabled: false, task_tags: [], preferred_browser: 'firefox', native_app_note: 'Work',
      manual_banked_resets: withManualReset([], 'One', '', 'a')!, billing: { ...edits.billing, renewal_day: 5 },
    };
    expect(accountPatch(opened, opened.billing, changed)).toEqual({ ...changed, billing: { renewal_day: 5 } });
    const withReset = { ...opened, banked_resets: changed.manual_banked_resets };
    expect(accountPatch(withReset, opened.billing, { manual_banked_resets: [...withReset.banked_resets] })).toEqual({});
    expect(accountPatch(withReset, opened.billing, { manual_banked_resets: [] })).toEqual({ manual_banked_resets: [] });
  });

  test('background billing advances the saved baseline and only updates untouched fields', () => {
    const detail = { renewal_day: 12, next_renewal_date: '2027-01-12', auto_renew: true };
    const sync = billingSyncUpdate(account.billing, { ...detail, interactive: false });
    expect(sync.interactive).toBe(false);
    expect(sync.saved).toEqual({ ...account.billing, ...detail });
    expect([sync.day('23'), sync.date(''), sync.autoRenew(false)]).toEqual(['23', '', false]);
    expect([sync.day('4'), sync.date('2027-01-04')]).toEqual(['12', '2027-01-12']);
    const next = billingSyncUpdate(sync.saved, { interactive: false, renewal_day: 18, auto_renew: false });
    expect([next.day('12'), next.day('23'), next.autoRenew(true)]).toEqual(['18', '23', false]);
    for (const interactive of [true, undefined]) {
      const manual = billingSyncUpdate(account.billing, { ...detail, interactive });
      expect(manual.interactive).toBe(true);
      expect([manual.day('23'), manual.date(''), manual.autoRenew(false)]).toEqual(['12', '2027-01-12', true]);
    }
  });

  test('banked reset Enter ignores composition, WebKit 229, repeat and empty follow-ups', () => {
    const enter = { isComposing: false, keyCode: 13, repeat: false };
    for (const patch of [{ isComposing: true }, { keyCode: 229 }, { repeat: true }]) {
      expect(canAddResetOnEnter({ ...enter, ...patch }, '리셋', '')).toBe(false);
    }
    expect(canAddResetOnEnter(enter, '리셋', '')).toBe(true);
    expect(canAddResetOnEnter(enter, '  ', '')).toBe(false);
    expect(canAddResetOnEnter(enter, '', '2027-01-02T09:00')).toBe(true);
  });

  test('demo cards allow non-button clicks and both states of the reset disclosure', () => {
    const target = (attrs: Record<string, string> | null) => ({
      closest: (selector: string) => selector === 'button' && attrs ? { hasAttribute: (key: string) => Object.hasOwn(attrs, key) } : null,
    });
    expect(demoCardClickAllowed(target(null))).toBe(true);
    expect(demoCardClickAllowed(target({ 'aria-expanded': 'false' }))).toBe(true);
    expect(demoCardClickAllowed(target({ 'aria-expanded': 'true' }))).toBe(true);
    expect(demoCardClickAllowed(target({}))).toBe(false);
    expect(demoCardClickAllowed(target({ 'aria-pressed': 'true' }))).toBe(false);
  });

  test('Save appends the pending reset once, preserving the draft and the existing list for retries', () => {
    const existing = [{ id: 'a', label: 'A', expires_at: null, source: 'manual' }];
    expect(withManualReset(existing, ' ', '', 'b')).toBe(existing);
    expect(withManualReset(existing, ' B ', '', 'b')).toEqual([
      ...existing, { id: 'b', label: 'B', expires_at: null, source: 'manual' },
    ]);
    expect(withManualReset(existing, 'B', 'invalid', 'b')).toBe(null);
    expect(withManualReset(existing, '', '', 'b', true)?.[1].label).toBe('Banked Reset #2');
    expect(existing.length).toBe(1);
  });

  test('a partial date is not a reset with no expiry even when the browser reports an empty value', () => {
    for (const explicit of [true, false]) {
      expect(withManualReset([], 'B', '', 'b', explicit, { badInput: true })).toBe(null);
      expect(withManualReset([], 'B', '', 'b', explicit, { badInput: false })?.length).toBe(1);
    }
  });

  test('early local morning reset and promo expiry keep the exact instant', () => {
    const local = '2026-12-26T01:15';
    const iso = new Date(2026, 11, 26, 1, 15).toISOString();
    expect(withManualReset([], '', local, 'id')).toEqual([{ id: 'id', label: 'Banked Reset #1', expires_at: iso, source: 'manual' }]);
    expect(promoPayload('all', ' Gift ', '  ', 'free_reset', local)).toEqual({
      provider: null, title: 'Gift', description: 'Gift', event_type: 'free_reset', expires_at: iso,
    });
    expect(promoPayload('codex', ' ', '', 'free_reset', '')).toBe(null);
  });

  test('watchlist labels are localized without changing destinations', () => {
    const en = watchlist('en'), ko = watchlist('ko');
    expect(en.some(w => /[가-힣]/.test(w.label))).toBe(false);
    expect(ko.some(w => w.label.includes('리셋'))).toBe(true);
    expect(en.map(w => w.url)).toEqual(ko.map(w => w.url));
  });

  test('the same news snapshot rolls out and expires as the clock advances', () => {
    const reset = {
      id: 'r', provider: 'codex' as const, author: 'A', summary: 'Reset', url: null, announced_at: null,
      target_at: '2026-12-26T11:00:00Z', end_at: '2026-12-26T12:00:00Z', confidence: 85, signal_type: 'announced',
    };
    const snapshot = [reset];
    const target = Date.parse(reset.target_at);
    expect(resetBanners(snapshot, target - 1)).toEqual([{ reset, rolling: false }]);
    expect(resetBanners(snapshot, target)).toEqual([{ reset, rolling: true }]);
    expect(resetBanners(snapshot, Date.parse(reset.end_at))).toEqual([]);
    expect(resetBanners([{ ...reset, end_at: null }], target)).toEqual([]);
  });

  test('a failed dashboard poll labels cached quotas and offers Retry until recovery', () => {
    const render = (error: string | null) => renderToStaticMarkup(createElement(DashboardRefreshWarning, {
      error, lang: 'en', retry: () => {},
    }));
    const warning = render('Failed to read /Users/private');
    expect(warning.includes('last known data')).toBe(true);
    expect(warning.includes('Retry')).toBe(true);
    expect(warning.includes('/Users/private')).toBe(false);
    expect(render(null)).toBe('');
  });

  test('setup waits for both reads and ignores a stale zero count after account recovery', () => {
    expect(needsAccountSetup(null, 0)).toBe(false);
    expect(needsAccountSetup({ accounts: [] })).toBe(false);
    expect(needsAccountSetup({ accounts: [], account_store_unavailable: true }, 0)).toBe(false);
    expect(needsAccountSetup({ accounts: [account] }, 0)).toBe(false);
    expect(needsAccountSetup({ accounts: [] }, 1)).toBe(false);
    expect(needsAccountSetup({ accounts: [] }, 0)).toBe(true);
  });

  test('identical empty account lists still report a change in store availability', () => {
    const empty = { accounts: [] as PublicAccount[] } as DashboardResponse;
    const failed = reconcileDashboard(empty, { ...empty, account_store_unavailable: true });
    expect(failed.account_store_unavailable).toBe(true);
    expect(reconcileDashboard(failed, empty).account_store_unavailable).toBe(undefined);
  });

  test('a successful poll can still report an unreadable account store', () => {
    for (const lang of ['en', 'ko'] as const) {
      const warning = renderToStaticMarkup(createElement(DashboardRefreshWarning, {
        error: null, lang, accountsUnavailable: true, retry: () => {},
      }));
      expect(warning.includes(lang === 'ko' ? '저장된 계정 정보를 읽을 수 없습니다.' : 'Could not read the saved accounts.')).toBe(true);
      expect(warning.includes(lang === 'ko' ? '다시 시도' : 'Retry')).toBe(true);
    }
  });

  test('Chromium, WebKit and Firefox fetch failures point to the local server', () => {
    for (const message of ['Failed to fetch', 'Load failed', 'NetworkError when attempting to fetch resource.']) {
      expect(toastMessage(message, 'ko')).toBe('nocap 서버에 연결할 수 없습니다. 앱 실행 여부를 확인하세요.');
      expect(toastMessage(message, 'en')).toBe('Could not reach nocap server. Check that nocap is running.');
    }
  });

  test('raw timeouts are translated, while a success message containing the same text is preserved', () => {
    expect(toastMessage('request_timeout', 'ko')).toBe('서버 응답 시간이 초과되었습니다');
    expect(toastMessage('request_timeout', 'en')).toBe('Connection timed out');
    expect(toastMessage('"request_timeout" deleted', 'en')).toBe('"request_timeout" deleted');
  });
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(done => { resolve = done; });
  return { promise, resolve };
}

test('a denied clipboard cannot release the provider while sign-in is still starting', async () => {
  const url = deferred<string>();
  const original = Object.getOwnPropertyDescriptor(navigator, 'clipboard');
  const item = Object.getOwnPropertyDescriptor(globalThis, 'ClipboardItem');
  try {
    Object.defineProperty(globalThis, 'ClipboardItem', { configurable: true, value: class {} });
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: {
      write: async () => { throw new Error('denied'); },
    } });
    let error = '';
    const copy = writeSignInUrl(url.promise).catch(e => { error = e.message; });
    await new Promise(resolve => setTimeout(resolve, 0));
    const early = error;
    url.resolve('sign-in-url');
    await copy;
    expect(early).toBe('');
    expect(error).toBe('Could not copy the sign-in link. Use Reopen to continue.');
    expect(await writeSignInUrl(Promise.reject(new Error('start failed'))).catch(e => e.message)).toBe('start failed');
    expect(await writeSignInUrl('existing-url', 'ko').catch(e => e.message)).toBe('로그인 링크를 복사하지 못했습니다. 다시 열기를 눌러 주세요.');
  } finally {
    if (original) Object.defineProperty(navigator, 'clipboard', original); else Reflect.deleteProperty(navigator, 'clipboard');
    if (item) Object.defineProperty(globalThis, 'ClipboardItem', item); else Reflect.deleteProperty(globalThis, 'ClipboardItem');
  }
});

test('the clipboard write starts synchronously and receives a promised plain-text blob', async () => {
  const url = deferred<string>(), writes: string[] = [];
  const original = Object.getOwnPropertyDescriptor(navigator, 'clipboard');
  const item = Object.getOwnPropertyDescriptor(globalThis, 'ClipboardItem');
  class Item { constructor(readonly data: { 'text/plain': Promise<Blob> }) {} }
  try {
    Object.defineProperty(globalThis, 'ClipboardItem', { configurable: true, value: Item });
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: {
      write: async ([entry]: Item[]) => {
        writes.push('write');
        const blob = await entry.data['text/plain'];
        writes.push(blob.type.split(';')[0], await blob.text());
      },
      writeText: async (value: string) => { writes.push(value); },
    } });
    const copy = writeSignInUrl(url.promise);
    expect(writes).toEqual(['write']);
    url.resolve('sign-in-url');
    await copy;
    Reflect.deleteProperty(globalThis, 'ClipboardItem');
    await writeSignInUrl(Promise.resolve('fallback'));
    expect(writes).toEqual(['write', 'text/plain', 'sign-in-url', 'fallback']);
  } finally {
    if (original) Object.defineProperty(navigator, 'clipboard', original); else Reflect.deleteProperty(navigator, 'clipboard');
    if (item) Object.defineProperty(globalThis, 'ClipboardItem', item); else Reflect.deleteProperty(globalThis, 'ClipboardItem');
  }
});

describe('dashboard GET invalidation', () => {
  test('dashboard writes are distinguished from unrelated requests', () => {
    expect(affectsDashboard('/api/accounts/a')).toBe(true);
    expect(affectsDashboard('/api/oauth/sessions/id/code')).toBe(true);
    expect(affectsDashboard('/api/promos')).toBe(true);
    expect(affectsDashboard('/api/harness/threads')).toBe(false);
  });

  test('saving a key detaches the previous API Studio balance request', async () => {
    const original = globalThis.fetch, old = deferred<Response>();
    let gets = 0;
    try {
      globalThis.fetch = async (_, init) => {
        if (init?.method === 'POST') return Response.json({ ok: true });
        return ++gets === 1 ? old.promise : Response.json({ ready_key_count: 1 });
      };
      const first = api.getApiCreditsStatus();
      await api.saveAccountApiKey('a', 'test');
      const next = api.getApiCreditsStatus();
      old.resolve(Response.json({ ready_key_count: 0 }));
      expect((await first).ready_key_count).toBe(0);
      expect((await next).ready_key_count).toBe(1);
    } finally {
      invalidateDashboard();
      globalThis.fetch = original;
    }
  });

  test('deleting an account detaches an analytics GET without aborting it', async () => {
    const original = globalThis.fetch, old = deferred<Response>();
    let gets = 0;
    try {
      globalThis.fetch = async (_, init) => {
        if (init?.method === 'DELETE') return new Response(null, { status: 204 });
        return ++gets === 1 ? old.promise : Response.json({ ...report, by_account: [] });
      };
      const first = api.getAnalytics('90d');
      await api.deleteAccount('a');
      const next = api.getAnalytics('90d');
      old.resolve(Response.json({ ...report, by_account: [{ account_id: 'a' }] }));
      expect(gets).toBe(2);
      expect((await first).by_account?.[0].account_id).toBe('a');
      expect((await next).by_account).toEqual([]);
    } finally {
      invalidateDashboard();
      globalThis.fetch = original;
    }
  });

  test('an edit during body download discards old data without detaching the replacement GET', async () => {
    const original = globalThis.fetch;
    const reading = deferred<void>(), body = deferred<string>(), replacement = deferred<Response>();
    let gets = 0;
    invalidateDashboard();
    try {
      globalThis.fetch = async (_, init) => {
        if (init?.method === 'PATCH') return new Response(null, { status: 204 });
        if (++gets > 1) return replacement.promise;
        const res = new Response();
        res.text = () => { reading.resolve(); return body.promise; };
        return res;
      };
      const stale = api.getDashboard('ko').catch(e => e.name);
      await reading.promise;
      await api.patchAccount('a', { label: 'new' });
      const fresh = api.getDashboard('ko');
      body.resolve('{"accounts":[{"label":"old"}]}');
      expect(await stale).toBe('AbortError');
      const shared = api.getDashboard('ko');
      replacement.resolve(Response.json({ accounts: [{ label: 'new' }] }));
      expect((await fresh).accounts[0].label).toBe('new');
      expect(await shared).toBe(await fresh);
      expect(gets).toBe(2);
    } finally {
      invalidateDashboard();
      globalThis.fetch = original;
    }
  });

  test('a deletion detaches both languages and late responses cannot replace the new cached data', async () => {
    const original = globalThis.fetch;
    const old = deferred<Response>(), oldKo = deferred<Response>();
    const headers: (string | null)[] = [];
    const json = (id: string) => Response.json({ accounts: [{ id }] }, { headers: { etag: id } });
    invalidateDashboard();
    try {
      globalThis.fetch = async (path, init) => {
        if (init?.method === 'DELETE') return new Response(null, { status: 204 });
        if (path === '/api/dashboard?lang=ko') return oldKo.promise;
        headers.push(new Headers(init?.headers).get('If-None-Match'));
        if (headers.length === 1) return json('initial');
        if (headers.length === 2) return old.promise;
        if (headers.length === 3) return json('fresh');
        return new Response(null, { status: 304 });
      };
      await api.getDashboard();
      const stale = Promise.allSettled([api.getDashboard(), api.getDashboard(), api.getDashboard('ko')]);
      await api.deleteAccount('initial');
      const fresh = api.getDashboard();
      expect(headers).toEqual([null, 'initial', null]);
      expect((await fresh).accounts[0].id).toBe('fresh');
      old.resolve(json('stale'));
      oldKo.resolve(json('stale'));
      expect((await stale).map(r => r.status === 'rejected' && r.reason.name)).toEqual(['AbortError', 'AbortError', 'AbortError']);
      expect((await api.getDashboard()).accounts[0].id).toBe('fresh');
      expect(headers.at(-1)).toBe('fresh');
    } finally {
      invalidateDashboard();
      globalThis.fetch = original;
    }
  });
});
