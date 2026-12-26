import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import EditAccountModal, { billingSyncUpdate, renewalPatch } from './components/EditAccountModal';
import { renewalTooltip } from './components/AccountCard';
import type { BillingInfo, PublicAccount } from './types';

interface BunTestApi {
  test(name: string, fn: () => void): void;
  expect(actual: unknown): { toBe(expected: unknown): void; toEqual(expected: unknown): void };
}
const bunTestModuleId: string = 'bun:test';
const { test, expect } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

const billing: BillingInfo = { renewal_day: 12, next_renewal_date: '2027-01-12', auto_renew: true, renewal_source: 'api', monthly_cost: null, currency: null, plan_name: null };

test('only a checkbox change from the saved or synced value sends a renewal choice', () => {
  expect(renewalPatch(billing, true, false)).toEqual({});
  expect(renewalPatch(billing, false, false)).toEqual({ auto_renew: false });
  const sync = billingSyncUpdate(billing, { interactive: false, auto_renew: false });
  expect(renewalPatch(sync.saved, sync.autoRenew(true), false)).toEqual({});
  expect(renewalPatch(sync.saved, true, false)).toEqual({ auto_renew: true });
  expect(renewalPatch(sync.saved, true, true)).toEqual({ reset_renewal: true });
});

test('saving a note after a Claude background sync preserves No renew without sending a checkbox change', () => {
  const pinned = { ...billing, renewal_source: 'claude_web' as const, manual_auto_renew: true, auto_renew: false };
  for (const auto_renew of [true, false]) {
    const sync = billingSyncUpdate(pinned, { interactive: false, auto_renew, next_renewal_date: '2027-02-12' });
    const checked = sync.autoRenew(pinned.auto_renew);
    expect(checked).toBe(false);
    expect(sync.saved).toEqual({ ...pinned, next_renewal_date: '2027-02-12' });
    expect(renewalPatch(sync.saved, checked, false)).toEqual({});
    expect(renewalPatch(sync.saved, true, false)).toEqual({ auto_renew: true });
  }
});

test('only an interactive provider sync replaces a manual renewal choice', () => {
  const pinned = { ...billing, manual_auto_renew: true };
  const background = billingSyncUpdate(pinned, { interactive: false, auto_renew: false, renewal_day: 22 });
  expect(background.saved).toEqual({ ...pinned, renewal_day: 22 });
  expect(background.autoRenew(true)).toBe(true);
  const interactive = billingSyncUpdate(pinned, { interactive: true, auto_renew: false });
  expect(interactive.saved.manual_auto_renew).toBe(false);
  expect(interactive.autoRenew(true)).toBe(false);
});

test('manual renewal overrides the provider badge and tooltip and offers reset even without a date', () => {
  for (const lang of ['ko', 'en'] as const) {
    const ko = lang === 'ko';
    for (const provider of ['codex', 'claude', 'antigravity'] as const) {
      const render = (billing: BillingInfo) => renderToStaticMarkup(createElement(EditAccountModal, {
        account: { id: 'a', label: 'A', provider, billing, windows: [], banked_resets: [], native_app_note: '' } as unknown as PublicAccount,
        browsers: [], lang, privacy: false, onClose() {}, onSaved() {},
      }));
      const reset = ko ? '비우고 자동 동기화로 되돌리기' : 'Reset to auto-sync';
      expect(render(billing).includes(reset)).toBe(false);
      for (const b of [billing, { ...billing, renewal_source: null, renewal_day: null, next_renewal_date: null }]) {
        const pinned = { ...b, manual_auto_renew: true };
        const html = render(pinned);
        expect(html.includes(ko ? '>수동 지정<' : '>Manual<')).toBe(true);
        expect(html.includes(reset)).toBe(true);
        expect(renewalTooltip(pinned, lang)?.includes(ko ? '직접 설정' : 'You chose')).toBe(true);
      }
    }
  }
});
