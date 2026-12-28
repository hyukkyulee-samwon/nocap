import * as React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { api } from './api';
import type { ApprovalRequest, ChatItem, ProviderCapabilities, ProviderKind, RemoteStatus } from './types';
import ChatItemRenderer, { failedPatchMessage } from './components/studio/ChatItemRenderer';
import ProviderControlsBar, { apiCreditSettings, apiDefaultModel, apiEfforts, codexApiDefault } from './components/studio/ProviderControlsBar';
import RemotePairingModal, { pairingAfterStatus } from './components/studio/RemotePairingModal';
import { CommandPalette } from './components/InstrumentPrimitives';
import ApprovalCard from './components/studio/ApprovalCard';
import PunchedTapeStrip, { AnonymousTimeline } from './components/studio/PunchedTapeStrip';
import { OrcaHerdrSidebar, type ChatRow } from './components/studio/SessionTree';
import SideChatPanel from './components/studio/SideChatPanel';
import type { StudioSnapshot } from './components/studio/useHarnessStream';

interface BunMatchers { toBe(expected: unknown): void; toEqual(expected: unknown): void; toContain(expected: string): void; not: BunMatchers; }
interface BunTestApi {
  test(name: string, fn: () => void): void; expect(actual: unknown): BunMatchers;
  spyOn(target: object, name: string): { mockImplementation(fn: (...args: any[]) => unknown): { mockRestore(): void } };
}
const bunTestModuleId: string = 'bun:test';
const { expect, spyOn, test } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

test('in short zoomed windows the command list shrinks and scrolls inside the dialog', () => {
  const items = Array.from({ length: 30 }, (_, i) => ({ id: String(i), label: '명령 ' + i, group: '앱', onRun() {} }));
  const html = renderToStaticMarkup(<CommandPalette open lang="ko" items={items} onClose={() => {}}/>);
  const dialog = html.match(/role="dialog"[^>]*class="([^"]+)"/)?.[1];
  const list = html.match(/role="listbox"[^>]*class="([^"]+)"/)?.[1];
  expect(dialog).toContain('max-h-full');
  expect(dialog).toContain('flex-col');
  expect(list).toContain('min-h-0');
  expect(list).toContain('overflow-y-auto');
  expect(html).toContain('명령 29');
});

const diff = '--- a/f.ts\n+++ b/f.ts\n@@ -1 +1 @@\n-before\n+after\n';
const edit: ChatItem = { id: 'edit', role: 'tool', kind: 'file_change', status: 'stopped', diff, text: '', timestamp: '' };
const command: ChatItem = { id: 'cmd', role: 'tool', kind: 'command', status: 'completed', text: '', timestamp: '' };
const chat = (items: ChatItem[], ko: boolean, provider: ProviderKind = 'codex') =>
  renderToStaticMarkup(<ChatItemRenderer items={items} provider={provider} ko={ko} streaming={false}/>);

test('textless Codex limit errors show the localized usage message without internal codes', () => {
  for (const ko of [false, true]) {
    const html = chat([{ id: 'e', kind: 'error', role: 'system', title: 'codex_error', text: 'subscription_limit', timestamp: '' }], ko);
    expect(html).toContain(ko ? '사용 한도에 도달했습니다.' : 'Usage limit reached.');
    expect(/codex_error|subscription_limit/.test(html)).toBe(false);
  }
});

test('the Korean execution tape localizes phases, counts and approvals even when details are private', () => {
  const tape = renderToStaticMarkup(<PunchedTapeStrip ko presentationMode items={[{ ...edit, status: 'completed' }]} status="idle"
    approvals={[{ approval_id: 'a', title: 'secret' } as ApprovalRequest]} onSelectItem={() => {}}/>);
  for (const text of ['실행 테이프 · 1단계 · 파일 1개', '수정', '승인 1']) expect(tape).toContain(text);
  const timeline = renderToStaticMarkup(<AnonymousTimeline ko items={[{ ...command, kind: 'message', role: 'user', text: 'secret' }, { ...command, id: 'tool' }]}/>);
  expect(timeline).toContain('입력');
  expect(timeline).toContain('실행');
  expect(tape + timeline).not.toContain('secret');
});

