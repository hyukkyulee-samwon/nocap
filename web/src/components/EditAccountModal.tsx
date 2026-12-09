import { useEffect, useRef, useState } from 'react';
import { Plus, RefreshCw, Trash2, X } from 'lucide-react';
import { api } from '../api';
import { TASK_OPTIONS, type Lang } from '../i18n';
import type { BankedResetCredit, BillingSyncPayload, InstalledBrowser, PublicAccount } from '../types';
import { formatShortDate, isWeeklyOnlyManualPlan, maskIdentity, resolveSession5hMode } from '../utils';
import { COUNTRY_OPTIONS, countryLabel } from '../perksMeta';

interface Props {
  account: PublicAccount | null;
  browsers: InstalledBrowser[];
  lang: Lang;
  privacy: boolean;
  resolvedDefaultCountry?: string;
  onClose: () => void;
  onSaved: () => void;
}

const inputStyle = {
  backgroundColor: 'var(--surface)',
  borderColor: 'var(--border-strong)',
  color: 'var(--ink)',
};

const subscriptionEndPolicy = {
  claude: {
    tone: 'danger',
    ko: 'Claude 구독이 끝나면 남은 주간 쿼터와 미사용 Banked Resets(cedar_ember)가 즉시 소멸합니다. 리셋권의 실제 만료일은 늦어도 구독 종료일이며, 유료 플랜이 없는 동안에는 Extra Usage 크레딧도 동결됩니다.',
    en: 'When your Claude subscription ends, you immediately lose any remaining weekly quota and unused Banked Resets (cedar_ember). Resets expire no later than the subscription end date. Extra Usage credits freeze while you have no active paid plan.',
  },
  codex: {
    tone: 'warn',
    ko: 'Codex 유료 주간 쿼터는 구독 종료일에 끝납니다. Banked Resets는 OpenAI 계정에 남아 각 만료일 전에 재구독하면 다시 쓸 수 있습니다. 구독이 중단된 동안에도 원래 만료일이 지나면 소멸합니다.',
    en: 'Your paid Codex weekly quota ends with your subscription. Banked Resets stay in your OpenAI account and are available again if you resubscribe before each reset expires. Their original expiry dates still apply during the lapse.',
  },
  antigravity: {
    tone: 'danger',
    ko: 'Antigravity 구독이 끝나면 유료 주간 쿼터와 월간 기본 AI 크레딧이 초기화됩니다. 별도로 구매한 AI 크레딧은 Pro 또는 Ultra 구독이 활성 상태일 때만 Antigravity 초과 사용분에 쓸 수 있습니다.',
    en: 'Your paid weekly quota and monthly included AI credits reset when your Antigravity subscription ends. Spending purchased AI credits on Antigravity overages requires an active Pro or Ultra subscription.',
  },
};

export default function EditAccountModal({
  account,
  browsers,
  lang,
  privacy,
  resolvedDefaultCountry,
  onClose,
  onSaved,
}: Props) {
  if (!account) return null;
  return (
    <EditAccountInner
      key={account.id}
      account={account}
      browsers={browsers}
      lang={lang}
      privacy={privacy}
      resolvedDefaultCountry={resolvedDefaultCountry}
      onClose={onClose}
      onSaved={onSaved}
    />
  );
}

