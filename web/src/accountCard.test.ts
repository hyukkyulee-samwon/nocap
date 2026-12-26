import { autoRenewToast } from './App';
import { autoStartState, extraCreditState, promoCreditActive, renewalLabels, showAutoRedeem } from './components/AccountCard';
import { fullBurnWeeksLabel, localSessionCount } from './components/AnalyticsPanel';
import type { QuotaWindow } from './types';

interface BunTestApi {
  test(name: string, fn: () => void): void;
  expect(actual: unknown): { toEqual(expected: unknown): void };
}
const bunTestModuleId: string = 'bun:test';
const { test, expect } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

test('marking a plan as not renewing directs the user to the provider for cancellation', () => {
  expect(autoRenewToast('Work', false, 'ko')).toEqual('"Work" 계정을 nocap에서 해지 예정으로 표시했습니다. 실제 해지는 서비스 웹사이트에서 해야 합니다.');
  expect(autoRenewToast('Work', false, 'en')).toEqual(`Marked "Work" as not renewing in nocap. Cancel the subscription itself on the provider's site.`);
  expect(autoRenewToast('Work', true, 'ko')).toEqual('"Work" 계정을 nocap에서 자동 갱신으로 표시했습니다.');
  expect(autoRenewToast('Work', true, 'en')).toEqual('Marked "Work" as renewing in nocap.');
});

const weekly = (remaining_percent: number): QuotaWindow => ({
  id: 'seven_day', label: 'Weekly', remaining_percent, used_percent: 100 - remaining_percent,
  window_seconds: 604800, resets_at: null, extra_note: null,
});
const now = new Date(2026, 11, 26, 23, 59, 59).getTime();

test('only a primary window rounded to zero signals overage, even when a low window comes first', () => {
  expect([0, 0.4, 0.6, 1, 1.1].map(p => extraCreditState([weekly(p)], false, now)))
    .toEqual(['overage', 'overage', 'low', 'low', null]);
  const session = { ...weekly(0), id: 'five_hour', label: '5h', window_seconds: 18000 };
  expect(extraCreditState([weekly(1), session], false, now)).toEqual('overage');
  expect(extraCreditState([weekly(1), session], true, now)).toEqual('low');
  expect(extraCreditState([{ ...weekly(0), resets_at: new Date(now).toISOString() }], false, now)).toEqual(null);
});

test('promo credits stay visible throughout the local expiry day', () => {
  expect(['2026-12-25', '2026-12-26', '2026-12-27', null].map(d => promoCreditActive(d, now)))
    .toEqual([false, true, true, true]);
});

test('non-renewing plans show elapsed days after the end date', () => {
  expect(renewalLabels(false, -7, 'ko')).toEqual({ label: '구독 종료됨', badge: '· 7일 지남' });
  expect(renewalLabels(false, -7, 'en')).toEqual({ label: 'Ended', badge: '· 7d ago' });
  expect([-1, 0, 1].map(d => renewalLabels(false, d, 'en').badge)).toEqual(['· 1d ago', 'D-Day', 'D-1']);
  expect(renewalLabels(true, 0, 'ko')).toEqual({ label: '재결제', badge: 'D-Day' });
});

test('auto-start pauses on sign-in and rate-limit failures and leaves manual start alone', () => {
  for (const error of ['Google 토큰 갱신 거부 (HTTP 400 Bad Request)', 'Claude API HTTP 401', 'HTTP 429', 'Too Many Requests', 'rate limit']) {
    expect(autoStartState(true, error)).toEqual('paused');
    expect(autoStartState(false, error)).toEqual('manual');
  }
  expect(autoStartState(true, 'Codex HTTP 503')).toEqual('auto');
  expect(autoStartState(true, null)).toEqual('auto');
});

test('automatic redemption must trigger strictly before the effective expiry', () => {
  const expiry = '2026-12-26T12:00:00+09:00';
  expect([-1, 0, 1].map(ms => showAutoRedeem(new Date(Date.parse(expiry) + ms).toISOString(), expiry)))
    .toEqual([true, false, false]);
  expect(showAutoRedeem(null, expiry)).toEqual(false);
});

test('weekly utilization and local session counts use the report threshold and singular form', () => {
  expect(fullBurnWeeksLabel(2, true)).toEqual('95% 이상 사용 2주');
  expect(fullBurnWeeksLabel(2, false)).toEqual('95%+ used in 2 wk');
  expect([0, 1, 2].map(n => localSessionCount(n, 'en'))).toEqual(['0 local sessions', '1 local session', '2 local sessions']);
  expect(localSessionCount(1, 'ko')).toEqual('1회');
});
