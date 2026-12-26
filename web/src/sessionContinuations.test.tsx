import * as React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { api, HttpError } from './api';
import SessionsView, { sidePanelAfter } from './components/SessionsView';
import ApprovalCard from './components/studio/ApprovalCard';
import { MessageAttachments } from './components/studio/ChatItemRenderer';
import { composerAttachments, type ComposedTurn } from './components/studio/ComposerExtras';
import { enqueueTurn, queueBaseline, readQueues, removeQueued, restoreDrafts } from './components/studio/promptQueue';
import SideChatPanel from './components/studio/SideChatPanel';
import * as harnessStream from './components/studio/useHarnessStream';
import type { ChatItem, HarnessThreadSummary, ProviderSettings, SessionSummary } from './types';

interface BunTestApi {
  afterEach(fn: () => void): void;
  test(name: string, fn: () => void | Promise<void>): void;
  expect(actual: unknown): { toBe(expected: unknown): void; toEqual(expected: unknown): void };
  spyOn(target: object, name: string): { mockImplementation(fn: (...args: any[]) => unknown): { mockRestore(): void } };
}
const bunTestModuleId: string = 'bun:test';
const { afterEach, expect, spyOn, test } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

const summary = { provider: 'claude', id: 'past', resume_id: 'native', cwd: '/repo', title: 'Chat', status: 'idle', updated_at: '' } as SessionSummary;
const archive = 'claude:past', live = 'live:new', prompt = 'Transcribe this';
const credits = { provider: 'codex', api_credit_account_id: 'credit' } as const;
const image = { name: 'card.png', path: '/files/card.png', mime: 'image/png', size: 42, kind: 'image' } as const;
const thread = (thread_id: string, settings: ProviderSettings): HarnessThreadSummary => ({
  thread_id, settings, provider: settings.provider, title: 'Chat', cwd: '/repo', status: 'idle', epoch: 'e', last_seq: 0, updated_at: '', pending_approval_count: 0, remote_shared: false,
});
type Composer = {
  paneKey: string; draft: string; settings: ProviderSettings; setDraft(text: string): void; onSettingsChange(next: ProviderSettings): Promise<void>;
  workspace: { privacyRef: { current: boolean } };
  onSend(turn: ComposedTurn, settings?: ProviderSettings): Promise<boolean>;
  chrome: { onFocus(): void; openFind(): void; find: { open: boolean }; runCommand(name: string, argument?: string): Promise<void> };
};
type Side = React.ComponentProps<typeof SideChatPanel>;

function find(node: React.ReactNode, prop: string, value?: string): React.ReactElement<any> | undefined {
  if (!React.isValidElement<Record<string, unknown> & { children?: React.ReactNode }>(node)) return;
  if (prop in node.props && (value === undefined || node.props[prop] === value)) return node;
  for (const child of React.Children.toArray(node.props.children)) { const hit = find(child, prop, value); if (hit) return hit; }
}

// Keep view state and refs across renders and run its layout effects. Leave network and timer effects off.
// With `beside`, that chat is open in the other pane. `closePane` is what the main pane runs when it goes away.
// With `inside`, `composer` is what the main pane's message field renders.
const savedDraft = JSON.stringify({ [archive]: { text: prompt, private: true } });
const disconnects: (() => void)[] = [];
function unmountSessions() {
  for (const disconnect of disconnects.splice(0)) disconnect();
}
afterEach(unmountSessions);

function savedChat(beside?: SessionSummary, inside = false, selected = summary, saved = savedDraft, key = selected.provider + ':' + selected.id, items?: ChatItem[]) {
  const state: unknown[] = [beside ? [selected, beside] : [selected]];
  const stored: Record<string, string | undefined> = { 'nocap-sessions-selected': key, 'nocap-sessions-drafts-v1': saved,
    ...(beside && { 'nocap-sessions-split-open': '1', 'nocap-sessions-split-key': beside.provider + ':' + beside.id }) };
  let panel = sidePanelAfter(null, archive);
  const refs: React.RefObject<unknown>[] = [];
  return (privacy = false, pendingApiSessionLaunch?: React.ComponentProps<typeof SessionsView>['pendingApiSessionLaunch']) => {
    let index = 0, side!: Side, main!: Composer, composer: React.ReactNode, other: Composer['chrome'] | undefined, closePane!: () => void, open!: (s: SessionSummary) => void;
    let reloadSessions!: () => void, scroll: any, listen!: () => () => void, restore!: () => void, retry: (() => void) | undefined, refIndex = 0;
    const layouts: (() => void | (() => void))[] = [];
    let diffButton: { pressed: boolean; onClick(): void } | undefined;
    const hooks = [
      spyOn(React, 'useState').mockImplementation(initial => {
        const i = index++;
        if (!(i in state)) state[i] = typeof initial === 'function' ? initial() : initial;
        return [state[i], (update: unknown) => { state[i] = typeof update === 'function' ? update(state[i]) : update; }];
      }),
      spyOn(React, 'useRef').mockImplementation(value => refs[refIndex++] ??= { current: value }),
      spyOn(React, 'useReducer').mockImplementation(reduce => [panel, (action: unknown) => { panel = reduce(panel, action); }]),
      spyOn(React, 'useSyncExternalStore').mockImplementation((_, read) => read()),
      spyOn(React, 'useLayoutEffect').mockImplementation(effect => { layouts.push(effect); }),
      spyOn(React, 'useEffect').mockImplementation((effect, deps) => {
        if (pendingApiSessionLaunch && deps?.includes(pendingApiSessionLaunch)) effect();
        if (String(effect).includes('mounted.current = ')) closePane = effect();
        if (String(effect).includes('scrollsUp')) listen = effect;
        if (String(effect).includes('restored.current[pane]')) restore = effect;
      }),
    ];
    const globals = ['window', 'localStorage'].map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
    const getItem = (key: string) => stored[key] ?? null;
    Object.assign(globalThis, { window: { innerWidth: 1200 }, localStorage: { getItem } });
    function Capture() {
      const noop = () => {};
      const view = SessionsView({ lang: 'en', privacy, presentationMode: false, privacyRef: { current: privacy }, accounts: [], recommendations: [], navigation: null, pendingApiSessionLaunch,
        onToast: noop, onActivateClaude: noop, onActivateCodex: noop, onActivateAntigravity: noop, onNavigated: noop, onOpenRelay: noop, onOpenPairing: noop });
      side = find(view, 'mainTitle')?.props;
      retry = find(view, 'children', 'Retry')?.props.onClick;
      open = session => find(view, 'onOpenSplit')!.props.onOpen({ key: session.provider + ':' + session.id, session });
      const pane = find(view, 'paneKey')!, props = pane.props;
      if (beside) other = find(view, 'paneKey', stored['nocap-sessions-split-key'])?.props.chrome;
      for (const hook of hooks.splice(0, 2)) hook.mockRestore();
      unmountSessions();
      for (const effect of layouts) { const cleanup = effect(); if (cleanup) disconnects.push(cleanup); }
      reloadSessions = props.workspace.reloadSessions;
      if (props.threadId && !props.listedThread && !props.snapshot) return null;
      const connected = props.listedThread ? { ...props, workspace: { ...props.workspace, connected: true }, synchronized: true, snapshot: { thread: props.listedThread, items: [], latest_plan: [] } } : props;
      const withItems = items ? { ...connected, workspace: { ...connected.workspace, watchedTranscript: { ...summary, items } } } : connected;
      const content = (pane.type as React.MemoExoticComponent<any>).type(withItems);
      if (items) {
        const header = find(content, 'gitKey')!;
        diffButton = find((header.type as (p: any) => React.ReactNode)(header.props), 'label', 'Turn diff')?.props;
      }
      const field = find(content, 'onSend')!;
      scroll = find(content, 'scroll')!.props.scroll;
      main = field.props;
      if (inside) composer = (field.type as React.MemoExoticComponent<any>).type(field.props);
      return null;
    }
    try { renderToStaticMarkup(<Capture/>); return { side, main, composer, other, closePane, diffButton, open, scroll, listen, restore, retry, reloadSessions }; }
    finally {
      for (const hook of hooks) hook.mockRestore();
      for (const [key, descriptor] of globals) if (descriptor) Object.defineProperty(globalThis, key, descriptor); else Reflect.deleteProperty(globalThis, key);
    }
  };
}

