import { claudeOnlyChat, imagePrice } from './components/ApiStudioView';
import { commandOptions } from './components/studio/ComposerExtras';
import { apiCreditSettings, defaultSettingsFor } from './components/studio/ProviderControlsBar';
import { LEVELS, pairingLevelDescription } from './components/studio/RemotePairingModal';
import type { ProviderKind, SlashCommandInfo } from './types';

interface BunTestApi {
  test(name: string, fn: () => void): void;
  expect(actual: unknown): { toEqual(expected: unknown): void };
}
const bunTestModuleId: string = 'bun:test';
const { test, expect } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

test('chat and approval pairing both disclose account and bot controls', () => {
  expect(LEVELS.chat).toEqual(['채팅 + 기본 조작', 'Chat + basic controls']);
  for (const level of ['chat', 'approve'] as const) {
    const ko = pairingLevelDescription(level, 'ko'), en = pairingLevelDescription(level, 'en');
    expect(ko.includes('계정 전환') && ko.includes('봇 일시정지')).toEqual(true);
    expect(en.includes('switch accounts') && en.includes('pause bots')).toEqual(true);
    expect(ko.includes('Mac에서만')).toEqual(level === 'chat');
    expect(en.includes('stay on the Mac')).toEqual(level === 'chat');
  }
});

test('web built-ins own their argument hints, including absent ones', () => {
  const hints = (provider: ProviderKind, commands: SlashCommandInfo[]) => {
    const options = commandOptions(provider, undefined, commands, false, false);
    return commands.map(c => options.find(o => o.text === '/' + c.name)!.hint);
  };
  const builtin = { source: 'builtin', trigger: '/' } as const;
  expect(hints('claude', [
    { ...builtin, name: 'fork', description: 'Copy this conversation into a new background session', argument_hint: '[prompt]', execution: 'local' },
    { ...builtin, name: 'btw', description: 'Ask a side question without interrupting Claude', argument_hint: '[question]', execution: 'side' },
  ])).toEqual([undefined, '[question]']);
  expect(hints('antigravity', [
    { ...builtin, name: 'copy', description: 'Copy the last planner response or /btw answer', argument_hint: '[n|btw]', execution: 'local' },
    { ...builtin, name: 'btw', description: 'Ask a side question without interrupting the current task', argument_hint: '[question]', execution: 'side' },
  ])).toEqual([undefined, '[question]']);
  expect(hints('codex', [
    { ...builtin, name: 'review', description: 'Review my current changes and find issues', argument_hint: '[target]', execution: 'rpc' },
    { source: 'project', trigger: '/', name: 'custom', description: 'Project command', argument_hint: '[target]' },
  ])).toEqual(['[instructions]', '[target]']);

  const agyOptions = commandOptions('antigravity', undefined, [
    { ...builtin, name: 'goal', description: 'Run until finished', execution: 'passthrough' },
    { ...builtin, name: 'live-acp-cmd', description: 'Advertised by agy acp', execution: 'passthrough' },
    { ...builtin, name: 'open', description: 'TUI only', execution: 'local' },
    { source: 'skill', trigger: '/', name: 'swarm', description: 'Coordinate swarm', execution: 'passthrough' },
  ], false, false);
  expect(agyOptions.some(o => o.text === '/live-acp-cmd' && o.group === 'builtin')).toEqual(true);
  expect(agyOptions.some(o => o.text === '/open')).toEqual(false);
  expect(agyOptions.filter(o => o.text === '/swarm').map(o => o.group)).toEqual(['skill']);
});

test('image price estimates apply the size multiplier before rounding to cents', () => {
  const qualities = ['low', 'medium', 'high'] as const;
  expect(qualities.map(q => imagePrice(q, '1024x1024'))).toEqual(['0.01', '0.04', '0.17']);
  for (const size of ['1536x1024', '1024x1536'] as const) {
    expect(qualities.map(q => imagePrice(q, size))).toEqual(['0.02', '0.06', '0.25']);
  }
});

test('web search is unavailable for Claude targets but available for mixed auto routing', () => {
  const ready = { claude: 1, codex: 1, antigravity: 0 };
  expect(claudeOnlyChat('provider:claude', '', 'claude', ready)).toEqual(true);
  expect(claudeOnlyChat('account', '', 'claude', ready)).toEqual(true);
  expect(claudeOnlyChat('auto', 'claude-sonnet-4-6', 'claude', ready)).toEqual(true);
  expect(claudeOnlyChat('auto', '', 'claude', { ...ready, codex: 0 })).toEqual(true);
  expect(claudeOnlyChat('auto', '', 'claude', ready)).toEqual(false);
  expect(claudeOnlyChat('provider:antigravity', '', 'antigravity', ready)).toEqual(false);
});

test('defaultSettingsFor defaults all three providers to full YOLO auto-allow while apiCreditSettings downgrades to safe API defaults', () => {
  expect(defaultSettingsFor('codex')).toEqual({
    provider: 'codex',
    approval_policy: 'never',
    sandbox_mode: 'danger-full-access',
  });
  expect(defaultSettingsFor('claude')).toEqual({
    provider: 'claude',
    permission_mode: 'bypassPermissions',
  });
  expect(defaultSettingsFor('antigravity')).toEqual({
    provider: 'antigravity',
    mode: 'auto',
  });

  expect(defaultSettingsFor('codex', 'gpt-5.4')).toEqual({
    provider: 'codex',
    approval_policy: 'never',
    sandbox_mode: 'danger-full-access',
    model: 'gpt-5.4',
  });
  expect(defaultSettingsFor('claude', 'sonnet')).toEqual({
    provider: 'claude',
    permission_mode: 'bypassPermissions',
    model: 'claude-sonnet-5-6',
  });
  expect(defaultSettingsFor('antigravity', 'gemini-2.5-pro')).toEqual({
    provider: 'antigravity',
    mode: 'auto',
    model: 'gemini-2.5-pro',
  });

  expect(apiCreditSettings(defaultSettingsFor('codex'), 'credit-1')).toEqual({
    provider: 'codex',
    approval_policy: 'on-request',
    sandbox_mode: 'workspace-write',
    api_credit_account_id: 'credit-1',
  });
  expect(apiCreditSettings(defaultSettingsFor('claude'), 'credit-1')).toEqual({
    provider: 'claude',
    permission_mode: 'default',
    api_credit_account_id: 'credit-1',
  });
  expect(apiCreditSettings({ provider: 'claude', permission_mode: 'plan' }, 'credit-1')).toEqual({
    provider: 'claude',
    permission_mode: 'plan',
    api_credit_account_id: 'credit-1',
  });
  expect(apiCreditSettings(defaultSettingsFor('antigravity'), 'credit-1')).toEqual({
    provider: 'antigravity',
    mode: 'default',
    api_credit_account_id: 'credit-1',
  });
});
