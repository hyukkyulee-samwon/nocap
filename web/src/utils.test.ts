import { formatAccountError, formatUserFriendlyError, shortTimeZoneName } from './utils';

interface BunTestApi {
  test(name: string, fn: () => void): void;
  expect(actual: unknown): { toEqual(expected: unknown): void };
}
const bunTestModuleId: string = 'bun:test';
const { test, expect } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

for (const lang of ['ko', 'en'] as const) {
  test(`rejected account logins share the existing sign-in title and recovery hint (${lang})`, () => {
    const expired = formatUserFriendlyError('HTTP 401', lang);
    for (const raw of [
      'Claude 토큰 갱신 거부 (HTTP 400 Bad Request)', 'Google 토큰 갱신 거부 (HTTP 400 Bad Request)',
      'Codex 토큰 갱신 거부 (HTTP 401 Unauthorized)', 'Claude OAuth 토큰이 없습니다',
      'Antigravity OAuth 토큰이 없습니다', 'Google refresh token 없음 — 재로그인 필요', 'Claude API HTTP 403 Forbidden',
    ]) expect(formatAccountError(raw, lang)).toEqual(expired);
    for (const raw of ['Claude 토큰 갱신 거부 (HTTP 400 Bad Request)', 'Claude API HTTP 403 Forbidden']) {
      expect(formatUserFriendlyError(raw, lang).title).toEqual(raw);
    }
  });

  test(`account errors keep non-login failures intact (${lang})`, () => {
    for (const raw of ['Claude API HTTP 429 Too Many Requests', 'Codex HTTP 503', 'Claude API HTTP 400 Bad Request',
      'Google 토큰 갱신 거부 (HTTP 503)', '토큰 갱신을 보류했습니다', 'Claude 응답 시간이 초과되었습니다', 'Google connection refused']) {
      expect(formatAccountError(raw, lang)).toEqual(formatUserFriendlyError(raw, lang));
    }
  });
}

test('short zone names follow the reset date across daylight saving changes', () => {
  const jan = new Date('2026-01-12T12:00:00Z'), jul = new Date('2026-07-12T12:00:00Z');
  expect(shortTimeZoneName(jan, 'America/New_York', 300)).toEqual('EST');
  expect(shortTimeZoneName(jul, 'America/New_York', 240)).toEqual('EDT');
  expect(shortTimeZoneName(jan, 'America/New_York', 300)).toEqual('EST');
  expect(shortTimeZoneName(jul, 'Asia/Seoul', -540)).toEqual('KST');
});
