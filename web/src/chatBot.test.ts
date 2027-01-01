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