test('a 20,000-row execution tape mounts only recent steps with their original numbers', () => {
  const items = Array.from({ length: 20_000 }, (_, i) => ({ ...command, id: String(i), title: 'secret' }));
  items[0] = { ...edit, id: '0', title: 'secret', status: 'completed' };
  const tape = renderToStaticMarkup(<PunchedTapeStrip presentationMode items={items} status="running" onSelectItem={() => {}}/>);
  expect(tape).toContain('20000 STEPS · 1 FILE');
  expect(tape).toContain('20000 · TEST');
  expect(tape.split('<button').length <= 257).toBe(true);
  expect(tape).not.toContain('secret');
});

test('a long history keeps both selected rows reachable and localizes masked worktrees', () => {
  const cwd = '/secret/' + '긴이름'.repeat(100) + '/.nocap-worktrees/feature';
  const rows = Array.from({ length: 5000 }, (_, i): ChatRow => ({
    key: String(i), provider: 'claude', title: 'secret' + i, project: '', cwd, updatedAt: '', time: Date.now(), state: 'idle', approvals: 0,
  }));
  const html = renderToStaticMarkup(<OrcaHerdrSidebar rows={rows} ko privacy isSelected={r => r.key === '4999'} isSplit={r => r.key === '4998'}
    onOpen={() => {}} onOpenNative={() => {}} onOpenSplit={() => {}} onNewChat={() => {}}/>);
  for (const text of ['워크스페이스', '워크트리', 'aria-current="true"', 'data-split="true"']) expect(html).toContain(text);
  expect(html).not.toContain('secret');
  expect(html.split('<li ').length < 20).toBe(true);
});

test('a busy nested checkout protects every enclosing nocap worktree from cleanup', () => {
  const outer = '/repo/.nocap-worktrees/outer', inner = outer + '/.nocap-worktrees/inner', child = inner + '/.claude/worktrees/child/src';
  const row = (cwd: string): ChatRow => ({ key: cwd, provider: 'claude', title: cwd, project: '', cwd, updatedAt: '', time: Date.now(), state: 'idle', approvals: 0 });
  const noop = () => {};
  const render = (busy: ChatRow, searching = false) => renderToStaticMarkup(<OrcaHerdrSidebar searching={searching} rows={[row(outer), row(inner), row('/repo/.nocap-worktrees/free'), busy]}
    ko={false} privacy={false} isSelected={() => false} onOpen={noop} onOpenNative={noop} onNewChat={noop} onRemoveWorktree={noop}/>);
  const active = { ...row(child), state: 'running' as const };
  const linked = { ...row('/repo'), state: 'streaming' as const, thread: { cwd: child } as ChatRow['thread'] };
  const aliases = ['//outer', '/./outer'].map(part => render({ ...active, cwd: child.replace('/outer', part) }));
  for (const html of [render(active), render(linked), ...aliases]) {
    expect(html).toContain('Remove worktree · free');
    expect(html).not.toContain('Remove worktree · outer');
    expect(html).not.toContain('Remove worktree · inner');
  }
  const idle = render(row(child));
  expect(idle).toContain('Remove worktree · inner');
  expect(idle).toContain('Remove worktree · outer');
  // A search can hide the chat that is busy in one of them.
  expect(render(row(child), true)).not.toContain('Remove worktree');
});

test('saved stopped edits use the interrupted label and count, without claiming the file changed', () => {
  for (const ko of [true, false]) {
    expect(chat([edit], ko)).toContain(ko ? '중단됨' : 'Stopped');
    const group = chat([command, edit], ko);
    expect(group).toContain(ko ? '중단 1개' : '1 stopped');
    expect(group).not.toContain('2개 단계 완료');
    const heading = ko ? '변경된 파일' : 'Changed files';
    expect(group).not.toContain(heading);
    expect(group).not.toContain('>+1<');
    const mixed = chat([edit, { ...edit, id: 'done', status: 'completed' }], ko);
    expect(mixed).toContain('>+1<');
    expect(mixed).not.toContain('>+2<');
    expect(chat([command, { ...edit, status: 'failed' }], ko)).not.toContain('>−1<');
    expect(chat([command, { ...edit, status: 'completed' }], ko)).toContain(heading);
  }
});