test('Retry reuses a lost API chat launch and replaces a rejected one', async () => {
  const original = { ...api }, render = savedChat(), calls: Parameters<typeof api.createHarnessThread>[0][] = [];
  try {
    api.createHarnessThread = async body => {
      calls.push(body);
      if (calls.length === 1) throw new HttpError(504, 'lost');
      if (calls.length === 2) throw new HttpError(400, 'rejected');
      return thread('api', credits);
    };
    render(false, { provider: 'codex', accountId: 'credit', seq: 1, commandId: 'launch' });
    await Promise.resolve();
    render().retry!();
    await Promise.resolve();
    render().retry!();
    await Promise.resolve();
    expect(calls[1]).toEqual(calls[0]);
    expect(calls[2].command_id === 'launch').toBe(false);
    expect({ ...calls[2], command_id: 'launch' }).toEqual(calls[0]);
  } finally { Object.assign(api, original); }
});

test('a late side fork leaves the other pane alone after focus moved there', async () => {
  const original = { ...api }, render = savedChat({ ...summary, id: 'beside', resume_id: 'beside' });
  const parent = thread('new', { provider: 'claude' }), hook = serve([parent]);
  let finish!: (t: HarnessThreadSummary) => void;
  try {
    api.getSessionDetail = async () => ({ summary, messages: [], active_run: false, last_run_error: null });
    api.askSideQuestion = async () => ({ response: 'answer' });
    api.createHarnessThread = async () => parent;
    await render().main.onSend({ prompt });
    await render().side.onSend('question');
    api.createHarnessThread = () => new Promise(resolve => { finish = resolve; });
    const { side, other } = render();
    side.onPromote();
    other!.onFocus(); render();
    finish(thread('fork', { provider: 'claude' }));
    await new Promise(resolve => setTimeout(resolve));
    side.onClear();
    expect(!!render().other).toBe(true);
  } finally { hook.mockRestore(); Object.assign(api, original); }
});

test('restoring a missing live chat from the index brings its draft and files back to the archive', async () => {
  const original = { ...api }, page = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  const real: (...args: any[]) => object = harnessStream.useHarnessStream;
  const hook = spyOn(harnessStream, 'useHarnessStream').mockImplementation((...args) => ({ ...real(...args), indexLoaded: true }));
  const render = savedChat(undefined, false, summary, JSON.stringify({ 'live:gone': { text: prompt } }), 'live:gone');
  const id = composerAttachments.add('live:gone', image);
  try {
    api.getSessions = async () => [summary];
    render().reloadSessions();
    await new Promise(resolve => setTimeout(resolve));
    Object.assign(globalThis, { localStorage: { getItem: (k: string) => k === 'nocap-sessions-thread-archives' ? JSON.stringify({ gone: archive }) : null } });
    render().restore();
    const result = render().main;
    expect([result.paneKey, result.draft, composerAttachments.read(archive).map(c => c.id)]).toEqual([archive, prompt, [id]]);
  } finally {
    hook.mockRestore(); composerAttachments.remove(id); Object.assign(api, original);
    if (page) Object.defineProperty(globalThis, 'localStorage', page); else Reflect.deleteProperty(globalThis, 'localStorage');
  }
});

test('a cancelled drag or release outside the pane lets it follow new lines again', async () => {
  const original = { ...api }, render = savedChat(), target = new EventTarget();
  const page = ['window', 'requestAnimationFrame', 'cancelAnimationFrame'].map(k => [k, Object.getOwnPropertyDescriptor(globalThis, k)] as const);
  let tick: (() => void) | undefined;
  try {
    api.getSessionDetail = async () => ({ summary, messages: [], active_run: false, last_run_error: null });
    api.createHarnessThread = async () => thread('new', { provider: 'claude' });
    await render().main.onSend({ prompt });
    Object.assign(globalThis, { window: target, requestAnimationFrame: (f: () => void) => { tick = f; return 1; }, cancelAnimationFrame: () => { tick = undefined; } });
    const { scroll, listen } = render(), stop = listen();
    let top = 300;
    const el = { scrollHeight: 500, clientHeight: 200, get scrollTop() { return top; },
      set scrollTop(value: number) { top = Math.min(value, this.scrollHeight - this.clientHeight); }, scrollTo() {} };
    scroll.viewport.current = el;
    try {
      for (const event of ['pointerup', 'pointercancel', 'blur']) {
        scroll.input.onPointerDown({ target: el, currentTarget: el });
        target.dispatchEvent(new Event(event));
        el.scrollHeight += 100;
        for (let i = 0; i < 50 && tick; i++) { const run: () => void = tick; tick = undefined; run(); }
        expect(el.scrollTop).toBe(el.scrollHeight - el.clientHeight);
      }
    } finally { stop(); }
  } finally {
    Object.assign(api, original);
    for (const [k, saved] of page) if (saved) Object.defineProperty(globalThis, k, saved); else Reflect.deleteProperty(globalThis, k);
  }
});

test('a Codex edit keeps the staged CLI and recovers drafts from other edited chats', async () => {
  const original = { ...api };
  const codex = (n: number, part: number) => {
    const resume_id = '0199aaaa-bbbb-7ccc-8ddd-eeeeffff000' + n;
    return { ...summary, provider: 'codex' as const, id: 'rollout-' + part + '-' + resume_id, resume_id };
  };
  const first = codex(1, 1), second = codex(2, 1), third = codex(3, 1), next = [codex(1, 2), codex(2, 2), codex(3, 2)];
  const saved = JSON.stringify({ ['codex:' + first.id]: { text: prompt }, ['codex:' + second.id]: { text: 'another' } });
  const render = savedChat(undefined, false, first, saved);
  const id = composerAttachments.add('codex:' + third.id, image);
  try {
    api.getSessions = async () => next;
    await render().main.onSettingsChange({ provider: 'claude', model: 'sonnet' });
    render().reloadSessions();
    await new Promise(resolve => setTimeout(resolve));
    const { main, open } = render();
    open(next[1]);
    expect(render().main.draft).toBe('another');
    expect([main.paneKey, main.draft, main.settings]).toEqual(['codex:' + next[0].id, prompt, { provider: 'claude', model: 'sonnet' }]);
    expect(composerAttachments.read('codex:' + next[2].id).map(c => c.id)).toEqual([id]);
  } finally { composerAttachments.remove(id); Object.assign(api, original); }
});

