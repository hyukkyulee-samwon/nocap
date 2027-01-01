import * as React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { api } from './api';
import type { ApprovalRequest, ChatItem, ProviderCapabilities, ProviderKind, RemoteStatus, SwarmSnapshot } from './types';
import MarkdownContent, { isLocalPreview, renderMarkdownLink, safeMarkdownUrlTransform, type NocapCustomLinkDetail } from './components/MarkdownContent';
import { decodeFileUriPath, turnDiff } from './components/SessionsView';
import RequestTrail from './components/studio/RequestTrail';
import SwarmBoardModal from './components/studio/SwarmBoardModal';
import ChatItemRenderer, { failedPatchMessage } from './components/studio/ChatItemRenderer';
import ProviderControlsBar, { apiCreditSettings, apiDefaultModel, apiEfforts, codexApiDefault, defaultSettingsFor } from './components/studio/ProviderControlsBar';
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

test('Korean particles stay outside bold quoted labels, even with copied star escapes', () => {
  const render = (text: string) => renderToStaticMarkup(<MarkdownContent text={text} ko={false}/>);
  for (const stars of ['**', '\\*\\*']) {
    const html = render(`알림이 늦게 오면 nocap에서 ${stars}"연결됨" → "백그라운드 절전 해제"${stars}를 눌러 주세요.`);
    expect(html).toContain('nocap에서 <strong>&quot;연결됨&quot; → &quot;백그라운드 절전 해제&quot;</strong>를 눌러 주세요.');
  }
  expect(render('**설정(권장)**을 보고 **“닫기”**를 누르면 **끝**입니다.'))
    .toContain('<strong>설정(권장)</strong>을 보고 <strong>“닫기”</strong>를 누르면 <strong>끝</strong>입니다.');
  expect(render('선택은**“설정”**.')).toContain('선택은<strong>“설정”</strong>.');
  expect(render('| 단계 |\n| --- |\n| **‘연결됨’**에서 |')).toContain('<strong>‘연결됨’</strong>에서');
  expect(render('**[문서](https://example.com)**를')).toContain('문서</a></strong>를');
  expect(render('**`설정`**을')).toContain('설정</code></strong>을');
  for (const literal of ['**“입력 중”', '\\*\\*literal\\*\\*', '2 ** 3 ** 4', '`**“설정”**을`',
    '```md\n**“설정”**을\n```', '**시작\n“여기”**를', '***']) {
    expect(render(literal)).not.toContain('<strong>');
  }
});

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

test('a large finished turn ends with its instructions, keeping file stats and patches in review', () => {
  const thread = { thread_id: 'summary', epoch: 'epoch', title: 'Project name', provider: 'codex', status: 'idle' } as StudioSnapshot['thread'];
  const prompts = Array.from({ length: 5 }, (_, i): ChatItem => ({
    id: 'user-' + i, role: 'user', kind: 'message', text: 'Request number ' + (i + 1), turn_id: 'turn', timestamp: '2026-01-01T00:00:00Z',
  }));
  const edits = Array.from({ length: 58 }, (_, i): ChatItem => ({
    ...edit, id: 'edit-' + i, turn_id: 'turn', status: 'completed', diff: diff.replaceAll('f.ts', 'candidate/file-' + i + '.ts'),
  }));
  const answer: ChatItem = { id: 'answer', turn_id: 'turn', role: 'assistant', kind: 'message', status: 'completed', text: 'Finished.', timestamp: '2026-01-01T01:52:00Z' };
  const items = [...prompts, ...edits, answer];
  for (const ko of [false, true]) {
    const html = chat(items, ko);
    expect(html).toContain(ko ? '1시간 52분 동안 작업함' : 'Worked for 1h 52m');
    for (const clutter of ['변경된 파일', 'Changed files', '모두 펼치기', 'Expand all', 'candidate/file-', '>+58<', '>−58<']) {
      expect(html).not.toContain(clutter);
    }
    const trail = (items: ChatItem[], props: Partial<typeof thread> = {}, privacy = false) =>
      renderToStaticMarkup(<RequestTrail items={items} thread={{ ...thread, ...props }} ko={ko} privacy={privacy} refresh={async () => {}}/>);
    const sent = trail(items);
    expect(sent).toContain(ko ? '보낸 지시 5' : 'Instructions 5');
    expect(sent).toContain('Request number 5');
    expect(sent).not.toContain(thread.title);
    expect(trail(items, { parent_thread_id: 'original' })).toContain(thread.title);
    expect(trail(items, {}, true)).not.toContain('Request number');
    const single = [prompts[0], edits[0], answer];
    expect(trail(single)).toContain('Request number 1');
    expect(trail(single, { status: 'running', active_turn_id: 'turn' })).toBe('');
    expect(chat(single, ko)).not.toContain('>+1<');
    expect(chat(single, ko)).not.toContain('+after');
  }
  const review = turnDiff({ items });
  for (let i = 0; i < 58; i++) expect(review).toContain('candidate/file-' + i + '.ts');
});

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
    expect(mixed).not.toContain('>+1<');
    expect(mixed).toContain(ko ? '중단 1개' : '1 stopped');
    expect(mixed).not.toContain('>+2<');
    expect(chat([command, { ...edit, status: 'failed' }], ko)).not.toContain('>−1<');
    expect(chat([command, { ...edit, status: 'completed' }], ko)).not.toContain(heading);
  }
});