test('Claude edit requests only appear in Changed files after the tool succeeds', () => {
  const block = { type: 'tool_use', name: 'Edit', input: { file_path: '/tmp/edit.ts' } };
  const request: ChatItem = { ...command, kind: 'tool_call', tool_name: 'Edit', metadata: { block } };
  expect(chat([request], false, 'claude')).not.toContain('Changed files');
  const done = { ...request, metadata: { block, tool_result: { type: 'tool_result' } } };
  expect(chat([done], false, 'claude')).toContain('Changed files');
});

test('an interrupted plan step is distinct from a pending step in both languages', () => {
  const plan_steps = [{ step: 'started', status: 'interrupted' }, { step: 'next', status: 'pending' }];
  for (const ko of [false, true]) {
    const html = chat([{ ...command, kind: 'plan', plan_steps }], ko);
    expect(html).toContain(ko ? 'aria-label="중단됨"' : 'aria-label="Stopped"');
    expect(html).toContain(ko ? 'aria-label="대기"' : 'aria-label="Pending"');
  }
});

test('the execution tape counts actual files, including deletions, and ignores header-like content', () => {
  const tape = (items: ChatItem[]) => renderToStaticMarkup(<PunchedTapeStrip items={items} status="idle" onSelectItem={() => {}}/>);
  expect(tape([edit])).toContain('aria-label="Execution tape · 1 STEP"');
  const remove = { ...edit, status: 'completed', diff: '--- a/file\n+++ /dev/null\n@@ -1 +0,0 @@\n-removed' };
  const add = { ...edit, id: 'add', status: 'completed', diff: '--- a/code\n+++ b/code\n@@ -0,0 +1 @@\n+++ value' };
  expect(tape([remove])).toContain('1 STEP · 1 FILE"');
  expect(tape([add])).toContain('1 STEP · 1 FILE"');
  expect(tape([remove, add])).toContain('2 STEPS · 2 FILES"');
  const write: ChatItem = { ...command, kind: 'tool_call', tool_name: 'Write', metadata: {
    block: { type: 'tool_use', input: { file_path: 'a.ts' } }, tool_result: {}, tool_use_result: { filePath: '/repo/a.ts' },
  } };
  expect(tape([write])).toContain('1 STEP · 1 FILE"');
});

test('a Codex question named constructor starts unanswered', () => {
  const question = { id: 'constructor', header: 'Constructor', question: 'Which constructor?', is_secret: false, options: [{ label: 'Default' }] };
  const html = renderToStaticMarkup(<ApprovalCard ko={false} resolve={async () => {}} approval={{ approval_id: 'a', thread_id: 't',
    provider: 'codex', kind: 'user_input', title: 'Question', options: [], questions: [question], revision: 1, created_at: '' }}/>);
  expect(html).toContain('Which constructor?');
  expect(html).toContain('disabled="">Answer');
});

test('an approval of Codex is named after what it asks for', () => {
  const card = (provider: 'codex' | 'claude', kind: 'command_execution' | 'tool_use', title: string) => renderToStaticMarkup(<ApprovalCard ko resolve={async () => {}}
    approval={{ approval_id: 'a', thread_id: 't', provider, kind, title, command: 'npm publish', options: [], revision: 1, created_at: '' }}/>);
  const codex = card('codex', 'command_execution', 'item/commandExecution/requestApproval');
  expect(codex).toContain('명령 실행</h3>');
  expect(codex).not.toContain('requestApproval');
  expect(card('claude', 'tool_use', 'Bash')).toContain('Bash</h3>');
});

test('a side question is shown once, before and after its thread has the message', () => {
  const hook = spyOn(React, 'useSyncExternalStore').mockImplementation((_, read) => read()), none = () => {}, later = async () => {};
  const shown = (items: ChatItem[]) => renderToStaticMarkup(<SideChatPanel ko={false} privacy={false} mainTitle="Main" provider="codex" session={{ provider: 'codex', threadId: 'child', exchanges: [], asking: 'what is this?' }}
    snapshot={{ thread: { provider: 'codex', status: 'idle' }, items } as unknown as StudioSnapshot} busy ready draft="" setDraft={none} onSend={later} onError={none} onInsert={none} onPromote={none} onClear={none} onClose={none}/>).split('what is this?').length - 1;
  try {
    expect(shown([])).toBe(1);
    expect(shown([{ id: 'q', role: 'user', kind: 'message', text: 'what is this?', timestamp: '' }])).toBe(1);
  } finally { hook.mockRestore(); }
});

