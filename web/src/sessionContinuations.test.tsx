import * as React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { api, HttpError } from './api';
import App from './App';
import AddAccountModal from './components/AddAccountModal';
import PerksModal from './components/PerksModal';
import SetupGuideModal from './components/SetupGuideModal';
import { NewsPanel } from './components/NewsPanel';
import EditAccountModal from './components/EditAccountModal';
import { botsApi } from './components/bots/botsApi';
import { BotsView } from './components/bots/BotsView';
import { ThreeChannelMixer } from './components/ThreeChannelMixer';
import { DiffPanel } from './components/studio/DiffDrawer';
import { BotEditorModal } from './components/bots/BotEditorModal';
import { defaultBotSchedule, defaultQuotaGatePolicy, type BotView } from './components/bots/botsTypes';
import { InterruptedRecoveryCard } from './components/studio/InterruptedRecoveryCard';
import ApiStudioView from './components/ApiStudioView';
import SessionsView, { sidePanelAfter } from './components/SessionsView';
import ApprovalCard from './components/studio/ApprovalCard';
import { MessageAttachments } from './components/studio/ChatItemRenderer';
import { composerAttachments, type ComposedTurn } from './components/studio/ComposerExtras';
import { enqueueTurn, queueBaseline, queueCanSteer, readQueues, removeQueued, restoreDrafts } from './components/studio/promptQueue';
import SideChatPanel from './components/studio/SideChatPanel';
import * as harnessStream from './components/studio/useHarnessStream';
import * as voiceModule from './components/studio/useVoice';
import type { ChatItem, HarnessThreadSummary, ProviderSettings, PublicAccount, SessionSummary } from './types';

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
  onStop?: () => void; stopDisabled?: boolean; canSend: boolean;
  paneKey: string; draft: string; settings: ProviderSettings; setDraft(text: string): void; onSettingsChange(next: ProviderSettings): Promise<void>;
  workspace: { privacyRef: { current: boolean } };
  onSend(turn: ComposedTurn, settings?: ProviderSettings): Promise<boolean>;
  chrome: { onFocus(): void; openFind(): void; find: { open: boolean }; runCommand(name: string, argument?: string): Promise<void> };
};
type Side = React.ComponentProps<typeof SideChatPanel>;

function find(node: React.ReactNode, prop: string, value?: unknown): React.ReactElement<any> | undefined {
  if (!React.isValidElement<Record<string, unknown> & { children?: React.ReactNode }>(node)) return;
  const actual = node.props[prop];
  if (prop in node.props && (value === undefined || actual === value || (prop === 'children' && Array.isArray(actual) && actual.includes(value)))) return node;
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

function savedChat(beside?: SessionSummary, inside = false, selected = summary, saved = savedDraft, key = selected.provider + ':' + selected.id, items?: ChatItem[],
  overrides?: Partial<React.ComponentProps<typeof SessionsView>>, composerRefs?: React.RefObject<unknown>[]) {
  const state: unknown[] = [beside ? [selected, beside] : [selected]];
  const stored: Record<string, string | undefined> = { 'nocap-sessions-selected': key, 'nocap-sessions-drafts-v1': saved,
    ...(beside && { 'nocap-sessions-split-open': '1', 'nocap-sessions-split-key': beside.provider + ':' + beside.id }) };
  let panel = sidePanelAfter(null, archive);
  const refs: React.RefObject<unknown>[] = [];
  return (privacy = false, pendingApiSessionLaunch?: React.ComponentProps<typeof SessionsView>['pendingApiSessionLaunch'], presentationMode = false,
    archiveDetail?: Awaited<ReturnType<typeof api.getSessionDetail>>) => {
    let index = 0, side!: Side, main!: Composer, composer: React.ReactNode, other: Composer['chrome'] | undefined, closePane!: () => void, open!: (s: SessionSummary) => void;
    let reloadSessions!: () => void, scroll: any, listen!: () => () => void, restore!: () => void, retry: (() => void) | undefined, refIndex = 0;
    const layouts: (() => void | (() => void))[] = [];
    let diffButton: { pressed: boolean; onClick(): void } | undefined, diffDrafts: any, search: any, approval: React.ComponentProps<typeof ApprovalCard> | undefined;
    let notice: React.ReactNode, badge: React.ReactElement<any> | undefined, timeline: React.ReactElement<any> | undefined, unread: boolean | undefined;
    let composerNode: React.ReactElement<any> | undefined, paneContent: React.ReactNode;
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
        if (overrides?.navigation && deps?.includes(overrides.navigation)) layouts.push(effect);
        if (String(effect).includes('mounted.current = ')) closePane = effect();
        if (String(effect).includes('scrollsUp')) listen = effect;
        if (String(effect).includes('restored.current[pane]')) restore = effect;
      }),
    ];
    const globals = ['window', 'localStorage'].map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
    const getItem = (key: string) => stored[key] ?? null;
    Object.assign(globalThis, { window: { innerWidth: 1200 }, localStorage: { getItem, setItem(k: string, v: string) { stored[k] = v; }, removeItem(k: string) { delete stored[k]; } } });
    function Capture() {
      const noop = () => {};
      const view = SessionsView({ lang: 'en', privacy, presentationMode, privacyRef: { current: privacy }, accounts: [], ...overrides, recommendations: [], navigation: overrides?.navigation ?? null, pendingApiSessionLaunch,
        onToast: overrides?.onToast ?? noop, onActivateClaude: noop, onActivateCodex: noop, onActivateAntigravity: noop, onNavigated: overrides?.onNavigated ?? noop, onOpenRelay: noop, onOpenPairing: noop });
      side = find(view, 'mainTitle')?.props;
      diffDrafts = find(view, 'onCommentLine')?.props.drafts;
      search = find(view, 'aria-label', 'Search sessions')?.props;
      retry = find(view, 'children', 'Retry')?.props.onClick;
      open = session => find(view, 'onOpenSplit')!.props.onOpen({ key: session.provider + ':' + session.id, session });
      const pane = find(view, 'paneKey');
      if (!pane) return null;
      const props = pane.props;
      if (beside) other = find(view, 'paneKey', stored['nocap-sessions-split-key'])?.props.chrome;
      // Optionally seed ArchivePane's first state (the loaded detail) without starting network effects.
      if (archiveDetail) {
        state[index] = archiveDetail;
        hooks.splice(1, 1)[0].mockRestore();
      } else for (const hook of hooks.splice(0, 2)) hook.mockRestore();
      unmountSessions();
      for (const effect of layouts) { const cleanup = effect(); if (cleanup) disconnects.push(cleanup); }
      reloadSessions = props.workspace.reloadSessions;
      if (props.threadId && !props.listedThread && !props.snapshot) return null;
      const connected = props.listedThread ? { ...props, workspace: { ...props.workspace, connected: true }, synchronized: true, snapshot: props.snapshot ?? { thread: props.listedThread, items: [], latest_plan: [] } } : props;
      const withItems = items ? { ...connected, workspace: { ...connected.workspace, watchedTranscript: { ...summary, items } } } : connected;
      const content = (pane.type as React.MemoExoticComponent<any>).type(withItems);
      paneContent = content;
      approval = find(content, 'approval')?.props;
      unread = find(content, 'unread')?.props.unread;
      if (items) {
        const header = find(content, 'gitKey')!;
        const bar = (header.type as (p: any) => React.ReactNode)(header.props);
        diffButton = find(bar, 'label', 'Turn diff')?.props;
        badge = find(bar, 'refreshKey');
        timeline = find(content, 'selected');
      }
      const field = find(content, 'onSend')!;
      composerNode = field;
      const viewport = find(content, 'scroll')!.props;
      scroll = viewport.scroll;
      notice = viewport.children.at(-1);
      main = field.props;
      if (inside) {
        // A mounted composer keeps its click guard and updates the deferred
        // send callback to see the latest target and settings on each render.
        let i = 0;
        const layoutStart = layouts.length;
        const refs = composerRefs && spyOn(React, 'useRef').mockImplementation(value => composerRefs[i++] ??= { current: value });
        try { composer = (field.type as React.MemoExoticComponent<any>).type(field.props); }
        finally { refs?.mockRestore(); }
        if (composerRefs) for (const effect of layouts.slice(layoutStart)) effect();
      }
      return null;
    }
    try { renderToStaticMarkup(<Capture/>); return { saved: stored['nocap-sessions-drafts-v1'], side, main, composer, composerNode, paneContent, other, closePane, diffButton, diffDrafts, search, open, scroll, listen, restore, retry, reloadSessions, approval, badge, timeline, notice, unread }; }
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

test('a session notification waits for the live index when its native archive has gone away', async () => {
  const original = { ...api }, calls: string[] = [];
  const frames = ['requestAnimationFrame', 'cancelAnimationFrame'].map(k => [k, Object.getOwnPropertyDescriptor(globalThis, k)] as const);
  const live = { ...thread('writer', { provider: 'codex' }), native_resume_id: 'still-live' };
  let loaded = false;
  const real: (...args: any[]) => object = harnessStream.useHarnessStream;
  const hook = spyOn(harnessStream, 'useHarnessStream').mockImplementation((...args) => ({
    ...real(...args), indexLoaded: loaded, threads: loaded ? [live] : [],
  }));
  const props: Partial<React.ComponentProps<typeof SessionsView>> = {
    navigation: { kind: 'session', provider: 'codex', sessionId: 'missing', resumeId: 'still-live' },
    onNavigated: () => { calls.push('opened'); props.navigation = null; },
    onToast: m => calls.push(m),
  };
  const render = savedChat(undefined, false, summary, '{}', archive, undefined, props);
  const settle = () => new Promise(resolve => setTimeout(resolve, 0));
  try {
    Object.assign(globalThis, { requestAnimationFrame: () => 1, cancelAnimationFrame: () => {} });
    api.getSessions = async () => [summary];
    api.getSessionDetail = async () => { calls.push('missing archive'); throw new Error('session_not_found'); };
    render().reloadSessions();
    await settle();
    render(); await settle();
    expect(calls).toEqual([]);
    loaded = true;
    render(); await settle();
    expect(render().main.paneKey).toBe('live:writer');
    expect(calls).toEqual(['missing archive', 'opened']);
  } finally {
    unmountSessions(); hook.mockRestore(); Object.assign(api, original);
    for (const [key, saved] of frames) if (saved) Object.defineProperty(globalThis, key, saved); else Reflect.deleteProperty(globalThis, key);
  }
});

test('a new chat pushing the open archive out of the most recent 120 leaves its draft on screen', async () => {
  const original = { ...api }, render = savedChat();
  const newer = Array.from({ length: 120 }, (_, i) => ({ ...summary, id: String(i), resume_id: String(i) }));
  try {
    api.getSessions = async () => [...newer.slice(1), summary];
    render().reloadSessions();
    await new Promise(resolve => setTimeout(resolve));
    api.getSessions = async () => newer;
    render().reloadSessions();
    await new Promise(resolve => setTimeout(resolve));
    expect(render().main?.draft).toBe(prompt);
  } finally { Object.assign(api, original); }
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
  const first = codex(1, 1), second = codex(2, 1), third = codex(3, 1), fourth = codex(4, 1), next = [codex(1, 2), codex(2, 2), codex(3, 2), codex(4, 2)];
  const saved = JSON.stringify({ ['codex:' + first.id]: { text: prompt }, ['codex:' + second.id]: { text: 'another' } });
  const render = savedChat(undefined, false, first, saved);
  await render().main.chrome.runCommand('diff');
  const { diffDrafts } = render();
  const comment = { row: { line: '+here', kind: 'add', newLineNumber: 1 }, index: 1, id: 1, text: 'check' };
  diffDrafts.write('codex:' + fourth.id, 'file', comment);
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
    expect(diffDrafts.read('codex:' + next[3].id, 'file')).toEqual(comment);
  } finally {
    for (const item of [fourth, next[3]]) diffDrafts.write('codex:' + item.id, 'file', null);
    composerAttachments.remove(id); Object.assign(api, original);
  }
});

// Keep local state and refs across interactions without mounting browser effects.
function capturePanel(render: () => React.ReactElement) {
  const state: unknown[] = [], refs: { current: unknown }[] = [];
  const mounted: { deps?: unknown[]; cleanup?: () => void }[] = [];
  return () => {
    let index = 0, ref = 0, view!: React.ReactElement<any>;
    const effects: React.EffectCallback[] = [], dependencies: (unknown[] | undefined)[] = [];
    const hooks = [
      spyOn(React, 'useState').mockImplementation(initial => {
        const i = index++;
        if (!(i in state)) state[i] = typeof initial === 'function' ? initial() : initial;
        return [state[i], (next: unknown) => { state[i] = typeof next === 'function' ? next(state[i]) : next; }];
      }),
      spyOn(React, 'useRef').mockImplementation(initial => refs[ref++] ??= { current: initial }),
      spyOn(React, 'useSyncExternalStore').mockImplementation((_, read) => read()),
      spyOn(React, 'useLayoutEffect').mockImplementation((effect, deps) => { effects.push(effect); dependencies.push(deps); }),
    ];
    function Capture() { view = render(); return null; }
    try { renderToStaticMarkup(<Capture/>); }
    finally { hooks.forEach(h => h.mockRestore()); }
    return { view, layout: () => effects.map(run => run()), commitLayout: () => effects.forEach((run, i) => {
      const deps = dependencies[i], prev = mounted[i];
      if (deps && prev?.deps?.length === deps.length && deps.every((d, j) => Object.is(d, prev.deps![j]))) return;
      prev?.cleanup?.();
      mounted[i] = { deps, cleanup: run() || undefined };
    }) };
  };
}

