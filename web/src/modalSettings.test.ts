import { createElement, type ComponentProps } from 'react';
import * as React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { api } from './api';
import { displayBuild, normalizeUpdateStatus } from './buildVersion';
import RecapModal, { currentRecap, recapKeyDown, recapPreview, recapSaveFolder, sharedRecapPayload } from './components/RecapModal';
import SetupGuideModal, { automationPill, demoSettingsActionAllowed, handleSettingsTestAlert, notificationSettings, settingsDisabled, switchMode, telegramPairingWarning, updateCheckFailed, updateControls, updateVersionLabel } from './components/SetupGuideModal';
import VaultModal, { finishVaultSearch, recentVaultSessions, shouldBootstrapVault, syncVaultOnce, vaultMarkdown, vaultSearchRequest } from './components/VaultModal';
import type { RecapResponse, VaultSessionRecord, VaultSyncResult } from './types';

interface BunMatchers {
  toBe(expected: unknown): void;
  toEqual(expected: unknown): void;
  not: BunMatchers;
}
interface BunTestApi {
  spyOn(target: object, name: string): { mockImplementation(fn: (initial: unknown) => unknown): { mockRestore(): void } };
  describe(name: string, fn: () => void): void;
  test(name: string, fn: () => void | Promise<void>): void;
  expect(actual: unknown): BunMatchers;
}
const bunTestModuleId: string = 'bun:test';
const { describe, expect, test, spyOn } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

const modal = { open: true, lang: 'en' as const, onClose: () => {} };
const buttons = (html: string) => html.match(/<button\b[^>]*>[\s\S]*?<\/button>/g) ?? [];
const disabled = (button: string) => button.includes(' disabled=""');
const buttonText = (button: string) => button.replace(/<[^>]+>/g, '');