test('failed edits show the error above the proposed patch without duplicating patch text', () => {
  const text = 'String to replace not found in file';
  for (const provider of ['claude', 'codex'] as const) {
    const html = chat([{ ...edit, status: 'failed', text }], false, provider);
    expect(html).toContain(text);
    expect(html.indexOf(text) < html.indexOf('+after')).toBe(true);
    expect(html).not.toContain('Changed files');
  }
  expect(failedPatchMessage('failed', '  ' + diff, diff)).toBe('');
  expect(failedPatchMessage('failed', '   ', diff)).toBe('');
  expect(failedPatchMessage('done', text, diff)).toBe('');
});

test('Gemini credit models expose the budget choices supported by the request builder', () => {
  const standard = ['low', 'medium', 'high'];
  expect(apiEfforts('antigravity')).toEqual([...standard, 'xhigh']);
  expect(apiEfforts('antigravity', undefined, 'minimal')).toEqual(['minimal', ...standard, 'xhigh']);
  expect(apiEfforts('claude')).toEqual([]);
  for (const id of ['gemini-2.5-flash', 'gemini-3-flash-preview', 'models/gemini-4-flash']) expect(apiEfforts('antigravity', id)).toEqual(standard);
  for (const id of ['gemini-2.5-pro', 'gemini-3.1-pro-preview', 'gemini-4-neon']) expect(apiEfforts('antigravity', id)).toEqual([...standard, 'xhigh']);
  for (const tag of ['image', 'tts', 'audio', 'live']) expect(apiEfforts('antigravity', 'gemini-3-' + tag + '-preview')).toEqual([]);
  expect(apiEfforts('antigravity', 'gemini-2.5-flash', 'minimal')).toEqual(['minimal', ...standard]);
  expect(apiEfforts('antigravity', 'gemini-2.0-flash')).toEqual([]);
  expect(apiEfforts('codex', 'gpt-5')).toEqual(standard);
  expect(apiEfforts('claude', 'gemini-2.5-flash')).toEqual([]);
});

test('Codex API credits use the verified default and the effort levels sent by the request builder', () => {
  const standard = ['low', 'medium', 'high'], extended = [...standard, 'xhigh'];
  expect(codexApiDefault()).toBe('gpt-5.4');
  expect(codexApiDefault(['gpt-5.4-mini', 'gpt-5', 'gpt-5.2'])).toBe('gpt-5.2');
  expect(codexApiDefault(['gpt-5.4-pro', 'gpt-5.4-mini', 'o3'])).toBe('gpt-5.4-mini');
  expect(codexApiDefault(['gpt-5.4-pro', 'o4-mini'])).toBe('o4-mini');
  expect(apiEfforts('codex')).toEqual(extended);
  for (const model of ['o3', 'o4-mini', 'codex-mini-latest', 'gpt-5.1']) expect(apiEfforts('codex', model)).toEqual(standard);
  for (const model of ['gpt-5.1-codex-max', 'gpt-5.4-2026-03-05', 'gpt-6.2-astra']) expect(apiEfforts('codex', model)).toEqual(extended);
  for (const model of ['gpt-4.1', 'gpt-5-chat-latest']) expect(apiEfforts('codex', model)).toEqual([]);
  const settings = apiCreditSettings({ provider: 'codex', effort: 'high' }, 'auto');
  const render = (ko: boolean, verified: string[], model?: string, runningModel?: string) => renderToStaticMarkup(<ProviderControlsBar settings={{ ...settings, model }}
    runningModel={runningModel} apiModelChoices={['gpt-5.4', 'gpt-5']} apiDefaultModels={verified} ko={ko} onChange={() => {}}/>);
  for (const ko of [true, false]) {
    const unused = ko ? '강도 미사용' : 'Effort unused';
    expect(render(ko, [])).toContain(ko ? 'value="high" selected="">높음' : 'value="high" selected="">High');
    expect(render(ko, [])).toContain('value="xhigh"');
    expect(render(ko, ['gpt-5'])).not.toContain('value="xhigh"');
    expect(render(ko, ['gpt-4.1'])).toContain(unused);
    expect(render(ko, [], 'gpt-4.1')).toContain(unused);
    expect(render(ko, ['gpt-4.1'], 'gpt-5.4')).not.toContain(unused);
    // The model a saved chat last ran on is not what an unpinned API turn uses.
    expect(render(ko, ['gpt-5.4', 'gpt-5'], undefined, 'gpt-5')).toContain(ko ? 'value="" selected="">기본 모델<' : 'value="" selected="">Default model<');
    expect(render(ko, ['gpt-5.4', 'gpt-5'], undefined, 'gpt-5.4')).toContain(ko ? 'value="" selected="">gpt-5.4 (기본)<' : 'value="" selected="">gpt-5.4 (default)<');
  }
});