function EditAccountInner({
  account,
  browsers,
  lang,
  privacy,
  resolvedDefaultCountry,
  onClose,
  onSaved,
}: {
  account: PublicAccount;
  browsers: InstalledBrowser[];
  lang: Lang;
  privacy: boolean;
  resolvedDefaultCountry?: string;
  onClose: () => void;
  onSaved: () => void;
}) {
  const ko = lang === 'ko';
  const [label, setLabel] = useState(account.label);
  const hasExistingManualPricing =
    account.billing.monthly_cost !== null ||
    Boolean(account.billing.plan_name) ||
    account.billing.custom_weekly_tokens !== null;
  const [manualPricing, setManualPricing] = useState(hasExistingManualPricing);
  const [planOverride, setPlanOverride] = useState(account.billing.plan_name || account.plan || '');
  const isWeeklyOnly = resolveSession5hMode(account) === 'weekly_only';
  const changingToWeeklyOnly = manualPricing && planOverride !== (account.billing.plan_name || account.plan || '') &&
    isWeeklyOnlyManualPlan(account.provider, planOverride);
  const hideSessionOverride = isWeeklyOnly || changingToWeeklyOnly;
  const [nativeNote, setNativeNote] = useState(account.native_app_note);
  const [preferredBrowser, setPreferredBrowser] = useState(account.preferred_browser || '');
  const [taskTags, setTaskTags] = useState<string[]>(account.task_tags || []);
  const [enabled, setEnabled] = useState(account.enabled);

  const [renewalDay, setRenewalDay] = useState(
    account.billing.renewal_day ? String(account.billing.renewal_day) : '',
  );
  const [nextRenewalDate, setNextRenewalDate] = useState(account.billing.next_renewal_date || '');
  const [monthlyCost, setMonthlyCost] = useState(
    account.billing.monthly_cost !== null && account.billing.monthly_cost !== undefined
      ? String(account.billing.monthly_cost)
      : '',
  );
  const [customWeeklyB, setCustomWeeklyB] = useState(
    account.billing.custom_weekly_tokens
      ? String(Math.round((account.billing.custom_weekly_tokens / 1_000_000_000) * 100) / 100)
      : '',
  );
  const [currency, setCurrency] = useState(account.billing.currency || 'USD');
  const [billingCountry, setBillingCountry] = useState(account.billing.country ?? '');
  const [autoRenew, setAutoRenew] = useState(account.billing.auto_renew ?? true);
  const policy = subscriptionEndPolicy[account.provider];
  const [extraCreditsIsPrepaid, setExtraCreditsIsPrepaid] = useState(Boolean(account.billing.extra_credits_is_prepaid));
  const [manualPromoUsd, setManualPromoUsd] = useState(
    account.billing.manual_promo_credits_usd != null ? String(account.billing.manual_promo_credits_usd) : '',
  );
  const [manualPromoExp, setManualPromoExp] = useState(account.billing.manual_promo_credits_expires_at || '');
  const [renewalSource, setRenewalSource] = useState(account.billing.renewal_source ?? null);
  const savedBilling = useRef(account.billing);
  const [syncingGoogleBilling, setSyncingGoogleBilling] = useState(false);
  const [syncingClaudeBilling, setSyncingClaudeBilling] = useState(false);
  const syncingBilling = syncingGoogleBilling || syncingClaudeBilling;
  const canSyncClaudeBilling = Boolean(
    account.provider === 'claude'
    && typeof window !== 'undefined'
    && window.__nocapNativeClaudeBilling
    && window.webkit?.messageHandlers?.nocapClaudeBilling,
  );
  const hasNativeGooglePopup = Boolean(
    typeof window !== 'undefined' &&
      (window.__nocapNativeGoogleBilling || window.webkit?.messageHandlers?.nocapGoogleBilling),
  );

  useEffect(() => {
    if (account.provider !== 'antigravity' && account.provider !== 'claude') return;
    const isClaude = account.provider === 'claude';
    const eventName = isClaude ? 'nocap-claude-billing-synced' : 'nocap-google-billing-synced';
    const handler = (ev: Event) => {
      const detail = (ev as CustomEvent<BillingSyncPayload>).detail;
      if (!detail || detail.account_id !== account.id) return;
      if (isClaude) setSyncingClaudeBilling(false);
      else setSyncingGoogleBilling(false);
      if (detail.status === 'matched') {
        savedBilling.current = {
          ...savedBilling.current,
          renewal_day: detail.renewal_day ?? savedBilling.current.renewal_day,
          next_renewal_date: detail.next_renewal_date ?? savedBilling.current.next_renewal_date,
          auto_renew: detail.auto_renew ?? savedBilling.current.auto_renew,
        };
        if (detail.renewal_day) setRenewalDay(String(detail.renewal_day));
        if (detail.next_renewal_date) setNextRenewalDate(detail.next_renewal_date);
        if (typeof detail.auto_renew === 'boolean') setAutoRenew(detail.auto_renew);
        setRenewalSource(isClaude ? 'claude_web' : 'play_store');
        onSaved();
      }
    };
    window.addEventListener(eventName, handler);
    return () => window.removeEventListener(eventName, handler);
  }, [account.id, account.provider, onSaved]);

  const handleSyncClaudeBilling = () => {
    const bridge = window.webkit?.messageHandlers?.nocapClaudeBilling;
    if (!bridge) return;
    setSyncingClaudeBilling(true);
    bridge.postMessage({
      accountId: account.id,
      email: account.email ?? null,
      interactive: true,
      expectedOrgUuid: account.external_account_id ?? null,
    });
  };

  const handleOpenGoogleBillingPopup = () => {
    if (window.webkit?.messageHandlers?.nocapGoogleBilling) {
      setSyncingGoogleBilling(true);
      window.webkit.messageHandlers.nocapGoogleBilling.postMessage({
        accountId: account.id,
        email: account.email ?? null,
        interactive: true,
      });
    } else {
      window.open(
        'https://play.google.com/store/account/subscriptions?docId=subs:com.google.android.apps.subscriptions.red:g1.ai.pro',
        '_blank',
        'noopener,noreferrer',
      );
    }
  };

  const apiResets = account.banked_resets.filter((b) => b.source !== 'manual');
  const [manualResets, setManualResets] = useState<BankedResetCredit[]>(
    account.banked_resets.filter((b) => b.source === 'manual'),
  );
  const [newResetLabel, setNewResetLabel] = useState('');
  const [newResetExpiry, setNewResetExpiry] = useState('');

  const [sessionOverride, setSessionOverride] = useState('');
  const [weeklyOverride, setWeeklyOverride] = useState('');
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const backdropPressed = useRef(false);
  const savingRef = useRef(saving);
  savingRef.current = saving;
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !savingRef.current) onCloseRef.current();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  const handleAddReset = () => {
    const safeExpIso = (() => {
      if (!newResetExpiry) return null;
      const d = new Date(newResetExpiry);
      return Number.isNaN(d.getTime()) ? null : d.toISOString();
    })();
    setManualResets((prev) => [
      ...prev,
      {
        id: `manual-br-${Date.now()}`,
        label: newResetLabel.trim() || `Banked Reset #${prev.length + 1}`,
        expires_at: safeExpIso,
        source: 'manual',
      },
    ]);
    setNewResetLabel('');
    setNewResetExpiry('');
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    setSaving(true);
    setSaveError(null);
    try {
      const safeNum = (raw: string, min = 0): number | null => {
        if (!raw.trim()) return null;
        const n = parseFloat(raw);
        return Number.isFinite(n) ? Math.max(min, n) : null;
      };
      const parsedDay = renewalDay.trim() ? parseInt(renewalDay, 10) : NaN;
      const normalizedDay = Number.isFinite(parsedDay) ? Math.max(1, Math.min(31, parsedDay)) : null;
      const normalizedNextDate = nextRenewalDate.trim() || null;
      const renewalEdited =
        normalizedDay !== (savedBilling.current.renewal_day ?? null) ||
        normalizedNextDate !== (savedBilling.current.next_renewal_date ?? null) ||
        autoRenew !== (savedBilling.current.auto_renew ?? true);
      const parsedWeeklyB = safeNum(customWeeklyB, 0);
      await api.patchAccount(account.id, {
        label: label.trim() || account.label,
        native_app_note: nativeNote.trim(),
        preferred_browser: preferredBrowser || 'default',
        task_tags: taskTags,
        enabled,
        billing: {
          renewal_day: normalizedDay,
          next_renewal_date: normalizedNextDate,
          monthly_cost: manualPricing ? safeNum(monthlyCost, 0) : null,
          currency,
          plan_name: manualPricing && planOverride.trim() !== '' ? planOverride.trim() : null,
          custom_weekly_tokens:
            manualPricing && parsedWeeklyB !== null
              ? Math.round(parsedWeeklyB * 1_000_000_000)
              : null,
          auto_renew: autoRenew,
          renewal_source: renewalEdited ? undefined : renewalSource,
          extra_credits_is_prepaid: extraCreditsIsPrepaid,
          manual_promo_credits_usd: safeNum(manualPromoUsd),
          manual_promo_credits_expires_at: manualPromoExp || null,
          country: billingCountry.trim() ? billingCountry.trim() : null,
        },
        manual_banked_resets: manualResets,
        session_remaining: !hideSessionOverride && sessionOverride.trim() !== '' ? (safeNum(sessionOverride, 0) ?? undefined) : undefined,
        weekly_remaining: weeklyOverride.trim() !== '' ? (safeNum(weeklyOverride, 0) ?? undefined) : undefined,
      });
      onSaved();
      onClose();
    } catch (err) {
      console.error(err);
      setSaveError(ko ? '설정을 저장하지 못했습니다. 입력값을 확인해 주세요.' : 'Could not save account settings. Please check your inputs.');
    } finally {
      setSaving(false);
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/45 p-4 backdrop-blur-[2px]"
      onMouseDown={(e) => {
        backdropPressed.current = e.target === e.currentTarget;
      }}
      onClick={(e) => {
        if (backdropPressed.current && e.target === e.currentTarget && !saving) onClose();
        backdropPressed.current = false;
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        className="max-h-[90vh] w-full max-w-lg overflow-y-auto rounded-2xl border p-5 shadow-xl"
        style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}
      >
        <div className="flex items-center justify-between">
          <div>
            <h2 className="text-base font-semibold">{ko ? '계정 설정' : 'Account Settings'}</h2>
            <p className="text-xs" style={{ color: 'var(--ink-muted)' }}>
              {account.provider_name} · {maskIdentity(account.email || account.label, privacy)}
            </p>
          </div>
          <button
            type="button"
            onClick={() => !saving && onClose()}
            aria-label={ko ? '닫기' : 'Close'}
            className="rounded-md p-1 transition hover:opacity-70 cursor-pointer"
            style={{ color: 'var(--ink-muted)' }}
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {saveError && (
          <div
            role="alert"
            className="mt-3 rounded-xl border px-3 py-2 text-xs font-medium"
            style={{
              backgroundColor: 'var(--danger-bg)',
              borderColor: 'var(--danger-border)',
              color: 'var(--danger-ink)',
            }}
          >
            {saveError}
          </div>
        )}

        <form onSubmit={handleSave} className="mt-5 space-y-5">
          {/* Basic */}
          <div className="space-y-3">
            <h3 className="text-xs font-semibold">{ko ? '기본 정보' : 'General'}</h3>
            <div>
              <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                {ko ? '계정 별칭' : 'Label'}
              </label>
              <input
                value={label}
                onChange={(e) => setLabel(e.target.value)}
                className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                style={inputStyle}
              />
            </div>
            <div>
              <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                {ko ? '선호 네이티브 앱 / 용도' : 'Preferred Native App / Workflow'}
              </label>
              <input
                value={nativeNote}
                onChange={(e) => setNativeNote(e.target.value)}
                className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                style={inputStyle}
              />
            </div>
            <div>
              <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                {ko ? '전용 브라우저 (Usage 페이지 열기)' : 'Dedicated Browser (Open Usage Page)'}
              </label>
              <select
                value={preferredBrowser}
                onChange={(e) => setPreferredBrowser(e.target.value)}
                className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                style={inputStyle}
              >
                <option value="">
                  {ko ? '시스템 기본 브라우저 (Default)' : 'System Default Browser'}
                </option>
                {browsers
                  .filter((b) => b.installed || b.id === preferredBrowser)
                  .map((b) => (
                    <option key={b.id} value={b.id}>
                      {b.name}
                      {!b.installed ? (ko ? ' (미설치)' : ' (Not installed)') : ''}
                    </option>
                  ))}
              </select>
              <p className="mt-1 text-[10.5px]" style={{ color: 'var(--ink-muted)' }}>
                {ko
                  ? '계정별로 로그인해 둔 브라우저(예: Comet, Firefox)를 지정하면 카드에서 바로 해당 브라우저로 Usage 페이지를 엽니다.'
                  : 'Assign the browser logged into this account (e.g. Comet, Firefox) to open its Usage page directly.'}
              </p>
            </div>
            <div>
              <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                {ko ? '적합한 작업 태그' : 'Task-Fit Tags'}
              </label>
              <div className="mt-1.5 flex flex-wrap gap-1.5">
                {TASK_OPTIONS.filter((o) => o.id !== 'all').map((opt) => {
                  const selected = taskTags.includes(opt.id);
                  return (
                    <button
                      key={opt.id}
                      type="button"
                      onClick={() =>
                        setTaskTags((prev) =>
                          prev.includes(opt.id)
                            ? prev.filter((x) => x !== opt.id)
                            : [...prev, opt.id],
                        )
                      }
                      className="rounded-md border px-2.5 py-1 text-[11px] font-medium transition cursor-pointer"
                      style={
                        selected
                          ? {
                              backgroundColor: 'var(--btn-primary-bg)',
                              color: 'var(--btn-primary-ink)',
                              borderColor: 'var(--btn-primary-bg)',
                            }
                          : {
                              borderColor: 'var(--border-strong)',
                              color: 'var(--ink-secondary)',
                            }
                      }
                    >
                      {opt[lang]}
                    </button>
                  );
                })}
              </div>
            </div>
            <label className="inline-flex items-center gap-2 text-xs cursor-pointer" style={{ color: 'var(--ink-secondary)' }}>
              <input
                type="checkbox"
                checked={enabled}
                onChange={(e) => setEnabled(e.target.checked)}
              />
              {ko ? '추천 점수 및 월 구독료 집계에 포함' : 'Include in Burn Priority & monthly spend totals'}
            </label>
          </div>

          {/* Billing & Plan Auto/Manual Toggle */}
          <div className="space-y-3 border-t pt-4" style={{ borderColor: 'var(--border)' }}>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2">
                <h3 className="text-xs font-semibold">
                  {ko ? '플랜 · 구독료 · 주간 용량' : 'Plan · Pricing · Weekly Capacity'}
                </h3>
                <span
                  className="rounded-full px-1.5 py-0.5 text-[10px] font-semibold"
                  style={
                    manualPricing
                      ? { backgroundColor: 'var(--warn-bg)', color: 'var(--warn-ink)' }
                      : { backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }
                  }
                >
                  {manualPricing
                    ? ko
                      ? '수동 고정'
                      : 'Manual'
                    : ko
                      ? '자동 추적'
                      : 'Auto'}
                </span>
              </div>
              <div
                className="inline-flex items-center gap-0.5 rounded-lg p-0.5 text-[11px]"
                style={{
                  backgroundColor: 'var(--surface-subtle)',
                  border: '1px solid var(--border)',
                }}
              >
                <button
                  type="button"
                  onClick={() => setManualPricing(false)}
                  className="rounded-md px-2.5 py-1 font-semibold transition cursor-pointer"
                  style={
                    !manualPricing
                      ? {
                          backgroundColor: 'var(--btn-primary-bg)',
                          color: 'var(--btn-primary-ink)',
                        }
                      : { color: 'var(--ink-secondary)' }
                  }
                >
                  {ko ? '자동 감지 (기본)' : 'Auto-Detect'}
                </button>
                <button
                  type="button"
                  onClick={() => {
                    setManualPricing(true);
                    if (monthlyCost === '' && account.token_estimate.effective_monthly_usd > 0) {
                      setMonthlyCost(String(Math.round(account.token_estimate.effective_monthly_usd)));
                      setCurrency('USD');
                    }
                  }}
                  className="rounded-md px-2.5 py-1 font-semibold transition cursor-pointer"
                  style={
                    manualPricing
                      ? {
                          backgroundColor: 'var(--btn-primary-bg)',
                          color: 'var(--btn-primary-ink)',
                        }
                      : { color: 'var(--ink-secondary)' }
                  }
                >
                  {ko ? '수동 지정' : 'Manual'}
                </button>
              </div>
            </div>

            {!manualPricing ? (
              <div
                className="rounded-xl border px-3 py-2.5 text-xs"
                style={{
                  backgroundColor: 'var(--surface-subtle)',
                  borderColor: 'var(--border)',
                }}
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="font-semibold" style={{ color: 'var(--ink)' }}>
                    {account.plan || account.token_estimate.tier_label}
                  </span>
                  <span className="font-mono-num text-[11px] font-semibold" style={{ color: 'var(--ok-ink)' }}>
                    {account.token_estimate.tier_label}
                  </span>
                </div>
                <p className="mt-1 text-[11px] leading-relaxed" style={{ color: 'var(--ink-muted)' }}>
                  {ko
                    ? '동기화 시 서버에서 플랜 변경(업그레이드/다운그레이드)을 자동으로 감지해 구독료·주간 용량·ROI를 함께 업데이트합니다. 프로모션/할인 가격을 직접 고정하려면 위에서 "수동 지정"을 켜세요.'
                    : 'Automatically tracks plan upgrades/downgrades from the provider on every sync and updates price, weekly capacity, and ROI. Switch to "Manual" above to pin a custom or discounted rate.'}
                </p>
              </div>
            ) : (
              <div
                className="space-y-3 rounded-xl border p-3"
                style={{
                  backgroundColor: 'var(--surface-subtle)',
                  borderColor: 'var(--border-strong)',
                }}
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="text-[11px]" style={{ color: 'var(--warn-ink)' }}>
                    {ko
                      ? '수동 고정 중 — 플랜이 바뀌면 "자동 감지"로 돌리거나 금액을 직접 수정하세요.'
                      : 'Manual override active — switch back to Auto-Detect or edit here when your plan changes.'}
                  </span>
                  <div className="flex items-center gap-1">
                    {[
                      { label: '$20', cost: '20' },
                      { label: '$100', cost: '100' },
                      { label: '$200', cost: '200' },
                      { label: '$250', cost: '250' },
                      { label: '$500', cost: '500' },
                    ].map((preset) => (
                      <button
                        key={preset.label}
                        type="button"
                        onClick={() => {
                          if (account.provider === 'claude' && preset.cost === '200') setPlanOverride('Ultra');
                          setMonthlyCost(preset.cost);
                          setCurrency('USD');
                        }}
                        className="rounded border px-1.5 py-0.5 font-mono-num text-[10px] hover:opacity-80 cursor-pointer"
                        style={{
                          backgroundColor: 'var(--surface)',
                          borderColor: 'var(--border-strong)',
                          color: 'var(--ink-secondary)',
                        }}
                      >
                        {preset.label}
                      </button>
                    ))}
                  </div>
                </div>
                <div className="grid grid-cols-3 gap-2.5">
                  <div>
                    <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                      {ko ? '플랜명 (선택)' : 'Plan Name'}
                    </label>
                    <input
                      value={planOverride}
                      onChange={(e) => setPlanOverride(e.target.value)}
                      placeholder="Pro / Max / Ultra"
                      className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                      style={inputStyle}
                    />
                  </div>
                  <div>
                    <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                      {ko ? '월 금액' : 'Monthly Cost'}
                    </label>
                    <input
                      type="number"
                      step="any"
                      placeholder={ko ? '200 또는 29000' : '200'}
                      value={monthlyCost}
                      onChange={(e) => setMonthlyCost(e.target.value)}
                      className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                      style={inputStyle}
                    />
                  </div>
                  <div>
                    <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                      {ko ? '통화' : 'Currency'}
                    </label>
                    <select
                      value={currency}
                      onChange={(e) => setCurrency(e.target.value)}
                      className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                      style={inputStyle}
                    >
                      <option value="USD">USD ($)</option>
                      <option value="KRW">KRW (₩)</option>
                    </select>
                  </div>
                </div>
                <div>
                  <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                    {ko
                      ? '주간 예상 총 토큰 직접 지정 (단위: B = 10억 토큰, 비워두면 자동 계산)'
                      : 'Custom Weekly Capacity (in Billions of tokens; blank for auto)'}
                  </label>
                  <input
                    type="number"
                    step="0.1"
                    placeholder={ko ? '예: 18 (= 18B tokens/주)' : 'e.g. 18 (= 18B tokens/wk)'}
                    value={customWeeklyB}
                    onChange={(e) => setCustomWeeklyB(e.target.value)}
                    className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                    style={inputStyle}
                  />
                </div>
              </div>
            )}

            {/* Billing country (per-account override of the global perks region) */}
            <div className="space-y-1.5 border-t pt-3.5" style={{ borderColor: 'var(--border)' }}>
              <label htmlFor="edit-billing-country" className="text-xs font-semibold">
                {ko ? '결제 국가' : 'Billing Country'}
              </label>
              <select
                id="edit-billing-country"
                value={billingCountry}
                onChange={(e) => setBillingCountry(e.target.value)}
                className="w-full rounded-lg border px-2.5 py-2 text-xs"
                style={inputStyle}
              >
                <option value="">
                  {ko
                    ? `자동 · ${countryLabel(account.perks?.effective_country ?? resolvedDefaultCountry, lang)}`
                    : `Auto · ${countryLabel(account.perks?.effective_country ?? resolvedDefaultCountry, lang)}`}
                </option>
                {billingCountry && !COUNTRY_OPTIONS.some((c) => c.code === billingCountry) && (
                  <option value={billingCountry}>{billingCountry}</option>
                )}
                {COUNTRY_OPTIONS.map((c) => (
                  <option key={c.code} value={c.code}>
                    {countryLabel(c.code, lang)}
                  </option>
                ))}
              </select>
              <p className="text-[11px] leading-relaxed" style={{ color: 'var(--ink-muted)' }}>
                {ko
                  ? '이 계정에만 적용되며 전역 지역 설정보다 우선합니다. 예: 한국 거주자가 미국 Google 계정으로 구독했다면 "미국"을 선택하세요.'
                  : 'Applies to this account only and overrides the global region. E.g. a Korea resident subscribed via a US Google account should pick "United States".'}
              </p>
            </div>

            {/* Renewal date (separate from Plan Auto-Tracking; Codex, Claude & Google Play auto-sync) */}
            <div className="space-y-2.5 border-t pt-3.5" style={{ borderColor: 'var(--border)' }}>
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2">
                  <h4 className="text-xs font-semibold">
                    {ko ? '재결제일 · 구독 갱신' : 'Billing Renewal Date'}
                  </h4>
                  {renewalSource === 'api' && (
                    <span
                      className="rounded-full px-1.5 py-0.5 text-[10px] font-semibold"
                      style={{ backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }}
                    >
                      {ko ? 'API 자동 동기화' : 'API synced'}
                    </span>
                  )}
                  {renewalSource === 'api_anchor' && (
                    <span
                      className="rounded-full px-1.5 py-0.5 text-[10px] font-semibold"
                      style={{ backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }}
                    >
                      {ko ? '구독 시작일 자동 추정' : 'Auto-inferred'}
                    </span>
                  )}
                  {(renewalSource === 'play_store' || renewalSource === 'claude_web') && (
                    <span
                      className="rounded-full px-1.5 py-0.5 text-[10px] font-semibold"
                      style={{ backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }}
                    >
                      {renewalSource === 'claude_web'
                        ? (ko ? 'Claude 웹 자동 동기화' : 'Claude web synced')
                        : (ko ? 'Google Play 자동 동기화' : 'Google Play synced')}
                    </span>
                  )}
                  {renewalSource === 'manual' && (
                    <span
                      className="rounded-full px-1.5 py-0.5 text-[10px] font-semibold"
                      style={{ backgroundColor: 'var(--warn-bg)', color: 'var(--warn-ink)' }}
                    >
                      {ko ? '수동 지정' : 'Manual'}
                    </span>
                  )}
                  {!renewalSource && (
                    <span
                      className="rounded-full px-1.5 py-0.5 text-[10px] font-semibold"
                      style={{ backgroundColor: 'var(--surface-subtle)', color: 'var(--ink-muted)' }}
                    >
                      {ko ? '미연동' : 'Not synced'}
                    </span>
                  )}
                </div>
                {(account.provider === 'antigravity' || canSyncClaudeBilling) && (
                  <button
                    type="button"
                    disabled={syncingBilling}
                    onClick={canSyncClaudeBilling ? handleSyncClaudeBilling : handleOpenGoogleBillingPopup}
                    className="inline-flex items-center gap-1 rounded-lg border px-2.5 py-1 text-[11px] font-semibold transition hover:opacity-85 cursor-pointer disabled:opacity-50"
                    style={{
                      backgroundColor: 'var(--surface-subtle)',
                      borderColor: 'var(--border-strong)',
                      color: 'var(--ink)',
                    }}
                  >
                    <RefreshCw className={`h-3 w-3 ${syncingBilling ? 'animate-spin' : ''}`} />
                    {syncingBilling
                      ? (ko ? '팝업에서 확인 중...' : 'Checking popup...')
                      : canSyncClaudeBilling
                        ? (ko ? 'Claude 결제일 자동 동기화' : 'Sync from Claude billing')
                        : hasNativeGooglePopup
                          ? (ko ? 'Google 구독 팝업으로 자동 인식' : 'Auto-detect via Google popup')
                          : (ko ? 'Google Play 정기 결제 열기 ↗' : 'Open Google Play ↗')}
                  </button>
                )}
                {renewalSource === 'manual' &&
                  (account.provider === 'codex' || account.provider === 'claude') && (
                    <button
                      type="button"
                      onClick={() => {
                        setRenewalDay('');
                        setNextRenewalDate('');
                      }}
                      className="text-[10.5px] font-medium underline hover:opacity-80 cursor-pointer"
                      style={{ color: 'var(--ink-secondary)' }}
                    >
                      {ko ? '비우고 자동 동기화로 되돌리기' : 'Reset to auto-sync'}
                    </button>
                  )}
              </div>

              <p className="text-[11px] leading-relaxed" style={{ color: 'var(--ink-muted)' }}>
                {account.provider === 'codex'
                  ? ko
                    ? 'OpenAI 구독 API에서 다음 결제일과 자동 갱신 여부를 자동 동기화합니다. 직접 입력하면 수동 값으로 고정됩니다.'
                    : 'Auto-synced from OpenAI subscription API. Editing below pins a manual override.'
                  : account.provider === 'claude'
                    ? canSyncClaudeBilling || renewalSource === 'claude_web'
                      ? (ko ? 'Claude 결제 페이지에서 다음 결제일과 자동 갱신 여부를 확인할 수 있습니다.'
                        : 'Claude billing settings show the next billing date and whether your subscription will renew.')
                      : (ko ? 'Claude 구독 시작일(Stripe 결제 앵커)로 매월 결제일을 자동 추정합니다. 실제 결제일이 다르면 직접 수정하세요.'
                        : 'Monthly billing day is inferred from your Claude subscription start date. Edit below if your billing day differs.')
                    : hasNativeGooglePopup
                      ? ko
                        ? '우측 버튼으로 Google 정기 결제 팝업에서 1회 로그인하면 다음 결제일을 자동으로 읽어 오고, 이후 백그라운드에서 계속 갱신합니다.'
                        : 'Sign in once via the Google subscription popup to auto-read your next billing date and keep it updated silently in the background.'
                      : ko
                        ? 'nocap.app에서는 팝업 로그인으로 자동 인식하며, 웹 브라우저에서는 Google Play 정기 결제 페이지에서 확인해 입력할 수 있습니다.'
                        : 'Use the nocap.app popup to auto-detect, or check Google Play Subscriptions and enter below.'}
              </p>

              <div className="grid grid-cols-2 gap-2.5">
                <div>
                  <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                    {ko ? '매월 결제일 (1~31)' : 'Monthly Renewal Day (1–31)'}
                  </label>
                  <input
                    type="number"
                    min={1}
                    max={31}
                    placeholder="15"
                    value={renewalDay}
                    onChange={(e) => setRenewalDay(e.target.value)}
                    className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                    style={inputStyle}
                  />
                </div>
                <div>
                  <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                    {ko ? '다음 결제일 지정 (선택)' : 'Next Renewal Date (optional)'}
                  </label>
                  <input
                    type="date"
                    value={nextRenewalDate}
                    onChange={(e) => setNextRenewalDate(e.target.value)}
                    className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                    style={inputStyle}
                  />
                </div>
              </div>
              <label className="inline-flex items-center gap-2 text-xs cursor-pointer" style={{ color: 'var(--ink-secondary)' }}>
                <input
                  type="checkbox"
                  checked={autoRenew}
                  onChange={(e) => setAutoRenew(e.target.checked)}
                />
                {ko ? '구독 자동 갱신 중 (해지 예정이면 체크 해제)' : 'Subscription auto-renews (uncheck if cancelling)'}
              </label>
              {!autoRenew && (
                <p
                  className="rounded-xl border px-3 py-2 text-[11px] leading-relaxed"
                  style={{
                    backgroundColor: `var(--${policy.tone}-bg)`,
                    borderColor: `var(--${policy.tone}-border)`,
                    color: `var(--${policy.tone}-ink)`,
                  }}
                >
                  {policy[lang]}
                </p>
              )}
            </div>

            <div className="space-y-2.5 border-t pt-3.5" style={{ borderColor: 'var(--border)' }}>
              <h4 className="text-xs font-semibold">
                {ko ? '선불 · 프로모션 크레딧 (선택)' : 'Prepaid & Promo Credits (optional)'}
              </h4>
              <label className="flex cursor-pointer items-start gap-2 text-xs" style={{ color: 'var(--ink-secondary)' }}>
                <input
                  type="checkbox"
                  className="mt-0.5"
                  checked={extraCreditsIsPrepaid}
                  onChange={(e) => setExtraCreditsIsPrepaid(e.target.checked)}
                />
                {ko
                  ? 'API 감지 Extra Usage/Credits를 선불·프로모션 잔액으로 취급 (구독 종료/만료 전 우선 소진 추천에 반영)'
                  : 'Treat API-detected Extra Usage/Credits as prepaid/promo balance (boost burn priority before expiry)'}
              </label>
              {!extraCreditsIsPrepaid && (
                <p className="text-[11px] leading-relaxed" style={{ color: 'var(--ink-muted)' }}>
                  {ko
                    ? '후불 지출 한도는 우선 소진 추천에서 제외되며, 구독 종료 시 사용 제한을 확인하라는 경고만 표시됩니다.'
                    : 'Postpaid spend limits only trigger a warning to check for frozen access. They do not raise the priority of paid overage.'}
                </p>
              )}
              <div className="grid grid-cols-2 gap-2.5">
                <label className="min-w-0 text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? '수동 크레딧 잔액 (USD)' : 'Manual Promo Credits (USD)'}
                  <input
                    type="number"
                    min={0}
                    step="any"
                    placeholder="50"
                    value={manualPromoUsd}
                    onChange={(e) => setManualPromoUsd(e.target.value)}
                    className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                    style={inputStyle}
                  />
                </label>
                <label className="min-w-0 text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? '만료일 (선택)' : 'Expiry Date (optional)'}
                  <input
                    type="date"
                    value={manualPromoExp}
                    onChange={(e) => setManualPromoExp(e.target.value)}
                    className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                    style={inputStyle}
                  />
                </label>
              </div>
            </div>
          </div>

          {/* Banked Resets */}
          <div className="space-y-3 border-t pt-4" style={{ borderColor: 'var(--border)' }}>
            <h3 className="text-xs font-semibold">
              {ko ? 'Banked Reset (만료일)' : 'Banked Resets (Expiry)'}
            </h3>

            {apiResets.length > 0 && (
              <div
                className="space-y-1 rounded-lg border p-3 text-xs"
                style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
              >
                <div className="font-medium">
                  {ko ? `API 자동 감지 (${apiResets.length}개)` : `Auto-detected via API (${apiResets.length})`}
                </div>
                {apiResets.map((b) => (
                  <div
                    key={b.id}
                    className="flex flex-wrap items-center justify-between gap-x-2 gap-y-1 text-[11px]"
                    style={{ color: 'var(--ink-secondary)' }}
                  >
                    <span>
                      {b.label}
                      {!autoRenew && b.survival_policy === 'survives_on_resubscribe' && (
                        <span className="ml-1 text-[10px]" style={{ color: 'var(--ink-muted)' }}>
                          {ko ? '(재구독 시 유지)' : '(retained on resubscription)'}
                        </span>
                      )}
                    </span>
                    {b.cutoff_by_subscription === true ? (
                      <span
                        className="rounded-full px-2 py-0.5 font-mono-num text-[10px] font-semibold"
                        style={{ backgroundColor: 'var(--danger-bg)', color: 'var(--danger-ink)' }}
                      >
                        {ko ? '구독 종료로 조기 만료' : 'Expires early at subscription end'}
                        {b.effective_expires_at && ` · ${formatShortDate(b.effective_expires_at, lang, true)}`}
                      </span>
                    ) : (
                      <span className="font-mono-num">
                        {b.expires_at
                          ? `${ko ? '만료 ' : 'Exp '}${formatShortDate(b.expires_at, lang, true)}`
                          : ko
                            ? '만료 없음'
                            : 'No expiry'}
                      </span>
                    )}
                  </div>
                ))}
              </div>
            )}

            <div className="space-y-1.5">
              {manualResets.map((b) => (
                <div
                  key={b.id}
                  className="flex items-center justify-between rounded-lg border px-3 py-2 text-xs"
                  style={{ borderColor: 'var(--border)' }}
                >
                  <div>
                    <span className="font-medium">{b.label}</span>
                    <span className="ml-2 font-mono-num text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                      {b.expires_at ? formatShortDate(b.expires_at, lang, true) : ko ? '만료 미지정' : 'No expiry'}
                    </span>
                  </div>
                  <button
                    type="button"
                    onClick={() => setManualResets((prev) => prev.filter((x) => x.id !== b.id))}
                    className="hover:text-red-500 cursor-pointer"
                    style={{ color: 'var(--ink-muted)' }}
                  >
                    <Trash2 className="h-3.5 w-3.5" />
                  </button>
                </div>
              ))}
            </div>

            <div className="grid grid-cols-12 gap-2">
              <input
                type="text"
                placeholder={ko ? '리셋권 이름' : 'Reset label'}
                value={newResetLabel}
                onChange={(e) => setNewResetLabel(e.target.value)}
                className="col-span-5 rounded-lg border px-2.5 py-1.5 text-xs"
                style={inputStyle}
              />
              <input
                type="datetime-local"
                value={newResetExpiry}
                onChange={(e) => setNewResetExpiry(e.target.value)}
                className="col-span-5 rounded-lg border px-2 py-1.5 text-[11px]"
                style={inputStyle}
              />
              <button
                type="button"
                onClick={handleAddReset}
                className="col-span-2 inline-flex items-center justify-center gap-1 rounded-lg border text-xs font-medium cursor-pointer"
                style={{ borderColor: 'var(--border-strong)', color: 'var(--ink)' }}
              >
                <Plus className="h-3.5 w-3.5" /> {ko ? '추가' : 'Add'}
              </button>
            </div>
          </div>

          {/* Manual quota override */}
          <div className="space-y-2 border-t pt-4" style={{ borderColor: 'var(--border)' }}>
            <h3 className="text-xs font-semibold">
              {ko ? '쿼터 수동 보정 (선택)' : 'Manual Quota Override (optional)'}
            </h3>
            <div className="grid grid-cols-2 gap-2.5">
              {hideSessionOverride ? (
                <p className="self-center text-[11px] text-[var(--ink-muted)]">
                  {ko ? '이 플랜은 5시간 세션 한도가 없습니다' : 'This plan has no 5-hour session limit'}
                </p>
              ) : (
                <input
                  type="number"
                  min={0}
                  max={100}
                  placeholder={ko ? '5h 잔여 %' : '5h Remaining %'}
                  value={sessionOverride}
                  onChange={(e) => setSessionOverride(e.target.value)}
                  className="rounded-lg border px-2.5 py-2 text-xs"
                  style={inputStyle}
                />
              )}
              <input
                type="number"
                min={0}
                max={100}
                placeholder={ko ? '주간 잔여 %' : 'Weekly Remaining %'}
                value={weeklyOverride}
                onChange={(e) => setWeeklyOverride(e.target.value)}
                className="rounded-lg border px-2.5 py-2 text-xs"
                style={inputStyle}
              />
            </div>
          </div>

          <div className="flex justify-end gap-2 pt-2">
            <button
              type="button"
              onClick={onClose}
              className="rounded-lg border px-4 py-2 text-xs font-medium cursor-pointer"
              style={{ borderColor: 'var(--border-strong)', color: 'var(--ink-secondary)' }}
            >
              {ko ? '취소' : 'Cancel'}
            </button>
            <button
              type="submit"
              disabled={saving}
              className="rounded-lg px-4 py-2 text-xs font-semibold cursor-pointer disabled:opacity-50"
              style={{
                backgroundColor: 'var(--btn-primary-bg)',
                color: 'var(--btn-primary-ink)',
              }}
            >
              {saving ? (ko ? '저장 중...' : 'Saving...') : ko ? '저장' : 'Save'}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