// Keep local state and refs across interactions without mounting browser effects.
function capturePanel(render: () => React.ReactElement) {
  const state: unknown[] = [], refs: { current: unknown }[] = [];
  return () => {
    let index = 0, ref = 0, view!: React.ReactElement<any>;
    const effects: (() => void)[] = [];
    const hooks = [
      spyOn(React, 'useState').mockImplementation(initial => {
        const i = index++;
        if (!(i in state)) state[i] = typeof initial === 'function' ? initial() : initial;
        return [state[i], (next: unknown) => { state[i] = typeof next === 'function' ? next(state[i]) : next; }];
      }),
      spyOn(React, 'useRef').mockImplementation(initial => refs[ref++] ??= { current: initial }),
      spyOn(React, 'useSyncExternalStore').mockImplementation((_, read) => read()),
      spyOn(React, 'useLayoutEffect').mockImplementation(effect => { effects.push(effect); }),
    ];
    function Capture() { view = render(); return null; }
    try { renderToStaticMarkup(<Capture/>); }
    finally { hooks.forEach(h => h.mockRestore()); }
    return { view, layout: () => effects.forEach(run => run()) };
  };
}

test('an earlier failed preview cannot shift the open attachment to a different image', async () => {
  const attachments = ['bad', 'selected', 'other'].map(id => ({ id, name: id, kind: 'image' as const }));
  const render = capturePanel(() => (MessageAttachments as React.MemoExoticComponent<any>).type({ attachments, ko: false }));
  const figures = find(render().view, 'className')!.props.children;
  find(figures[1], 'title', 'Click to expand')!.props.onClick();
  const index = find(render().view, 'initialIndex')!.props.initialIndex;
  const head = spyOn(globalThis, 'fetch').mockImplementation(async () => ({ ok: true }));
  try {
    find(figures[0], 'onError')!.props.onError();
    await Promise.resolve(); await Promise.resolve();
    expect(find(render().view, 'initialIndex')!.props.items[index].name).toBe('selected');
  } finally { head.mockRestore(); }
});

