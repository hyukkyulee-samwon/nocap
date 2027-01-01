import { createVoiceController } from './components/studio/useVoice';

interface BunTestApi {
  test(name: string, fn: () => void): void;
  expect(actual: unknown): { toBe(expected: unknown): void; toEqual(expected: unknown): void };
  spyOn(target: object, name: string): { mockImplementation(fn: (...args: any[]) => unknown): { mockRestore(): void } };
}
const bunTestModuleId: string = 'bun:test';
const { test, expect, spyOn } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

function nativeSession(engine = 'koasr', prefix = '기존 초안') {
  const messages: Record<string, unknown>[] = [], drafts: string[] = [], errors: string[] = [], sends: string[] = [], phases: string[] = [];
  const voice = createVoiceController({ postMessage: msg => messages.push(msg) }, undefined, {
    current: { ko: true, onLiveDraft: text => drafts.push(text), onError: text => errors.push(text) },
  }, phase => phases.push(phase));
  voice.startListening(prefix);
  const requestId = String(messages[0].requestId);
  const ready = () => voice.receive({ type: 'listening', engine, requestId });
  const speak = (text: string) => voice.receive({ type: 'result', text, isFinal: false, requestId });
  const end = (text: string, needsReview?: boolean) => voice.receive({ type: 'end', text, needsReview, requestId });
  const send = () => voice.deferSend(text => sends.push(text));
  return { voice, requestId, ready, speak, end, send, messages, drafts, errors, sends, phases };
}

test('KoASR replaces previews, retains paused speech and waits for the last words of an explicit Send', () => {
  const v = nativeSession();
  v.ready(); v.speak('테스트'); v.speak('테스트하고 배포');
  expect(v.send()).toBe(true);
  v.voice.deferSend(() => { throw new Error('duplicate Send'); });
  expect(v.messages.map(m => m.action)).toEqual(['start', 'stop']);
  expect([v.messages[0].autoSendOnSilence, v.messages[1].autoSend]).toEqual([false, false]);
  expect(v.sends).toEqual([]);
  v.end('테스트하고 배포하지 마');
  v.end('늦게 온 중복');
  expect(v.drafts).toEqual(['기존 초안 테스트', '기존 초안 테스트하고 배포', '기존 초안 테스트하고 배포하지 마']);
  expect(v.sends).toEqual(['기존 초안 테스트하고 배포하지 마']);
  expect(v.phases).toEqual(['starting', 'local', 'sendPending', 'idle']);
});

test('Done alone keeps a draft and Send before the first preview consumes the final result', () => {
  const done = nativeSession();
  done.ready(); done.voice.finishListening(); done.end('git status');
  expect(done.sends).toEqual([]);
  expect(done.drafts).toEqual(['기존 초안 git status']);
  const early = nativeSession('koasr', '');
  early.ready(); early.send(); early.end('git status');
  expect(early.sends).toEqual(['git status']);
});

test('Send after manual Stop waits for one final and never issues a second stop', () => {
  const v = nativeSession();
  v.ready(); v.speak('앞부분'); v.voice.finishListening();
  expect(v.send()).toBe(true);
  expect(v.send()).toBe(true);
  expect(v.phases).toEqual(['starting', 'local', 'finishing', 'sendPending']);
  v.end('앞부분과 뒷부분');
  expect(v.messages.map(m => m.action)).toEqual(['start', 'stop']);
  expect(v.sends).toEqual(['기존 초안 앞부분과 뒷부분']);
});

test('unconfirmed speech never submits a typed prefix or preview, and warns only on Send', () => {
  for (const send of [true, false]) {
    for (const preview of ['', '미리보기']) {
      const v = nativeSession();
      v.ready(); if (preview) v.speak(preview);
      if (send) v.send(); else v.voice.finishListening();
      v.end('  '); v.end('늦은 결과');
      expect(v.sends).toEqual([]);
      expect(v.drafts).toEqual(preview ? ['기존 초안 미리보기'] : []);
      expect(v.errors.length).toBe(send ? 1 : 0);
      if (send) expect(v.errors[0].includes('전송하지 않았습니다')).toBe(true);
      expect(v.phases.at(-1)).toBe('idle');
    }
    const v = nativeSession();
    v.ready(); v.speak('이전 문장');
    if (send) v.send(); else v.voice.finishListening();
    v.end('이전 문장과 마지막 문장', true);
    expect(v.drafts.at(-1)).toBe('기존 초안 이전 문장과 마지막 문장');
    expect(v.sends).toEqual([]);
    expect(v.errors.length).toBe(send ? 1 : 0);
    expect(v.phases.at(-1)).toBe('idle');
  }
});

test('typing or switching chats drops pending Send, Cancel restores the starting draft', () => {
  const v = nativeSession();
  v.ready(); v.speak('앞부분'); v.send();
  expect(v.voice.commitForImmediateSend()).toBe('기존 초안 앞부분');
  v.voice.startListening('다른 채팅');
  v.end('이전 채팅의 최종 결과');
  expect(v.sends).toEqual([]);
  expect(v.drafts).toEqual(['기존 초안 앞부분']);
  v.voice.cancelListening();
  expect(v.drafts.at(-1)).toBe('다른 채팅');
  const cancel = nativeSession();
  cancel.ready(); cancel.speak('받아쓰기'); cancel.send(); cancel.voice.cancelListening(); cancel.end('취소된 결과');
  expect(cancel.drafts).toEqual(['기존 초안 받아쓰기', '기존 초안']);
  expect(cancel.sends).toEqual([]);
});