test('switching to API credits keeps High selected and editable in both languages', () => {
  const cap: ProviderCapabilities = {
    provider: 'antigravity', available: true, surface: 'gemini_api', supports_streaming: true, supports_steer: false,
    supports_interrupt: true, supports_approvals: true, supports_live_settings: true, models: [], permission_modes: [],
    approval_policies: [], sandbox_modes: [], slash_commands: [], observed_at: '',
  };
  const settings = apiCreditSettings({ provider: 'antigravity', effort: 'high' }, 'auto'), flash = 'gemini-2.5-flash';
  const render = (ko: boolean, model?: string, effort = settings.effort) => renderToStaticMarkup(<ProviderControlsBar settings={{ ...settings, model, effort }} cap={cap} ko={ko} onChange={() => {}}/>);
  for (const ko of [true, false]) for (const model of [undefined, flash]) {
    const html = render(ko, model);
    expect(html).toContain(ko ? '<select aria-label="추론 강도"' : '<select aria-label="Reasoning effort"');
    expect(html).toContain(ko ? 'value="high" selected="">높음' : 'value="high" selected="">High');
    expect(html.includes('value="xhigh"')).toBe(!model);
    expect(html).not.toContain(ko ? '강도 미사용' : 'Effort unused');
  }
  expect(render(false, flash, 'minimal')).toContain('value="minimal" selected="">Minimal');
  expect(render(false, flash, 'xhigh')).toContain('High (clamped)');
});

test('unpinned Gemini uses the selected API account default for XHigh and its clamp', () => {
  const pro = 'gemini-2.5-pro', flash = 'gemini-2.5-flash', settings = apiCreditSettings({ provider: 'antigravity', effort: 'xhigh' }, 'auto');
  expect(apiDefaultModel('antigravity', [flash, pro])).toBe(pro);
  expect(apiDefaultModel('antigravity', [pro + '-exp', flash])).toBe(flash);
  expect(apiDefaultModel('antigravity', [flash + '-lite', pro + '-preview-tts', pro + '-exp'])).toBe(pro + '-exp');
  const render = (ko: boolean, verified: string[], model?: string, runningModel = model) => renderToStaticMarkup(<ProviderControlsBar settings={{ ...settings, model }}
    runningModel={runningModel} apiModelChoices={[flash, pro]} apiDefaultModels={verified} ko={ko} onChange={() => {}}/>);
  for (const ko of [true, false]) {
    const clamped = ko ? '높음 (자동 조정)' : 'High (clamped)', selected = ko ? 'value="xhigh" selected="">매우 높음' : 'value="xhigh" selected="">XHigh';
    expect(render(ko, [flash, pro], pro)).toContain(selected);
    expect(render(ko, [flash, pro], flash)).toContain(clamped);
    for (const unpinned of [render(ko, [flash, pro]), render(ko, [flash, pro], undefined, flash)]) {
      expect(unpinned).toContain(ko ? 'value="" selected="">기본 모델' : 'value="" selected="">Default model');
      expect(unpinned).toContain(selected);
      expect(unpinned).not.toContain(clamped);
    }
    expect(render(ko, [flash])).toContain(clamped);
    expect(render(ko, [flash])).not.toContain('value="xhigh"');
  }
});

const endpoint = 'https://old.invalid';
const pending = { invite: { endpoint, invite_id: 'invite', code: '', pair_uri: '', expires_at: '' }, known: ['old'], joinedId: null };
const phone = { device_id: 'old', name: 'Phone', allow_write: false, allow_approvals: false, created_at: '' };
const remote: RemoteStatus = { enabled: true, desired_enabled: true, listening: true, port: 0, bind_address: '', tunnel_mode: 'cloudflare', tunnel_url: endpoint, devices: [phone] };