test('Merge rechecks the checkout after terminal commits and edits even during a slow orphan scan', async () => {
  const cwd = '/repo/.nocap-worktrees/한글/src', original = { ...api };
  const badge = savedChat(undefined, false, { ...summary, cwd }, '{}', archive, [])().badge!;
  const render = capturePanel(() => (badge.type as any).type(badge.props));
  let dirty = 3, last: unknown[] = [];
  const effects = spyOn(React, 'useEffect').mockImplementation((effect, deps) => {
    if (deps?.[0] !== cwd || deps.every((v: unknown, i: number) => v === last[i])) return;
    last = deps; effect();
  });
  const tick = () => new Promise(resolve => setTimeout(resolve));
  const toggle = () => { find(render().view, 'aria-haspopup', 'menu')!.props.onClick(); render(); };
  try {
    api.getGitStatus = async folder => {
      expect(folder).toBe(cwd);
      return { is_git_repo: true, is_worktree: true, branch: 'feature', repo_root: '/repo', dirty_files: dirty, worktrees: [] };
    };
    api.listManagedWorktrees = () => new Promise(() => {});
    render(); await tick();
    expect(find(render().view, 'aria-haspopup')!.props.title.includes('3 uncommitted')).toBe(true);
    for (dirty of [0, 1]) {
      toggle(); await tick();
      expect(find(render().view, 'children', 'Merge worktree into base')!.props.disabled).toBe(dirty > 0);
      toggle();
    }
  } finally { effects.mockRestore(); Object.assign(api, original); }
});

test('a private transcript windows long histories and includes the selected step with its original number', () => {
  const items = Array.from({ length: 20_000 }, (_, i): ChatItem => ({ id: String(i), kind: 'command', role: 'tool', text: 'secret', timestamp: '' }));
  const { timeline } = savedChat(undefined, false, summary, '{}', archive, items)(true);
  const masked = renderToStaticMarkup(React.cloneElement(timeline!, { ko: true }));
  expect(masked.includes('이전 메시지 보기') && masked.includes('>20000<')).toBe(true);
  expect(masked.split('>실행<').length).toBe(81);
  expect(masked.includes('secret')).toBe(false);
  const jumped = renderToStaticMarkup(React.cloneElement(timeline!, { selected: { id: '19900' } }));
  expect(jumped.includes('>19901<')).toBe(true);
});

test('App starts with blocked storage and keeps view changes when writes fail', () => {
  const saved = ['document', 'localStorage'].map(k => [k, Object.getOwnPropertyDescriptor(globalThis, k)] as const);
  const writes: string[] = [];
  const blocked = () => { throw new Error('blocked'); };
  const effects = spyOn(React, 'useEffect').mockImplementation((fn, deps) => {
    if (deps?.[0] === 'nocap-view') fn();
  });
  try {
    Object.assign(globalThis, { document: { body: { nodeType: 1 } } });
    Object.defineProperty(globalThis, 'localStorage', { configurable: true, get: blocked });
    const render = capturePanel(App);
    const views = () => find(render().view, 'aria-label', 'Primary views')!.props.children;
    expect(views()[0].props['aria-pressed']).toBe(true);
    Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: {
      getItem: () => null, setItem: (_: string, value: string) => { writes.push(value); blocked(); },
    } });
    views()[1].props.onClick();
    expect(views()[1].props['aria-pressed']).toBe(true);
    expect(writes.at(-1)).toBe('sessions');
  } finally {
    effects.mockRestore();
    for (const [k, d] of saved) if (d) Object.defineProperty(globalThis, k, d); else Reflect.deleteProperty(globalThis, k);
  }
});

async function withApp(check: (render: ReturnType<typeof capturePanel>) => Promise<void> | void) {
  const saved = ['document', 'localStorage', 'sessionStorage', 'window'].map(k => [k, Object.getOwnPropertyDescriptor(globalThis, k)] as const);
  try {
    Object.assign(globalThis, { document: { body: { nodeType: 1 } }, window: { setTimeout() { return 1; }, clearTimeout() {} },
      localStorage: { getItem: (k: string) => k === 'nocap-view' ? 'api' : null } });
    const session = new Map<string, string>();
    Object.assign(globalThis, { sessionStorage: { getItem: (k: string) => session.get(k), setItem: (k: string, v: string) => session.set(k, v), removeItem: (k: string) => session.delete(k) } });
    await check(capturePanel(App));
  } finally {
    for (const [k, d] of saved) if (d) Object.defineProperty(globalThis, k, d); else Reflect.deleteProperty(globalThis, k);
  }
}

test('changing language reaches the Mac menu even when storage rejects the preference', () => withApp(render => {
  const messages: unknown[] = [];
  window.webkit = { messageHandlers: { nocapSync: { postMessage: message => messages.push(message) } } };
  Object.assign(document, { documentElement: { lang: '' } });
  localStorage.setItem = () => { throw Error('full'); };
  const effects = spyOn(React, 'useEffect').mockImplementation((fn, deps) => {
    if (deps?.length === 1 && (deps[0] === 'ko' || deps[0] === 'en')) fn();
  });
  try {
    find(render().view, 'title', 'KO / EN')!.props.onClick();
    render();
    expect(document.documentElement.lang).toBe('ko');
    expect(messages).toEqual([{ action: 'setLanguage', lang: 'en' }, { action: 'setLanguage', lang: 'ko' }]);
  } finally { effects.mockRestore(); }
}));

test('enabling privacy removes a detailed error still visible in a toast', () => withApp(render => {
  const detail = 'failed to run private prompt';
  const visible = () => {
    const portal = render().view.props.children.find((child: any) => child?.containerInfo);
    return !!find(portal.children, 'children', detail);
  };
  find(render().view, 'onDashboardUpdated')!.props.onToast(detail);
  expect(visible()).toBe(true);
  find(render().view, 'title', 'Privacy Mask')!.props.onClick();
  render().layout();
  expect(visible()).toBe(false);
}));

test('News refresh contacts the server only outside demo mode', () => withApp(async render => {
  const dashboard = { generated_at: '2026-12-31T23:59:00Z', accounts: [], recommendations: [], timeline: [], news: { feed_items: [] }, promo_events: [] };
  let refreshes = 0, reports = 0;
  const usage = spyOn(api, 'getAnalytics').mockImplementation(async () => {
    reports++;
    return { generated_at: dashboard.generated_at, range: '30d', by_account: [], top_projects: [] };
  });
  const refresh = spyOn(api, 'refreshNews').mockImplementation(async () => { refreshes++; });
  const load = spyOn(api, 'getDashboard').mockImplementation(async () => dashboard);
  try {
    find(render().view, 'onDashboardUpdated')!.props.onDashboardUpdated(dashboard);
    find(render().view, 'aria-label', 'Primary views')!.props.children[0].props.onClick();
    const news = () => find(render().view, 'onRefreshNews')!.props;
    const click = () => {
      const props = news();
      const panel = capturePanel(() => (NewsPanel as React.MemoExoticComponent<any>).type(props))();
      return find(panel.view, 'title', 'Refresh')!.props.onClick();
    };
    await click();
    expect(refreshes).toBe(1);
    expect(reports).toBe(1);
    await click();
    expect(reports).toBe(1);
    dashboard.generated_at = '2027-01-01T00:00:00Z';
    await click();
    expect(reports).toBe(2);
    find(render().view, 'aria-label', 'Demo / Presentation Mode')!.props.onClick();
    await click();
    expect(refreshes).toBe(3);
    expect(reports).toBe(2);
    expect(news().onAddPromo).toBe(undefined);
    expect(find(render().view, 'blockedControl')?.props.blockedControl).toBe(true);
  } finally {
    refresh.mockRestore(); load.mockRestore(); usage.mockRestore();
  }
}));

test('the quota shortcut opens General at account switching and reflects only the saved percentage', () => withApp(async render => {
  const legacy = { enabled: true, codex: true, claude: false, antigravity: false };
  const event = { provider: 'codex', timestamp: '2026-12-27T12:00:00Z', outcome: 'switched' };
  const dashboard = {
    generated_at: event.timestamp, accounts: [], recommendations: [], timeline: [], news: { feed_items: [] }, promo_events: [],
    auto_failover: { ...legacy, threshold_percent: 0 },
    auto_failover_status: { recent_events: [{ ...event, reason: 'auto_failover', from_label: 'Work', to_label: 'Home' }] },
  };
  find(render().view, 'onDashboardUpdated')!.props.onDashboardUpdated(dashboard);
  find(render().view, 'aria-label', 'Primary views')!.props.children[0].props.onClick();
  const shortcut = () => {
    const props = find(render().view, 'onOpenAutoFailover')!.props;
    const panel = capturePanel(() => (ThreeChannelMixer as React.MemoExoticComponent<any>).type(props))();
    return find(panel.view, 'aria-haspopup', 'dialog')!.props;
  };
  expect(shortcut().children.includes('Auto switch: 0%')).toBe(true);
  let loads = 0;
  const load = spyOn(api, 'getDashboard').mockImplementation(async () => ++loads === 1 ? dashboard : { ...dashboard, auto_failover: legacy });
  const usage = spyOn(api, 'getAnalytics').mockImplementation(async () => ({ generated_at: dashboard.generated_at, by_account: [], top_projects: [] }));
  shortcut().onClick();
  await Promise.resolve();
  expect(loads).toBe(1);
  const settings = () => find(render().view, 'onUpdateAutoFailover')!.props;
  const opened = settings();
  expect([opened.open, opened.initialTab, opened.focusAutoFailover]).toEqual([true, 'general', true]);
  const modal = capturePanel(() => SetupGuideModal(opened)!);
  const sent: unknown[] = [], original = globalThis.fetch;
  globalThis.fetch = async (url, init) => {
    const patch = JSON.parse(String(init?.body));
    sent.push([url, init?.method, patch]);
    return patch.threshold_percent === 7 ? Response.json({ error: 'server detail' }, { status: 400 }) : Response.json(legacy);
  };
  try {
    const card = find(modal().view, 'aria-label', 'Automatic account switching')!;
    expect(card.props.tabIndex).toBe(-1);
    const saving = find(card, 'ariaLabel', 'Switch at')!.props.onChange(10);
    const group = find(modal().view, 'ariaLabel', 'Switch at')!;
    const busy = renderToStaticMarkup(group);
    expect(busy.includes('aria-disabled="true"')).toBe(true);
    expect(busy.includes(' disabled=""')).toBe(false);
    await group.props.onChange(5);
    await saving;
    expect(sent).toEqual([['/api/auto-failover', 'PATCH', { threshold_percent: 10 }]]);
    expect(settings().autoFailover).toEqual(legacy);
    expect(shortcut().children.includes('Auto switch: 1%')).toBe(true);
    const toast = render().view.props.children.find((child: any) => child?.containerInfo);
    expect(renderToStaticMarkup(toast.children).includes('Update nocap')).toBe(true);
    await settings().onUpdateAutoFailover({ ...legacy, threshold_percent: 7 });
    expect(settings().autoFailover).toEqual(legacy);
    const rejected = render().view.props.children.find((child: any) => child?.containerInfo);
    expect(renderToStaticMarkup(rejected.children).includes('Choose 0%, 1%, 3%, 5% or 10%.')).toBe(true);
    const latest = settings();
    const feedback = capturePanel(() => SetupGuideModal(latest)!)();
    expect(find(find(feedback.view, 'aria-label', 'Automatic account switching'), 'role', 'status')?.props.children).toBe('Choose 0%, 1%, 3%, 5% or 10%.');
    find(render().view, 'title', 'Demo / Presentation Mode')!.props.onClick();
    expect(settings().lastAutoSwitch).toEqual(event);
    settings().onClose();
    find(render().view, 'title', 'Settings (⌘,)')!.props.onClick();
    expect(settings().focusAutoFailover).toBe(false);
  } finally { globalThis.fetch = original; load.mockRestore(); usage.mockRestore(); }
}));

function captureLiveAlerts(render: ReturnType<typeof capturePanel>, privacy = false) {
  const alerts = find(render().view, 'onOpenHistory')!;
  const banner = capturePanel(() => (alerts.type as any).type({ ...alerts.props, privacy }));
  function read() {
    const effects = spyOn(React, 'useEffect').mockImplementation(effect => effect());
    try { return banner().view; } finally { effects.mockRestore(); }
  }
  read(); // Install the native notification callback.
  return read;
}

