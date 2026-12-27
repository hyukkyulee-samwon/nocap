import { nativeOverlayActions, relayCompletion, syncNativeLanguage } from './App';
import { createPromoEditor, nextPromoDraft, promoDraftLocked, promoFormState } from './components/NewsPanel';
import { botDraftSnapshot, formFromSeed, restoreBotDraft } from './components/bots/BotEditorModal';

interface BunMatchers { toBe(expected: unknown): void; toEqual(expected: unknown): void; }
interface BunTestApi { test(name: string, fn: () => void): void; expect(actual: unknown): BunMatchers; }
const bunTestModuleId: string = 'bun:test';
const { expect, test } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

test('the menu receives both Studio language choices and a missing bridge is harmless', () => {
  const messages: unknown[] = [];
  const host = { webkit: { messageHandlers: { nocapSync: { postMessage: (message: unknown) => messages.push(message) } } } };
  syncNativeLanguage('ko', host);
  syncNativeLanguage('en', host);
  syncNativeLanguage('ko', {});
  syncNativeLanguage('ko', { webkit: { messageHandlers: { nocapSync: { postMessage() { throw Error('unavailable'); } } } } });
  expect(messages).toEqual([{ action: 'setLanguage', lang: 'ko' }, { action: 'setLanguage', lang: 'en' }]);
});

test('native view changes keep input dialogs except in demo mode, full navigation always closes them', () => {
  const calls: string[] = [];
  const actions = (demo: boolean) => nativeOverlayActions(view => calls.push(view), () => calls.push('panels'), () => calls.push('forms'), demo);
  const { openView, closeOverlays } = actions(false);
  openView('sessions');
  openView('sessions');
  expect(calls).toEqual(['panels', 'sessions', 'panels', 'sessions']);
  closeOverlays();
  expect(calls.slice(-2)).toEqual(['panels', 'forms']);
  actions(true).openView('sessions');
  expect(calls.slice(-3)).toEqual(['panels', 'forms', 'sessions']);
});

test('a promo survives unmount and a failed save, then clears on success or cancellation', () => {
  const editor = createPromoEditor();
  const fields = { title: ' Promo ', description: '  메모 ', provider: 'claude', eventType: 'double_quota', expiresAt: '2026-12-27T02:05' };
  const leave = editor.subscribe(() => {});
  const { title, ...rest } = fields;
  editor.update({ title });
  editor.update(rest);
  leave();
  expect(editor.snapshot()).toEqual({ ...fields, saving: false, privateOnly: false });
  editor.update('saving');
  expect(editor.snapshot()?.saving).toBe(true);
  editor.update('failed');
  expect(editor.snapshot()).toEqual({ ...fields, saving: false, privateOnly: false });
  editor.update('saving');
  editor.update('saved');
  expect(editor.snapshot()).toBe(null);
  editor.update(fields);
  editor.update('cancel');
  expect(editor.snapshot()).toBe(null);
  editor.update('start');
  expect(editor.snapshot()).toEqual({
    title: '', description: '', provider: 'all', eventType: 'free_reset', expiresAt: '', saving: false, privateOnly: true,
  });
});

test('privacy mode allows Add for a new or entirely private promo and locks drafts edited openly', () => {
  expect(promoDraftLocked(null, true)).toBe(false);
  const started = nextPromoDraft(null, 'start');
  expect(promoDraftLocked(started, true)).toBe(false);
  const draft = nextPromoDraft(started, { title: 'Private promo' }, true);
  expect(draft?.privateOnly).toBe(true);
  expect(promoDraftLocked(draft, true)).toBe(false);
  const open = nextPromoDraft(null, { title: 'Open promo' }, false);
  expect(promoDraftLocked(open, true)).toBe(true);
  expect(promoDraftLocked(open, false)).toBe(false);
  expect(nextPromoDraft(open, 'start')).toBe(open);
  const mixed = nextPromoDraft(draft, { description: 'Open note' }, false);
  expect(promoDraftLocked(mixed, true)).toBe(true);
  expect(promoDraftLocked(nextPromoDraft(mixed, { provider: 'claude' }, true), true)).toBe(true);
});

