import { abortStudioRun, balanceLoadNotice, shouldRestorePromptFocus, studioActionBlocked, studioDeleteStep, studioInput, syncWebBalance } from './components/ApiStudioView';
import { handlePaletteKeyDown } from './components/InstrumentPrimitives';
import { isNotificationRowKey, notificationDisplayText, notificationWriteAction } from './components/NotificationHistoryPanel';
import { dialogReturnTarget, focusDialog, notificationMasker, notificationPreview, preventRepeatedEnter, trapTab } from './components/modalShared';
import { maskIdentity } from './utils';
import type { ApiCreditPoolAccount } from './types';
import { demoBlocksNotification } from './App';

interface BunMatchers { toBe(expected: unknown): void; toEqual(expected: unknown): void; }
interface BunTestApi { test(name: string, fn: () => void | Promise<void>): void; expect(actual: unknown): BunMatchers; }
const bunTestModuleId: string = 'bun:test';
const { expect, test } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

test('a failed balance refresh warns about cached figures until success and keeps first-load Retry', () => {
  const error = 'offline';
  expect(balanceLoadNotice(error, false, false)).toEqual({ message: error, retry: true });
  expect(balanceLoadNotice(error, true, false)).toEqual({ message: 'Could not update balances. Showing the last known balances.', retry: false });
  expect(balanceLoadNotice(error, true, true)).toEqual({ message: '잔액을 갱신하지 못해 마지막으로 확인한 잔액을 표시합니다.', retry: false });
  expect(balanceLoadNotice(null, true, false)).toBe(null);
  expect(balanceLoadNotice(null, false, true)).toBe(null);
});

test('demo blocks explicit notification writes and silently skips marking a followed link read', () => {
  expect(notificationWriteAction(true)).toBe('block');
  expect(notificationWriteAction(true, true)).toBe('skip');
  expect(notificationWriteAction(false)).toBe('write');
  expect(notificationWriteAction(false, true)).toBe('write');
});

test('demo blocks opening real chats in native apps and account switches but allows masked views', () => {
  for (const action of ['open_session_chat', 'switch_account:claude:backup']) expect(demoBlocksNotification(action)).toBe(true);
  for (const action of ['open_sessions', 'open_thread:abc', 'bot_needs_you:id', 'open_update']) expect(demoBlocksNotification(action)).toBe(false);
});

test('palette Tab cycles between search and ESC even with enabled result buttons, except during IME', () => {
  const calls: string[] = [];
  const control = (name: string, tabIndex = 0) => ({
    tabIndex, matches: () => false, getClientRects: () => [{}], focus: () => calls.push(name),
  });
  const search = control('search'), close = control('ESC'), result = control('result', -1);
  const dialog = { contains: () => true, querySelectorAll: () => [search, close, result] };
  const tab = (shiftKey: boolean, isComposing = false, keyCode = 9) => handlePaletteKeyDown({
    key: 'Tab', keyCode, shiftKey, nativeEvent: { isComposing }, currentTarget: dialog, target: shiftKey ? search : close,
    preventDefault: () => calls.push('prevented'),
  } as unknown as React.KeyboardEvent<HTMLDivElement>);
  tab(false, true);
  tab(true, false, 229);
  expect(calls).toEqual([]);
  tab(false);
  tab(true);
  expect(calls).toEqual(['prevented', 'search', 'prevented', 'ESC']);
});

test('API Studio can reclaim focus after Stop disappears only when the keyboard is free', () => {
  const body = new EventTarget(), field = new EventTarget();
  expect(shouldRestorePromptFocus(false, body, body)).toBe(true);
  expect(shouldRestorePromptFocus(false, null, body)).toBe(true);
  expect(shouldRestorePromptFocus(false, field, body)).toBe(false);
  expect(shouldRestorePromptFocus(true, field, body)).toBe(false);
  expect(shouldRestorePromptFocus(true, body, body)).toBe(false);
  expect(shouldRestorePromptFocus(true, null, body)).toBe(false);
});