test('live completion banner opens the exact thread or archive, with an independent dismiss button', () => withApp(render => {
  const reads: string[] = [];
  let lookups = 0;
  const mark = spyOn(api, 'markNotificationsRead').mockImplementation(async ({ id }) => { reads.push(id); return { unread_count: 0 }; });
  const history = spyOn(api, 'getNotificationHistory').mockImplementation(async () => { lookups++; return { items: [] }; });
  const item = { id: 'one', action: 'open_thread:abc', title: '✅ Claude · private project', body: 'private prompt' };
  const archive = { id: 'two', action: 'open_session_chat', session_target: { provider: 'claude' as const, session_id: 'saved', resume_id: 'native', cwd: '/private/project' } };
  const nav = () => find(render().view, 'onNavigated')?.props.navigation;
  try {
    const read = captureLiveAlerts(render);
    window.__nocapOnLiveNotifications!([item]);
    const button = find(read(), 'type', 'button')!;
    expect(button.type).toBe('button');
    expect(renderToStaticMarkup(button).includes('private prompt')).toBe(true);
    expect(renderToStaticMarkup(button).includes('Open session')).toBe(true);
    button.props.onClick();
    expect(nav()).toEqual({ kind: 'thread', threadId: 'abc' });
    expect(read()).toBe(null);
    window.__nocapOnLiveNotifications!([{ ...item, id: 'dismiss', action: 'open_thread:dismissed' }]);
    find(read(), 'aria-label', 'Dismiss alert')!.props.onClick();
    expect(nav()).toEqual({ kind: 'thread', threadId: 'abc' });
    expect(read()).toBe(null);

    const privateBanner = captureLiveAlerts(render, true);
    window.__nocapOnLiveNotifications!([{ ...item, ...archive }]);
    const hidden = privateBanner();
    expect(renderToStaticMarkup(hidden).includes('private')).toBe(false);
    find(hidden, 'type', 'button')!.props.onClick();
    expect(nav()).toEqual({ kind: 'session', provider: 'claude', sessionId: 'saved', resumeId: 'native' });
    expect(reads).toEqual(['one', 'two']);
    expect(lookups).toBe(0);
    expect(find(render().view, 'onUnreadCountChange')).toBe(undefined);
  } finally { history.mockRestore(); mark.mockRestore(); }
}));

test('old Mac banners recover a missing session target by notification ID once, never by prompt', () => withApp(async render => {
  const item = { id: 'legacy', action: 'open_session_chat', title: '✅ Chat complete', body: 'same prompt' };
  const other = { ...item, id: 'different', session_target: { provider: 'claude', session_id: 'wrong' } };
  let lookups = 0, signal!: AbortSignal, release!: () => void;
  const history = spyOn(api, 'getNotificationHistory').mockImplementation(async (_category, _limit, requestSignal) => {
    lookups++;
    signal = requestSignal;
    await new Promise<void>(resolve => { release = resolve; });
    return { items: [other, { ...item, session_target: { provider: 'codex', session_id: 'exact', resume_id: 'resume' } }] };
  });
  const mark = spyOn(api, 'markNotificationsRead').mockImplementation(async () => ({ unread_count: 0 }));
  try {
    find(render().view, 'onOpenHistory')!.props.onOpenHistory();
    const before = render();
    before.commitLayout();
    expect(!!find(before.view, 'onUnreadCountChange')).toBe(true);
    const read = captureLiveAlerts(render);
    window.__nocapOnLiveNotifications!([item]);
    find(read(), 'type', 'button')!.props.onClick();
    const closed = render();
    closed.commitLayout();
    expect(find(closed.view, 'onUnreadCountChange')).toBe(undefined);
    expect(signal.aborted).toBe(false);
    release();
    await new Promise(resolve => setTimeout(resolve));
    expect(lookups).toBe(1);
    expect(find(render().view, 'onNavigated')!.props.navigation).toEqual({ kind: 'session', provider: 'codex', sessionId: 'exact', resumeId: 'resume' });
    expect(find(render().view, 'onUnreadCountChange')).toBe(undefined);
  } finally { history.mockRestore(); mark.mockRestore(); }
}));

test('a missing UUID falls back to Sessions and a slow lookup cannot override a newer click', () => withApp(async render => {
  const item = { id: 'old', action: 'open_session_chat', title: '✅ Chat complete', body: 'same prompt' };
  const match = { ...item, id: 'other', session_target: { provider: 'claude', session_id: 'late' } };
  const history = spyOn(api, 'getNotificationHistory').mockImplementation(async () => ({ items: [match] }));
  const mark = spyOn(api, 'markNotificationsRead').mockImplementation(async () => ({ unread_count: 0 }));
  try {
    const read = captureLiveAlerts(render);
    const click = (id: string, action = item.action) => {
      window.__nocapOnLiveNotifications!([{ ...item, id, action }]);
      find(read(), 'type', 'button')!.props.onClick();
    };
    click('old');
    await new Promise(resolve => setTimeout(resolve));
    expect(find(render().view, 'onNavigated')!.props.navigation).toBe(null);
    click('other');
    click('current', 'open_thread:new');
    await new Promise(resolve => setTimeout(resolve));
    expect(find(render().view, 'onNavigated')!.props.navigation).toEqual({ kind: 'thread', threadId: 'new' });
  } finally { history.mockRestore(); mark.mockRestore(); }
}));

test('generic live alerts still open history and a history row goes straight to its chat', () => withApp(render => {
  const read = captureLiveAlerts(render);
  window.__nocapOnLiveNotifications!([{ id: 'other', title: 'Quota', body: 'Remaining', action: 'open_dashboard' }]);
  const button = find(read(), 'type', 'button')!;
  expect(renderToStaticMarkup(button).includes('Alerts')).toBe(true);
  button.props.onClick();
  const row = find(render().view, 'onUnreadCountChange')!;
  row.props.onAction({ action: 'open_session_chat', session_target: { provider: 'antigravity', session_id: 'archive' } });
  expect(find(render().view, 'onNavigated')!.props.navigation).toEqual({ kind: 'session', provider: 'antigravity', sessionId: 'archive', resumeId: undefined });
  expect(find(render().view, 'onUnreadCountChange')).toBe(undefined);
}));

test('notification history refreshes switch results and checks suggestions against the current login', () => withApp(async render => {
  const dashboard = { generated_at: '2026-12-27T00:00:00Z', recommendations: [], timeline: [], news: { feed_items: [] }, promo_events: [],
    accounts: [{ id: 'backup', label: 'New label', token_estimate: { tier_label: 'Plus' }, enabled: true, is_active_local: true, has_credentials: true, provider: 'codex', windows: [], billing: {} }],
    auto_failover_status: { recent_events: [{ timestamp: '2026-12-27T00:00:00Z', provider: 'codex', outcome: 'skipped', reason: 'auto_failover: no_backup' }] } };
  let loads = 0, check!: () => () => void, poll!: () => Promise<unknown>;
  let checkDeps: unknown[] = [];
  const load = spyOn(api, 'getDashboard').mockImplementation(async () => { loads++; return dashboard; });
  const usage = spyOn(api, 'getAnalytics').mockImplementation(async () => ({ generated_at: dashboard.generated_at, by_account: [], top_projects: [] }));
  const effects = spyOn(React, 'useEffect').mockImplementation((fn, deps) => {
    if (deps?.[0] === 'backup') { check = fn; checkDeps = deps; }
    if (deps?.[1] === 30_000 && typeof deps[0] === 'function') poll = deps[0];
  });
  const open = (action: string) => {
    find(render().view, 'onOpenHistory')!.props.onOpenHistory();
    find(render().view, 'onUnreadCountChange')!.props.onAction({ action });
  };
  const openSuggestion = () => { open('switch_account:codex:backup'); render(); return check(); };
  try {
    open('open_account_switching');
    await Promise.resolve();
    const settings = find(render().view, 'onUpdateAutoFailover')!.props;
    expect([settings.focusAutoFailover, settings.lastAutoSwitch.reason, loads]).toEqual([true, 'auto_failover: no_backup', 1]);
    settings.onClose();
    openSuggestion();
    await poll();
    await Promise.resolve();
    expect(loads).toBe(2);
    const toast = render().view.props.children.find((child: any) => child?.containerInfo);
    expect(renderToStaticMarkup(toast.children).includes('already using this account')).toBe(true);

    find(render().view, 'title', 'Privacy Mask')!.props.onClick();
    render().layout();
    dashboard.accounts[0].is_active_local = false;
    const cancel = openSuggestion();
    expect(checkDeps.includes('quotas')).toBe(true);
    find(render().view, 'aria-label', 'Primary views')!.props.children[1].props.onClick();
    render();
    expect(checkDeps.includes('sessions')).toBe(true);
    cancel();
    check();
    await poll();
    expect(find(render().view, 'children', 'Switch Now')).toBe(undefined);
    openSuggestion();
    await poll();
    const confirm = find(render().view, 'children', 'Switch Now')!.props;
    expect(confirm.autoFocus).toBe(false);
    const note = 'Codex is still restarting in the background.';
    const activate = spyOn(api, 'activateCodexAccount').mockImplementation(async () =>
      ({ ok: true, activated_label: 'pro-02@example.test', daemon_note: note, dashboard }));
    try { await confirm.onClick(); } finally { activate.mockRestore(); }
    const result = render().view.props.children.find((child: any) => child?.containerInfo);
    expect(!!find(result.children, 'children', 'Account switched. ' + note)).toBe(true);
  } finally { effects.mockRestore(); load.mockRestore(); usage.mockRestore(); }
}));

test('an old settings response and a delayed API panel cannot undo a newer manual choice', () => withApp(async render => {
  const automatic = { enabled: true, codex: true, claude: false, antigravity: false, threshold_percent: 10 };
  const manual = { ...automatic, enabled: false };
  const old = { generated_at: '2026-12-27T00:00:00Z', accounts: [], recommendations: [], timeline: [], news: { feed_items: [] }, promo_events: [], auto_failover: automatic };
  const current = { ...old, generated_at: '2026-12-27T00:01:00Z', auto_failover: manual };
  const apply = find(render().view, 'onDashboardUpdated')!.props.onDashboardUpdated;
  apply(old);
  find(render().view, 'title', 'Settings (⌘,)')!.props.onClick();
  const panel = () => find(render().view, 'onUpdateAutoFailover')!.props;
  let finish!: () => void;
  let saves = 0;
  const save = spyOn(api, 'updateAutoFailover').mockImplementation(async () => ++saves === 1 ? new Promise(resolve => { finish = () => resolve(automatic); }) : manual);
  const load = spyOn(api, 'getDashboard').mockImplementation(async () => current);
  const usage = spyOn(api, 'getAnalytics').mockImplementation(async () => ({ generated_at: current.generated_at, by_account: [], top_projects: [] }));
  try {
    const pending = panel().onUpdateAutoFailover({ threshold_percent: 5 });
    // The second window saved Manual without this window polling.
    finish();
    await pending;
    expect(panel().autoFailover).toEqual(manual);
    expect(panel().switchFeedback.includes('10%')).toBe(false);
    apply(old);
    expect(panel().autoFailover).toEqual(manual);
    await Promise.resolve();
    await panel().onUpdateAutoFailover({ enabled: false });
    apply({ ...old, generated_at: current.generated_at });
    expect(panel().autoFailover).toEqual(manual);
    await Promise.resolve();
    apply({ ...current, account_store_unavailable: true });
    expect(panel().autoFailover).toBe(null);
    await panel().onUpdateAutoFailover({ enabled: true });
    expect(saves).toBe(2);
  } finally { save.mockRestore(); load.mockRestore(); usage.mockRestore(); }
}));

test('legacy saves reread all flags, stop on a mode change and switch to partial updates after upgrade', () => withApp(async render => {
  const legacy = { enabled: true, codex: true, claude: false, antigravity: false };
  const dashboard = { generated_at: '2026-12-27T00:01:00Z', accounts: [], recommendations: [], timeline: [], news: { feed_items: [] }, promo_events: [], auto_failover: legacy };
  const apply = find(render().view, 'onDashboardUpdated')!.props.onDashboardUpdated;
  apply(dashboard);
  find(render().view, 'title', 'Settings (⌘,)')!.props.onClick();
  const panel = () => find(render().view, 'onUpdateAutoFailover')!.props;
  const requests: unknown[] = [];
  let saved: typeof legacy & { threshold_percent?: number } = { ...legacy, enabled: false };
  const load = spyOn(api, 'getDashboard').mockImplementation(async () => ({ ...dashboard, auto_failover: saved }));
  const usage = spyOn(api, 'getAnalytics').mockImplementation(async () => ({ generated_at: dashboard.generated_at, by_account: [], top_projects: [] }));
  const save = spyOn(api, 'updateAutoFailover').mockImplementation(async next => { requests.push(next); return saved = { ...saved, ...next }; });
  try {
    await panel().onUpdateAutoFailover({ claude: true });
    expect([requests, panel().autoFailover.enabled]).toEqual([[], false]);
    saved = { ...legacy, enabled: false, antigravity: true };
    await panel().onUpdateAutoFailover({ enabled: true });
    expect(requests).toEqual([{ ...legacy, antigravity: true }]);
    saved = { ...saved, threshold_percent: 10 };
    await panel().onUpdateAutoFailover({ claude: true });
    expect(requests[1]).toEqual({ claude: true });
    expect(panel().autoFailover.threshold_percent).toBe(10);
  } finally { load.mockRestore(); usage.mockRestore(); save.mockRestore(); }
}));

