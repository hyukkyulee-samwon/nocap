import { chatBotSeed } from './components/bots/chatBot';
import { formFromSeed } from './components/bots/BotEditorModal';
const moduleName: string = 'bun:test';
const { test, expect } = await import(moduleName);

test('new chat automation only seeds a reviewed user instruction, never outputs or local commands', () => {
  const seed = chatBotSeed([
    { role: 'user', text: 'first' }, { role: 'user', text: '[Attached image: /private.png]\nweekly\nstatus' },
    { role: 'user', text: 'You are taking over this chat from another assistant. earlier private chat' },
    { role: 'assistant', text: 'response' }, { role: 'user', kind: 'tool_call', text: 'tool' },
    { role: 'user', text: 'child', parent_tool_use_id: 'parent' },
    { role: 'user', text: 'hidden', id: 'local:123' }, { role: 'user', text: '  /rename example' },
  ], 'claude', '/work/demo/', true);
  const form = { ...formFromSeed(seed, true), ...seed.draft };
  expect(seed.fromChat).toBe(true);
  expect(form.prompt).toBe('weekly\nstatus');
  expect(form.cwd).toBe('/work/demo/');
  expect(form.name).toBe('demo · 자동화');
  expect(form.providerRoute).toBe('claude');
  expect(form.enabled).toBe(false);
  expect(form.schedTab).toBe('manual_only');
  expect(form.permissionMode).toBe('read_only');
  expect(form.accountId).toBe('');
  expect(form.model).toBe('');
});

test('a chat without instructions or a folder starts with empty required fields', () => {
  const seed = chatBotSeed([{role: 'assistant', text: 'private'}], 'codex', undefined, false);
  expect(seed.draft?.prompt).toBe('');
  expect(seed.defaultCwd).toBe('');
  expect(JSON.stringify(seed)).not.toContain('private');
});

test('a prompt beginning with a project path supersedes the previous task', () => {
  const path = '/Users/example/프로젝트 작업 상태 확인';
  const seed = chatBotSeed([{ role: 'user', text: 'older' }, { role: 'user', text: path },
    { role: 'user', text: '/rename title' }], 'codex', '/work', true);
  expect(seed.draft?.prompt).toBe(path);
});

test('a prefilled chat bot opens clean and Undo preserves the original discard baseline', async () => {
  const { botDraftSnapshot, restoreBotDraft } = await import('./components/bots/BotEditorModal');
  for (const ko of [true, false]) {
    const seed = chatBotSeed([{ role: 'user', text: 'Check the latest notes' }], 'codex', '/work/demo', ko);
    const baseline = formFromSeed(seed, ko);
    const shown = { ...baseline, ...seed.draft };
    expect(baseline).toEqual(shown);
    expect(botDraftSnapshot(seed, shown, baseline, false)).toBeNull();
    const edited = { ...shown, prompt: 'Check the latest notes every morning' };
    const saved = botDraftSnapshot(seed, edited, baseline, false)!;
    const restored = restoreBotDraft(saved, []);
    const original = formFromSeed(restored, !ko);
    expect(original).toEqual(baseline);
    expect(botDraftSnapshot(restored, { ...original, ...restored.draft }, original, false)?.form).toEqual(edited);
    expect(botDraftSnapshot(restored, shown, original, false)).toBeNull();
    expect(botDraftSnapshot(seed, { ...shown, enabled: true }, baseline, false)).not.toBeNull();
  }
});