test('a click that commits IME text cannot submit a partial answer to Codex', () => {
  const saved = Object.getOwnPropertyDescriptor(globalThis, 'Element');
  class Field {
    isConnected = true;
    closest(selector: string) { return selector.includes('button') && !selector.includes('submit') ? this : null; }
  }
  const resolutions: unknown[] = [];
  const question = { id: 'name', header: 'Name', question: 'Which name?', is_secret: false, options: [] };
  const render = capturePanel(() => ApprovalCard({ ko: false, hotkeys: true, approval: { provider: 'codex', approval_id: 'a',
    revision: 3, thread_id: 't', kind: 'user_input', title: 'Question', questions: [question], options: [], created_at: '' },
    resolve: async res => { resolutions.push(res); } }));
  try {
    Object.assign(globalThis, { Element: Field });
    const { view } = render();
    view.props.onCompositionStart({ target: new Field() });
    find(view, 'aria-label', question.question)!.props.onChange({ target: { value: '하' } });
    const click = () => {
      const { view: card } = render(), answer = find(card, 'aria-keyshortcuts', 'Meta+Enter Control+Enter')!.props;
      expect(answer.disabled).toBe(false);
      const e = { target: new Field(), detail: 1, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
      card.props.onPointerDownCapture();
      card.props.onCompositionEnd();
      card.props.onClickCapture(e);
      answer.onClick(e);
    };
    click();
    expect(resolutions).toEqual([]);
    find(view, 'aria-label', question.question)!.props.onChange({ target: { value: '한' } });
    click();
    expect(resolutions).toEqual([{ decision: 'accept', revision: 3, answers: { name: ['한'] } }]);
  } finally {
    if (saved) Object.defineProperty(globalThis, 'Element', saved); else Reflect.deleteProperty(globalThis, 'Element');
  }
});

test('turning privacy off again leaves the previous Find closed', () => {
  const render = savedChat();
  render().main.chrome.openFind();
  expect(render().main.chrome.find.open).toBe(true);
  render(true);
  expect(render(true).main.chrome.find.open).toBe(false);
  expect(render(false).main.chrome.find.open).toBe(false);
});

test('expanding earlier /btw answers leaves the newly revealed text in view', () => {
  const viewport = { scrollTop: 0, scrollHeight: 0 }, noop = () => {};
  const exchanges = ['earlier', 'latest'].map(question => ({ question, response: 'answer' }));
  const render = capturePanel(() => SideChatPanel({ ko: false, privacy: false, mainTitle: 'Main', provider: 'claude', session: { exchanges },
    busy: false, ready: true, draft: '', setDraft: noop, onSend: async () => {}, onError: noop, onInsert: noop, onPromote: noop, onClear: noop, onClose: noop }));
  const first = render();
  find(first.view, 'onScroll')!.props.ref.current = viewport;
  first.layout();
  find(first.view, 'aria-expanded')!.props.onClick();
  const next = render();
  expect(find(next.view, 'aria-expanded')!.props['aria-expanded']).toBe(true);
  viewport.scrollHeight = 1500;
  next.layout();
  expect(viewport.scrollTop).toBe(0);
});

test('a saved chat with changes can reopen /diff from its header without replacing the draft', async () => {
  const edit: ChatItem = { id: 'edit', role: 'tool', kind: 'file_change', diff: '--- a/f\n+++ b/f\n@@ -1 +1 @@\n-old\n+new', text: '', timestamp: '' };
  expect(savedChat(undefined, false, summary, savedDraft, archive, [])().diffButton).toBe(undefined);
  const render = savedChat(undefined, false, summary, savedDraft, archive, [edit]);
  await render().main.chrome.runCommand('diff');
  expect(render().diffButton?.pressed).toBe(true);
  render().diffButton!.onClick();
  expect(render().diffButton?.pressed).toBe(false);
  render().diffButton!.onClick();
  expect(render().diffButton?.pressed).toBe(true);
  expect(render().main.draft).toBe(prompt);
});

test('the panel explains why a foreign exchange cannot be promoted and still offers to open an existing child', () => {
  const hook = spyOn(React, 'useSyncExternalStore').mockImplementation((_, read) => read()), noop = () => {};
  const render = (ko: boolean, threadId?: string) => renderToStaticMarkup(<SideChatPanel ko={ko} privacy={false} mainTitle="Chat" provider="codex"
    session={{ provider: 'claude', threadId, exchanges: [{ question: 'question', response: 'answer' }] }} busy={false} ready draft="" setDraft={noop}
    onSend={async () => {}} onError={noop} onInsert={noop} onPromote={noop} onClear={noop} onClose={noop}/>);
  try {
    for (const ko of [true, false]) {
      const action = (html: string) => html.split('<button ').find(b => b.includes(ko ? '2분할로 승격' : 'Promote to Pane B'))!;
      const stale = action(render(ko));
      expect(stale.includes('disabled=""')).toBe(true);
      expect(stale.includes(ko ? '다른 CLI에서 받은 답변' : 'This answer came from another CLI')).toBe(true);
      expect(action(render(ko, 'child')).includes('disabled=""')).toBe(false);
    }
  } finally { hook.mockRestore(); }
});

test('a side-panel question succeeds after main chat resume and clears only the unchanged live draft', async () => {
  const original = { ...api };
  try {
    api.getSessionDetail = async () => ({ summary, messages: [], active_run: false, last_run_error: null });
    for (const edit of ['', 'next question']) {
      const render = savedChat(), question = '  already sent  ';
      let finish!: (t: HarnessThreadSummary) => void;
      const child = new Promise<HarnessThreadSummary>(resolve => { finish = resolve; });
      api.createHarnessThread = async body => body.continue_from ? child : thread('new', { provider: 'claude' });
      render().side.setDraft(question);
      const { side, main } = render(), pending = side.onSend(side.draft.trim());
      expect(await main.onSend({ prompt })).toBe(true);
      const resumed = render();
      expect(resumed.main.paneKey).toBe(live);
      expect(resumed.side.draft).toBe(question);
      if (edit) resumed.side.setDraft(edit);
      finish(thread('child', { provider: 'claude' })); await pending;
      const completed = render().side;
      expect(completed.session.threadId).toBe('child');
      expect(completed.draft).toBe(edit);
      expect(completed.busy).toBe(false);
      completed.setDraft(''); completed.onClear(); render(); // side chats last as long as the page
    }
  } finally { Object.assign(api, original); }
});

test('a reused Claude side chat follows composer billing and keeps its own tools', async () => {
  const original = { ...api };
  try {
    for (const [before, after] of [['acct-A', undefined], [undefined, 'acct-A'], ['acct-A', 'acct-B'], ['acct-A', 'acct-A'], [undefined, undefined]] as const) {
      const render = savedChat(), sends: unknown[] = [];
      const child = thread('billing-child', { provider: 'claude', allowed_tools: ['Read'], permission_mode: 'default', model: 'haiku', effort: 'low', api_credit_account_id: before });
      api.createHarnessThread = async body => {
        expect(body.initial_prompt).toBe('first');
        expect(body.settings?.api_credit_account_id).toBe(before);
        return child;
      };
      api.getHarnessThread = async () => ({ thread: child, epoch: 'e', seq: 0, items: [], pending_approvals: [], latest_plan: [] });
      api.sendHarnessTurn = async (thread_id, { command_id, ...body }) => {
        sends.push([thread_id, body]);
        expect(Object.hasOwn(body, 'settings')).toBe(before !== after);
        expect(Object.hasOwn(body.settings ?? {}, 'api_credit_account_id')).toBe(before !== after && !!after);
        return { ok: true, thread_id };
      };
      await render().main.onSettingsChange({ provider: 'claude', api_credit_account_id: before });
      await render().side.onSend('first');
      await render().main.onSettingsChange({ provider: 'claude', api_credit_account_id: after, allowed_tools: ['Edit'], model: 'sonnet', effort: 'high' });
      await render().side.onSend('second');
      const settings = { provider: 'claude', allowed_tools: ['Read'], permission_mode: 'default', model: 'sonnet', effort: 'high', ...(after && { api_credit_account_id: after }) };
      expect(sends).toEqual([['billing-child', { prompt: 'second', ...(before !== after && { settings }) }]]);
      render().side.onClear();
    }
  } finally { Object.assign(api, original); }
});

test('Clear closes only temporary Codex copies still in the side panel, even if closing fails', async () => {
  const original = { ...api }, closed: string[] = [], threads: HarnessThreadSummary[] = [];
  const real: (...args: any[]) => object = harnessStream.useHarnessStream;
  const hook = spyOn(harnessStream, 'useHarnessStream').mockImplementation((...args) => ({ ...real(...args), threads }));
  try {
    api.closeHarnessThread = async id => { closed.push(id); throw Error('offline'); };
    api.createHarnessThread = async () => thread('seeded', { provider: 'claude' });
    const saved = savedChat();
    await saved().side.onSend('question');
    expect(saved().side.session.threadId).toBe('seeded');
    saved().side.onClear();
    expect(closed).toEqual([]);

    threads.push({ ...thread('parent', { provider: 'codex' }), cli_sessions: [{ provider: 'claude', native_resume_id: 'native', settings: { provider: 'claude' } }] });
    api.sendHarnessTurn = async thread_id => ({ ok: true, thread_id });
    for (const id of ['copy', 'promoted']) {
      const render = savedChat();
      api.runThreadCommand = async (parent, name) => {
        expect([parent, name]).toEqual(['parent', 'side']);
        return { ok: true, kind: 'side_forked', thread: thread(id, { provider: 'codex' }) };
      };
      await render().side.onSend('question');
      if (id === 'promoted') {
        render().side.onPromote();
        await render().main.chrome.runCommand('side');
      }
      const { side } = render();
      expect(side.session.threadId).toBe(id);
      side.onClear();
      expect(render().side.session).toEqual({ exchanges: [] });
      expect(closed).toEqual(['copy']);
    }
  } finally { hook.mockRestore(); Object.assign(api, original); }
});

/** The live chats as the server lists them. */
const serve = (threads: HarnessThreadSummary[], supports_steer = false, provider = 'claude') => {
  const real: (...args: any[]) => object = harnessStream.useHarnessStream;
  return spyOn(harnessStream, 'useHarnessStream').mockImplementation((...args) => ({ ...real(...args), threads, capabilities: [{ provider, available: true, supports_steer }] }));
};

test('a lost side creation keeps its receipt when Sessions reopens or the parent goes live', async () => {
  const original = { ...api }, parent = thread('new', { provider: 'claude' }), hook = serve([parent]);
  try {
    api.getSessionDetail = async () => ({ summary, messages: [], active_run: false, last_run_error: null });
    for (const resume of [false, true]) {
      const calls: unknown[] = [], first = savedChat();
      api.askSideQuestion = async () => { calls.push('asked again'); return { response: 'answer' }; };
      api.createHarnessThread = async body => {
        if (!body.continue_from) return parent;
        calls.push(body);
        if (calls.length === 1) throw new HttpError(504, 'lost');
        return thread('side-retry', { provider: 'claude' });
      };
      first().side.setDraft('same question');
      await first().side.onSend('same question').catch(() => {});
      if (resume) await first().main.onSend({ prompt });
      const reopened = resume ? first : savedChat();
      const { side } = reopened();
      expect(side.draft).toBe('same question');
      await side.onSend(side.draft);
      reopened().side.onClear();
      expect(calls.length).toBe(2);
      expect(calls[1]).toEqual(calls[0]);
    }
  } finally { hook.mockRestore(); Object.assign(api, original); }
});

test('retrying a side question after switching Antigravity from Auto to Ask keeps Ask across reopening', async () => {
  const original = { ...api }, hook = serve([], true, 'antigravity');
  const open = () => savedChat(undefined, false, { ...summary, provider: 'antigravity' }, '{}');
  const render = open();
  const calls: Parameters<typeof api.createHarnessThread>[0][] = [];
  try {
    api.createHarnessThread = async body => {
      calls.push(body);
      if (calls.length <= 2) throw new HttpError(504, 'request_timeout');
      return thread('side-ask', body.settings!);
    };
    await render().main.chrome.runCommand('side');
    render().side.setDraft('question');
    await render().side.onSend('question').catch(() => {});
    await render().main.onSettingsChange({ provider: 'antigravity', mode: 'default' });
    const { side } = render();
    await side.onSend(side.draft).catch(() => {});
    expect(calls.map(c => c.settings?.provider === 'antigravity' && c.settings.mode)).toEqual(['auto', 'default']);
    expect(calls[0].command_id === calls[1].command_id).toBe(false);
    const reopened = open();
    await reopened().main.chrome.runCommand('side');
    const retry = reopened().side;
    await retry.onSend(retry.draft);
    reopened().side.onClear();
    expect(calls[2]).toEqual(calls[1]);
  } finally { hook.mockRestore(); Object.assign(api, original); }
});

test('a missed Claude side billing switch uses the newly selected model on retry', async () => {
  const original = { ...api }, render = savedChat(), child = thread('side-model', { provider: 'claude' });
  const calls: Parameters<typeof api.sendHarnessTurn>[1][] = [];
  try {
    api.createHarnessThread = async () => child;
    api.getHarnessThread = async () => ({ thread: child, epoch: 'e', seq: 0, items: [], pending_approvals: [], latest_plan: [] });
    api.sendHarnessTurn = async (thread_id, body) => {
      calls.push(body);
      if (calls.length === 1) throw new HttpError(504, 'request_timeout');
      return { ok: true, thread_id };
    };
    await render().side.onSend('first');
    render().side.setDraft('second');
    await render().main.onSettingsChange({ provider: 'claude', api_credit_account_id: 'account', model: 'sonnet' });
    await render().side.onSend('second').catch(() => {});
    await render().main.onSettingsChange({ provider: 'claude', api_credit_account_id: 'account', model: 'opus' });
    const { side } = render();
    await side.onSend(side.draft);
    expect(calls.map(c => c.settings?.model)).toEqual(['sonnet', 'opus']);
    expect(calls[0].command_id === calls[1].command_id).toBe(false);
  } finally { render().side.onClear(); Object.assign(api, original); }
});

test('a side send begun before resume replays the billing change after the child has applied it', async () => {
  const original = { ...api }, render = savedChat(), calls: unknown[] = [];
  let child = thread('side-billing', { provider: 'claude' });
  const parent = thread('new', { provider: 'claude', api_credit_account_id: 'account' }), hook = serve([parent]);
  let release!: () => void;
  const loading = new Promise<void>(resolve => { release = resolve; });
  try {
    api.getSessionDetail = async () => ({ summary, messages: [], active_run: false, last_run_error: null });
    api.createHarnessThread = async body => body.continue_from ? child : parent;
    api.getHarnessThread = async () => { await loading; return { thread: child, epoch: 'e', seq: 0, items: [], pending_approvals: [], latest_plan: [] }; };
    api.sendHarnessTurn = async (thread_id, body) => {
      calls.push(body);
      if (body.settings) child = thread(thread_id, body.settings);
      if (calls.length === 1) throw new HttpError(504, 'lost');
      return { ok: true, thread_id };
    };
    await render().side.onSend('first');
    await render().main.onSettingsChange({ provider: 'claude', api_credit_account_id: 'account' });
    const pending = render().side.onSend('second').catch(() => {});
    expect(await render().main.onSend({ prompt })).toBe(true);
    release(); await pending;
    await render().side.onSend('second');
    expect(child.settings.api_credit_account_id).toBe('account');
    expect(calls[1]).toEqual(calls[0]);
  } finally { render().side.onClear(); hook.mockRestore(); Object.assign(api, original); }
});

test('turning on privacy hides an open conversation search and its query', () => {
  const render = savedChat();
  render().main.chrome.openFind();
  expect(render().main.chrome.find.open).toBe(true);
  render(true);
  expect(render(true).main.chrome.find.open).toBe(false);
});

test('privacy enabled while /export loads a live chat cancels the download', async () => {
  const original = { ...api }, open = thread('new', { provider: 'claude' }), hook = serve([open]), render = savedChat();
  const files: Blob[] = [], download = spyOn(URL, 'createObjectURL').mockImplementation(file => { files.push(file); return 'blob:download'; });
  try {
    api.getSessionDetail = async () => ({ summary, messages: [], active_run: false, last_run_error: null });
    api.createHarnessThread = async () => open;
    api.getHarnessThread = async () => ({ thread: open, epoch: 'e', seq: 1, pending_approvals: [], latest_plan: [],
      items: [{ id: 'reply', role: 'assistant', kind: 'message', text: 'sensitive', timestamp: '' }] });
    await render().main.onSend({ prompt });
    const { main } = render(), exporting = main.chrome.runCommand('export');
    main.workspace.privacyRef.current = true;
    const reason = await exporting.catch((e: Error) => e.message);
    expect(files).toEqual([]);
    expect(reason).toBe('Turn off privacy mode and try again.');
  } finally { download.mockRestore(); hook.mockRestore(); Object.assign(api, original); }
});

test('privacy enabled while /copy loads an archive keeps its reply off the clipboard', async () => {
  const original = { ...api }, saved = Object.getOwnPropertyDescriptor(navigator, 'clipboard'), copied: string[] = [];
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: async (text: string) => { copied.push(text); } } });
  try {
    const { main } = savedChat(undefined, false, { ...summary, provider: 'codex' })();
    api.getSessionDetail = async () => ({ summary, messages: [{ role: 'assistant', text: 'sensitive', timestamp: null, model: null }], active_run: false, last_run_error: null });
    const copy = main.chrome.runCommand('copy');
    main.workspace.privacyRef.current = true;
    const reason = await copy.catch((e: Error) => e.message);
    expect(copied).toEqual([]);
    expect(reason).toBe('Turn off privacy mode and try again.');
  } finally {
    if (saved) Object.defineProperty(navigator, 'clipboard', saved); else Reflect.deleteProperty(navigator, 'clipboard');
    Object.assign(api, original);
  }
});