test('a lost save reply hides the unconfirmed mode and reconciles without exposing server errors', () => withApp(async render => {
  const manual = { enabled: false, codex: true, claude: false, antigravity: false, threshold_percent: 5 };
  const current = { generated_at: '2026-12-27T00:01:00Z', accounts: [], recommendations: [], timeline: [], news: { feed_items: [] }, promo_events: [], auto_failover: { ...manual, enabled: true } };
  find(render().view, 'onDashboardUpdated')!.props.onDashboardUpdated({ ...current, auto_failover: manual });
  find(render().view, 'title', 'Settings (⌘,)')!.props.onClick();
  const panel = () => find(render().view, 'onUpdateAutoFailover')!.props;
  let finish!: () => void;
  const save = spyOn(api, 'updateAutoFailover').mockImplementation(async () => { throw Error('Permission denied (os error 13)'); });
  let poll!: () => Promise<unknown>;
  const effects = spyOn(React, 'useEffect').mockImplementation((_, deps) => { if (deps?.[1] === 1_000 && typeof deps[0] === 'function') poll = deps[0]; });
  const load = spyOn(api, 'getDashboard').mockImplementation(() => new Promise(resolve => { finish = () => resolve({ ...current, auto_failover: manual }); }));
  const usage = spyOn(api, 'getAnalytics').mockImplementation(async () => ({ generated_at: current.generated_at, by_account: [], top_projects: [] }));
  try {
    await panel().onUpdateAutoFailover({ enabled: true });
    expect(panel().autoFailover).toBe(null);
    expect(panel().switchFeedback.includes('Couldn’t confirm')).toBe(true);
    expect(panel().switchFeedback.includes('Permission denied')).toBe(false);
    finish();
    await Promise.resolve();
    expect(panel().autoFailover).toBe(null);
    render = capturePanel(App);
    find(render().view, 'title', 'Settings (⌘,)')!.props.onClick();
    expect(panel().autoFailover).toBe(null);
    const first = poll();
    finish();
    await first;
    expect(panel().autoFailover).toBe(null);
    load.mockRestore();
    const committed = spyOn(api, 'getDashboard').mockImplementation(async () => current);
    try { await poll(); } finally { committed.mockRestore(); }
    expect(panel().autoFailover).toEqual(current.auto_failover);
  } finally { effects.mockRestore(); save.mockRestore(); load.mockRestore(); usage.mockRestore(); }
}));

test('empty quota channels use the selected language', () => {
  const stores = spyOn(React, 'useSyncExternalStore').mockImplementation((_, read) => read());
  try {
    for (const lang of ['ko', 'en'] as const) {
      const props = { accounts: [], recommendations: [], lang } as unknown as React.ComponentProps<typeof ThreeChannelMixer>;
      const html = renderToStaticMarkup(<ThreeChannelMixer {...props} onOpenAutoFailover={() => {}}/>);
      expect(html.includes(lang === 'ko' ? 'AI 믹서' : 'AI MIXER')).toBe(true);
      expect(html.includes(lang === 'ko' ? '비어 있음' : 'EMPTY')).toBe(true);
      expect(html.includes(lang === 'ko' ? '자동 전환: 수동' : 'Auto switch: Manual')).toBe(true);
    }
  } finally { stores.mockRestore(); }
});

test('saved promos mask account labels, emails and home paths, including after changing languages', () => {
  let privacy = false;
  const promo = { id: 'p', title: 'Team Alpha bonus', description: 'team@example.test · /Users/me/client' };
  const render = capturePanel(() => (NewsPanel as React.MemoExoticComponent<any>).type({
    news: { feed_items: [] }, promos: [promo], lang: privacy ? 'ko' : 'en', privacy, accountLabels: ['Team Alpha'],
    onAddPromo: async () => true,
  }));
  find(render().view, 'ariaLabel', 'News view')!.props.onChange('promos');
  expect(!!find(render().view, 'children', promo.title)).toBe(true);
  privacy = true;
  const masked = render().view;
  const clock = spyOn(React, 'useSyncExternalStore').mockImplementation((_, read) => read());
  let html: string;
  try { html = renderToStaticMarkup(masked); } finally { clock.mockRestore(); }
  for (const secret of ['Team Alpha', 'team@example.test', '/Users/me']) expect(html.includes(secret)).toBe(false);
  expect(html.includes('bonus')).toBe(true);
  const toggle = () => find(render().view, 'disabled', false)!.props.onClick();
  toggle();
  try { expect(find(render().view, 'value', 'double_quota')!.props.children).toBe('2배 프로모션'); }
  finally { toggle(); }
});

test('removing the focused service restores the Manual button without stealing focus elsewhere', () => withApp(() => {
  Object.assign(window, { addEventListener() {}, removeEventListener() {} });
  const autoFailover = { enabled: true, codex: true, claude: false, antigravity: false, threshold_percent: 1 };
  const props = { open: true, initialTab: 'general', lang: 'en', autoFailover, serviceStatus: [], onClose() {} } as unknown as React.ComponentProps<typeof SetupGuideModal>;
  const modal = capturePanel(() => SetupGuideModal(props)!);
  const focused: string[] = [];
  for (const activeElement of [document.body, {}]) {
    Object.assign(document, { activeElement });
    autoFailover.enabled = true;
    const card = find(modal().view, 'aria-label', 'Automatic account switching')!.props;
    card.ref.current = { querySelector: (selector: string) => ({ focus: () => focused.push(selector) }) };
    card.onFocusCapture();
    autoFailover.enabled = false;
    const cleanups: unknown[] = modal().layout();
    for (const cleanup of cleanups) if (typeof cleanup === 'function') cleanup();
  }
  expect(focused).toEqual(['button[aria-pressed="true"]']);
}));

test('Telegram pairing ignores IME and repeat keys and protects the input until the request finishes', async () => {
  const props = { open: true, initialTab: 'notifications', lang: 'ko', serviceStatus: [], onToast() {}, onClose() {} } as unknown as React.ComponentProps<typeof SetupGuideModal>;
  const render = capturePanel(() => SetupGuideModal(props)!);
  const token = () => find(render().view, 'type', 'password')!.props;
  let calls = 0;
  const pair = spyOn(api, 'pairTelegram').mockImplementation(async () => { calls++; throw new Error(''); });
  try {
    token().onChange({ target: { value: 'test' } });
    const enter = (extra: object) => token().onKeyDown({ key: 'Enter', nativeEvent: {}, ...extra });
    enter({ keyCode: 229 });
    enter({ nativeEvent: { isComposing: true } });
    enter({ repeat: true });
    expect(calls).toBe(0);
    enter({});
    expect(calls).toBe(1);
    expect(token().readOnly).toBe(true);
    await Promise.resolve();
    await Promise.resolve();
    expect(token().value).toBe('test');
    expect(token().readOnly).toBe(false);
  } finally { pair.mockRestore(); }
});

test('renewing an expired Telegram link leaves an unsubmitted replacement token intact', async () => {
  const props = { open: true, initialTab: 'notifications', lang: 'en', serviceStatus: [], onToast() {}, onClose() {} } as unknown as React.ComponentProps<typeof SetupGuideModal>;
  const render = capturePanel(() => SetupGuideModal(props)!);
  const token = () => find(render().view, 'type', 'password')!.props;
  const submitted: string[] = [];
  const pair = spyOn(api, 'pairTelegram').mockImplementation(async value => {
    submitted.push(value);
    return { pairing_expired: !!value, pairing: !value };
  });
  try {
    token().onChange({ target: { value: 'old' } });
    await find(render().view, 'children', 'Connect & Pair')!.props.onClick();
    expect(token().value).toBe('');
    token().onChange({ target: { value: 'replacement' } });
    await find(render().view, 'children', 'Create a new link')!.props.onClick();
    expect(submitted).toEqual(['old', '']);
    expect(token().value).toBe('replacement');
  } finally { pair.mockRestore(); }
});

for (const [workflow, lang] of [['manual_code', 'en'], ['browser_callback', 'ko']] as const)
test(workflow + ' sign-in survives disconnects and offers a fresh start after a server restart', async () => {
  const page = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const panel = AddAccountModal({ open: true, lang, browsers: [], onClose() {}, onSuccess() {} })!;
  const render = capturePanel(() => (panel.type as any)(panel.props));
  const session = { id: 'test', provider: 'codex', workflow, status: 'waiting' };
  const startText = lang === 'ko' ? '기본 브라우저로 열기' : 'Open Default Browser';
  let poll: (() => Promise<void>) | undefined, offline = true;
  const start = spyOn(api, 'startOAuth').mockImplementation(async () => session);
  const open = spyOn(api, 'openOAuthInBrowser').mockImplementation(async () => ({}));
  const check = spyOn(api, 'pollOAuth').mockImplementation(async () => {
    if (offline) throw new TypeError('offline');
    throw new HttpError(404, 'missing');
  });
  try {
    await find(render().view, 'children', startText)!.props.onClick();
    const paste = () => find(render().view, 'placeholder', lang === 'ko' ? '(자동 완료 안 될 때) 콜백 URL 붙여넣기' : 'Paste the entire callback URL');
    paste()!.props.onChange('typed');
    Object.assign(globalThis, { window: { setInterval: (tick: typeof poll) => { poll = tick; }, clearInterval() {} } });
    const effects = spyOn(React, 'useEffect').mockImplementation(effect => effect());
    try { render(); } finally { effects.mockRestore(); }
    expect(typeof poll).toBe('function');
    await poll!();
    expect(paste()!.props.value).toBe('typed');
    offline = false;
    await poll!();
    expect(paste()).toBe(undefined);
    expect(!!find(render().view, 'children', lang === 'ko' ? '로그인 세션이 만료되었습니다. 다시 시도해 주세요.' : 'This sign-in session has expired. Try again.')).toBe(true);
    find(render().view, 'children', lang === 'ko' ? '다시 시도' : 'Try again')!.props.onClick();
    expect(!!find(render().view, 'children', startText)).toBe(true);
  } finally {
    check.mockRestore(); open.mockRestore(); start.mockRestore();
    if (page) Object.defineProperty(globalThis, 'window', page); else Reflect.deleteProperty(globalThis, 'window');
  }
});

for (const manual of [true, false])
test((manual ? 'Add' : 'Edit') + ' Account stops accepting changes until the pending save finishes', async () => {
  const props = { browsers: [], lang: 'en' as const, onClose() {} };
  const account = { id: 'a', label: 'A', provider: 'codex', source: 'manual', billing: {}, native_app_note: '', task_tags: [], banked_resets: [], windows: [] } as unknown as PublicAccount;
  const panel = manual ? AddAccountModal({ ...props, open: true, onSuccess() {} })! : EditAccountModal({ ...props, account, privacy: false, onSaved() {} })!;
  const render = capturePanel(() => (panel.type as any)(panel.props));
  const save = spyOn(api, manual ? 'createManualAccount' : 'patchAccount').mockImplementation(async () => ({}));
  try {
    if (manual) {
      find(render().view, 'children', 'Manual')!.props.onClick();
      find(render().view, 'label', 'Account Label *')!.props.onChange('Account');
    }
    const form = () => find(render().view, 'onSubmit')!;
    const pending = form().props.onSubmit({ preventDefault() {} });
    const fields = find(form(), 'disabled')!;
    expect([fields.type, fields.props.disabled]).toEqual(['fieldset', true]);
    expect(render().view.props.canClose()).toBe(false);
    if (manual) expect(find(render().view, 'children', 'Multi-Account OAuth')!.props.disabled).toBe(true);
    await pending;
  } finally { save.mockRestore(); }
});

test('saving a rename from an older bot editor preserves other edits and still allows explicit clears', async () => {
  const bot = { spec: { id: 'b', name: 'old', enabled: true, provider: 'codex', account_id: 'gone',
    cwd: '/repo', prompt: '원본', permission_mode: 'worktree_write', schedule: defaultBotSchedule(), gate: defaultQuotaGatePolicy() } } as BotView;
  const current: BotView = { ...bot, spec: { ...bot.spec, account_id: 'new', enabled: false, permission_mode: 'read_only',
    schedule: { ...bot.spec.schedule, catch_up_missed: false }, gate: { ...bot.spec.gate, max_runs_per_day: 1 } } };
  const seed = { mode: 'edit', bot } as const;
  for (const clear of [false, true]) {
    let saved: unknown;
    const render = capturePanel(() => BotEditorModal({ open: true, seed, liveBot: current, lang: 'en', privacy: false,
      presentationMode: false, accounts: [], onClose() {}, onSaveCreate: async () => {},
      onSaveUpdate: async (id, patch) => { saved = [id, patch]; }, onToast() {} })!);
    const hydrate = spyOn(React, 'useEffect').mockImplementation((effect, deps) => {
      if (deps?.[1] === seed) effect();
    });
    try { render(); } finally { hydrate.mockRestore(); }
    const form = () => find(render().view, 'onSubmit')!;
    find(form(), 'data-autofocus')!.props.onChange('새 이름');
    if (clear) find(form(), 'value', 'gone')!.props.onChange({ target: { value: '' } });
    form().props.onSubmit({ preventDefault() {} });
    expect(saved).toEqual(['b', clear ? { name: '새 이름', account_id: null } : { name: '새 이름' }]);
    await Promise.resolve();
  }
});