test('a pending or failed save preserves promo privacy and edits typed during the request', () => {
  const editor = createPromoEditor();
  editor.update({ title: 'Private promo' }, true);
  editor.update('saving');
  expect(editor.snapshot()?.privateOnly).toBe(true);
  editor.update({ description: 'Still typing' }, true);
  expect(editor.snapshot()?.saving).toBe(true);
  editor.update('failed');
  expect(editor.snapshot()?.privateOnly).toBe(true);
  expect(editor.snapshot()?.description).toBe('Still typing');
  expect(promoDraftLocked(editor.snapshot(), true)).toBe(false);
});

test('switching privacy on hides an already open promo without discarding it', () => {
  const editor = createPromoEditor();
  editor.update({ title: 'Open promo' });
  expect(promoFormState(editor.snapshot(), true, true)).toEqual({ draft: null, addLocked: true });
  expect(promoFormState(editor.snapshot(), true, false).draft?.title).toBe('Open promo');
  expect(promoFormState(editor.snapshot(), false, false)).toEqual({ draft: null, addLocked: false });
});

test('a successful promo save only clears the revision that was submitted', () => {
  const editor = createPromoEditor();
  editor.update({ title: 'Original' });
  editor.update('saving');
  editor.update({ title: 'Later edit' });
  editor.update('saved');
  expect(editor.snapshot()?.title).toBe('Later edit');
  expect(editor.snapshot()?.saving).toBe(false);
  editor.update('saving');
  editor.update('saved');
  expect(editor.snapshot()).toBe(null);
});

test('only the still-open relay navigates on success and handles its own error', () => {
  const source = { source_thread_id: 'first' };
  expect(relayCompletion(source, source, 'target', 'en')).toEqual({ kind: 'thread', threadId: 'target' });
  expect(relayCompletion(source, source, null, 'en')).toBe(null);
  expect(relayCompletion(null, source, null, 'en', 'Preview expired.')).toEqual({ kind: 'toast', message: 'Relay handoff failed · Preview expired.' });
  for (const current of [null, { ...source }, { source_thread_id: 'second' }]) {
    expect(relayCompletion(current, source, 'target', 'en')).toEqual({ kind: 'toast', message: 'Relay chat started.' });
    expect(relayCompletion(current, source, null, 'ko')).toEqual({ kind: 'toast', message: '릴레이 대화를 시작하지 못했습니다.' });
  }
});

test('leaving Bots captures every raw control and keeps the original baseline across repeated Undo', () => {
  const seed = { mode: 'create', defaultCwd: '/project' } as const;
  const baseline = formFromSeed(seed, false);
  const form = { ...baseline, name: 'draft', prompt: '  draft\n본문\n', everyMins: '07', notifySuccess: true };
  const first = botDraftSnapshot(seed, form, baseline, false)!;
  expect(first.form).toEqual(form);
  const restored = restoreBotDraft(first, []);
  expect(restored.draft).toEqual(form);
  const edited = { ...form, prompt: '두 번째 수정' };
  const second = botDraftSnapshot(restored, edited, formFromSeed(restored, false), false)!;
  expect(second.seed).toEqual(seed);
  expect(second.form).toEqual(edited);
  expect(second.prompt).toBe(edited.prompt);
});

test('leaving a clean, closed, uninitialized or saving editor creates no Undo offer', () => {
  const seed = { mode: 'create' } as const;
  const baseline = formFromSeed(seed, true);
  const form = { ...baseline, enabled: !baseline.enabled };
  expect(botDraftSnapshot(seed, baseline, baseline, false)).toBe(null);
  expect(botDraftSnapshot(null, form, baseline, false)).toBe(null);
  expect(botDraftSnapshot(seed, form, null, false)).toBe(null);
  expect(botDraftSnapshot(seed, form, baseline, true)).toBe(null);
  expect(botDraftSnapshot(seed, form, baseline, false)?.form).toEqual(form);
});