test('demo blocks both clicks for regular and Admin keys, even when deletion was armed before switching', () => {
  const notices: string[] = [];
  const mode = { presentationMode: true, onDemoBlocked: () => notices.push('blocked') };
  for (const which of ['key', 'admin'] as const) {
    expect(studioDeleteStep(studioActionBlocked(mode), null, which)).toBe('block');
    expect(studioDeleteStep(studioActionBlocked(mode), which, which)).toBe('block');
    expect(studioDeleteStep(false, null, which)).toBe('confirm');
    expect(studioDeleteStep(false, which, which)).toBe('delete');
  }
  expect(notices.length).toBe(4);
  expect(studioActionBlocked({ presentationMode: true })).toBe(true);
  expect(studioActionBlocked({ ...mode, presentationMode: false })).toBe(false);
  expect(notices.length).toBe(4);
});

test('holding Enter cannot confirm key deletion on the same button', () => {
  const prevented: string[] = [];
  for (const [key, repeat] of [['Enter', false], ['Enter', true], [' ', true], ['Enter', false]] as const) {
    preventRepeatedEnter({ key, repeat, preventDefault: () => prevented.push(key) });
  }
  expect(prevented).toEqual(['Enter']);
});

test('live balance checks current demo mode before setting busy, posting account details or opening a browser', () => {
  const acc = { account_id: 'a', provider: 'codex', email: 'private@company.test', balance_url: 'https://billing.test' } as ApiCreditPoolAccount;
  for (const native of [false, true]) {
    const calls: unknown[] = [];
    const host = {
      __nocapNativeApiCreditBalance: native,
      webkit: { messageHandlers: { nocapApiCreditBalance: { postMessage: (msg: unknown) => calls.push(msg) } } },
      open: (url?: string | URL) => { calls.push(url); return null; },
    };
    const mode = { presentationMode: false, onDemoBlocked: () => calls.push('blocked') };
    const sync = () => syncWebBalance(mode, acc, id => calls.push(id), host);
    mode.presentationMode = true;
    sync();
    expect(calls).toEqual(['blocked']);
    mode.presentationMode = false;
    sync();
    expect(calls).toEqual(native
      ? ['blocked', 'a', { accountId: 'a', provider: 'codex', email: acc.email, interactive: true }]
      : ['blocked', acc.balance_url]);
  }
});

test('demo mode cannot stop a live API request', () => {
  const controller = new AbortController();
  const calls: string[] = [];
  abortStudioRun({ presentationMode: true, onDemoBlocked: () => calls.push('blocked') }, controller);
  expect(calls).toEqual(['blocked']);
  expect(controller.signal.aborted).toBe(false);
  abortStudioRun({ presentationMode: false }, controller);
  expect(controller.signal.aborted).toBe(true);
});

test('demo mode blanks Studio and key inputs and leaves the stored drafts intact', () => {
  for (const value of ['system instructions', 'unsent draft', 'key draft', 'admin draft']) {
    expect(studioInput(value, true)).toEqual({ value: '', readOnly: true });
    expect(studioInput(value, true, true)).toEqual({ value: '', readOnly: true });
    expect(studioInput(value, false, true)).toEqual({ value, readOnly: true });
    expect(studioInput(value, false)).toEqual({ value, readOnly: false });
  }
});

test('closing History never returns focus to the composer after Settings has taken it', () => {
  const composer = { isConnected: true } as HTMLElement, gear = {}, settings = {}, body = {};
  const doc = { activeElement: gear, body };
  const panel = { ownerDocument: doc, contains: (node: unknown) => node === gear || node === panel } as unknown as HTMLElement;
  expect(dialogReturnTarget(panel, composer)).toBe(composer);
  doc.activeElement = body;
  expect(dialogReturnTarget(panel, composer)).toBe(composer);
  expect(dialogReturnTarget(panel, { isConnected: false } as HTMLElement)).toBe(null);
  doc.activeElement = settings;
  expect(dialogReturnTarget(panel, composer)).toBe(null);
});