test('a hidden bot prompt and note are preserved on save and the pending form is locked', async () => {
  let privacy = false, saved: unknown;
  const render = capturePanel(() => BotEditorModal({ open: true, seed: { mode: 'create' }, lang: 'en', privacy, presentationMode: false,
    accounts: [], onClose() {}, onSaveCreate: async req => { saved = [req.prompt, req.description]; }, onSaveUpdate: async () => {}, onToast() {} })!);
  const form = () => find(render().view, 'onSubmit')!;
  const input = (placeholder: string) => find(form(), 'placeholder', placeholder)!.props;
  input('e.g. Build Health Watch').onChange('Health');
  input('/path/to/repository').onChange('/project');
  input('Short purpose note').onChange('private note');
  find(form(), 'rows')!.props.onChange({ target: { value: 'private prompt' } });
  privacy = true;
  expect(input('Short purpose note').value).toBe('••••••');
  expect(find(form(), 'rows')!.props.value).toBe('••••••');
  find(form(), 'rows')!.props.onFocus();
  expect(find(form(), 'rows')!.props.value).toBe('private prompt');
  find(form(), 'rows')!.props.onBlur();
  form().props.onSubmit({ preventDefault() {} });
  expect(saved).toEqual(['private prompt', 'private note']);
  const fields = find(form(), 'disabled')!;
  expect([fields.type, fields.props.disabled]).toEqual(['fieldset', true]);
  await Promise.resolve();
});

test('privacy hides recovery edits on blur and obscures a previous failure without replacing the edit', async () => {
  let privacy = false, toast = '';
  const render = capturePanel(() => (InterruptedRecoveryCard as React.MemoExoticComponent<any>).type({
    thread: thread('recover', { provider: 'codex' }), ko: false, privacy, onToast(msg: string) { toast = msg; },
  }));
  const field = () => find(render().view, 'rows')!.props;
  field().onChange({ target: { value: 'private' } });
  const recover = spyOn(api, 'recoverThread').mockImplementation(async () => { throw new Error('private error'); });
  try {
    find(render().view, 'data-recovery-resume')!.props.onClick();
    await Promise.resolve();
    expect(!!find(render().view, 'children', 'private error')).toBe(true);
    find(render().view, 'data-recovery-resume')!.props.onClick();
    privacy = true;
    render();
    await Promise.resolve();
    expect(toast).toBe('Recovery request failed.');
  } finally { recover.mockRestore(); }
  privacy = true;
  expect(!!find(render().view, 'children', 'Recovery request failed.')).toBe(true);
  expect(field().value).toBe('••••••');
  field().onFocus();
  field().onChange({ target: { value: 'private edit' } });
  expect(field().value).toBe('private edit');
  field().onBlur();
  expect(field().value).toBe('••••••');
  privacy = false;
  expect(field().value).toBe('private edit');
});

test('the Perks key field stops accepting edits while verification is pending', async () => {
  let saves = 0;
  const account = { id: 'a', label: 'A', provider: 'codex', billing: {}, token_estimate: { tier_label: 'Pro' }, perks: { effective_country: 'US',
    items: [{ id: 'openai_api_credits', claimed: true, availability: 'available' }] } } as unknown as PublicAccount;
  const modal = PerksModal({ account, privacy: false, lang: 'en', onClose() {}, onToggleClaim: async () => {}, onOpenPerk: async () => {},
    onChangeAccountCountry: async () => {}, onSaveApiKey: async () => { saves++; } })!;
  const panel = capturePanel(() => (modal.type as any)(modal.props))();
  const row = find(panel.view, 'guideOpen')!;
  const details = capturePanel(() => (row.type as React.MemoExoticComponent<any>).type(row.props))();
  const guide = find(details.view, 'guide')!;
  const render = capturePanel(() => (guide.type as any)(guide.props));
  const key = () => find(render().view, 'aria-label', 'API key input')!.props;
  key().onChange({ target: { value: 'test' } });
  key().onKeyDown({ key: 'Enter', repeat: true, nativeEvent: {}, preventDefault() {} });
  expect(saves).toBe(0);
  key().onKeyDown({ key: 'Enter', nativeEvent: {}, preventDefault() {} });
  expect(saves).toBe(1);
  expect(key().readOnly).toBe(true);
  await new Promise(resolve => setTimeout(resolve));
  expect(key().value).toBe('');
});

const longName = 'A'.repeat(500);
const credit = { provider: 'codex', account_id: 'a', label: longName, monthly_allowance_usd: 10, remaining_usd: 10, spent_usd: 0, request_count: 0 };
const studioStatus = { proxy_token: 'test-only', accounts: [credit, { ...credit, account_id: 'b', has_key: true, verified_models: [] }],
  recent_calls: [], ready_key_count: 1, total_monthly_allowance_usd: 20, total_remaining_ready_usd: 10, total_spent_usd: 0 };

async function withStudio(check: (view: (privacy?: boolean, demo?: boolean) => React.ReactElement) => Promise<void>) {
  let privacy = false, demo = false, clearCache = false;
  const render = capturePanel(() => ApiStudioView({ lang: 'ko', privacy, presentationMode: demo, onToast() {}, onDashboardUpdated() {} }));
  const load = spyOn(api, 'getApiCreditsStatus').mockImplementation(async () => clearCache ? null : studioStatus);
  const refresh = async () => {
    find(render().view, 'children', '잔액 새로고침')!.props.onClick();
    await Promise.resolve();
  };
  try {
    await refresh();
    await check((mask = false, presenting = false) => {
      privacy = mask; demo = presenting;
      return render().view;
    });
  } finally {
    clearCache = true;
    try { await refresh(); } finally { load.mockRestore(); }
  }
}

test('Studio privacy hides pending and saved turns and unsent input without discarding them', () => withStudio(async view => {
  const run = spyOn(api, 'runApiStudio').mockImplementation(async () => ({ status: studioStatus, results: [{ text: 'private reply' }] }));
  try {
    let props = find(view(), 'onSubmit')!.props;
    const type = (find(view(), 'onSubmit')!.type as React.MemoExoticComponent<any>).type;
    const render = capturePanel(() => type(props));
    const field = () => find(render().view, 'rows', 2)!.props;
    expect(field().disabled).toBe(false);
    field().onChange({ target: { value: 'private draft' } });
    const submit = props.onSubmit('private prompt');
    expect(find(view(), 'run')?.props.run.prompt).toBe('private prompt');
    expect(find(view(true), 'run')).toBe(undefined);
    expect(await submit).toBe(true);
    expect(find(view(true), 'turn')).toBe(undefined);
    props = find(view(true), 'onSubmit')!.props;
    expect([field().value, field().readOnly]).toEqual(['', true]);
    const restored = find(view(), 'turn')!.props.turn;
    expect([restored.userPrompt, restored.results[0].text]).toEqual(['private prompt', 'private reply']);
    props = find(view(), 'onSubmit')!.props;
    expect(field().value).toBe('private draft');
  } finally { run.mockRestore(); }
}));

test('demo proxy examples never copy the real local token', () => withStudio(async view => {
  for (const demo of [false, true]) {
    const snippets = find(view(true, demo), 'proxyToken')!;
    const card = capturePanel(() => (snippets.type as React.MemoExoticComponent<any>).type(snippets.props))();
    expect(find(card.view, 'text')!.props.text.includes('test-only')).toBe(!demo);
  }
}));

test('a long routing option and unbroken Studio prompts fit their containers', () => withStudio(async view => {
  const select = find(view(), 'aria-label', '라우팅 계정')!;
  expect(renderToStaticMarkup(select).includes(longName)).toBe(true);
  expect(select.props.className.includes('max-w-full')).toBe(true);
  const result = { account_id: 'b', account_label: longName, provider: 'codex', error: longName };
  const run = spyOn(api, 'runApiStudio').mockImplementation(async () => ({ status: studioStatus, results: [result] }));
  try {
    const pending = find(view(), 'onSubmit')!.props.onSubmit(longName);
    const rowView = (prop: string) => {
      const row = find(view(), prop)!;
      return capturePanel(() => (row.type as React.MemoExoticComponent<any>).type(row.props))().view;
    };
    expect(find(rowView('run'), 'children', longName)!.props.className.includes('wrap-anywhere')).toBe(true);
    await pending;
    const turn = rowView('turn');
    expect(find(turn, 'children', longName)!.props.className.includes('wrap-anywhere')).toBe(true);
    const card = turn.props.children[1].props.children[0];
    expect(!!find(card, 'children', longName)).toBe(true);
    expect(card.props.className.includes('wrap-anywhere')).toBe(true);
  } finally { run.mockRestore(); }
}));

test('a key save completed after enabling privacy omits the key hint from its toast', () => withStudio(async view => {
  let modal = find(view(), 'acc', credit)!, toast = '';
  const card = capturePanel(() => (modal.type as React.MemoExoticComponent<any>).type({
    ...modal.props, actions: { ...modal.props.actions, onToast: (message: string) => { toast = message; } },
  }));
  const key = () => find(card().view, 'aria-label', 'API 키 붙여넣기')!.props;
  const save = spyOn(api, 'saveAccountApiKey').mockImplementation(async () =>
    ({ status: studioStatus, dashboard: {}, key_hint: 'sensitive hint', verified_models: [] }));
  try {
    key().onChange({ target: { value: 'test' } });
    key().onKeyDown({ key: 'Enter', nativeEvent: {}, preventDefault() {} });
    modal = find(view(true), 'acc', credit)!;
    card();
    await Promise.resolve();
    expect(toast.includes('Keychain')).toBe(true);
    expect(toast.includes('sensitive hint')).toBe(false);
    expect(key().value).toBe('');
  } finally { save.mockRestore(); }
}));

test('opening the key page during API and Admin verification keeps each pending field locked', () => withStudio(async view => {
  let modal = find(view(), 'acc', credit)!;
  const card = capturePanel(() => (modal.type as React.MemoExoticComponent<any>).type(modal.props));
  const key = () => find(card().view, 'aria-label', 'API 키 붙여넣기')!.props;
  const admin = () => find(card().view, 'placeholder', 'sk-admin-...')!.props;
  let attempts = 0;
  const fail = async () => { attempts++; throw new Error('offline'); };
  const save = spyOn(api, 'saveAccountApiKey').mockImplementation(fail);
  const link = spyOn(api, 'saveAccountAdminApiKey').mockImplementation(fail);
  const open = spyOn(api, 'openAccountApiKeysPage').mockImplementation(async () => ({ browser: 'test' }));
  try {
    find(card().view, 'children', 'Admin 키 자동')!.props.onClick();
    for (const field of [key, admin]) {
      const before = attempts;
      field().onChange({ target: { value: 'test' } });
      const enter = { key: 'Enter', nativeEvent: {}, preventDefault() {} };
      field().onKeyDown({ ...enter, repeat: true });
      expect(attempts).toBe(before);
      field().onKeyDown(enter);
      expect(attempts).toBe(before + 1);
      expect(field().readOnly).toBe(true);
    }
    find(card().view, 'children', '발급 열기')!.props.onClick();
    expect([key().readOnly, admin().readOnly]).toEqual([true, true]);
    await Promise.resolve();
    expect([key().value, admin().value, key().readOnly, admin().readOnly]).toEqual(['test', 'test', false, false]);
    expect(!!find(card().view, 'children', 'offline')).toBe(true);
    modal = find(view(true), 'acc', credit)!;
    expect(find(card().view, 'children', 'offline')).toBe(undefined);
  } finally { save.mockRestore(); link.mockRestore(); open.mockRestore(); }
}));

test('entering demo before the draft timer fires saves the edit for the next visit', () => {
  const render = savedChat(undefined, true);
  const field = find(render().composer, 'data-composer')!.props;
  field.onChange({ currentTarget: { value: '수정 중', selectionStart: 4 } });
  expect(render().main.draft).toBe('수정 중');
  const demo = render(true, undefined, true);
  expect(find(demo.composer, 'data-composer')!.props.value).toBe('');
  unmountSessions();
  expect(savedChat(undefined, false, summary, demo.saved)().main.draft).toBe('수정 중');
});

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

for (const bots of [true, false])
test((bots ? 'Bots' : 'Sessions') + ' search preserves Hangul composition and ignores repeated Escape', async () => {
  const page = Object.getOwnPropertyDescriptor(globalThis, 'document'), sessions = savedChat();
  const fleet = capturePanel(() => BotsView({ lang: 'ko', accounts: [], protectedCapacity: [], privacy: false, presentationMode: false,
    navigation: null, onNavigated() {}, onCountsChange() {}, onToast() {}, discardedDraft: null, setDiscardedDraft() {} }));
  const search = () => bots ? find(fleet().view, 'aria-keyshortcuts', 'Meta+F Control+F')!.props : sessions().search;
  try {
    Object.assign(globalThis, { document: { querySelector: () => null } });
    if (bots) {
      const list = spyOn(botsApi, 'listBots').mockImplementation(async () => ({ bots: [], active_run_count: 0 }));
      const inbox = spyOn(botsApi, 'listNeedsYou').mockImplementation(async () => ({ items: [], pending_count: 0 }));
      try {
        find(fleet().view, 'title', '새로고침')!.props.onClick();
        await new Promise(resolve => setTimeout(resolve));
      } finally { list.mockRestore(); inbox.mockRestore(); }
    }
    search().onChange({ target: { value: '작업' } });
    const press = (patch: object) => search().onKeyDown({ key: 'Escape', ...patch, nativeEvent: { key: 'Escape', ...patch }, preventDefault() {}, stopPropagation() {} });
    for (const patch of [{ keyCode: 229 }, { isComposing: true }, { repeat: true }]) {
      press(patch);
      expect(search().value).toBe('작업');
    }
    press({});
    expect(search().value).toBe('');
    search().onChange({ target: { value: '검색' } });
    const input = search();
    input.onCompositionEnd();
    input.onKeyDown({ key: 'Escape', nativeEvent: { key: 'Escape' }, preventDefault() {}, stopPropagation() {} });
    expect(search().value).toBe('검색');
  } finally {
    if (page) Object.defineProperty(globalThis, 'document', page); else Reflect.deleteProperty(globalThis, 'document');
  }
});