test('only the unchanged initial prompt replays creation after the thread appears', async () => {
  const original = { ...api }, threads: HarnessThreadSummary[] = [], hook = serve(threads, true);
  try {
    api.getSessionDetail = async () => ({ summary, messages: [], active_run: false, last_run_error: null });
    for (const changeBilling of [false, true]) {
      threads.length = 0;
      const render = savedChat(), calls: Parameters<typeof api.createHarnessThread>[0][] = [];
      api.createHarnessThread = async body => {
        calls.push(body);
        if (changeBilling && calls.length === 1) throw new HttpError(504, 'lost');
        if (!threads.length) {
          threads.push({ ...thread('new', body.settings!), native_resume_id: 'native' });
          throw new HttpError(504, 'lost');
        }
        return threads[0];
      };
      api.sendHarnessTurn = async () => { throw Error('sent twice'); };
      expect(await render().main.onSend({ prompt })).toBe(false);
      if (changeBilling) {
        await render().main.onSettingsChange({ provider: 'claude', api_credit_account_id: 'credit' });
        expect(await render().main.onSend({ prompt })).toBe(false);
        expect(calls[1].settings?.api_credit_account_id).toBe('credit');
        expect(calls[1].command_id === calls[0].command_id).toBe(false);
      }
      expect(await render().main.onSend({ prompt })).toBe(true);
      expect(calls.at(-1)).toEqual(calls.at(-2));
      expect(render().main.draft).toBe('');
    }
  } finally { hook.mockRestore(); Object.assign(api, original); }
});