test('Claude edit requests keep their step and no longer gain a file summary on success', () => {
  const block = { type: 'tool_use', name: 'Edit', input: { file_path: '/tmp/edit.ts' } };
  const request: ChatItem = { ...command, kind: 'tool_call', tool_name: 'Edit', metadata: { block } };
  expect(chat([request], false, 'claude')).not.toContain('Changed files');
  const done = { ...request, metadata: { block, tool_result: { type: 'tool_result' } } };
  const finished = chat([done], false, 'claude');
  expect(finished).not.toContain('Changed files');
  expect(finished).toContain('File edit');
  expect(finished).not.toContain('/tmp/edit.ts');
  expect(finished).toContain('aria-expanded="false"');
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
  expect(html).toContain('Other…');
  expect(html).toContain('disabled="">Answer');
});

test('Antigravity ACP bare model family matches the advertised effort-suffixed model label', () => {
  const cap: ProviderCapabilities = {
    provider: 'antigravity', available: true, surface: 'agy_stream_json', supports_streaming: true, supports_steer: true,
    supports_interrupt: true, supports_approvals: true, supports_live_settings: false,
    models: [
      { id: 'gemini-4-neon-high', display_name: 'Gemini Neon (High)', supported_efforts: [], service_tiers: [], is_default: false },
      { id: 'gemini-4-carbon-high', display_name: 'Gemini Carbon (High)', supported_efforts: [], service_tiers: [], is_default: false },
    ],
    permission_modes: ['default', 'plan', 'accept-edits', 'auto'], approval_policies: [], sandbox_modes: [], slash_commands: [], observed_at: '',
  };
  const html = renderToStaticMarkup(<ProviderControlsBar settings={{ provider: 'antigravity' }} runningModel="gemini-4-carbon" cap={cap} ko={false} onChange={() => {}}/>);
  expect(html).toContain('Gemini Carbon (High) (default)');
  expect(html).toContain('CLI default');
});