test('privacy masks a draft typed in the ordinary composer and returns it intact', () => {
  const render = savedChat(undefined, true, summary, '{}');
  render().main.setDraft('private note');
  const field = (privacy: boolean) => find(render(privacy).composer, 'data-composer')!.props;
  expect(field(true).value).toBe('');
  expect(field(true).readOnly).toBe(true);
  expect(field(false).value).toBe('private note');
});

test('restoring older drafts masks the original text only while privacy is on', () => {
  const render = savedChat(undefined, true, summary, JSON.stringify({ [archive]: { text: prompt } }));
  expect(find(render(true).composer, 'data-composer')!.props.value).toBe('');
  expect(find(render().composer, 'data-composer')!.props.value).toBe(prompt);
});

test('an entirely private draft remains editable on return until edited in the open', () => {
  const render = savedChat(undefined, true, summary, '{}');
  render(true).main.setDraft(prompt);
  expect(find(render(true).composer, 'data-composer')!.props.readOnly).toBe(false);
  const stored = render(true, undefined, true).saved;
  unmountSessions();
  const restored = savedChat(undefined, true, summary, stored);
  expect(find(restored(true).composer, 'data-composer')!.props.value).toBe(prompt);
  restored().main.setDraft('새 메모');
  expect(find(restored(true).composer, 'data-composer')!.props.value).toBe('');
  expect(restored().main.draft).toBe('새 메모');
});