test('KoASR failure and WebKit timeout both preserve previews without sending them', () => {
  let timeout!: () => void;
  const timer = spyOn(globalThis, 'setTimeout').mockImplementation((callback, ms) => {
    expect(ms).toBe(6000); timeout = callback; return 0;
  });
  try {
    for (const failure of ['timeout', 'native']) {
      const v = nativeSession();
      v.ready(); v.speak('진행 중'); v.send();
      if (failure === 'native') v.voice.receive({ type: 'error', requestId: v.requestId, code: 'local-recognition-failed' });
      timeout(); v.end('늦게 온 최종 결과');
      expect(v.errors.length).toBe(1);
      expect(v.errors[0].includes('초안')).toBe(true);
      expect(v.sends).toEqual([]);
      expect(v.drafts).toEqual(['기존 초안 진행 중']);
      expect(v.phases.at(-1)).toBe('idle');
    }
  } finally { timer.mockRestore(); }
});

test('Apple fallback preserves immediate Send and starting can still be stopped', () => {
  const v = nativeSession('apple');
  v.ready(); v.speak('인식 결과');
  expect(v.send()).toBe(false);
  expect(v.voice.commitForImmediateSend()).toBe('기존 초안 인식 결과');
  expect(v.messages.map(m => m.action)).toEqual(['start', 'cancel']);
  const starting = nativeSession();
  starting.voice.finishListening(); starting.ready(); starting.voice.finishListening();
  expect(starting.phases).toEqual(['starting', 'finishing']);
  expect(starting.voice.local).toBe(false);
  expect(starting.messages.map(m => m.action)).toEqual(['start', 'stop']);
  starting.end('');
  expect(starting.phases).toEqual(['starting', 'finishing', 'idle']);
});

test('one native stop immediately hides listening, keeps the active engine and still accepts final words', () => {
  for (const engine of ['koasr', 'apple']) {
    const v = nativeSession(engine);
    v.ready();
    v.voice.receive({ type: 'level', level: 0.7, requestId: v.requestId });
    expect(v.voice.level).toBe(0.7);
    v.voice.finishListening();
    expect(v.phases.at(-1)).toBe('finishing');
    v.voice.finishListening();
    v.voice.receive({ type: 'listening', engine: engine === 'koasr' ? undefined : 'koasr', requestId: v.requestId });
    v.voice.receive({ type: 'level', level: 0.8, requestId: v.requestId });
    expect(v.phases.at(-1)).toBe('finishing');
    expect(v.voice.local).toBe(engine === 'koasr');
    expect(v.voice.level).toBe(0);
    expect(v.messages.map(m => m.action)).toEqual(['start', 'stop']);
    v.end('마지막 내용');
    expect(v.drafts).toEqual(['기존 초안 마지막 내용']);
    expect(v.sends).toEqual([]);
    expect(v.phases.at(-1)).toBe('idle');
    expect(v.voice.local).toBe(false);
  }
});

test('a missing end during Apple recognition or microphone startup leaves the draft intact and releases the mic', () => {
  let expire!: () => void;
  const timer = spyOn(globalThis, 'setTimeout').mockImplementation((callback, ms) => {
    expect(ms).toBe(1200); expire = callback; return 0;
  });
  try {
    for (const started of [true, false]) {
      const v = nativeSession('apple');
      if (started) { v.ready(); v.speak('미리보기'); }
      v.voice.finishListening(); v.voice.finishListening();
      expire(); v.end('늦은 응답');
      expect(v.messages.map(m => m.action)).toEqual(['start', 'stop', 'cancel']);
      expect(v.phases.at(-1)).toBe('idle');
      expect(v.drafts).toEqual(started ? ['기존 초안 미리보기'] : []);
      expect(v.errors.length).toBe(1);
      expect(v.sends).toEqual([]);
    }
  } finally { timer.mockRestore(); }
});

test('browser stop is immediate and idempotent even if the start callback is late or end never arrives', () => {
  let start!: () => void, end!: () => void, expire!: () => void, stops = 0;
  class BrowserSpeech {
    lang = '';
    interimResults = false;
    continuous = false;
    onstart: (() => void) | null = null;
    onend: (() => void) | null = null;
    onresult = null;
    onerror = null;
    start() { start = this.onstart!; end = this.onend!; }
    stop() { stops++; }
    abort() {}
  }
  const timer = spyOn(globalThis, 'setTimeout').mockImplementation((callback, ms) => {
    expect(ms).toBe(260); expire = callback; return 0;
  });
  try {
    for (const started of [true, false]) {
      const phases: string[] = [];
      const v = createVoiceController(undefined, BrowserSpeech, {
        current: { ko: true, onLiveDraft() {}, onError() { throw new Error('unexpected browser error'); } },
      }, phase => phases.push(phase));
      v.startListening('기존 초안');
      if (started) start();
      v.finishListening(); v.finishListening(); start();
      expect(phases.at(-1)).toBe('finishing');
      expect(v.local).toBe(false);
      if (started) end();
      expire(); end();
      expect(phases).toEqual(started ? ['starting', 'listening', 'finishing', 'idle'] : ['starting', 'finishing', 'idle']);
    }
    expect(stops).toBe(2);
  } finally { timer.mockRestore(); }
});