describe('Vault', () => {
  test('recent chats cap the combined list after filtering by provider', () => {
    const newest = Array.from({ length: 20 }, (_, id) => ({ id, provider: 'codex' }));
    const older = { id: 20, provider: 'claude' };
    const sessions = [...newest, older];
    expect(recentVaultSessions(sessions, 'all')).toEqual(newest);
    expect(recentVaultSessions(sessions, 'claude')).toEqual([older]);
    expect(recentVaultSessions(sessions, 'antigravity')).toEqual([]);
  });

  test('provider changes keep the submitted search and server limit, with a fresh identity even on return', () => {
    const first = vaultSearchRequest('  news  ', 'all')!;
    const next = vaultSearchRequest(first.q, 'claude')!;
    expect(next).toEqual({ q: 'news', provider: 'claude', limit: 40 });
    const back = vaultSearchRequest(next.q, 'all');
    expect(back).toEqual(first);
    expect(back).not.toBe(first);
    expect(vaultSearchRequest('  ', 'codex')).toBe(null);
  });

  test('late hits and errors cannot end a newer search, replace filtered totals, or undo Clear', () => {
    const all = vaultSearchRequest('news', 'all')!;
    const filtered = vaultSearchRequest(all.q, 'codex')!;
    const answer = { query: 'news', total_hits: 56, searched_months: 3, search_ms: 9, hits: [] };
    expect(finishVaultSearch(filtered, all, answer)).toBe(filtered);
    const complete = finishVaultSearch(filtered, filtered, answer);
    expect(complete?.result?.total_hits).toBe(56);
    expect(finishVaultSearch(complete, all, 'timeout')).toBe(complete);
    expect(finishVaultSearch(null, filtered, answer)).toBe(null);
    expect(finishVaultSearch(filtered, filtered, 'timeout')?.error).toBe('timeout');
  });

  test('resubmitting a cleared search after enabling redaction cannot reuse unmasked hits', async () => {
    const original = globalThis.fetch;
    let finish!: (response: Response) => void;
    const pending = new Promise<Response>(resolve => { finish = resolve; });
    let searches = 0;
    try {
      globalThis.fetch = async (_, init) => {
        if (init?.method === 'PATCH') return Response.json({ redact_secrets: true });
        return ++searches === 1 ? pending : Response.json({ hits: [{ snippet: 'masked' }] });
      };
      const search = () => api.searchVault('configuration', 'all', 40);
      const before = search();
      await api.updateVaultSettings({ redact_secrets: true });
      const after = search();
      finish(Response.json({ hits: [{ snippet: 'unmasked' }] }));
      expect((await before).hits[0].snippet).toBe('unmasked');
      expect((await after).hits[0].snippet).toBe('masked');
    } finally {
      globalThis.fetch = original;
    }
  });

  test('reopening a slow Vault session after enabling redaction reads the masked transcript', async () => {
    const original = globalThis.fetch;
    let finish!: (response: Response) => void;
    const pending = new Promise<Response>(resolve => { finish = resolve; });
    let reads = 0;
    try {
      globalThis.fetch = async (_, init) => {
        if (init?.method === 'PATCH') return Response.json({ redact_secrets: true });
        return ++reads === 1 ? pending : Response.json({ turns: [{ text: 'masked' }] });
      };
      const before = api.getVaultSession('codex:slow');
      await api.updateVaultSettings({ redact_secrets: true });
      const after = api.getVaultSession('codex:slow');
      finish(Response.json({ turns: [{ text: 'unmasked' }] }));
      await before;
      expect((await after).turns[0].text).toBe('masked');
    } finally {
      globalThis.fetch = original;
    }
  });

  test('private Vault masks recent chats, search hits and opened records in both languages and hides paths on both tabs', () => {
    const dir = '/Users/example/private';
    const session: VaultSessionRecord = {
      v: 1, session_key: 'codex:1', provider: 'codex', month: '2026-11', started_at: 'start', ended_at: 'end',
      project: 'alpha', models: ['demo'], user_turns: 1, assistant_turns: 1, tool_calls: 0,
      turns: [{ ts: 'start', role: 'user', text: 'Original conversation 본문' }, { ts: 'end', role: 'assistant', model: 'demo', text: '비공개 답변 예시' }],
    };
    const status = {
      vault_dir: dir, total_sessions: 2, total_user_turns: 1, total_assistant_turns: 1, total_redactions: 0,
      providers: [], months: [{ month: '2026-11', sessions: 2, user_turns: 1, assistant_turns: 1 }],
      recent_sessions: [{ ...session, first_prompt: 'Secret title' }, { ...session, session_key: 'private-key', first_prompt: '' }],
    };
    const search = { result: { query: 'Secret title', total_hits: 1, hits: [{ ...session, snippet: 'Secret snippet' }] } };
    function render(view: string, privacy: boolean, lang: 'en' | 'ko') {
      // Seed the modal's state after the status, search or record request has finished.
      const state = [status, false, false, false, null, null, null, view === 'months' ? 'months' : 'browse',
        '', 'all', view === 'search' ? search : null, view === 'reader' ? session : null];
      const hook = spyOn(React, 'useState').mockImplementation(initial => [state.length ? state.shift() : initial, () => {}]);
      try { return renderToStaticMarkup(createElement(VaultModal, { ...modal, lang, privacy })); }
      finally { hook.mockRestore(); }
    }
    for (const lang of ['en', 'ko'] as const) {
      for (const [view, marker] of Object.entries({ recent: 'Secret title', search: 'Secret snippet', reader: 'Original conversation', months: '2026-11.jsonl.zst' })) {
        const hidden = render(view, true, lang), visible = render(view, false, lang);
        expect(visible.includes(marker) && visible.includes(dir)).toBe(true);
        expect(/Secret title|private-key|Secret snippet|Original conversation|비공개 답변 예시|alpha|\/Users\/example/.test(hidden)).toBe(false);
        if (view === 'months') expect(hidden.includes(marker)).toBe(true);
        else {
          expect(hidden.includes(lang === 'ko' ? 'Codex 대화' : 'Codex chat')).toBe(true);
          expect(hidden.includes(lang === 'ko' ? '워크스페이스' : 'workspace')).toBe(true);
          expect(visible.includes('alpha')).toBe(true);
        }
      }
    }
    expect(vaultMarkdown(session)).toBe('# Codex Session (start)\nProject: alpha\nModels: demo\n### User · start\n\nOriginal conversation 본문\n\n### Assistant (demo) · end\n\n비공개 답변 예시\n');
  });

  test('an empty vault starts a sync only when enabled and not already bootstrapped or syncing', () => {
    const empty = { total_sessions: 0, last_sync_at: null, auto_sync: true };
    expect(shouldBootstrapVault({ ...empty, auto_sync: false }, false, false)).toBe(false);
    expect(shouldBootstrapVault(empty, false, false)).toBe(true);
    expect(shouldBootstrapVault(empty, true, false)).toBe(false);
    expect(shouldBootstrapVault(empty, false, true)).toBe(false);
    expect(shouldBootstrapVault({ ...empty, total_sessions: 1 }, false, false)).toBe(false);
    expect(shouldBootstrapVault({ ...empty, last_sync_at: '2026-12-25' }, false, false)).toBe(false);
  });

  test('reopening follows one pending sync, permits close, and releases the job after success or failure', async () => {
    let calls = 0;
    const result = { new_sessions: 1 } as VaultSyncResult;
    const start = async () => { calls++; return result; };
    const first = syncVaultOnce(start);
    const html = renderToStaticMarkup(createElement(VaultModal, { ...modal, privacy: true }));
    expect(html.includes('Syncing vault')).toBe(true);
    expect(buttons(html).filter(disabled).map(buttonText)).toEqual(['Syncing...']);
    expect(buttons(html).some(b => b.includes('aria-label="Close"') && !disabled(b))).toBe(true);
    expect(syncVaultOnce(start)).toBe(first);
    expect(await first).toBe(result);
    expect(calls).toBe(1);
    const error = new Error('sync');
    expect(await syncVaultOnce(async () => { throw error; }).catch(e => e)).toBe(error);
    expect(await syncVaultOnce(start)).toBe(result);
    expect(calls).toBe(2);
  });
});