test('a lost send or steer replays the original operation when the turn changes', async () => {
  const original = { ...api }, open = { ...thread('new', { provider: 'claude' }), native_resume_id: 'native' };
  const running = { ...open, status: 'running' as const, active_turn_id: 'first' };
  const threads = [open], hook = serve(threads, true);
  try {
    api.getSessionDetail = async () => ({ summary, messages: [], active_run: false, last_run_error: null });
    for (const [before, after] of [[running, open], [open, running], [running, { ...running, active_turn_id: 'second' }]]) {
      const render = savedChat(), calls: unknown[] = [];
      const reply = (action: string, id?: string, expected?: string) => {
        calls.push([action, id, expected]);
        if (calls.length === 1) throw new HttpError(504, 'lost');
        return { ok: true, thread_id: 'new' };
      };
      api.sendHarnessTurn = async (_, req) => reply('send', req.command_id);
      api.steerHarnessTurn = async (_, req) => reply('steer', req.command_id, req.expected_turn_id);
      threads[0] = before;
      expect(await render().main.onSend({ prompt })).toBe(false);
      threads[0] = after;
      expect(await render().main.onSend({ prompt })).toBe(true);
      expect(calls[1]).toEqual(calls[0]);
    }
  } finally { hook.mockRestore(); Object.assign(api, original); }
});

test('Send now on an idle chat sends a queued message once a missed steer is definitively rejected', async () => {
  const original = { ...api }, open = thread('new', { provider: 'claude' });
  const threads: HarnessThreadSummary[] = [{ ...open, status: 'running', active_turn_id: 'first' }];
  const hook = serve(threads, true), render = savedChat(undefined, true, summary, '{}', live);
  const steers: Parameters<typeof api.steerHarnessTurn>[1][] = [], sends: Parameters<typeof api.sendHarnessTurn>[1][] = [];
  enqueueTurn(live, { turn: { prompt, attachments: [image] }, after: queueBaseline(open) });
  const id = readQueues()[live][0].id;
  const sendNow = async () => {
    find(render().composer, 'onSendNow')!.props.onSendNow(id);
    await new Promise(resolve => setTimeout(resolve));
  };
  try {
    api.steerHarnessTurn = async (_, body) => {
      steers.push(body);
      if (steers.length === 1) throw new HttpError(504, 'request_timeout');
      throw new HttpError(400, 'turn_mismatch');
    };
    api.sendHarnessTurn = async (thread_id, body) => { sends.push(body); return { ok: true, thread_id }; };
    await sendNow();
    expect(readQueues()[live][0].held).toBe(true);
    threads[0] = { ...open, last_completed_seq: 7 };
    await sendNow();
    expect(steers).toEqual([steers[0], steers[0]]);
    expect(sends.map(({ prompt, attachments }) => ({ prompt, attachments }))).toEqual([{ prompt, attachments: [image] }]);
    expect(sends[0].command_id === steers[0].command_id).toBe(false);
    expect(readQueues()[live]).toBe(undefined);
  } finally { removeQueued(id); hook.mockRestore(); Object.assign(api, original); }
});

test('a lost Antigravity attachment fallback retries the same send instead of steering', async () => {
  const original = { ...api }, provider = 'antigravity', session = { ...summary, provider } as SessionSummary;
  const open = { ...thread('new', { provider }), native_resume_id: 'native' }, threads = [open];
  const hook = serve(threads, true, provider), render = savedChat(undefined, false, session), calls: unknown[] = [];
  const turn = { prompt, attachments: [image] };
  try {
    api.getSessionDetail = async () => ({ summary: session, messages: [], active_run: false, last_run_error: null });
    api.sendHarnessTurn = async (thread_id, body) => {
      calls.push(body);
      if (body.attachments) throw new HttpError(400, 'attachments_unsupported');
      if (calls.length === 2) throw new HttpError(504, 'lost');
      return { ok: true, thread_id };
    };
    api.steerHarnessTurn = async (_, body) => { calls.push(body); return { ok: true }; };
    expect(await render().main.onSend(turn)).toBe(false);
    threads[0] = { ...open, status: 'running', active_turn_id: 'first' };
    expect(await render().main.onSend(turn)).toBe(true);
    expect(calls.length).toBe(3);
    expect(calls[2]).toEqual(calls[1]);
  } finally { hook.mockRestore(); Object.assign(api, original); }
});

test('an archive that turns out to be busy moves the original image into the live composer', async () => {
  const original = { ...api }, page = Object.getOwnPropertyDescriptor(globalThis, 'Element');
  const open = { ...thread('new', { provider: 'claude' }), native_resume_id: 'native' };
  const threads: HarnessThreadSummary[] = [], hook = serve(threads, true), render = savedChat(undefined, true);
  const id = composerAttachments.add(archive, image), sends: unknown[] = [];
  const submit = () => find(render().composer, 'onSubmit')!.props.onSubmit({ preventDefault() {} });
  try {
    Object.assign(globalThis, { Element: class {} });
    api.getSessionDetail = async () => ({ summary, messages: [], active_run: false, last_run_error: null });
    // The archive looks idle at submit time. The server finds an existing chat still stopping.
    api.createHarnessThread = async () => { throw new HttpError(400, 'thread_already_open'); };
    api.getHarnessThreads = async () => [{ ...open, status: 'stopping', active_turn_id: 'last' }];
    api.sendHarnessTurn = async (thread_id, body) => { sends.push([body.prompt, body.attachments]); return { ok: true, thread_id }; };
    submit();
    await new Promise(resolve => setTimeout(resolve));
    threads.push(open);
    const { main } = render();
    expect([main.paneKey, main.draft, sends]).toEqual([live, prompt, []]);
    submit();
    await new Promise(resolve => setTimeout(resolve));
    expect(sends).toEqual([[prompt, [image]]]);
    expect(composerAttachments.read(live)).toEqual([]);
  } finally {
    composerAttachments.remove(id); hook.mockRestore(); Object.assign(api, original);
    if (page) Object.defineProperty(globalThis, 'Element', page); else Reflect.deleteProperty(globalThis, 'Element');
  }
});