test('closing Settings returns focus to the composer when History closed with the gear that opened it', () => {
  const doc: { activeElement: FakeElement | null; body: unknown } = { activeElement: null, body: {} };
  class FakeElement {
    name: string;
    isConnected = true;
    ownerDocument = doc;
    constructor(name: string) { this.name = name; }
    focus() { doc.activeElement = this; }
    contains(node: unknown) { return node === this; }
    querySelector() { return null; }
  }
  const saved = (['document', 'HTMLElement'] as const).map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  Object.defineProperty(globalThis, 'document', { configurable: true, value: doc });
  Object.defineProperty(globalThis, 'HTMLElement', { configurable: true, value: FakeElement });
  try {
    const composer = new FakeElement('composer'), gear = new FakeElement('gear'), settings = new FakeElement('settings');
    const openAndClose = () => {
      const close = focusDialog(settings as unknown as HTMLElement, gear as unknown as HTMLElement);
      const opened = doc.activeElement?.name;
      close();
      return [opened, doc.activeElement?.name];
    };
    gear.focus();
    expect(openAndClose()).toEqual(['settings', 'gear']);
    // History's cleanup runs before Settings takes the focus: it hands the focus back and the gear is gone.
    composer.focus();
    gear.isConnected = false;
    expect(openAndClose()).toEqual(['settings', 'composer']);
  } finally {
    for (const [key, descriptor] of saved) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  }
});

test('private notification text omits chat and bot details but retains masked quota and switch messages', () => {
  const labels = ['Work', 'private@company.test'], display = notificationDisplayText(true, labels);
  const full = notificationDisplayText(false, labels);
  const attempt = { title: 'Auto-redeem · Work', body: 'Reset redeemed' };
  expect(notificationPreview(attempt, true)).toEqual(attempt);
  const suggestion = { action: 'switch_account:codex:old', title: '⚡ OpenAI Codex · Suggested account switch', body: 'Secret Project (5%) → New (80%)' };
  for (const ko of [false, true]) {
    const title = ko ? 'Codex · 계정 자동 전환 · 0% · 계정 전환 완료' : 'Codex · Automatic account switching · 0% · Account switched';
    const note = ko ? 'Codex 앱을 다시 열어 주세요.' : 'Reopen the Codex app.';
    const names = ko ? 'pro@old.test (0%) → pro@new.test (88%)' : 'pro-02 (0%) → pro (88%)';
    const alert = { action: 'open_account_switching', title, body: names + '\n' + note };
    const privateText = notificationDisplayText(true, [], ko);
    expect(privateText(alert)).toEqual({ title, body: note });
    expect(notificationPreview({ ...alert, body: '\n' + note }, true, ko)).toEqual({ title, body: note });
    expect(privateText({ ...alert, body: names }).body).toBe('');
    expect(privateText({ ...suggestion, body: names })).toEqual({ title: ko ? 'Codex · 계정 전환 제안' : 'Codex · Suggested account switch', body: '' });
    expect(full(alert).body).toBe(alert.body);
  }
  const legacy = { action: 'open_dashboard', title: '⚡ Claude 0% 자동 페일오버 완료', body: suggestion.body };
  expect(display({ ...legacy, title: '⚡ OpenAI Codex 0% 자동 페일오버 완료' }).title).toBe('Codex · Account switched automatically');
  expect(full(legacy)).toEqual({ title: 'Claude · Account switched automatically', body: '' });
  expect(notificationDisplayText(true, [], true)(legacy).title).toBe('Claude · 계정 자동 전환 완료');
  expect(display({ ...legacy, title: 'Codex · Secret Project', body: 'No backup account is available after checking quota.' }).title).toBe('Codex · No other account available.');
  for (const action of ['open_session_chat', 'open_sessions', 'open_thread:abc', 'bot_run_done:abc', 'bot_needs_you', 'open_bots']) {
    const text = { title: '완료 · private project · subject', body: 'opening prompt or result' };
    const alert = { action, ...text };
    expect(notificationPreview(alert, false)).toEqual(text);
    expect(notificationPreview(alert, true)).toEqual({ title: '완료', body: '' });
    expect(notificationPreview(alert, false)).toEqual(text);
    expect(display({ action, ...text })).toEqual({ title: '완료', body: '' });
    expect(full({ action, ...text })).toEqual(text);
    expect(display({ action, title: 'Done', body: text.body })).toEqual({ title: 'Done', body: '' });
  }
  const text = { title: 'Quota · Work', body: 'private@company.test · 50% left' };
  const quota = { action: 'open_dashboard', ...text };
  expect(notificationPreview(quota, true)).toEqual(text);
  expect(display(quota)).toEqual({
    title: 'Quota · ' + maskIdentity(labels[0], true), body: maskIdentity(labels[1], true) + ' · 50% left',
  });
  expect(full(quota)).toEqual(text);
});

