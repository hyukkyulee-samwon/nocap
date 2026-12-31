import { buildRunRequest, callSourceLabel, studioNotice } from './components/ApiStudioView';
import { knownErr } from './components/SessionsView';
import type { StudioResultItem } from './types';

interface BunTestApi {
  test(name: string, fn: () => void | Promise<void>): void;
  expect(actual: unknown): { toBe(expected: unknown): void; toEqual(expected: unknown): void };
}
const bunTestModuleId: string = 'bun:test';
const { expect, test } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

test('Studio notices use the UI language and distinguish an empty answer at the length limit', () => {
  for (const text of ['', 'answer']) {
    for (const [code, en, ko] of [
      ['max_tokens', text ? 'The answer was cut off at the length limit.' : 'Thinking used up the length limit, so there is no answer.',
        text ? '길이 제한에 걸려 답변이 중간에 끊겼습니다.' : '길이 제한을 생각하는 데 모두 써서 답변이 없습니다.'],
      ['refusal', 'The model declined to answer.', '모델이 답변을 거절했습니다.'],
      ['blocked', "The provider's safety filter blocked the answer.", '서비스의 안전 필터가 답변을 막았습니다.'],
      ['incomplete', 'The answer ended early.', '답변이 끝까지 오지 않았습니다.'],
      [undefined, '', ''],
    ] as const) {
      expect(studioNotice(code, text, false)).toBe(en);
      expect(studioNotice(code, text, true)).toBe(ko);
    }
  }
});

test('Studio sends only actual replies in chat history and keeps notices out of the request', () => {
  const result: StudioResultItem = {
    provider: 'codex', account_id: 'test', account_label: 'Test', model: 'model', text: '', images: [], citations: [],
    input_tokens: 1, output_tokens: 2, est_cost_usd: 0, latency_ms: 3, failovers: 0, notice: 'max_tokens',
  };
  const req = buildRunRequest({
    mode: 'chat', selectedRoute: 'auto', selectedModel: '', webSearch: false, showSystem: false, systemPrompt: '',
    imageSize: '1024x1024', imageQuality: 'medium', activeCompareProviders: [], readyAccounts: [],
  }, 'continue', [
    { id: '1', mode: 'chat', userPrompt: 'empty reply', results: [result] },
    { id: '2', mode: 'chat', userPrompt: 'question', results: [{ ...result, text: 'partial' }] },
  ]);
  expect(req.messages).toEqual([{ role: 'user', content: 'question' }, { role: 'assistant', content: 'partial' }, { role: 'user', content: 'continue' }]);
});

test('API sessions translate the error frame and preserve provider text including codes', () => {
  const reason = ': rate_limit reported: model does not exist\nMore details';
  for (const [frame, ko] of [
    ['OpenAI Codex rejected the request (status 400)', 'OpenAI Codex에서 요청을 거부했습니다(상태 코드 400)'],
    ['Antigravity rejected the request (status 404)', 'Antigravity에서 요청을 거부했습니다(상태 코드 404)'],
    ['OpenAI response failed', 'OpenAI 응답을 받지 못했습니다'],
    ['Gemini stream failed', 'Gemini 응답을 받는 중에 오류가 발생했습니다'],
  ]) {
    expect(knownErr(frame + reason, false)).toBe(frame + reason);
    expect(knownErr(frame + reason, true)).toBe(ko + reason);
    expect(knownErr(frame, true)).toBe(ko);
    expect(knownErr(frame + reason, true, true)).toBe(undefined);
  }
  const cooldown = 'All eligible API credit accounts are in cooldown. Retry later.';
  expect(knownErr(cooldown, true)).toBe('사용 가능한 모든 API 크레딧 계정이 대기 중입니다. 잠시 후 다시 시도해 주세요.');
  expect(knownErr(cooldown, false)).toBe(cooldown);
  expect(knownErr(cooldown, true, true)).toBe(undefined);
  expect(knownErr('rate_limit', true)).toBe('요청이 너무 많습니다. 잠시 후 다시 시도해 주세요.');
  expect(knownErr('claude_api_key_missing', false)).toBe('The selected Claude account has no API key or is disabled.');
  expect(knownErr('claude_api_key_unreadable', true)).toBe('macOS Keychain에서 Claude API 키를 읽지 못했습니다. 키를 다시 등록해 주세요.');
});

test('the call log identifies each API credit source in both languages', () => {
  for (const [source, en, ko] of [
    ['studio', 'Studio', '스튜디오'], ['proxy', 'Proxy', '프록시'], ['bot_run', 'Bot', '봇'],
    ['claude_harness', 'Session', '세션'], ['session_openai_api', 'Session', '세션'], ['session_gemini_api', 'Session', '세션'],
    ['unknown', 'API', 'API'],
  ]) {
    expect(callSourceLabel(source, false)).toBe(en);
    expect(callSourceLabel(source, true)).toBe(ko);
  }
});

test('Codex writer conflicts are localized without showing thread IDs', () => {
  for (const error of ['thread thread-id already has an active writer', 'CODEX_ACTIVE_WRITER: busy', 'thread-store conflict: busy']) {
    expect(knownErr(error, true)).toBe('다른 Codex 창이 이 대화에 연결돼 있습니다.');
    expect(knownErr(error, false)).toBe('Another Codex window has this chat open for writing.');
  }
});