test('closing Sessions before finding a busy chat leaves the file with its saved draft', async () => {
  const original = { ...api }, id = composerAttachments.add(archive, image);
  const { main, closePane } = savedChat()();
  try {
    api.getSessionDetail = async () => ({ summary, messages: [], active_run: false, last_run_error: null });
    api.getHarnessThreads = async () => [{ ...thread('new', { provider: 'claude' }), native_resume_id: 'native', status: 'running' }];
    const sending = main.onSend({ prompt, attachments: [image] }, credits);
    closePane();
    unmountSessions();
    expect(await sending).toBe(false);
    expect(composerAttachments.read(archive).map(c => c.id)).toEqual([id]);
  } finally { composerAttachments.remove(id); Object.assign(api, original); }
});

test('a message and a side question whose replies were lost are only repeated after the chat opened live', async () => {
  const original = { ...api }, render = savedChat(), sent: Record<string, unknown[]> = { new: [], child: [] }, threads: HarnessThreadSummary[] = [], hook = serve(threads);
  const child = thread('child', { provider: 'claude' }), open = { ...thread('new', { provider: 'claude' }), native_resume_id: 'native' };
  let lost = true;
  try {
    api.getSessionDetail = async () => ({ summary, messages: [], active_run: false, last_run_error: null });
    api.getHarnessThreads = async () => threads;
    api.getHarnessThread = async () => ({ thread: child, epoch: 'e', seq: 0, items: [], pending_approvals: [], latest_plan: [] });
    api.createHarnessThread = async () => child;
    api.sendHarnessTurn = async (thread_id, { command_id }) => { sent[thread_id].push(command_id); if (lost) throw new HttpError(504, 'lost'); return { ok: true, thread_id }; };
    await render().side.onSend('first');
    threads.push(open);
    await render().side.onSend('second').catch(() => {});
    expect(await render().main.onSend({ prompt })).toBe(false);
    threads[0] = { ...open, status: 'running', active_turn_id: 'turn' }; // it did arrive: the next try only moves the draft to the live chat
    expect(await render().main.onSend({ prompt })).toBe(false);
    threads[0] = open; lost = false;
    const { main } = render();
    expect([main.paneKey, main.draft]).toEqual([live, prompt]);
    expect(await main.onSend({ prompt })).toBe(true);
    await render().side.onSend('second');
    for (const ids of Object.values(sent)) expect([ids.length, new Set(ids).size]).toEqual([2, 1]);
    lost = true; await render().side.onSend('third').catch(() => {});
    render().side.setDraft('third'); // typed again
    lost = false; await render().side.onSend('third');
    expect([sent.child.length, new Set(sent.child).size]).toEqual([4, 3]);
    render().side.setDraft(''); render().side.onClear();
  } finally { hook.mockRestore(); Object.assign(api, original); }
});

test('an unchanged message repeats its attempt, but not once it was edited or queued', async () => {
  const original = { ...api }, render = savedChat(undefined, true), sent: unknown[] = [], open = thread('new', { provider: 'claude' }), threads = [open], hook = serve(threads);
  const page = Object.getOwnPropertyDescriptor(globalThis, 'Element'), strip = () => find(render().composer, 'onCancel')!.props;
  const type = (value: string) => find(render().composer, 'data-composer')!.props.onChange({ currentTarget: { value, selectionStart: value.length } });
  const send = async (reply: boolean) => { lost = !reply; const { main } = render(); expect(await main.onSend({ prompt: main.draft })).toBe(reply); };
  const queue = () => { // what Send does while a turn runs
    threads[0] = { ...open, status: 'running', active_turn_id: 'turn' };
    find(render().composer, 'onSubmit')!.props.onSubmit({ preventDefault() {} });
    threads[0] = open;
  };
  const takeBack = () => { expect(render().main.draft).toBe(''); strip().onCancel(strip().items[0].id); expect(render().main.draft).toBe('continue'); };
  let lost = false;
  try {
    Object.assign(globalThis, { Element: class {} });
    api.getSessionDetail = async () => ({ summary, messages: [], active_run: false, last_run_error: null });
    api.getHarnessThreads = async () => threads;
    api.createHarnessThread = async () => open;
    api.sendHarnessTurn = async (thread_id, { command_id }) => { sent.push(command_id); if (lost) throw new HttpError(504, 'lost'); return { ok: true, thread_id }; };
    await send(true); // opens the live chat
    type('continue'); await send(false); await send(false);
    type('continue!'); type('continue'); await send(false);
    queue(); takeBack(); await send(true);
    type('continue'); queue(); type('continue'); queue();
    const items = strip().items; lost = true; strip().onSendNow(items[0].id);
    while (!strip().items[0].held) await new Promise(resolve => setTimeout(resolve));
    lost = false; strip().onSendNow(items[1].id);
    while (strip().items.length > 1) await new Promise(resolve => setTimeout(resolve));
    takeBack(); await send(true);
    const [first, repeated, edited, unsent, queued, sameWords, takenBack] = sent;
    expect([repeated, takenBack]).toEqual([first, queued]);
    expect([sent.length, new Set([first, edited, unsent, queued, sameWords]).size]).toEqual([7, 5]);
  } finally {
    hook.mockRestore(); Object.assign(api, original);
    if (page) Object.defineProperty(globalThis, 'Element', page); else Reflect.deleteProperty(globalThis, 'Element');
  }
});

test('promoting a side answer never resubmits its question to the CLI the chat moved to', async () => {
  const original = { ...api }, render = savedChat(), creates: unknown[] = [];
  const moveTo = async (provider: 'claude' | 'codex') => {
    api.updateHarnessSettings = async () => thread('new', { provider });
    await render().main.onSettingsChange({ provider });
    const { side } = render(); expect(side.provider).toBe(provider);
    side.onPromote(); await new Promise(resolve => setTimeout(resolve));
    return side;
  };
  try {
    api.getSessionDetail = async () => ({ summary, messages: [], active_run: false, last_run_error: null });
    api.createHarnessThread = async ({ provider, initial_prompt }) => { creates.push([provider, initial_prompt]); return thread(creates.length > 1 ? 'fork' : 'new', { provider }); };
    api.askSideQuestion = async () => ({ response: 'answer' });
    expect(await render().main.onSend({ prompt })).toBe(true);
    await render().side.onSend('private question');
    await moveTo('codex'); expect(creates.length).toBe(1);
    const side = await moveTo('claude'); expect(creates.slice(1)).toEqual([['claude', 'private question']]);
    side.onClear();
  } finally { Object.assign(api, original); }
});