describe('Recap', () => {
  test('the open dialog can take focus before the preview loads', () => {
    const html = renderToStaticMarkup(createElement(RecapModal, { ...modal, privacy: false }));
    const dialog = html.match(/<div\b[^>]*aria-modal="true"[^>]*>/)?.[0];
    expect(dialog?.includes('tabindex="-1"')).toBe(true);
  });

  test('a ready Recap routes the first arrow from the dialog to the preview exactly once', () => {
    const moves: number[] = [];
    function press(key: string, ready = true, metaKey = false) {
      let handled = false;
      recapKeyDown({ key, metaKey, preventDefault: () => { handled = true; } } as React.KeyboardEvent<HTMLElement>,
        ready ? delta => moves.push(delta) : undefined);
      return handled;
    }
    expect(press('ArrowRight', false)).toBe(false);
    expect(press('ArrowRight')).toBe(true);
    expect(press('ArrowLeft')).toBe(true);
    expect(press('ArrowLeft', true, true)).toBe(false);
    expect(press('Escape')).toBe(false);
    expect(moves).toEqual([1, -1]);
  });

  test('private Recap masks cards and inspection while preserving the selected share content', () => {
    const scan = { sessions: 3, quote: 'Secret title', shortest: 'alpha', say: 'phrase', words: [['private', 3]], anger_words: [['word', 1]] } as RecapResponse['payload'];
    const shared = sharedRecapPayload(scan, true, true);
    expect(recapPreview(shared, true)).toEqual({ sessions: 3, words: [], anger_words: [] });
    expect(shared).toEqual(scan);
    expect(recapPreview(shared, false)).toEqual(scan);
    expect(scan.quote).toBe('Secret title');
    const html = renderToStaticMarkup(createElement(RecapModal, { ...modal, privacy: true }));
    const toggle = html.match(/<input[^>]*type="checkbox"[^>]*>/)?.[0] ?? '';
    expect(!disabled(toggle) && toggle.includes('checked')).toBe(true);
  });

  test('separate seconds and ranges get distinct local Downloads folders', () => {
    const now = new Date(2026, 0, 2, 3, 4, 5);
    const names = [recapSaveFolder('year', now), recapSaveFolder('year', new Date(+now + 1000)), recapSaveFolder('30d', now)];
    expect(names).toEqual(['nocap-recap-year-2026-01-02-030405', 'nocap-recap-year-2026-01-02-030406', 'nocap-recap-30d-2026-01-02-030405']);
    for (const name of names) expect(/^[A-Za-z0-9_-]{1,80}$/.test(name)).toBe(true);
  });

  test('sharing switches independently remove both messages and both amounts without changing the scan', () => {
    const stats = { range: 'year', messages: 5, words: [['hello', 2]] } as RecapResponse['payload'];
    const quotes = { quote: 'Try again', shortest: 'Hi' }, money = { sub_usd: 20, api_usd: 80 };
    const payload = { ...stats, ...quotes, ...money };
    expect(sharedRecapPayload(payload, false, false)).toEqual(stats);
    expect(sharedRecapPayload(payload, true, false)).toEqual({ ...stats, ...quotes });
    expect(sharedRecapPayload(payload, false, true)).toEqual({ ...stats, ...money });
    expect(sharedRecapPayload(payload, true, true)).toEqual({ ...stats, ...quotes, ...money });
  });

  test('no cards or share data during a scan, after failure, or for another period', () => {
    const year = { payload: { range: 'year' } } as RecapResponse;
    expect(currentRecap(year, 'year', true)).toBe(null);
    expect(currentRecap(year, '30d', false)).toBe(null);
    expect(currentRecap(null, '30d', false)).toBe(null);
    expect(currentRecap(year, 'year', false)).toBe(year);
    const html = renderToStaticMarkup(createElement(RecapModal, { ...modal, privacy: false }));
    expect(html.includes('Scanning all local AI logs')).toBe(true);
    expect(html.includes('visibility:hidden')).toBe(true);
    expect(buttons(html).filter(disabled).map(buttonText)).toEqual(['Copy GitHub Pages Share Link', 'Save All 9:16 PNG Cards']);
  });
});