test('a line comment survives leaving and reopening Sessions in the same window', async () => {
  const open = async () => {
    const render = savedChat();
    await render().main.chrome.runCommand('diff');
    const drafts = render().diffDrafts;
    const panel = DiffPanel({ threadKey: archive, drafts, diff: '--- a/a.ts\n+++ b/a.ts\n@@ -0,0 +1 @@\n+value', ko: false, onClose() {}, onCommentLine() {} });
    const inspector = find(panel, 'titleId', 'turn-diff-panel-title')!;
    const file = find(capturePanel(() => (inspector.type as (props: any) => React.ReactElement)(inspector.props))().view, 'section')!;
    const rows = capturePanel(() => (file.type as React.MemoExoticComponent<any>).type(file.props));
    return { drafts, rows };
  };
  const first = await open();
  try {
    find(first.rows().view, 'aria-label', 'Comment on this line')!.props.onClick();
    find(first.rows().view, 'onEdit')!.props.onEdit('검토 중');
    unmountSessions();
    const again = await open();
    expect(find(again.rows().view, 'onEdit')?.props.initial).toBe('검토 중');
    expect(again.drafts.read(live, 'a.ts')).toBe(undefined);
  } finally { first.drafts.write(archive, 'a.ts', null); }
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
const serve = (threads: HarnessThreadSummary[], supports_steer = false, provider = 'claude', snapshotsById = {}) => {
  const real: (...args: any[]) => object = harnessStream.useHarnessStream;
  return spyOn(harnessStream, 'useHarnessStream').mockImplementation((...args) => ({ ...real(...args), threads, snapshotsById, capabilities: [{ provider, available: true, supports_steer }] }));
};

test('a slow refresh in a split pane does not keep an acknowledged send busy', async () => {
  const original = { ...api }, open = thread('new', { provider: 'claude' }), render = savedChat(summary, false, summary, '{}', live);
  const real: (...args: any[]) => object = harnessStream.useHarnessStream;
  let finish!: () => void, sent = false;
  const refresh = () => new Promise<void>(resolve => { finish = resolve; });
  const hook = spyOn(harnessStream, 'useHarnessStream').mockImplementation((...args) => ({ ...real(...args), threads: [open], capabilities: [{ provider: 'claude', available: true }], refresh }));
  try {
    api.sendHarnessTurn = async thread_id => ({ ok: true, thread_id });
    const sending = render().main.onSend({ prompt }).then(ok => { sent = ok; });
    await new Promise(resolve => setTimeout(resolve));
    expect(typeof finish).toBe('function');
    expect(sent).toBe(true);
    finish(); await sending;
  } finally { finish?.(); hook.mockRestore(); Object.assign(api, original); }
});

test('an existing process can be stopped or answered while a fresh CLI probe is unavailable', () => {
  const open = { ...thread('new', { provider: 'claude' }), status: 'needs_approval', active_turn_id: 'turn', pending_approval_count: 1 };
  const snapshotsById = { new: { thread: open, items: [], latest_plan: [], pending_approvals: [{ approval_id: 'one', revision: 1 }] } };
  const real: (...args: any[]) => object = harnessStream.useHarnessStream;
  const hook = spyOn(harnessStream, 'useHarnessStream').mockImplementation((...args) => ({ ...real(...args), threads: [open], snapshotsById, capabilities: [{ provider: 'claude', available: false, supports_interrupt: false }] }));
  try {
    const { main, approval } = savedChat(undefined, false, summary, '{}', live)();
    expect([!!main.onStop, main.stopDisabled, approval?.disabled, main.canSend]).toEqual([true, false, false, true]);
  } finally { hook.mockRestore(); }
});

test('a message for a running Codex turn waits until Codex reads it, a command that nocap answers does not', async () => {
  const original = { ...api }, open = { ...thread('new', { provider: 'codex' }), status: 'running' as const, active_turn_id: 'turn', updated_at: '2026-12-01T00:00:00Z' };
  const said = (id: string, second: number) => ({ id, kind: 'message', role: 'user', text: 'x', timestamp: `2026-12-01T00:00:0${second}Z`, turn_id: id.startsWith('local:') ? undefined : 'turn' }) as ChatItem;
  const items = [said('first', 0)], hook = serve([open], true, 'codex', { new: { thread: open, items, latest_plan: [], pending_approvals: [] } });
  const render = savedChat(undefined, false, { ...summary, provider: 'codex' }, '{}', live);
  try {
    api.steerHarnessTurn = async () => ({ ok: true });
    await render().main.onSend({ prompt: '/model' });
    expect(render().unread).toBe(false);
    await render().main.onSend({ prompt: 'Only the web part' });
    expect(render().unread).toBe(true);
    await render().main.onSend({ prompt: '/model' });
    items.push(said('local:x:user', 1));
    expect(render().unread).toBe(true);
    items.push(said('second', 2));
    expect(render().unread).toBe(false);
  } finally { hook.mockRestore(); Object.assign(api, original); }
});

test('editing a draft dismisses review without claiming the approval changed', () => {
  const page = Object.getOwnPropertyDescriptor(globalThis, 'Element'), notices: string[] = [];
  const open = { ...thread('new', { provider: 'claude' }), status: 'needs_approval' as const, active_turn_id: 'turn', pending_approval_count: 1 };
  const requests = [{ approval_id: 'one', revision: 1 }];
  const hook = serve([open], false, 'claude', { new: { thread: open, items: [], latest_plan: [], pending_approvals: requests } });
  try {
    Object.assign(globalThis, { Element: class {} });
    const node = savedChat(undefined, false, summary, '{}', live, undefined, { onToast: text => notices.push(text) })().composerNode!;
    let draft = prompt, gate = node.props.gate;
    const panel = capturePanel(() => (node.type as any).type({ ...node.props, draft, gate }));
    const effects = spyOn(React, 'useEffect').mockImplementation(run => run());
    try {
      const submit = () => find(panel().view, 'onSubmit')!.props.onSubmit({ preventDefault() {} });
      const reviewing = () => !!find(panel().view, 'label', 'An approval is pending');
      submit(); expect(reviewing()).toBe(true);
      draft += ' including the diff comment';
      expect(reviewing()).toBe(false);
      expect(find(panel().view, 'data-composer')!.props.value).toBe(draft);
      expect(notices).toEqual([]);
      submit(); expect(reviewing()).toBe(true);
      gate = { ...gate, requests: [{ ...requests[0], revision: 2 }] };
      expect(reviewing()).toBe(false);
      expect(notices).toEqual(['The approval changed. Your draft is saved.']);
    } finally { effects.mockRestore(); }
  } finally {
    hook.mockRestore();
    if (page) Object.defineProperty(globalThis, 'Element', page); else Reflect.deleteProperty(globalThis, 'Element');
  }
});

test('Mac Enter waits for local dictation and steers exactly once with the final words', async () => {
  const original = { ...api }, page = Object.getOwnPropertyDescriptor(globalThis, 'Element');
  const open = { ...thread('new', { provider: 'codex' }), status: 'running' as const, active_turn_id: 'turn' };
  const hook = serve([open], true, 'codex'), calls: string[] = [];
  const render = savedChat(undefined, true, { ...summary, provider: 'codex' }, '{}', live);
  let requestId = '', starting = true, stops = 0;
  const voice = voiceModule.createVoiceController({ postMessage: msg => {
    requestId = String(msg.requestId);
    if (msg.action === 'stop') stops++;
  } },
    undefined, { current: { ko: true, onLiveDraft() {}, onError() {} } }, () => {});
  const mic = spyOn(voiceModule, 'useVoice').mockImplementation(() => ({ ...voice, listening: true, nativeStarting: starting, local: !starting, finishing: false, sttSupported: true }));
  try {
    Object.assign(globalThis, { Element: class {} });
    api.steerHarnessTurn = async (_, body) => { calls.push(body.prompt); return { ok: true }; };
    const oldDraft = savedChat(undefined, true, { ...summary, provider: 'codex' }, JSON.stringify({ [live]: { text: prompt } }), live)().composer;
    expect(find(oldDraft, 'type', 'submit')!.props.disabled).toBe(true);
    find(oldDraft, 'onSubmit')!.props.onSubmit({ preventDefault() {} });
    starting = false;
    const { composer } = render();
    const field = find(composer, 'data-composer')!.props;
    field.ref.current = {};
    voice.startListening('');
    voice.receive({ type: 'listening', engine: 'koasr', requestId });
    const submit = () => find(composer, 'onSubmit')!.props.onSubmit({ preventDefault() {} });
    expect(find(composer, 'type', 'submit')!.props.disabled).toBe(false);
    const key = { key: 'Enter', preventDefault() {}, currentTarget: { form: { requestSubmit: submit } } };
    field.onKeyDown({ ...key, repeat: true });
    expect(stops).toBe(0);
    field.onKeyDown(key);
    submit();
    expect(stops).toBe(1);
    voice.receive({ type: 'result', text: '테스트하고 배포', isFinal: false, requestId });
    expect(calls).toEqual([]);
    voice.receive({ type: 'end', text: '테스트하고 배포하지 마', requestId });
    await new Promise(resolve => setTimeout(resolve));
    expect(calls).toEqual(['테스트하고 배포하지 마']);
  } finally {
    hook.mockRestore(); mic.mockRestore(); Object.assign(api, original);
    if (page) Object.defineProperty(globalThis, 'Element', page); else Reflect.deleteProperty(globalThis, 'Element');
  }
});

function macDictationChat(running: boolean, steer: boolean, lang: 'en' | 'ko') {
  const original = { ...api }, commands: string[] = [], bridge: string[] = [], notices: string[] = [];
  const open = thread('new', { provider: 'codex' });
  if (running) Object.assign(open, { status: 'running', active_turn_id: 'work' });
  const real: (...args: any[]) => object = harnessStream.useHarnessStream;
  const hook = spyOn(harnessStream, 'useHarnessStream').mockImplementation((...args) => ({
    ...real(...args), threads: [open], refresh: async () => {},
    capabilities: [{ provider: 'codex', available: true, supports_steer: steer, supports_interrupt: true }],
  }));
  const render = savedChat(undefined, true, { ...summary, provider: 'codex' }, JSON.stringify({ [live]: { text: '초안' } }), live,
    undefined, { lang, onToast: msg => notices.push(msg) }, []);
  let now = Date.now();
  const clock = spyOn(Date, 'now').mockImplementation(() => now);
  let requestId = '', phase = 'idle';
  const options = { current: { ko: false, onLiveDraft(_text: string) {}, onError(_text: string) {} } };
  const controller = voiceModule.createVoiceController({ postMessage: message => {
    bridge.push(String(message.action)); requestId = String(message.requestId);
  } }, undefined, options, next => { phase = next; });
  const mic = spyOn(voiceModule, 'useVoice').mockImplementation(value => {
    options.current = value;
    return {
      ...controller, listening: phase !== 'idle', sttSupported: true, starting: phase === 'starting',
      nativeStarting: phase === 'starting', finishing: phase === 'finishing' || phase === 'sendPending', sendPending: phase === 'sendPending',
      // savedChat runs the top-level unmount cleanup on each simulated render.
      commitForImmediateSend: () => null,
    };
  });
  api.interruptHarnessTurn = async (_, body) => { commands.push('interrupt ' + body.turn_id); return { ok: true }; };
  api.sendHarnessTurn = async thread_id => { commands.push('send'); return { ok: true, thread_id }; };
  api.steerHarnessTurn = async (_, body) => { commands.push('steer ' + body.prompt); return { ok: true }; };
  return {
    open, render, controller, commands, bridge, notices, get requestId() { return requestId; },
    advance(ms: number) { now += ms; },
    restore() {
      controller.commitForImmediateSend(); clock.mockRestore(); mic.mockRestore(); hook.mockRestore(); Object.assign(api, original);
    },
  };
}

for (const running of [false, true]) test(`Mac dictation Stop keeps the final draft while the chat is ${running ? 'running' : 'idle'}`, async () => {
  const chat = macDictationChat(running, true, running ? 'en' : 'ko');
  const { render, controller, commands, bridge } = chat;
  const record = running ? 'Dictate a steer' : '음성 입력';
  const engine = running ? undefined : 'koasr';
  const stopLabel = running ? 'Stop dictation' : '음성 입력 중지', taskLabel = running ? 'Stop' : '중단';
  try {
    find(render().composer, 'label', record)!.props.onClick();
    let requestId = chat.requestId;
    expect(find(render().composer, 'label', taskLabel)).toBe(undefined);
    controller.receive({ type: 'listening', engine, requestId });
    controller.receive({ type: 'result', text: '빌드하고 배포', requestId, isFinal: false });
    const { composer } = render();
    expect(find(composer, 'data-composer')!.props.value).toBe('초안 빌드하고 배포');
    expect(find(composer, 'label', record)).toBe(undefined);
    expect(find(composer, 'label', taskLabel)).toBe(undefined);
    expect(find(composer, 'children', running ? 'Done' : '완료')).toBe(undefined);
    const actions = find(composer, 'data-composer-bar')!.props.children.at(-1).props.children;
    const labels = React.Children.toArray(actions).flatMap(child => React.isValidElement<{ label?: string; type?: string }>(child)
      ? [child.props.label ?? child.props.type] : []).filter(Boolean);
    expect(labels).toEqual([stopLabel, 'submit']);
    const stop = find(composer, 'label', stopLabel)!.props;
    expect(stop.children.type.displayName).toBe('Square');
    stop.onClick();
    stop.onClick();
    const finishing = render().composer;
    expect(find(finishing, 'label', stopLabel)!.props.disabled).toBe(true);
    expect(find(finishing, 'label', taskLabel)).toBe(undefined);
    expect(find(finishing, 'type', 'submit')!.props.disabled).toBe(engine !== 'koasr');
    expect(bridge).toEqual(['start', 'stop']);
    chat.advance(700); // Finalization can outlast the double-click window.
    controller.receive({ type: 'end', text: '빌드하고 배포하지 마', requestId });
    const ready = render().composer;
    expect(find(ready, 'data-composer')!.props.value).toBe('초안 빌드하고 배포하지 마');
    expect(find(ready, 'label', stopLabel)).toBe(undefined);
    expect(!!find(ready, 'label', taskLabel)).toBe(running);
    if (running) find(ready, 'label', taskLabel)!.props.onClick();
    expect(commands).toEqual([]);

    chat.advance(1000);
    find(ready, 'label', record)!.props.onClick();
    requestId = chat.requestId;
    controller.receive({ type: 'listening', engine, requestId });
    controller.receive({ type: 'result', text: '버릴 말', requestId, isFinal: false });
    find(render().composer, 'children', running ? 'Cancel' : '취소')!.props.onClick();
    controller.receive({ type: 'end', text: '늦게 온 결과', requestId });
    const cancelled = render();
    expect(cancelled.main.draft).toBe('초안 빌드하고 배포하지 마');
    expect(bridge).toEqual(['start', 'stop', 'start', 'cancel']);
    expect(commands).toEqual([]);
    if (running) {
      chat.advance(1000);
      const task = find(cancelled.composer, 'label', taskLabel)!.props;
      expect(!!task.disabled).toBe(false);
      task.onClick();
      await new Promise(resolve => setTimeout(resolve));
      expect(commands).toEqual(['interrupt work']);
    }
  } finally {
    chat.restore();
  }
});

for (const change of ['queue', 'stream refresh', 'billing', 'permissions', 'turn', 'epoch', 'stopping'] as const) {
  test('Mac Send after dictation Stop rechecks the destination · ' + change, async () => {
    const page = Object.getOwnPropertyDescriptor(globalThis, 'Element');
    const chat = macDictationChat(true, change !== 'queue', 'en');
    const { render, controller, open, commands, bridge, notices } = chat;
    try {
      Object.assign(globalThis, { Element: class {} });
      find(render().composer, 'label', change === 'queue' ? 'Dictate message' : 'Dictate a steer')!.props.onClick();
      const requestId = chat.requestId;
      controller.receive({ type: 'listening', engine: 'koasr', requestId });
      controller.receive({ type: 'result', text: '배포', requestId, isFinal: false });
      find(render().composer, 'label', 'Stop dictation')!.props.onClick();
      const stopped = render().composer;
      expect(find(stopped, 'type', 'submit')!.props.disabled).toBe(false);
      const submit = () => find(stopped, 'onSubmit')!.props.onSubmit({ preventDefault() {} });
      submit(); submit();
      const pending = render().composer;
      expect(find(pending, 'type', 'submit')!.props.disabled).toBe(true);
      expect(find(pending, 'billingDisabled')!.props.billingDisabled).toBe(true);
      expect(bridge).toEqual(['start', 'stop']);
      if (change === 'stream refresh') { open.last_seq++; open.settings = { ...open.settings }; }
      if (change === 'billing') open.settings = credits;
      if (change === 'permissions') open.settings = { provider: 'codex', approval_policy: 'never' };
      if (change === 'turn') open.active_turn_id = 'next';
      if (change === 'epoch') open.epoch = 'reopened';
      if (change === 'stopping') open.status = 'stopping';
      const field = find(render().composer, 'data-composer')!.props.ref;
      field.current = {};
      chat.advance(700);
      controller.receive({ type: 'end', text: '배포하지 마', requestId });
      field.current = null;
      await new Promise(resolve => setTimeout(resolve));
      const ready = render();
      if (change === 'queue') {
        expect(readQueues()[live]?.map(q => q.turn.prompt)).toEqual(['초안 배포하지 마']);
        expect(ready.main.draft).toBe('');
        expect(find(ready.composer, 'type', 'submit')).toBe(undefined);
        const stop = find(ready.composer, 'label', 'Stop')!.props;
        stop.onClick(); // The second click at the old Queue position.
        expect(commands).toEqual([]);
        chat.advance(500); stop.onClick();
        await new Promise(resolve => setTimeout(resolve));
        expect(commands).toEqual(['interrupt work']);
      } else {
        expect(readQueues()[live]).toBe(undefined);
        if (change === 'stream refresh') {
          expect(commands).toEqual(['steer 초안 배포하지 마']);
          expect(ready.main.draft).toBe('');
        } else {
          expect(commands).toEqual([]);
          expect(ready.main.draft).toBe('초안 배포하지 마');
          expect(notices.at(-1)?.includes('Check your draft')).toBe(true);
        }
      }
    } finally {
      for (const q of readQueues()[live] ?? []) removeQueued(q.id);
      chat.restore();
      if (page) Object.defineProperty(globalThis, 'Element', page); else Reflect.deleteProperty(globalThis, 'Element');
    }
  });
}

test('Enter sends directly to the running turn during a cold or failed probe and on API credits', async () => {
  const original = { ...api }, page = Object.getOwnPropertyDescriptor(globalThis, 'Element');
  const real: (...args: any[]) => object = harnessStream.useHarnessStream;
  let threads: HarnessThreadSummary[] = [], capabilities: unknown[] = [];
  const hook = spyOn(harnessStream, 'useHarnessStream').mockImplementation((...args) => ({ ...real(...args), threads, capabilities }));
  try {
    Object.assign(globalThis, { Element: class {} });
    const steers: unknown[] = [], unexpected: string[] = [];
    api.steerHarnessTurn = async (id, body) => { steers.push([id, body.expected_turn_id, body.prompt]); return { ok: true }; };
    api.sendHarnessTurn = async thread_id => { unexpected.push('new'); return { ok: true, thread_id }; };
    api.interruptHarnessTurn = async () => { unexpected.push('stop'); return { ok: true }; };
    for (const provider of ['claude', 'codex', 'antigravity'] as const) {
      for (const mode of ['cold', 'failed', 'ready', 'api']) {
        const settings = { provider, ...(mode === 'api' && { api_credit_account_id: 'account' }) };
        const active_turn_id = provider + '-' + mode;
        threads = [{ ...thread('new', settings), status: 'running', active_turn_id }];
        capabilities = mode === 'cold' ? [] : [{ provider, available: mode === 'ready', supports_steer: mode === 'ready' }];
        const render = savedChat(undefined, true, { ...summary, provider }, JSON.stringify({ [live]: { text: prompt } }), live);
        const { composer } = render();
        const submit = () => find(composer, 'onSubmit')!.props.onSubmit({ preventDefault() {} });
        const key = find(composer, 'data-composer')!.props.onKeyDown;
        const event = { key: 'Enter', preventDefault() {}, currentTarget: { form: { requestSubmit: submit } } };
        key({ ...event, shiftKey: true });
        expect(steers).toEqual([]);
        key(event);
        await new Promise(resolve => setTimeout(resolve));
        expect(steers.splice(0)).toEqual([['new', active_turn_id, prompt]]);
        expect(unexpected).toEqual([]);
        expect(readQueues()[live]).toBe(undefined);
        expect(render().main.draft).toBe('');
      }
    }
  } finally {
    hook.mockRestore(); Object.assign(api, original);
    if (page) Object.defineProperty(globalThis, 'Element', page); else Reflect.deleteProperty(globalThis, 'Element');
  }
});

test('input waiting for an active ID can only join that turn', () => {
  const current = { ...thread('new', { provider: 'codex' }), status: 'running' as const, active_turn_id: 'started' };
  const head = { id: 1, turn: { prompt }, awaitingTurn: true, after: queueBaseline(current) };
  expect(queueCanSteer(head, current)).toBe(true);
  expect(queueCanSteer(head, { ...current, active_turn_id: undefined })).toBe(false);
  expect(queueCanSteer(head, { ...current, epoch: 'restart' })).toBe(false);
  expect(queueCanSteer(head, { ...current, last_completed_seq: 1 })).toBe(false);
  expect(queueCanSteer({ ...head, held: true }, current)).toBe(false);
  expect(queueCanSteer({ ...head, awaitingTurn: false }, current)).toBe(false);
});

test('a linked archive can steer before its history loads', async () => {
  const original = { ...api }, calls: string[] = [];
  const open = { ...thread('new', { provider: 'claude' }), native_resume_id: 'native', status: 'running' as const, active_turn_id: 'active' };
  const hook = serve([open], true);
  try {
    api.getSessionDetail = async () => { throw new Error('History not ready'); };
    api.steerHarnessTurn = async (_, body) => { calls.push(body.expected_turn_id); return { ok: true }; };
    expect(await savedChat()().main.onSend({ prompt })).toBe(true);
    expect(calls).toEqual(['active']);
  } finally { hook.mockRestore(); Object.assign(api, original); }
});

test('Send now steers the existing process even if a launch probe failed', async () => {
  const open = { ...thread('new', { provider: 'claude' }), status: 'running' as const, active_turn_id: 'turn' };
  const real: (...args: any[]) => object = harnessStream.useHarnessStream;
  const hook = spyOn(harnessStream, 'useHarnessStream').mockImplementation((...args) => ({ ...real(...args), threads: [open], capabilities: [{ provider: 'claude', available: false, supports_interrupt: false }] }));
  const calls: unknown[] = [], original = { ...api };
  enqueueTurn(live, { turn: { prompt }, after: queueBaseline(open) });
  const id = readQueues()[live][0].id;
  try {
    api.interruptHarnessTurn = async () => { calls.push('stop'); return { ok: true }; };
    api.steerHarnessTurn = async (thread, body) => { calls.push([thread, body.expected_turn_id]); return { ok: true }; };
    const { composer } = savedChat(undefined, true, summary, '{}', live)();
    find(composer, 'onSendNow')!.props.onSendNow(id);
    await new Promise(resolve => setTimeout(resolve));
    expect(calls).toEqual([['new', 'turn']]);
  } finally { removeQueued(id); hook.mockRestore(); Object.assign(api, original); }
});

test('retrying a lost native command reply reuses the receipt only until success', async () => {
  const original = globalThis.fetch, open = thread('new', { provider: 'codex' }), hook = serve([open], true, 'codex');
  const render = savedChat(undefined, false, summary, '{}', live);
  try {
    for (const command of ['compact', 'review', 'fork']) {
      const ids: string[] = [];
      globalThis.fetch = async (url, init) => {
        expect(url).toBe('/api/harness/threads/new/command');
        const body = JSON.parse(String(init?.body));
        expect(body.command).toBe(command);
        ids.push(body.command_id);
        return ids.length === 1 ? Response.json({ error: 'lost' }, { status: 504 })
          : Response.json({ ok: true, thread: command === 'fork' ? thread('copy', open.settings) : undefined });
      };
      const run = render().main.chrome.runCommand;
      await run(command).catch(() => {});
      await run(command);
      expect(!!ids[0]).toBe(true);
      expect(ids[1]).toBe(ids[0]);
      if (command !== 'fork') { await run(command); expect(ids[2] !== ids[1]).toBe(true); }
    }
  } finally { globalThis.fetch = original; hook.mockRestore(); }
});

test('retyping a native command after a lost reply starts a new attempt', async () => {
  const original = api.runThreadCommand, hook = serve([thread('new', { provider: 'codex' })], true, 'codex');
  const render = savedChat(undefined, true, summary, '{}', live), ids: unknown[] = [];
  const type = (value: string) => find(render().composer, 'data-composer')!.props.onChange({ currentTarget: { value, selectionStart: value.length } });
  try {
    api.runThreadCommand = async (_, _name, _arg, id) => { ids.push(id); throw new HttpError(504, 'lost'); };
    for (const name of ['compact', 'review', 'fork']) {
      for (let attempt = 0; attempt < 2; attempt++) {
        type(''); type('/' + name);
        await render().main.chrome.runCommand(name).catch(() => {});
      }
    }
    expect(new Set(ids).size).toBe(6);
  } finally { type(''); hook.mockRestore(); api.runThreadCommand = original; }
});

test('a lost Codex side fork retries once for the same question and starts over after an edit', async () => {
  const original = { ...api }, open = { ...thread('parent', { provider: 'codex' }), native_resume_id: 'native' };
  const past = { ...summary, provider: 'codex' as const }, render = savedChat(undefined, false, past, '{}');
  const hook = serve([open], true, 'codex'), ids: unknown[] = [], sends: string[] = [];
  try {
    api.closeHarnessThread = async () => ({ ok: true });
    await render().main.chrome.runCommand('side');
    api.runThreadCommand = async (id, name, _arg, cmd) => {
      expect([id, name]).toEqual(['parent', 'side']);
      ids.push(cmd);
      if (ids.length < 3) throw new HttpError(504, 'lost');
      return { ok: true, kind: 'side_forked', thread: thread('child', open.settings) };
    };
    api.sendHarnessTurn = async (thread_id, body) => { sends.push(body.prompt); return { ok: true, thread_id }; };
    for (let n = 0; n < 2; n++) await render().side.onSend('question').catch(() => {});
    render().side.setDraft('edited');
    await render().side.onSend('edited');
    expect(!!ids[0] && ids[0] === ids[1] && ids[1] !== ids[2]).toBe(true);
    expect(sends).toEqual(['edited']);
  } finally { render().side.onClear(); hook.mockRestore(); Object.assign(api, original); }
});

test('a lost direct /btw reply reuses its command id until the answer arrives', async () => {
  const original = { ...api }, render = savedChat(), parent = thread('new', { provider: 'claude' }), hook = serve([parent]);
  const originalFetch = globalThis.fetch, ids: string[] = [];
  try {
    api.getSessionDetail = async () => ({ summary, messages: [], active_run: false, last_run_error: null });
    api.createHarnessThread = async () => parent;
    await render().main.onSend({ prompt });
    globalThis.fetch = async (url, init) => {
      expect(url).toBe('/api/harness/threads/new/side-question');
      const body = JSON.parse(String(init?.body));
      expect(body.question).toBe('다시?');
      expect(body.history).toEqual(ids.length < 2 ? [] : [{ question: '다시?', response: 'answer' }]);
      ids.push(body.command_id);
      return ids.length === 1 ? Response.json({ error: 'lost' }, { status: 504 }) : Response.json({ response: 'answer' });
    };
    await render().side.onSend('다시?').catch(() => {});
    await render().side.onSend('다시?');
    expect(render().side.session.exchanges).toEqual([{ question: '다시?', response: 'answer' }]);
    await render().side.onSend('다시?');
    expect(ids.length).toBe(3);
    expect(!!ids[0]).toBe(true);
    expect(ids[1]).toBe(ids[0]);
    expect(ids[2] !== ids[0]).toBe(true);
    render().side.onClear();
  } finally { globalThis.fetch = originalFetch; hook.mockRestore(); Object.assign(api, original); }
});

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

test('a retry replays the lost handoff to the picked CLI even if Codex can resume again', async () => {
  const source = { ...summary, provider: 'codex' as const }, settings = { provider: 'claude' as const };
  const original = { ...api }, hook = serve([], true, 'codex');
  const render = savedChat(undefined, false, source);
  const creates: Parameters<typeof api.createHarnessThread>[0][] = [], turns: string[] = [];
  let lookups = 0;
  try {
    api.getSessionDetail = async () => ({ summary: source, messages: [], active_run: false, last_run_error: null });
    api.getHarnessThreads = async () => { lookups++; return []; };
    api.createHarnessThread = async body => {
      creates.push(body);
      if (creates.length === 1) throw new HttpError(409, 'CODEX_ACTIVE_WRITER');
      if (creates.length === 2) throw new HttpError(504, 'lost');
      return body.resume_id ? thread('original', { provider: 'codex' }) : thread('handoff', settings);
    };
    api.switchHarnessCli = async id => thread(id, settings);
    api.sendHarnessTurn = async thread_id => { turns.push(thread_id); return { ok: true, thread_id }; };
    expect(await render().main.onSend({ prompt }, settings)).toBe(false);
    expect(await render().main.onSend({ prompt }, settings)).toBe(true);
    expect(creates.map(body => body.provider)).toEqual(['codex', 'claude', 'claude']);
    expect(creates[0].resume_id).toBe(source.resume_id);
    expect(creates[1].continue_from).toEqual({ provider: 'codex', session_id: source.id });
    expect(creates[1].initial_prompt).toBe(prompt);
    expect(!!creates[1].command_id).toBe(true);
    expect(creates[2]).toEqual(creates[1]);
    expect(lookups).toBe(1);
    expect(turns).toEqual([]);
  } finally { hook.mockRestore(); Object.assign(api, original); }
});

test('a Codex writer conflict after the archive pane closes still raises one toast', async () => {
  const original = { ...api }, source = { ...summary, provider: 'codex' as const };
  const toasts: string[] = [], hook = serve([], true, 'codex');
  const render = savedChat(undefined, false, source, '{}', 'codex:past', undefined, { onToast: msg => toasts.push(msg) });
  try {
    let rejectCreate!: (reason: Error) => void;
    api.getSessionDetail = async () => ({ summary: source, messages: [], active_run: false, last_run_error: null });
    api.createHarnessThread = () => new Promise((_, reject) => { rejectCreate = reject; });
    const { main, closePane } = render();
    const sending = main.onSend({ prompt });
    await new Promise(resolve => setTimeout(resolve));
    closePane();
    rejectCreate(new HttpError(409, 'thread native already has an active writer'));
    expect(await sending).toBe(false);
    expect(toasts).toEqual(['Another Codex window has this chat open for writing.']);
  } finally { hook.mockRestore(); Object.assign(api, original); }
});

test('a healthy linked Codex chat supersedes the old writer error in its archive', () => {
  const source = { ...summary, provider: 'codex' as const };
  const detail = { summary: source, messages: [], active_run: false, last_run_error: 'thread native already has an active writer' };
  const threads: HarnessThreadSummary[] = [], hook = serve(threads, true, 'codex');
  const render = () => savedChat(undefined, false, source)(false, undefined, false, detail);
  try {
    expect(!!find(render().paneContent, 'children', 'Continue in a fork')).toBe(true);
    const healthy = { ...thread('linked', { provider: 'codex' }), native_resume_id: source.resume_id ?? undefined };
    // The wire response can explicitly clear an optional error with JSON null.
    Object.assign(healthy, { last_error: null });
    threads.push(healthy);
    const linked = render();
    expect(linked.composerNode?.props.target?.thread_id).toBe('linked');
    expect(!!find(linked.paneContent, 'children', 'Continue in a fork')).toBe(false);
  } finally { hook.mockRestore(); }
});

test('a stale idle branch steers only its own running turn after a definitive rejection', async () => {
  const original = { ...api }, branch = { ...thread('new', { provider: 'codex' }), detached_from_native: true, native_resume_id: 'branch' };
  const running = { ...branch, status: 'running' as const, active_turn_id: 'branch-turn' };
  const parent = { ...running, thread_id: 'original', native_resume_id: 'parent', active_turn_id: 'parent-turn' };
  const hook = serve([branch, parent], true, 'codex');
  try {
    const calls: unknown[] = [];
    api.sendHarnessTurn = async id => { calls.push(['send', id]); throw new HttpError(400, 'turn_active'); };
    api.steerHarnessTurn = async (id, req) => { calls.push(['steer', id, req.expected_turn_id, req.prompt]); return { ok: true }; };
    for (const now of [running, { ...running, epoch: 'reopened' }, { ...running, native_resume_id: 'parent' }, { ...running, status: 'stopping' as const }]) {
      api.getHarnessThreads = async () => [parent, now];
      const render = savedChat(summary, false, summary, '{}', live);
      expect(await render().main.onSend({ prompt })).toBe(now === running);
      expect(calls.splice(0)).toEqual(now === running ? [['send', 'new'], ['steer', 'new', 'branch-turn', prompt]] : [['send', 'new']]);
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

test('a lost image send on a same-provider API continuation stays with the new thread across reopening', async () => {
  const original = { ...api }, past = { ...summary, provider: 'codex' as const }, key = 'codex:past';
  const open = thread('new', credits), hook = serve([open], false, 'codex');
  const id = composerAttachments.add(key, image), page = Object.getOwnPropertyDescriptor(globalThis, 'Element');
  const calls: unknown[] = [];
  const submit = async (render: ReturnType<typeof savedChat>) => {
    find(render().composer, 'onSubmit')!.props.onSubmit({ preventDefault() {} });
    await new Promise(resolve => setTimeout(resolve));
  };
  try {
    Object.assign(globalThis, { Element: class {} });
    api.getSessionDetail = async () => ({ summary: past, messages: [], active_run: false, last_run_error: null });
    api.createHarnessThread = async () => open;
    api.sendHarnessTurn = async (thread_id, body) => {
      calls.push([thread_id, body]);
      if (calls.length === 1) throw new HttpError(504, 'lost');
      return { ok: true, thread_id };
    };
    const render = savedChat(undefined, true, past, JSON.stringify({ [key]: { text: prompt } }));
    await render().main.onSettingsChange(credits);
    await submit(render);
    const { main } = render();
    expect([main.paneKey, main.draft, composerAttachments.read(live).map(c => c.id)]).toEqual([live, prompt, [id]]);
    const { saved } = render(true, undefined, true); // Entering Demo flushes the pending draft save.
    unmountSessions();
    const reopened = savedChat(undefined, true, past, saved, main.paneKey);
    expect(reopened().main.draft).toBe(prompt);
    await submit(reopened);
    expect(calls.length).toBe(2);
    expect(calls[1]).toEqual(calls[0]);
    expect([reopened().main.draft, composerAttachments.read(live)]).toEqual(['', []]);
  } finally {
    composerAttachments.remove(id); hook.mockRestore(); Object.assign(api, original);
    if (page) Object.defineProperty(globalThis, 'Element', page); else Reflect.deleteProperty(globalThis, 'Element');
  }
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

test('a rejected send keeps its limit notice across visits and ignores an older switch marker', async () => {
  const open = thread('limited-chat', { provider: 'codex' });
  const snap = { thread: open, items: [], latest_plan: [], pending_approvals: [], account_switched: true };
  const original = api.sendHarnessTurn, hook = serve([open], false, 'codex', { [open.thread_id]: snap });
  const visit = () => savedChat(undefined, false, summary, '{}', 'live:' + open.thread_id)();
  let calls = 0;
  try {
    api.sendHarnessTurn = async thread_id => {
      if (++calls === 1) throw new HttpError(400, 'usageLimitExceeded');
      return { ok: true, thread_id };
    };
    expect(await visit().main.onSend({ prompt })).toBe(false);
    expect(renderToStaticMarkup(visit().notice).includes('Usage limit reached')).toBe(true);
    expect(calls).toBe(1);
    expect(await visit().main.onSend({ prompt })).toBe(true);
    expect(renderToStaticMarkup(visit().notice)).toBe('');
  } finally { hook.mockRestore(); api.sendHarnessTurn = original; }
});

test('a reopened chat needs its own switch marker even after a verified provider switch', () => withApp(render => {
  const open = { ...thread('limit', { provider: 'codex' }), last_error: 'subscription_limit', updated_at: '2026-12-27T00:00:00Z' };
  const event = { provider: open.provider, outcome: 'switched', verified: true, timestamp: '2026-12-27T00:01:00Z' };
  find(render().view, 'onDashboardUpdated')!.props.onDashboardUpdated({ generated_at: event.timestamp, accounts: [], recommendations: [],
    timeline: [], news: { feed_items: [] }, promo_events: [], auto_failover_status: { recent_events: [event] } });
  find(render().view, 'aria-label', 'Primary views')!.props.children[1].props.onClick();
  const props = find(render().view, 'onAccountSwitch')!.props;
  const snap = { thread: open, items: [], latest_plan: [], pending_approvals: [], account_switched: undefined as boolean | undefined };
  const hook = serve([open], false, 'codex', { limit: snap });
  const notice = () => renderToStaticMarkup(savedChat(undefined, false, summary, '{}', 'live:limit', undefined, props)().notice);
  try {
    expect(notice().includes('Usage limit reached')).toBe(true);
    snap.account_switched = true;
    expect(notice().includes('Account switched. Your next message uses the new account.')).toBe(true);
  } finally { hook.mockRestore(); }
}));