test('an API image sent at once leaves the new chat empty unless more was typed meanwhile', async () => {
  const original = { ...api };
  try {
    api.getSessionDetail = async () => ({ summary, messages: [], active_run: false, last_run_error: null });
    api.getHarnessThreads = async () => [];
    api.createHarnessThread = async () => thread('new', credits);
    for (const edit of ['', 'next question']) {
      const render = savedChat();
      api.sendHarnessTurn = async thread_id => { if (edit) render().main.setDraft(edit); return { ok: true, thread_id }; };
      expect(await render().main.onSend({ prompt, attachments: [image] }, credits)).toBe(true);
      const { main } = render();
      expect(main.paneKey).toBe(live);
      expect(main.draft).toBe(edit);
    }
  } finally { Object.assign(api, original); }
});

test('after an API image send fails the live composer retries on the same continued chat', async () => {
  const render = savedChat(), original = { ...api }, settings = credits;
  const id = composerAttachments.add(archive, image), turn = { prompt, attachments: [image] };
  const creates: unknown[] = [], sends: unknown[] = [];
  try {
    api.getSessionDetail = async () => ({ summary, messages: [], active_run: false, last_run_error: null });
    api.getHarnessThreads = async () => [];
    api.createHarnessThread = async ({ command_id, ...body }) => { creates.push(body); return thread('new', settings); };
    api.sendHarnessTurn = async (thread_id, { command_id, ...body }) => {
      sends.push([thread_id, body, composerAttachments.read(live).map(c => c.id)]);
      if (sends.length === 1) throw Error('attachments_unsupported');
      return { ok: true, thread_id };
    };
    const sent = await render().main.onSend(turn, settings);
    expect(creates).toEqual([{ provider: 'codex', cwd: '/repo', settings, continue_from: { provider: 'claude', session_id: 'past' }, wait_for_prompt: true }]);
    expect(sent).toBe(false);
    const { main } = render();
    expect(main.paneKey).toBe(live);
    expect(main.draft).toBe(prompt);
    expect(composerAttachments.read(archive)).toEqual([]);
    expect(composerAttachments.read(live)).toEqual([{ ...image, id }]);
    expect(await main.onSend(turn)).toBe(true);
    expect(sends).toEqual([['new', turn, [id]], ['new', turn, [id]]]);
    expect(creates.length).toBe(1);
  } finally { composerAttachments.remove(id); Object.assign(api, original); }
});

test('an API image message ends up whole in its new chat when its pane or all of Sessions is closed meanwhile', async () => {
  const original = { ...api }, page = Object.getOwnPropertyDescriptor(globalThis, 'localStorage'), saved = new Map<string, string>();
  try {
    Object.assign(globalThis, { localStorage: {
      getItem: (key: string) => saved.get(key) ?? null, setItem: (key: string, text: string) => { saved.set(key, text); }, removeItem: (key: string) => { saved.delete(key); },
    } });
    api.getSessionDetail = async () => ({ summary, messages: [], active_run: false, last_run_error: null });
    api.getHarnessThreads = async () => [];
    for (const sessionsOpen of [true, false]) for (const fails of [true, false]) {
      saved.set('nocap-sessions-drafts-v1', savedDraft);
      const id = composerAttachments.add(archive, image), render = savedChat(), { main, closePane } = render();
      let finish!: (t: HarnessThreadSummary) => void;
      api.createHarnessThread = () => new Promise(resolve => { finish = resolve; });
      api.sendHarnessTurn = async thread_id => { if (fails) throw Error('gif_unsupported_for_gemini'); return { ok: true, thread_id }; };
      const sending = main.onSend({ prompt, attachments: [image] }, credits);
      while (!finish) await new Promise(resolve => setTimeout(resolve));
      closePane(); if (!sessionsOpen) unmountSessions();
      finish(thread('new', credits)); expect(await sending).toBe(!fails);
      if (sessionsOpen) { const { main } = render(); expect([main.paneKey, main.draft]).toEqual([live, fails ? prompt : '']); }
      else expect(restoreDrafts()).toEqual(fails ? { drafts: { [live]: prompt }, privateDrafts: { [live]: true } } : { drafts: {}, privateDrafts: {} });
      expect([composerAttachments.read(archive).length, composerAttachments.read(live).map(c => c.id)]).toEqual([0, [id]]);
      composerAttachments.remove(id);
    }
  } finally { Object.assign(api, original); if (page) Object.defineProperty(globalThis, 'localStorage', page); else Reflect.deleteProperty(globalThis, 'localStorage'); }
});

test('a chat that opens late leaves the focus in the other pane, and its side panel comes back with it', async () => {
  const original = { ...api }, render = savedChat({ ...summary, id: 'beside', resume_id: 'beside' });
  try {
    api.getSessionDetail = async () => ({ summary, messages: [], active_run: false, last_run_error: null });
    let finish!: (t: HarnessThreadSummary) => void;
    api.createHarnessThread = () => new Promise(resolve => { finish = resolve; });
    const first = render(); first.side.setDraft('side text');
    const sending = first.main.onSend({ prompt });
    while (!finish) await new Promise(resolve => setTimeout(resolve));
    render().other!.onFocus(); expect(render().side).toBe(undefined);
    finish(thread('new', { provider: 'claude' })); expect(await sending).toBe(true);
    const { main, side } = render(); expect(main.paneKey).toBe(live);
    expect(side).toBe(undefined); // it takes the keyboard when it opens
    main.chrome.onFocus(); expect(render().side.draft).toBe('side text');
    render().side.setDraft(''); render();
  } finally { Object.assign(api, original); }
});

test('a side question that fails after a switch to API credits comes back as it was typed', async () => {
  const original = { ...api }, render = savedChat(), page = Object.getOwnPropertyDescriptor(globalThis, 'window');
  try {
    Object.assign(globalThis, { window: { setTimeout } });
    let fail!: (e: Error) => void;
    api.createHarnessThread = () => new Promise((_, reject) => { fail = reject; });
    render().main.setDraft('');
    await render().main.chrome.runCommand('side', 'question');
    await render().main.onSettingsChange(credits);
    render(); fail(Error('side_question_failed'));
    while (render().side.busy) await new Promise(resolve => setTimeout(resolve));
    expect(render().main.draft).toBe('/btw question');
  } finally {
    Object.assign(api, original);
    if (page) Object.defineProperty(globalThis, 'window', page); else Reflect.deleteProperty(globalThis, 'window');
  }
});

test('the side panel explains an error in the words of the main chat instead of showing its code', async () => {
  const original = { ...api }, render = savedChat(), child = thread('child', { provider: 'claude' }), real: (...args: any[]) => object = harnessStream.useHarnessStream;
  const snapshotsById = { child: { thread: { ...child, last_error: 'codex_system_error' }, items: [] } };
  const hook = spyOn(harnessStream, 'useHarnessStream').mockImplementation((...args) => ({ ...real(...args), snapshotsById }));
  try {
    api.createHarnessThread = async () => child;
    await render().side.onSend('question');
    const { side } = render(); side.onClear();
    expect(side.error).toBe('Codex reported an internal error.');
  } finally { hook.mockRestore(); Object.assign(api, original); }
});