test('ProviderControlsBar renders full YOLO defaults across Codex, Claude, and Antigravity and safe Ask defaults in API credit mode', () => {
  for (const ko of [false, true]) {
    const codexHtml = renderToStaticMarkup(<ProviderControlsBar settings={defaultSettingsFor('codex')} ko={ko} onChange={() => {}}/>);
    expect(codexHtml).toContain(ko ? 'value="danger-full-access" selected="">전체 접근<' : 'value="danger-full-access" selected="">Full Access<');
    expect(codexHtml).toContain(ko ? 'value="never" selected="">승인 요청 안 함<' : 'value="never" selected="">Never<');

    const claudeHtml = renderToStaticMarkup(<ProviderControlsBar settings={defaultSettingsFor('claude')} ko={ko} onChange={() => {}}/>);
    expect(claudeHtml).toContain(ko ? 'value="bypassPermissions" selected="">권한 검사 생략<' : 'value="bypassPermissions" selected="">Bypass<');
    expect(claudeHtml.indexOf('value="bypassPermissions"') < claudeHtml.indexOf('value="auto"')).toBe(true);

    const claudeApiHtml = renderToStaticMarkup(<ProviderControlsBar settings={apiCreditSettings(defaultSettingsFor('claude'), 'credit-1')} ko={ko} onChange={() => {}}/>);
    expect(claudeApiHtml).toContain(ko ? 'value="default" selected="">확인 후 실행<' : 'value="default" selected="">Ask<');

    const agyHtml = renderToStaticMarkup(<ProviderControlsBar settings={defaultSettingsFor('antigravity')} ko={ko} onChange={() => {}}/>);
    expect(agyHtml).toContain(ko ? 'value="auto" selected="">자동 실행<' : 'value="auto" selected="">Auto<');
  }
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

test('MarkdownContent preserves sidecar, conversation and file URLs without rendering empty href="" and blocks dangerous schemes', () => {
  const swarmUrl = 'sidecar://swarm/swarm_board/?auto_open=false';
  const convUrl = 'conversation://00000000-0000-4000-8000-000000000007';
  const fileUrl = 'file:///Users/test/a.rs#L10';
  const md = [
    `[Open the Swarm UI](${swarmUrl})`,
    `[Worker 1](${convUrl})`,
    `[a.rs](${fileUrl})`,
    '[Safe HTTPS](https://example.com/docs)',
    '[XSS JS](javascript:alert(1))',
    '[XSS Data](data:text/html,<script>alert(1)</script>)',
    '[XSS VB](vbscript:msgbox(1))',
  ].join(' · ');

  expect(safeMarkdownUrlTransform(`  ${swarmUrl}\n`)).toBe(swarmUrl);
  expect(safeMarkdownUrlTransform(convUrl)).toBe(convUrl);
  expect(safeMarkdownUrlTransform(fileUrl)).toBe(fileUrl);
  expect(safeMarkdownUrlTransform('#section-1')).toBe('#section-1');
  expect(safeMarkdownUrlTransform('/api/sessions/antigravity/id/swarm')).toBe('/api/sessions/antigravity/id/swarm');
  expect(safeMarkdownUrlTransform('javascript:alert(1)')).toBe('');
  expect(safeMarkdownUrlTransform('  JaVaScRiPt:alert(1) ')).toBe('');
  expect(safeMarkdownUrlTransform('java\tscript:alert(1)')).toBe('');
  expect(safeMarkdownUrlTransform('data:text/html,hi')).toBe('');
  expect(safeMarkdownUrlTransform('vbscript:msgbox(1)')).toBe('');

  const html = renderToStaticMarkup(<MarkdownContent text={md} ko={false}/>);
  expect(html).toContain(`href="${swarmUrl}"`);
  expect(html).toContain('>Open the Swarm UI</a>');
  expect(html).toContain(`href="${convUrl}"`);
  expect(html).toContain('>Worker 1</a>');
  expect(html).toContain(`href="${fileUrl}"`);
  expect(html).toContain(`title="${fileUrl}"`);
  expect(html).toContain('href="https://example.com/docs"');
  expect(html).not.toContain('href=""');
  expect(html).not.toContain('javascript:');
  expect(html).not.toContain('data:text/html');
  expect(html).not.toContain('vbscript:');
  expect(html).toContain('<span class="text-[var(--ink-secondary)]">XSS JS</span>');
  expect(html).toContain('<span class="text-[var(--ink-secondary)]">XSS Data</span>');
  expect(html).toContain('<span class="text-[var(--ink-secondary)]">XSS VB</span>');
});

test('clicking custom Markdown links dispatches nocap:custom-link and decodes percent-encoded file paths', () => {
  const swarmUrl = 'sidecar://swarm/swarm_board/?auto_open=false';
  const convId = '00000000-0000-4000-8000-000000000007';
  const convUrl = `conversation://${convId}`;
  const koreanFileUrl = 'file:///Users/example/Documents/sample/%EC%83%98%ED%94%8C%20%ED%8F%B4%EB%8D%94/src/main.rs#L10';

  const host = new EventTarget();
  const prevWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  Object.defineProperty(globalThis, 'window', { configurable: true, value: host });
  const received: NocapCustomLinkDetail[] = [];
  const listener = (ev: Event) => {
    received.push((ev as CustomEvent<NocapCustomLinkDetail>).detail);
  };
  host.addEventListener('nocap:custom-link', listener);
  try {
    for (const href of [swarmUrl, convUrl, koreanFileUrl]) {
      const linkEl = renderMarkdownLink({ href, children: 'Click' }) as React.ReactElement<{
        href?: string;
        onClick?: (e: { preventDefault(): void; stopPropagation(): void }) => void;
      }>;
      expect(linkEl.type).toBe('a');
      expect(linkEl.props.href).toBe(href);
      let prevented = false;
      let stopped = false;
      linkEl.props.onClick?.({
        preventDefault() { prevented = true; },
        stopPropagation() { stopped = true; },
      });
      expect(prevented).toBe(true);
      expect(stopped).toBe(true);
    }

    const blockedEl = renderMarkdownLink({ href: 'javascript:alert(1)', children: 'Blocked' }) as React.ReactElement<{ href?: string }>;
    expect(blockedEl.type).toBe('span');
    expect(blockedEl.props.href).toBe(undefined);
  } finally {
    host.removeEventListener('nocap:custom-link', listener);
    if (prevWindow) Object.defineProperty(globalThis, 'window', prevWindow);
    else Reflect.deleteProperty(globalThis, 'window');
  }

  expect(received).toEqual([
    { kind: 'swarm', href: swarmUrl },
    { kind: 'conversation', id: convId, href: convUrl },
    { kind: 'file', href: koreanFileUrl },
  ]);
  expect(decodeFileUriPath(koreanFileUrl)).toBe('/Users/example/Documents/sample/샘플 폴더/src/main.rs');
  expect(decodeFileUriPath('file:///Users/test/a.rs#L10')).toBe('/Users/test/a.rs');
});

test('SwarmBoardModal renders overview groups, roster states, screenshots and board preview in English and Korean', () => {
  const snapshot: SwarmSnapshot = {
    available: true,
    swarm_id: 'swarm-123',
    title: 'Fallback Swarm Title',
    head: 4,
    plan: {
      goal: { title: 'Ship Native Swarm UI', line: 'Bridge sidecar:// links and render live roster + board.' },
      tasks: { 'coder-a': 'Backend swarm parser', 'coder-b': 'Frontend modal & Markdown links' },
      threads: [{ id: 'g1', title: 'Full-Stack Swarm Integration', goal: 'End-to-end swarm viewer', tasks: ['coder-a', 'coder-b'] }],
    },
    members: [
      {
        name: 'coordinator',
        conversation_id: 'conv-coord',
        role: 'coordinator',
        model: 'Gemini Neon (High)',
        state: 'waiting',
        killed: false,
        last_read_seq: 4,
      },
      {
        name: 'coder-b',
        conversation_id: 'conv-b',
        role: 'worker',
        model: 'Gemini Neon (High)',
        workspace_mode: 'share',
        state: 'working',
        killed: false,
        last_read_seq: 3,
        task: 'Frontend modal & Markdown links',
      },
    ],
    board: [
      { seq: 4, agent: 'coder-b', kind: 'status', text: 'Completed SwarmBoardModal UI', time: '2026-12-30T04:30:00Z', mentions: ['coordinator'] },
    ],
    screenshots: [
      { seq: 2, agent: 'coder-b', caption: 'Swarm modal screenshot', url: '/api/sessions/antigravity/conv-coord/swarm/screenshots/1.png' },
    ],
  };

  const enHtml = renderToStaticMarkup(
    <SwarmBoardModal
      sessionId="conv-coord"
      ko={false}
      initialSnapshot={snapshot}
      onClose={() => {}}
      onOpenConversation={() => {}}
      onOpenInNativeApp={() => {}}
    />,
  );
  for (const text of [
    'Ship Native Swarm UI',
    'Bridge sidecar:// links and render live roster + board.',
    '2 members',
    '1 working',
    '#4 messages',
    'Full-Stack Swarm Integration',
    '@coder-b',
    'Waiting',
    'Working',
    'read #3 / #4',
    'View Chat',
    'Open in Antigravity',
    'Swarm modal screenshot',
    'Completed SwarmBoardModal UI',
    'View full board -&gt;',
  ]) {
    expect(enHtml).toContain(text);
  }

  const koHtml = renderToStaticMarkup(
    <SwarmBoardModal
      sessionId="conv-coord"
      ko
      initialSnapshot={snapshot}
      onClose={() => {}}
      onOpenConversation={() => {}}
      onOpenInNativeApp={() => {}}
    />,
  );
  for (const text of ['팀원 2명', '작업 중 1', '개요', '메시지 보드', '팀원 상태', '대기', '작업 중', '대화 열기', '원본 앱에서 열기']) {
    expect(koHtml).toContain(text);
  }
});

test('Mac screenshots use the local preview loader, attachments and external URLs stay separate', () => {
  for (const path of ['/tmp/nocap-input-preview.png', 'file:///Users/me/화면%20보기.JPG', '/private/tmp/image.webp']) {
    expect(isLocalPreview(path)).toBe(true);
    const html = renderToStaticMarkup(<MarkdownContent text={`![화면](${path})`} ko/>);
    expect(html).toContain('aria-busy="true"');
    expect(html).not.toContain('<img');
  }
  for (const path of ['/api/harness/attachments/a.png', 'https://x.dev/a.png', '//x.dev/a.png', 'file://host/a.png', '/tmp/a.svg'])
    expect(isLocalPreview(path)).toBe(false);
  const other = renderToStaticMarkup(<MarkdownContent text="![a](/api/harness/attachments/a.png) ![b](https://example.com/b.png)" ko/>);
  expect(other).toContain('src="/api/harness/attachments/a.png"');
  expect(other).toContain('외부 이미지 불러오기');
});
