import type { RelayPreviewRequest } from './api';
import type { RelayPreview, RelaySection } from './types';
import { mergeRelayDraft, relayDraftForSource } from './components/studio/RelayHandoffModal';

interface BunMatchers { toBe(expected: unknown): void; toEqual(expected: unknown): void; }
interface BunTestApi { test(name: string, fn: () => void): void; expect(actual: unknown): BunMatchers; }
const bunTestModuleId: string = 'bun:test';
const { expect, test } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

const section = (id: string, included: boolean): RelaySection => ({ id, included, kind: id, title: id, content: '' });
const source: RelayPreviewRequest = { source_provider: 'codex', source_thread_id: 'thread' };
const preview: RelayPreview = {
  ...source, source_provider: 'codex', source_label: '', changed_files: [], reason: '', total_redactions: 0,
  recommended_target: 'claude', target_candidates: ['claude', 'antigravity'], preserve_remote_shared: false,
  preview_id: 'old', suggested_prompt: 'original', sections: [section('plan', true), section('diff', false), section('checks', true)],
};
const edited = { ...mergeRelayDraft(undefined, source, preview), target: 'antigravity' as const, included: ['diff', 'checks'], prompt: '수정한 내용', isolate: true };
const fresh = {
  ...preview, preview_id: 'fresh', suggested_prompt: 'updated',
  sections: [section('diff', false), section('plan', true), section('excerpts', true), section('objective', false)],
};

test('refresh uses the new preview and preserves edits by section ID, defaulting only new sections', () => {
  const next = mergeRelayDraft(edited, { ...source }, fresh);
  expect(next).toEqual({ ...edited, preview: fresh, included: ['diff', 'excerpts'] });
  expect(edited.included).toEqual(['diff', 'checks']);
});

test('refresh respects an emptied prompt, removed targets and previously unchecked sections', () => {
  const next = mergeRelayDraft({ ...edited, prompt: '', included: [] }, source, { ...fresh, target_candidates: ['claude'] });
  expect(next.prompt).toBe('');
  expect(next.target).toBe('claude');
  expect(next.included).toEqual(['excerpts']);
  expect(mergeRelayDraft(next, source, { ...fresh, target_candidates: [] }).target).toBe(undefined);
});

test('a failed preview can retry with the same draft until a different source is requested', () => {
  const retry = relayDraftForSource(edited, { ...source, target_provider: 'claude' });
  expect(retry).toBe(edited);
  expect(mergeRelayDraft(retry, source, fresh).prompt).toBe(edited.prompt);
  const switched = relayDraftForSource(retry, { ...source, source_thread_id: 'other' });
  expect(switched).toBe(undefined);
  expect(mergeRelayDraft(switched, source, fresh).prompt).toBe(fresh.suggested_prompt);
});

test('a different thread or archive starts with its own defaults and requested target', () => {
  const archive: RelayPreviewRequest = { source_provider: 'codex', source_session_id: 'archive' };
  for (const [from, to] of [
    [source, { ...source, source_thread_id: 'other' }],
    [source, archive],
    [archive, { ...archive, source_session_id: 'other' }],
    [archive, { ...archive, source_provider: 'claude' }],
  ] as const) {
    const next = mergeRelayDraft({ ...edited, source: from }, to, fresh);
    expect(next).toEqual({ source: to, preview: fresh, included: ['plan', 'excerpts'], target: 'claude', prompt: 'updated', isolate: false });
  }
  expect(mergeRelayDraft(undefined, { ...source, target_provider: 'antigravity' }, fresh).target).toBe('antigravity');
});