describe('Settings', () => {
  const status = { prefs: { auto_check: true, auto_install_releases: true }, repo_dir: null, updating: false };

  test('Update stays locked during the initial request, install and restart, then unlocks when idle', () => {
    expect(updateControls(status, { applyUpdate: true }, false)).toEqual({ installing: true, locked: true, autoInstallBlocked: null });
    expect(updateControls({ ...status, updating: true }, {}, false).locked).toBe(true);
    expect(updateControls(status, {}, true).locked).toBe(true);
    expect(updateControls(status, { updatePrefs: true }, false).locked).toBe(true);
    expect(updateControls(status, { applyUpdate: false }, false).locked).toBe(false);
  });

  test('automatic installation requires background checks and no local source repository', () => {
    expect(updateControls({ ...status, repo_dir: '/repo' }, {}, false).autoInstallBlocked).toBe('repo');
    const paused = { ...status, prefs: { ...status.prefs, auto_check: false } };
    expect(updateControls(paused, {}, false).autoInstallBlocked).toBe('checks');
    expect(paused.prefs.auto_install_releases).toBe(true);
  });

  test('missing notification settings use defaults while saved empty milestones and disabled rules survive', () => {
    const fallback = notificationSettings(null, false);
    expect(fallback.enabled).toBe(false);
    expect(fallback.reset_countdown_minutes).toEqual([60, 30, 15, 5, 1, 0]);
    const saved = { ...fallback, reset_countdown_minutes: [], session_done: false, perk_credit_expiry: false };
    expect(notificationSettings(saved, true)).toEqual(saved);
  });

  test('only an expired Telegram link offers a replacement', () => {
    expect(telegramPairingWarning(null, false)).toBe(null);
    expect(telegramPairingWarning({ pairing_expired: false }, true)).toBe(null);
    const expired = { pairing_expired: true };
    expect(telegramPairingWarning(expired, true)).toEqual({ pill: '링크 만료', message: '연결 링크가 만료되었습니다.', action: '새 링크 만들기' });
    expect(telegramPairingWarning(expired, false)).toEqual({ pill: 'Link expired', message: 'The link has expired.', action: 'Create a new link' });
  });

  test('5h and auto-redeem need at least one provider to run', () => {
    const redeem = { enabled: true, claude: false, codex: false, lead_minutes: 5 };
    expect(automationPill(redeem, 'Auto', false)).toEqual([false, 'Auto', 'Manual · Select providers']);
    expect(automationPill({ ...redeem, enabled: false }, 'Auto', true)[2]).toBe('수동만');
    const timer = { enabled: true, claude: false, codex: false, antigravity: true, active_start_hour: 8, active_end_hour: 21 };
    expect(automationPill(timer, 'Auto', false)[0]).toBe(true);
    expect(automationPill({ ...timer, antigravity: false }, 'Auto', false)[0]).toBe(false);
  });

  function settingsHtml(overrides: Partial<ComponentProps<typeof SetupGuideModal>> = {}) {
    const noop = () => {}, save = async () => {};
    const props: ComponentProps<typeof SetupGuideModal> = {
      ...modal, dark: false, privacy: false, menuBarMode: 'overall', syncIntervalMins: 10, serviceStatus: [],
      notifications: null, autoFailover: null, updateStatus: null,
      autoRedeemBanked: { enabled: false, lead_minutes: 3, claude: true, codex: true },
      autoStart5h: { enabled: true, claude: true, codex: true, antigravity: true, active_start_hour: 8, active_end_hour: 21 },
      onUpdateStatusChange: noop, onChangeLang: noop, onToggleDark: noop, onTogglePrivacy: noop,
      onChangeMenuBarMode: save, onChangeSyncInterval: save, onUpdateNotifications: save,
      onUpdateAutoStart5h: save, onUpdateAutoRedeemBanked: save, onUpdateAutoFailover: save,
      onDiscover: save, onOpenAddAccount: noop, onStatusUpdated: noop, onToast: noop,
    };
    return renderToStaticMarkup(createElement(SetupGuideModal, { ...props, ...overrides }));
  }

  const manual = { enabled: false, codex: false, claude: false, antigravity: false, threshold_percent: 1 };
  const automatic = { ...manual, enabled: true, codex: true, claude: true };
  const pressed = (button: string) => button.includes('aria-pressed="true"');

  test('mode changes send only the master switch and any first-time provider choices', () => {
    const few = { codex: 0, claude: 1, antigravity: 0 };
    expect(switchMode(manual, true, { codex: 3, claude: 2, antigravity: 1 })).toEqual({ enabled: true, codex: true, claude: true });
    expect(switchMode(manual, true, few)).toEqual({ enabled: true, codex: true, claude: true, antigravity: true });
    expect(switchMode(automatic, false, few)).toEqual({ enabled: false });
    expect(switchMode({ ...automatic, enabled: false, threshold_percent: 0 }, true, few)).toEqual({ enabled: true });
  });

  test('disabled active and quota-only cards do not count as switchable logins', () => {
    const html = settingsHtml({ autoFailover: automatic, accounts: [
      { provider: 'codex', enabled: false, is_active_local: true, has_credentials: true },
      { provider: 'codex', enabled: true, has_credentials: true }, { provider: 'codex', enabled: true, has_credentials: false },
    ] });
    expect(html.includes('Codex (1 account)')).toBe(true);
    expect(html.includes('two enabled accounts')).toBe(true);
    expect(html.includes('Enable the current login')).toBe(true);
  });

  test('account switching comes first, defaults to manual and offers five thresholds only in automatic mode', () => {
    for (const lang of ['ko', 'en'] as const) {
      const ko = lang === 'ko', title = ko ? '계정 자동 전환' : 'Automatic account switching';
      const label = ko ? '전환 시점' : 'Switch at';
      const off = settingsHtml({ lang, autoFailover: manual });
      expect(off.includes(`aria-label="${title}"`)).toBe(true);
      expect(off.indexOf(title) < off.indexOf(ko ? '5시간 세션 타이머 자동 시동' : 'Auto-Start 5h Session Timer')).toBe(true);
      expect(off.includes(label)).toBe(false);
      expect(off.includes(ko ? '서비스 · 활성화한 계정' : 'Services · enabled accounts')).toBe(false);
      expect(off.includes(ko ? '알림이 켜져 있고 여유가 있는 다른 계정' : 'With notifications on')).toBe(true);
      expect(off.includes('/switch')).toBe(true);
      expect(buttons(off).filter(pressed).map(buttonText).includes(ko ? '수동 (기본값)' : 'Manual (default)')).toBe(true);
      const on = settingsHtml({ lang, autoFailover: automatic, accounts: [
        { provider: 'codex', enabled: true, has_credentials: true }, { provider: 'codex', enabled: false, has_credentials: true },
        { provider: 'claude', enabled: true, has_credentials: true }, { provider: 'claude', enabled: true, has_credentials: true },
      ] });
      expect(on.includes(label)).toBe(true);
      const options = buttons(on).filter(b => /^\d+%$/.test(buttonText(b)));
      expect(options.map(buttonText)).toEqual(['0%', '1%', '3%', '5%', '10%']);
      expect(options.filter(pressed).map(buttonText)).toEqual(['1%']);
      expect(options.some(disabled)).toBe(false);
      expect(on.includes(ko ? 'Codex (계정 1개)' : 'Codex (1 account)')).toBe(true);
      expect(on.includes(ko ? 'Antigravity (계정 0개)' : 'Antigravity (0 accounts)')).toBe(true);
      expect(on.includes(ko ? '계정이 2개' : 'two enabled accounts')).toBe(false);
      expect(on.includes('/switch')).toBe(false);
      expect(on.includes(ko ? '사용량 기준' : 'Usage left')).toBe(true);
      expect(on.includes(ko ? '현재 로그인한 계정' : 'Could not match the current login')).toBe(true);
      expect(on.includes(ko ? '1% 이하에서' : 'At 1% or less')).toBe(true);
      expect(on.includes(ko ? '다음 메시지' : 'next message')).toBe(true);
      const zero = settingsHtml({ lang, autoFailover: { ...automatic, threshold_percent: 0 } });
      expect(zero.includes(ko ? 'CLI가 한도에 도달' : 'the CLI says a limit is reached')).toBe(true);
      expect(zero.includes(ko ? '마지막 요청' : 'last request')).toBe(true);
      expect(buttons(zero).filter(pressed).map(buttonText).includes('0%')).toBe(true);
    }
  });

  test('an older server shows a fixed 1% while leaving service selection available', () => {
    const html = settingsHtml({ autoFailover: { enabled: true, codex: true, claude: false, antigravity: false } });
    const thresholds = buttons(html).filter(b => /^\d+%$/.test(buttonText(b)));
    expect(thresholds.filter(pressed).map(buttonText)).toEqual(['1%']);
    expect(thresholds.every(disabled)).toBe(true);
    expect(html.includes('Update nocap')).toBe(true);
    expect(buttons(html).some(b => buttonText(b).startsWith('Codex') && pressed(b) && !disabled(b))).toBe(true);
  });

  test('last automatic result stays useful in manual and private modes without exposing labels or errors', () => {
    const event = { timestamp: '2026-12-27T12:00:00Z', provider: 'codex' as const, outcome: 'switched',
      from_label: 'Work Secret', to_label: 'Home Secret', reason: 'auto_failover' };
    for (const lang of ['ko', 'en'] as const) {
      const render = (outcome: string, privacy: boolean) => settingsHtml({ lang, privacy, autoFailover: manual,
        lastAutoSwitch: { ...event, outcome, reason: outcome === 'failed' ? 'auto_failover: Secret' : event.reason } });
      expect(render('switched', false).includes('Work Secret → Home Secret')).toBe(true);
      for (const [outcome, ko, en] of [['switched', '계정 전환 완료', 'Switched accounts'], ['skipped', '건너뛰', 'Switch skipped'], ['failed', '전환 실패', 'Switch failed']]) {
        const html = render(outcome, true);
        expect(html.includes(event.timestamp) && html.includes(lang === 'ko' ? ko : en)).toBe(true);
        expect(html.includes('Secret')).toBe(false);
      }
      expect(render('failed', false).includes('Secret')).toBe(false);
      const noSpare = settingsHtml({ lang, autoFailover: manual, lastAutoSwitch: { ...event, outcome: 'skipped', reason: 'auto_failover: no_backup' } });
      expect(noSpare.includes(lang === 'ko' ? '충분히 남은' : 'No spare account')).toBe(true);
    }
  });

  test('update notices name the available commit even when the latest release is known', () => {
    const versions = { latest_version: '1.9.32', latest_commit: 'abcdef1' };
    expect(updateVersionLabel({ ...versions, update_kind: 'commit' })).toBe('abcdef1');
    expect(updateVersionLabel({ ...versions, update_kind: 'release' })).toBe('v1.9.32');
  });

  const failed = { ...status, current_version: '1', current_commit: 'a', latest_version: null, latest_commit: null,
    update_available: false, update_kind: null, release_notes: null, release_url: null, download_url: null,
    install_mode: 'app_bundle' as const, can_self_update: true, progress: null, last_error: 'offline', checked_at: null };

  test('the beta label follows the local build even while a previous server is running', () => {
    const version = '1.9.35-beta.1';
    expect(displayBuild('1.9.34', version)).toEqual({ version, beta: true, mismatch: true });
    expect(displayBuild(undefined, version).beta).toBe(true);
    expect(displayBuild(version, version).mismatch).toBe(false);
    expect(displayBuild('1.9.35+test-beta.1', '').beta).toBe(false);
    expect(displayBuild('1.9.35-rc.1', '').beta).toBe(false);
    expect(displayBuild('0.0.20', '').beta).toBe(true);
    expect(displayBuild('1.0.0', '').beta).toBe(false);
    const updateStatus = { ...failed, current_version: version };
    expect(settingsHtml({ updateStatus, lang: 'ko' }).includes(`베타 · v${version}`)).toBe(true);
    expect(settingsHtml({ updateStatus, lang: 'en' }).includes(`Beta · v${version}`)).toBe(true);
    expect(settingsHtml({ updateStatus: failed, lang: 'en' }).includes('Beta · ')).toBe(false);
  });

  test('packaged apps ignore commit offers from old servers but retain release and source updates', () => {
    const legacy = { ...failed, current_version: '1.9.34', last_error: null, update_available: true,
      update_kind: 'commit' as const, latest_commit: 'abcdef1' };
    const normalized = normalizeUpdateStatus(legacy);
    expect(normalized).toEqual({ ...legacy, update_available: false, update_kind: null });
    expect(displayBuild(normalized.current_version, '1.9.35-beta.1').mismatch).toBe(true);
    expect(settingsHtml({ updateStatus: normalized, lang: 'en' }).includes('Update available')).toBe(false);
    expect(legacy.update_available).toBe(true);
    const release = { ...legacy, update_kind: 'release' as const, latest_version: '1.9.36' };
    expect(normalizeUpdateStatus(release)).toBe(release);
    for (const install_mode of ['git_repo', 'binary'] as const) {
      const source = { ...legacy, install_mode };
      expect(normalizeUpdateStatus(source)).toBe(source);
    }
  });

  test('a successful HTTP response containing a lookup error cannot claim the app is current', () => {
    expect(updateCheckFailed(failed)).toBe(true);
    expect(settingsHtml({ updateStatus: failed }).includes('Up to date')).toBe(false);
    const current = { ...failed, last_error: null };
    expect(updateCheckFailed(current)).toBe(false);
    expect(settingsHtml({ updateStatus: current }).includes('Up to date')).toBe(true);
    const available = { ...failed, update_available: true };
    expect(updateCheckFailed(available)).toBe(false);
    expect(settingsHtml({ updateStatus: available }).includes('Update available')).toBe(true);
  });

  test('a newer release without a compatible download explains the problem in either language', () => {
    const updateStatus = { ...failed, latest_version: '9.0', last_error: 'No compatible download for this Mac. / 이 Mac과 호환되는 다운로드 파일이 없습니다.' };
    const en = settingsHtml({ updateStatus, lang: 'en', privacy: true });
    const ko = settingsHtml({ updateStatus, lang: 'ko', privacy: true });
    expect(en.includes('No compatible download') && !en.includes('Up to date')).toBe(true);
    expect(ko.includes('호환되는 다운로드') && !ko.includes('No compatible download')).toBe(true);
  });

  test('private update errors hide paths in both text and tooltips', () => {
    const path = '/Users/owner/Applications/nocap.app';
    for (const last_error of ['Update target is not writable: ' + path, 'Connection timed out at ' + path]) {
      const updateStatus = { ...failed, update_available: true, last_error };
      expect(settingsHtml({ updateStatus }).includes(path)).toBe(true);
      const masked = settingsHtml({ updateStatus, privacy: true });
      expect(masked.includes(path)).toBe(false);
      expect(masked.includes(last_error.startsWith('Update') ? 'Update failed' : 'Connection timed out')).toBe(true);
    }
  });

  test('demo permits status checks and blocks preference changes and discovery', () => {
    for (const key of ['check', 'svc', 'checkUpdate']) expect(demoSettingsActionAllowed(key)).toBe(true);
    for (const key of ['notif', 'failover', 'auto5h', 'redeem', 'tg', 'menuBar', 'interval', 'autostart', 'updatePrefs', 'region', 'discover', 'cli', 'applyUpdate']) {
      expect(demoSettingsActionAllowed(key)).toBe(false);
    }
    const html = settingsHtml({ privacy: true, onDemoBlocked: () => {} });
    expect(html.includes('Privacy mode stays on during presentations.')).toBe(true);
  });

  test('the Settings test alert handler shows the demo notice without sending a notification', async () => {
    for (const lang of ['en', 'ko'] as const) {
      const calls: string[] = [], onToast = (msg: string) => calls.push(msg);
      const send = async () => { calls.push('sent'); return { ok: true }; };
      await handleSettingsTestAlert({ lang, onDemoBlocked: () => calls.push('blocked'), onToast }, send);
      expect(calls).toEqual(['blocked']);
      await handleSettingsTestAlert({ lang, onToast }, send);
      expect(calls).toEqual(['blocked', 'sent', lang === 'ko' ? '테스트 알림을 보냈습니다.' : 'Sent a macOS test notification.']);
    }
  });

  test('blocked auto-install can be turned off but cannot be turned on', () => {
    for (const repo_dir of [null, '/repo']) {
      for (const checked of [true, false]) {
        const html = settingsHtml({ updateStatus: {
          ...status, repo_dir, prefs: { auto_check: !!repo_dir, auto_install_releases: checked },
          current_version: '1', current_commit: 'a', latest_version: null, latest_commit: null, update_available: false,
          update_kind: null, release_notes: null, release_url: null, download_url: null, install_mode: 'app_bundle',
          can_self_update: true, progress: null, last_error: null, checked_at: null,
        } });
        expect(buttons(html).filter(b => b.includes('aria-label="Auto-install GitHub releases"')).map(disabled)).toEqual([!checked]);
      }
    }
  });

  test('unloaded or saving groups cannot submit defaults, and loaded groups unlock independently', () => {
    expect(settingsDisabled(null)).toBe(true);
    expect(settingsDisabled({ enabled: false }, true)).toBe(true);
    expect(settingsDisabled({ enabled: false })).toBe(false);
    const general = buttons(settingsHtml({ autoStart5h: null }));
    const switches = (list: string[]) => list.filter(b => b.includes('role="switch"'));
    expect(switches(general).filter(disabled).map(b => b.match(/aria-label="([^"]+)"/)?.[1])).toEqual(['Auto-Start 5h Session Timer']);
    expect(general.filter(disabled).map(buttonText).filter(s => s === 'Manual (default)' || s === 'Automatic')).toEqual(['Manual (default)', 'Automatic']);
    const providers = ['Claude', 'Antigravity', 'Codex (5h plans)'];
    expect(general.filter(b => providers.includes(buttonText(b))).map(disabled)).toEqual([true, true, true]);
    const alerts = buttons(settingsHtml({ initialTab: 'notifications' }));
    expect(switches(alerts).filter(disabled).length).toBe(11);
    const steps = ['1h', '30m', '15m', '5m', '1m', 'Done'];
    expect(alerts.filter(disabled).map(buttonText).filter(label => steps.includes(label))).toEqual(steps);
  });

  test('5h controls retain the toggle and providers without an hours picker', () => {
    const html = settingsHtml();
    expect(html.includes('aria-label="Auto-Start 5h Session Timer"')).toBe(true);
    expect(html.includes('Codex (5h plans)')).toBe(true);
    expect(html.includes('Active Hours')).toBe(false);
    expect(html.includes('Start hour')).toBe(false);
  });
});