test('paired devices disclose basic controls and do not call an approval grant view only', () => {
  const render = (lang: 'ko' | 'en', write: boolean) => {
    const status = { ...remote, devices: [{ ...phone, allow_write: write, allow_approvals: true }] };
    const states = [status, null, { ...pending, joinedId: phone.device_id }];
    const hook = spyOn(React, 'useState').mockImplementation(initial => [states.length ? states.shift() : typeof initial === 'function' ? initial() : initial, () => {}]);
    try { return renderToStaticMarkup(<RemotePairingModal lang={lang} privacy={false} onClose={() => {}}/>); }
    finally { hook.mockRestore(); }
  };
  for (const lang of ['ko', 'en'] as const) {
    const controls = lang === 'ko' ? '채팅 + 기본 조작' : 'Chat + basic controls';
    const html = render(lang, true);
    expect(html).toContain('Phone · ' + controls);
    expect(html).toContain(controls + '</button>');
    expect(html).toContain(lang === 'ko' ? 'title="메시지 전송, 계정 전환' : 'title="Can send messages, switch accounts');
    expect(render(lang, false)).toContain('Phone · ' + (lang === 'ko' ? '도구 승인' : 'Tool approvals'));
  }
});

test('listener loss or a changed managed URL permanently expires a pending QR', () => {
  const expired = pairingAfterStatus(pending, { ...remote, listening: false, tunnel_url: undefined });
  expect(expired).toBe('expired');
  expect(pairingAfterStatus(expired, remote)).toBe('expired');
  for (const tunnel_mode of ['cloudflare', 'tailscale_serve'] as const) {
    expect(pairingAfterStatus(pending, { ...remote, tunnel_mode, tunnel_url: 'https://new.invalid' })).toBe('expired');
  }
  expect(pairingAfterStatus(pending, remote)).toBe(pending);
  expect(pairingAfterStatus(pending, { ...remote, tunnel_url: undefined })).toBe(pending);
  expect(pairingAfterStatus(pending, { ...remote, tunnel_mode: 'none', tunnel_url: 'https://new.invalid' })).toBe(pending);
  expect(pairingAfterStatus(pending, { ...remote, enabled: false })).toBe(null);
});

test('a QR only confirms its own phone and expires after replacement or a restart at the same URL', () => {
  const devices = [phone, { ...phone, device_id: 'other' }, { ...phone, device_id: 'mine' }];
  expect(pairingAfterStatus(pending, { ...remote, devices, pairings: { invite: null } })).toBe(pending);
  expect(pairingAfterStatus(pending, { ...remote, devices, pairings: { replacement: 'other' } })).toBe('expired');
  expect(pairingAfterStatus(pending, { ...remote, pairings: {} })).toBe('expired');
  expect(pairingAfterStatus(pending, { ...remote, devices, pairings: { invite: 'mine' } })).toEqual({ ...pending, joinedId: 'mine' });
});

test('the first poll after creating a QR cannot reuse a request from before creation', async () => {
  const original = globalThis.fetch;
  let resolve!: (value: Response) => void;
  const old = new Promise<Response>(done => { resolve = done; });
  let gets = 0;
  try {
    globalThis.fetch = async (_, init) => {
      if (init?.method === 'POST') return Response.json(pending.invite);
      return ++gets === 1 ? old : Response.json({ ...remote, pairings: { invite: null } });
    };
    const before = api.getRemoteStatus();
    await api.createRemotePairing({});
    const after = api.getRemoteStatus();
    resolve(Response.json({ ...remote, pairings: {} }));
    expect((await before).pairings).toEqual({});
    expect(pairingAfterStatus(pending, await after)).toBe(pending);
  } finally { globalThis.fetch = original; }
});

test('a newly detected device takes precedence over tunnel changes and stays paired until removed', () => {
  const devices = [phone, { ...phone, device_id: 'new' }];
  const joined = pairingAfterStatus(pending, { ...remote, devices, tunnel_url: 'https://new.invalid' });
  expect(joined).toEqual({ ...pending, joinedId: 'new' });
  expect(pairingAfterStatus(joined, { ...remote, devices, listening: false })).toBe(joined);
  expect(pairingAfterStatus(joined, remote)).toBe(null);
});