test('privacy masks punctuation inside a home path and keeps the following quota detail', () => {
  for (const label of ['/Users/owner/개발·운영/client', '/home/owner/Work—Private/client']) {
    const body = label + ' · 50% left';
    expect(notificationDisplayText(true, [label])({ action: 'open_dashboard', title: 'Quota', body }).body).toBe('~/••• · 50% left');
    expect(notificationMasker([label])(body)).toBe('~/••• · 50% left');
  }
});

test('only the focused notification row owns its activation keys', () => {
  const row = new EventTarget(), read = new EventTarget();
  for (const key of ['Enter', ' ']) {
    expect(isNotificationRowKey(key, row, row)).toBe(true);
    expect(isNotificationRowKey(key, read, row)).toBe(false);
  }
  expect(isNotificationRowKey('Tab', row, row)).toBe(false);
});

test('dialog Tab wraps at the edges and recovers when WebKit skips controls', async () => {
  let focused = '', prevented = false;
  const control = (name: string, disabled = false, visible = true, tabIndex = 0) => ({
    tabIndex, matches: () => disabled, getClientRects: () => visible ? [{}] : [], focus: () => { focused = name; },
  });
  const first = control('first'), middle = control('middle'), last = control('last'), outside = control('outside');
  const controls = [control('disabled', true), first, middle, last, control('hidden', false, false), control('skipped', false, true, -1)];
  const dialog = { isConnected: true, contains: (node: unknown): boolean => node === dialog || controls.some(c => c === node), querySelectorAll: () => controls };
  const saved = Object.getOwnPropertyDescriptor(globalThis, 'document'), doc = { activeElement: dialog as object };
  const press = (target: object, shiftKey = false, key = 'Tab', defaultPrevented = false) => {
    focused = ''; prevented = false; doc.activeElement = target;
    trapTab({ key, shiftKey, defaultPrevented, target, currentTarget: dialog, preventDefault: () => { prevented = true; } } as unknown as React.KeyboardEvent<HTMLElement>);
    return [prevented, focused];
  };
  const afterTab = async (landing: object) => {
    doc.activeElement = landing;
    await new Promise(resolve => setTimeout(resolve, 0));
    return focused;
  };
  Object.defineProperty(globalThis, 'document', { configurable: true, value: doc });
  try {
    expect(press(outside)).toEqual([false, '']);
    expect(await afterTab(outside)).toBe('');
    expect(press(dialog)).toEqual([false, '']);
    expect(await afterTab(middle)).toBe('');
    expect(press(dialog)).toEqual([false, '']);
    expect(await afterTab(outside)).toBe('first');
    expect(press(dialog, true)).toEqual([true, 'last']);
    expect(press(first, true)).toEqual([true, 'last']);
    expect(press(last)).toEqual([true, 'first']);
    expect(press(middle)).toEqual([false, '']);
    expect(await afterTab(outside)).toBe('last');
    expect(press(middle, true)).toEqual([false, '']);
    expect(await afterTab(outside)).toBe('first');
    expect(press(first)).toEqual([false, '']);
    expect(await afterTab(outside)).toBe('middle');
    expect(press(last, true)).toEqual([false, '']);
    expect(await afterTab(outside)).toBe('middle');
    expect(press(first)).toEqual([false, '']);
    dialog.isConnected = false;
    expect(await afterTab(outside)).toBe('');
    dialog.isConnected = true;
    expect(press(last, false, 'Enter')).toEqual([false, '']);
    expect(press(last, false, 'Tab', true)).toEqual([false, '']);
    controls.length = 0;
    expect(press(dialog)).toEqual([true, '']);
  } finally {
    if (saved) Object.defineProperty(globalThis, 'document', saved);
    else Reflect.deleteProperty(globalThis, 'document');
  }
});
