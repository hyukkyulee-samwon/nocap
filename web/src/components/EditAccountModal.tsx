import { useEffect, useMemo, useRef, useState, type FormEvent, type ReactNode } from 'react';
import { Plus, RefreshCw, Trash2 } from 'lucide-react';
import { api } from '../api';
import { TASK_OPTIONS, type Lang } from '../i18n';
import type { BankedResetCredit, BillingSyncPayload, InstalledBrowser, PublicAccount } from '../types';
import { changedPlanIsWeeklyOnly, formatShortDate, isWeeklyOnlyManualPlan, maskIdentity, resolveSession5hMode } from '../utils';
import { COUNTRY_OPTIONS, countryLabel } from '../perksMeta';
import {
  CloseButton, CurrencySelect, Field, INPUT_CLS, Input, LabeledInput, ModalShell, Notice, Pill, Segmented,
  inputStyle, notificationMasker, primaryStyle, safeIso, safeNum, tr, useEscape, useLatest,
} from './modalShared';

interface Props {
  account: PublicAccount | null;
  browsers: InstalledBrowser[];
  lang: Lang;
  privacy: boolean;
  resolvedDefaultCountry?: string;
  onClose: () => void;
  onSaved: () => void;
}

const PRICE_PRESETS = ['20', '100', '200', '250', '500'] as const;
const SELECTABLE_TASKS = TASK_OPTIONS.filter((o) => o.id !== 'all');
const BORDER = { borderColor: 'var(--border)' };

const END_POLICY = {
  claude: {
    tone: 'danger',
    ko: 'Claude 구독이 끝나면 남은 주간 쿼터와 미사용 Banked Resets가 즉시 소멸합니다. 리셋권의 실제 만료일은 늦어도 구독 종료일이며, 유료 플랜이 없는 동안에는 Extra Usage 크레딧도 동결됩니다.',
    en: 'When your Claude subscription ends, you immediately lose any remaining weekly quota and unused Banked Resets. Resets expire no later than the subscription end date. Extra Usage credits freeze while you have no active paid plan.',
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
} as const;

const RENEWAL_BADGE: Record<string, { tone: 'ok' | 'warn' | 'muted'; ko: string; en: string }> = {
  api: { tone: 'ok', ko: 'API 자동 동기화', en: 'API synced' },
  api_anchor: { tone: 'ok', ko: '구독 시작일 자동 추정', en: 'Auto-inferred' },
  claude_web: { tone: 'ok', ko: 'Claude 웹 자동 동기화', en: 'Claude web synced' },
  play_store: { tone: 'ok', ko: 'Google Play 자동 동기화', en: 'Google Play synced' },
  manual: { tone: 'warn', ko: '수동 지정', en: 'Manual' },
  none: { tone: 'muted', ko: '미연동', en: 'Not synced' },
};

const Section = ({ children, className = 'space-y-3 border-t border-dashed pt-4' }: { children: ReactNode; className?: string }) => (
  <div className={className} style={BORDER}>{children}</div>
);

export function withManualReset(resets: BankedResetCredit[], label: string, expiry: string, id: string, explicit = false, validity?: Pick<ValidityState, 'badInput'>) {
  if (validity?.badInput) return null;
  if (!explicit && !label.trim() && !expiry) return resets;
  const expires_at = safeIso(expiry);
  if (expiry && !expires_at) return null;
  const name = label.trim() || `Banked Reset #${resets.length + 1}`;
  return [...resets, { id, label: name, expires_at, source: 'manual' }];
}

export function canAddResetOnEnter(e: Pick<KeyboardEvent, 'isComposing' | 'keyCode' | 'repeat'>, label: string, expiry: string) {
  return !e.isComposing && e.keyCode !== 229 && !e.repeat && Boolean(label.trim() || expiry);
}

export function editedPlan(account: PublicAccount, manualPricing: boolean, override: string) {
  const planName = manualPricing ? override.trim() || null : null;
  const plan = account.source === 'manual' && manualPricing ? override.trim() : undefined;
  const weeklyOnly = resolveSession5hMode(account) === 'weekly_only';
  // For an unchanged plan the server's mode wins: it also knows the monthly price and the last error.
  const hideSessionOverride = plan === undefined
    ? weeklyOnly || (manualPricing && override !== (account.billing.plan_name || account.plan || '') && isWeeklyOnlyManualPlan(account.provider, override))
    : plan === (account.plan ?? '') ? weeklyOnly : changedPlanIsWeeklyOnly(account, plan);
  return { plan, planName, hideSessionOverride };
}

export type BillingSyncResult = BillingSyncPayload & { interactive?: boolean };

export function renewalPatch(saved: PublicAccount['billing'], autoRenew: boolean, reset: boolean) {
  if (reset) return { reset_renewal: true };
  return autoRenew === (saved.auto_renew ?? true) ? {} : { auto_renew: autoRenew };
}

// A sync or account merge can change the stored account while this editor is open.
export function accountPatch(account: PublicAccount, saved: PublicAccount['billing'], edits: Parameters<typeof api.patchAccount>[1]) {
  const patch = { ...edits };
  if (patch.plan === (account.plan ?? '')) delete patch.plan;
  if (patch.native_app_note === account.native_app_note.trim()) delete patch.native_app_note;
  if (patch.preferred_browser === (account.preferred_browser || 'default')) delete patch.preferred_browser;
  const tags = patch.task_tags;
  if (tags && tags.length === account.task_tags.length && tags.every((tag, i) => tag === account.task_tags[i])) delete patch.task_tags;
  if (patch.enabled === account.enabled) delete patch.enabled;
  if (patch.manual_banked_resets) {
    const before = account.banked_resets.filter(r => r.source === 'manual');
    const after = patch.manual_banked_resets;
    if (before.length === after.length && before.every((r, i) => r === after[i])) delete patch.manual_banked_resets;
  }
  if (patch.billing) {
    // A custom price or capacity also shows the detected plan in the manual form.
    if (!saved.plan_name && (saved.monthly_cost !== null || saved.custom_weekly_tokens !== null) && patch.billing.plan_name === account.plan) {
      patch.billing = { ...patch.billing, plan_name: saved.plan_name };
    }
    const before = { ...saved, currency: saved.currency || 'USD', extra_credits_is_prepaid: !!saved.extra_credits_is_prepaid };
    const next = patch.billing;
    const keys = Object.keys(next) as (keyof typeof next)[];
    patch.billing = { ...next };
    for (const k of keys) {
      if ((next[k] ?? null) === (before[k] ?? null)) delete patch.billing[k];
    }
    if (!Object.keys(patch.billing).length) delete patch.billing;
  }
  return patch;
}

export function billingSyncUpdate(saved: PublicAccount['billing'], detail: BillingSyncResult) {
  const interactive = detail.interactive !== false;
  const autoRenew = !interactive && saved.manual_auto_renew ? undefined : detail.auto_renew;
  const merge = <T extends string | boolean>(before: T, next?: T) => (current: T) =>
    interactive || current === before ? next ?? current : current;
  return {
    interactive,
    saved: {
      ...saved, renewal_day: detail.renewal_day ?? saved.renewal_day,
      next_renewal_date: detail.next_renewal_date ?? saved.next_renewal_date,
      auto_renew: autoRenew ?? saved.auto_renew,
      ...(interactive && { manual_auto_renew: false }),
    },
    day: merge(String(saved.renewal_day ?? ''), detail.renewal_day ? String(detail.renewal_day) : undefined),
    date: merge(saved.next_renewal_date ?? '', detail.next_renewal_date),
    autoRenew: merge(saved.auto_renew ?? true, autoRenew),
  };
}

export default function EditAccountModal(props: Props) {
  return props.account ? <EditAccountInner key={props.account.id} {...props} account={props.account} /> : null;
}

function EditAccountInner({
  account, browsers, lang, privacy, resolvedDefaultCountry, onClose, onSaved,
}: Omit<Props, 'account'> & { account: PublicAccount }) {
  const ko = lang === 'ko';
  const t = tr(ko);
  const b = account.billing;
  const origPlan = b.plan_name || account.plan || '';

  const [label, setLabel] = useState(account.label);
  const [showLabel, setShowLabel] = useState(false);
  const maskLabel = privacy && !showLabel;
  const maskReset = useMemo(() => maskLabel ? notificationMasker([account.label, account.email]) : null, [maskLabel, account.label, account.email]);
  const [manualPricing, setManualPricing] = useState(b.monthly_cost !== null || Boolean(b.plan_name) || b.custom_weekly_tokens !== null);
  const [planOverride, setPlanOverride] = useState(origPlan);
  const [nativeNote, setNativeNote] = useState(account.native_app_note);
  const [preferredBrowser, setPreferredBrowser] = useState(account.preferred_browser || '');
  const [taskTags, setTaskTags] = useState<string[]>(account.task_tags || []);
  const [enabled, setEnabled] = useState(account.enabled);

  const [renewalDay, setRenewalDay] = useState(b.renewal_day ? String(b.renewal_day) : '');
  const [nextRenewalDate, setNextRenewalDate] = useState(b.next_renewal_date || '');
  const [monthlyCost, setMonthlyCost] = useState(b.monthly_cost != null ? String(b.monthly_cost) : '');
  const [customWeeklyB, setCustomWeeklyB] = useState(
    b.custom_weekly_tokens != null ? String(b.custom_weekly_tokens / 1_000_000_000) : '',
  );
  const [currency, setCurrency] = useState(b.currency || 'USD');
  const [billingCountry, setBillingCountry] = useState(b.country ?? '');
  const [autoRenew, setAutoRenew] = useState(b.auto_renew ?? true);
  const [extraCreditsIsPrepaid, setExtraCreditsIsPrepaid] = useState(Boolean(b.extra_credits_is_prepaid));
  const [manualPromoUsd, setManualPromoUsd] = useState(b.manual_promo_credits_usd != null ? String(b.manual_promo_credits_usd) : '');
  const [manualPromoExp, setManualPromoExp] = useState(b.manual_promo_credits_expires_at || '');
  const [savedBilling, setSavedBilling] = useState(b);
  const [resetRenewal, setResetRenewal] = useState(false);
  const renewalSource = savedBilling.renewal_source;
  const [syncingBilling, setSyncingBilling] = useState(false);

  const [manualResets, setManualResets] = useState<BankedResetCredit[]>(() =>
    account.banked_resets.filter((r) => r.source === 'manual'),
  );
  const [newResetLabel, setNewResetLabel] = useState('');
  const [newResetExpiry, setNewResetExpiry] = useState('');
  const [invalidExpiry, setInvalidExpiry] = useState(false);
  const [sessionOverride, setSessionOverride] = useState('');
  const [weeklyOverride, setWeeklyOverride] = useState('');
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);

  const resetSeq = useRef(0);
  const expiryInput = useRef<HTMLInputElement>(null);
  const onSavedRef = useLatest(onSaved);
  useEscape(true, onClose, () => saving);

  const apiResets = useMemo(() => account.banked_resets.filter((r) => r.source !== 'manual'), [account.banked_resets]);
  const browserOptions = useMemo(() => browsers.filter((br) => br.installed || br.id === preferredBrowser), [browsers, preferredBrowser]);
  const hasCustomCountry = useMemo(() => Boolean(billingCountry && !COUNTRY_OPTIONS.some((c) => c.code === billingCountry)), [billingCountry]);

  const { plan, planName, hideSessionOverride } = editedPlan(account, manualPricing, planOverride);

  const canSyncClaudeBilling = Boolean(
    account.provider === 'claude' && typeof window !== 'undefined' &&
    window.__nocapNativeClaudeBilling && window.webkit?.messageHandlers?.nocapClaudeBilling,
  );
  const hasNativeGooglePopup = Boolean(
    typeof window !== 'undefined' && (window.__nocapNativeGoogleBilling || window.webkit?.messageHandlers?.nocapGoogleBilling),
  );

  useEffect(() => {
    if (account.provider !== 'antigravity' && account.provider !== 'claude') return;
    const isClaude = account.provider === 'claude';
    const eventName = isClaude ? 'nocap-claude-billing-synced' : 'nocap-google-billing-synced';
    const handler = (ev: Event) => {
      const detail = (ev as CustomEvent<BillingSyncResult>).detail;
      if (!detail || detail.account_id !== account.id) return;
      if (detail.interactive !== false) setSyncingBilling(false);
      if (detail.status === 'matched') {
        if (detail.interactive === false && renewalSource === 'manual') return;
        const update = billingSyncUpdate(savedBilling, detail);
        setSavedBilling({ ...update.saved, renewal_source: isClaude ? 'claude_web' : 'play_store' });
        if (!resetRenewal || update.interactive) {
          setRenewalDay(update.day);
          setNextRenewalDate(update.date);
        }
        setAutoRenew(update.autoRenew);
        if (update.interactive) { setResetRenewal(false); onSavedRef.current(); }
      }
    };
    window.addEventListener(eventName, handler);
    return () => window.removeEventListener(eventName, handler);
  }, [account.id, account.provider, onSavedRef, savedBilling, resetRenewal]);

  const handleSyncBilling = () => {
    if (canSyncClaudeBilling) {
      setSyncingBilling(true);
      window.webkit?.messageHandlers?.nocapClaudeBilling?.postMessage({
        accountId: account.id, email: account.email ?? null, interactive: true, expectedOrgUuid: account.external_account_id ?? null,
      });
    } else if (window.webkit?.messageHandlers?.nocapGoogleBilling) {
      setSyncingBilling(true);
      window.webkit.messageHandlers.nocapGoogleBilling.postMessage({ accountId: account.id, email: account.email ?? null, interactive: true });
    } else {
      window.open('https://play.google.com/store/account/subscriptions?docId=subs:com.google.android.apps.subscriptions.red:g1.ai.pro', '_blank', 'noopener,noreferrer');
    }
  };

  const collectResets = (explicit = false) => {
    const id = `manual-br-${Date.now()}-${++resetSeq.current}`;
    const resets = withManualReset(manualResets, newResetLabel, newResetExpiry, id, explicit, expiryInput.current?.validity);
    setInvalidExpiry(!resets);
    return resets;
  };

  const handleAddReset = () => {
    const resets = collectResets(true);
    if (!resets) return;
    setManualResets(resets);
    setNewResetLabel('');
    setNewResetExpiry('');
  };

  const handleSave = async (e: FormEvent) => {
    e.preventDefault();
    if (saving) return;
    const resets = collectResets();
    if (!resets) return;
    setSaving(true);
    setSaveError(null);
    try {
      const parsedDay = renewalDay.trim() ? parseInt(renewalDay, 10) : NaN;
      const normalizedDay = Number.isFinite(parsedDay) ? Math.max(1, Math.min(31, parsedDay)) : null;
      const normalizedNextDate = nextRenewalDate.trim() || null;
      const parsedWeeklyB = safeNum(customWeeklyB, 0);

      await api.patchAccount(account.id, accountPatch(account, savedBilling, {
        label: label === account.label ? undefined : label.trim() || account.label,
        plan,
        native_app_note: nativeNote.trim(),
        preferred_browser: preferredBrowser || 'default',
        task_tags: taskTags,
        enabled,
        ...renewalPatch(savedBilling, autoRenew, resetRenewal),
        billing: {
          renewal_day: normalizedDay,
          next_renewal_date: normalizedNextDate,
          monthly_cost: manualPricing ? safeNum(monthlyCost, 0) : null,
          currency,
          plan_name: planName,
          custom_weekly_tokens: manualPricing && parsedWeeklyB !== null ? Math.round(parsedWeeklyB * 1_000_000_000) : null,
          extra_credits_is_prepaid: extraCreditsIsPrepaid,
          manual_promo_credits_usd: safeNum(manualPromoUsd),
          manual_promo_credits_expires_at: manualPromoExp || null,
          country: billingCountry.trim() || null,
        },
        manual_banked_resets: resets,
        session_remaining: !hideSessionOverride && sessionOverride.trim() !== '' ? (safeNum(sessionOverride, 0) ?? undefined) : undefined,
        weekly_remaining: weeklyOverride.trim() !== '' ? (safeNum(weeklyOverride, 0) ?? undefined) : undefined,
      }));
      onSaved();
      onClose();
    } catch (err) {
      console.error(err);
      setSaveError(err instanceof Error && err.message ? err.message : t('설정을 저장하지 못했습니다. 입력값을 확인해 주세요.', 'Could not save account settings. Please check your inputs.'));
    } finally {
      setSaving(false);
    }
  };

  const policy = END_POLICY[account.provider];
  const manualRenewal = renewalSource === 'manual' || savedBilling.manual_auto_renew;
  const badge = RENEWAL_BADGE[resetRenewal ? 'none' : manualRenewal ? 'manual' : renewalSource ?? 'none'] ?? RENEWAL_BADGE.none;
  const renewalHelp =
    account.provider === 'codex'
      ? t('OpenAI 구독 API에서 다음 결제일과 자동 갱신 여부를 자동 동기화합니다. 직접 입력하면 수동 값으로 고정됩니다.', 'Auto-synced from OpenAI subscription API. Editing below pins a manual override.')
      : account.provider === 'claude'
        ? canSyncClaudeBilling || renewalSource === 'claude_web'
          ? t('Claude 결제 페이지에서 다음 결제일과 자동 갱신 여부를 확인할 수 있습니다.', 'Claude billing settings show the next billing date and whether your subscription will renew.')
          : t('Claude 구독 시작일(Stripe 결제 앵커)로 매월 결제일을 자동 추정합니다. 실제 결제일이 다르면 직접 수정하세요.', 'Monthly billing day is inferred from your Claude subscription start date. Edit below if your billing day differs.')
        : hasNativeGooglePopup
          ? t('우측 버튼으로 Google 정기 결제 팝업에서 1회 로그인하면 다음 결제일을 자동으로 읽어 오고, 이후 백그라운드에서 계속 갱신합니다.', 'Sign in once via the Google subscription popup to auto-read your next billing date and keep it updated silently in the background.')
          : t('nocap.app에서는 팝업 로그인으로 자동 인식하며, 웹 브라우저에서는 Google Play 정기 결제 페이지에서 확인해 입력할 수 있습니다.', 'Use the nocap.app popup to auto-detect, or check Google Play Subscriptions and enter below.');

  const syncBtnLabel = syncingBilling
    ? t('팝업에서 확인 중...', 'Checking popup...')
    : canSyncClaudeBilling
      ? t('Claude 결제일 자동 동기화', 'Sync from Claude billing')
      : hasNativeGooglePopup
        ? t('Google 구독 팝업으로 자동 인식', 'Auto-detect via Google popup')
        : t('Google Play 정기 결제 열기 ↗', 'Open Google Play ↗');

  return (
    <ModalShell onClose={onClose} canClose={() => !saving} className="flex max-h-[88vh] w-full max-w-lg flex-col overflow-hidden rounded-[10px] border shadow-2xl">
      <div className="flex shrink-0 items-center justify-between border-b border-dashed border-[var(--border)] px-5 py-4">
        <div>
          <h2 className="text-base font-semibold">{t('계정 설정', 'Account Settings')}</h2>
          <p className="text-xs" style={{ color: 'var(--ink-muted)' }}>
            {account.provider_name} · {maskIdentity(account.email || account.label, privacy)}
          </p>
        </div>
        <CloseButton onClick={() => !saving && onClose()} label={t('닫기', 'Close')} />
      </div>

      <form onSubmit={handleSave} className="flex min-h-0 flex-1 flex-col">
        <fieldset disabled={saving} className="min-w-0 flex-1 space-y-5 overflow-y-auto px-5 py-4">
          {saveError && <Notice tone="danger" className="rounded-xl font-medium">{saveError}</Notice>}
        <div className="space-y-3">
          <h3 className="text-xs font-semibold">{t('기본 정보', 'General')}</h3>
          <div className="flex items-end gap-2">
            <div className="min-w-0 flex-1">
              <LabeledInput label={t('계정 별칭', 'Label')} value={maskIdentity(label, maskLabel)} readOnly={maskLabel} onChange={setLabel} />
            </div>
            {privacy && <button type="button" className="te-key cursor-pointer rounded-[6px] px-3 py-2 text-xs" onClick={() => setShowLabel(v => !v)}>
              {maskLabel ? t('표시 및 편집', 'Reveal & edit') : t('숨기기', 'Hide')}
            </button>}
          </div>
          <LabeledInput label={t('선호 네이티브 앱 / 용도', 'Preferred Native App / Workflow')} value={maskLabel && nativeNote ? '••••' : nativeNote} readOnly={maskLabel} onChange={setNativeNote} />
          <div>
            <Field label={t('전용 브라우저 (Usage 페이지 열기)', 'Dedicated Browser (Open Usage Page)')}>
              <select value={preferredBrowser} onChange={(e) => setPreferredBrowser(e.target.value)} className={INPUT_CLS} style={inputStyle}>
                <option value="">{t('시스템 기본 브라우저 (Default)', 'System Default Browser')}</option>
                {browserOptions.map((br) => (
                  <option key={br.id} value={br.id}>{br.name}{!br.installed ? t(' (미설치)', ' (Not installed)') : ''}</option>
                ))}
              </select>
            </Field>
            <p className="mt-1 text-[10.5px]" style={{ color: 'var(--ink-muted)' }}>
              {t('계정별로 로그인해 둔 브라우저(예: Comet, Firefox)를 지정하면 카드에서 바로 해당 브라우저로 Usage 페이지를 엽니다.', 'Assign the browser logged into this account (e.g. Comet, Firefox) to open its Usage page directly.')}
            </p>
          </div>

          <div>
            <span className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>{t('적합한 작업 태그', 'Task-Fit Tags')}</span>
            <div className="mt-1.5 flex flex-wrap gap-1.5">
              {SELECTABLE_TASKS.map((opt) => {
                const selected = taskTags.includes(opt.id);
                return (
                  <button
                    key={opt.id}
                    type="button"
                    onClick={() => setTaskTags((prev) => (prev.includes(opt.id) ? prev.filter((x) => x !== opt.id) : [...prev, opt.id]))}
                    className="rounded-md border px-2.5 py-1 text-[11px] font-medium transition cursor-pointer"
                    style={selected ? { ...primaryStyle, borderColor: 'var(--btn-primary-bg)' } : { borderColor: 'var(--border-strong)', color: 'var(--ink-secondary)' }}
                  >
                    {opt[lang]}
                  </button>
                );
              })}
            </div>
          </div>

          <label className="inline-flex items-center gap-2 text-xs cursor-pointer" style={{ color: 'var(--ink-secondary)' }}>
            <input type="checkbox" checked={enabled} onChange={(e) => setEnabled(e.target.checked)} />
            <span>{t('추천 점수 및 월 구독료 집계에 포함', 'Include in Burn Priority & monthly spend totals')}
              {account.has_credentials && t(' · 계정 자동 전환을 켜면 이 계정도 사용할 수 있습니다.', ' · Automatic switching can use this account when enabled.')}
            </span>
          </label>
        </div>

        <Section>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <h3 className="text-xs font-semibold">{t('플랜 · 구독료 · 주간 용량', 'Plan · Pricing · Weekly Capacity')}</h3>
              <Pill tone={manualPricing ? 'warn' : 'ok'}>{manualPricing ? t('수동 고정', 'Manual') : t('자동 추적', 'Auto')}</Pill>
            </div>
            <Segmented
              value={manualPricing ? 'manual' : 'auto'}
              options={[
                { id: 'auto', label: t('자동 감지 (기본)', 'Auto-Detect') },
                { id: 'manual', label: t('수동 지정', 'Manual') },
              ]}
              onChange={(mode) => {
                const next = mode === 'manual';
                setManualPricing(next);
                if (next && monthlyCost === '' && account.token_estimate.effective_monthly_usd > 0) {
                  setMonthlyCost(String(Math.round(account.token_estimate.effective_monthly_usd)));
                  setCurrency('USD');
                }
              }}
            />
          </div>

          {!manualPricing ? (
            <div className="rounded-xl border px-3 py-2.5 text-xs" style={{ backgroundColor: 'var(--surface-subtle)', ...BORDER }}>
              <div className="flex items-center justify-between gap-2">
                <span className="font-semibold" style={{ color: 'var(--ink)' }}>{account.plan || account.token_estimate.tier_label}</span>
                <span className="font-mono-num text-[11px] font-semibold" style={{ color: 'var(--ok-ink)' }}>{account.token_estimate.tier_label}</span>
              </div>
              <p className="mt-1 text-[11px] leading-relaxed" style={{ color: 'var(--ink-muted)' }}>
                {t('동기화 시 서버에서 플랜 변경(업그레이드/다운그레이드)을 자동으로 감지해 구독료·주간 용량·ROI를 함께 업데이트합니다. 프로모션/할인 가격을 직접 고정하려면 위에서 "수동 지정"을 켜세요.', 'Automatically tracks plan upgrades/downgrades from the provider on every sync and updates price, weekly capacity, and ROI. Switch to "Manual" above to pin a custom or discounted rate.')}
              </p>
            </div>
          ) : (
            <div className="space-y-3 rounded-xl border p-3" style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border-strong)' }}>
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="text-[11px]" style={{ color: 'var(--warn-ink)' }}>
                  {t('수동 고정 중 — 플랜이 바뀌면 "자동 감지"로 돌리거나 금액을 직접 수정하세요.', 'Manual override active — switch back to Auto-Detect or edit here when your plan changes.')}
                </span>
                <div className="flex items-center gap-1">
                  {PRICE_PRESETS.map((cost) => (
                    <button
                      key={cost}
                      type="button"
                      onClick={() => { if (account.provider === 'claude' && cost === '200') setPlanOverride('Ultra'); setMonthlyCost(cost); setCurrency('USD'); }}
                      className="rounded border px-1.5 py-0.5 font-mono-num text-[10px] hover:opacity-80 cursor-pointer"
                      style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border-strong)', color: 'var(--ink-secondary)' }}
                    >
                      ${cost}
                    </button>
                  ))}
                </div>
              </div>
              <div className="grid grid-cols-3 gap-2.5">
                <LabeledInput label={t('플랜명 (선택)', 'Plan Name')} value={planOverride} onChange={setPlanOverride} placeholder="Pro / Max / Ultra" />
                <LabeledInput label={t('월 금액', 'Monthly Cost')} type="number" step="any" placeholder={t('200 또는 29000', '200')} value={monthlyCost} onChange={setMonthlyCost} />
                <Field label={t('통화', 'Currency')}><CurrencySelect value={currency} onChange={setCurrency} /></Field>
              </div>
              <LabeledInput
                label={t('주간 예상 총 토큰 직접 지정 (단위: B = 10억 토큰, 비워두면 자동 계산)', 'Custom Weekly Capacity (in Billions of tokens; blank for auto)')}
                type="number" step="any" placeholder={t('예: 18 (= 18B tokens/주)', 'e.g. 18 (= 18B tokens/wk)')} value={customWeeklyB} onChange={setCustomWeeklyB}
              />
            </div>
          )}

          <Section className="space-y-1.5 border-t pt-3.5">
            <label htmlFor="edit-billing-country" className="text-xs font-semibold">{t('결제 국가', 'Billing Country')}</label>
            <select id="edit-billing-country" value={billingCountry} onChange={(e) => setBillingCountry(e.target.value)} className="w-full rounded-lg border px-2.5 py-2 text-xs" style={inputStyle}>
              <option value="">{`${t('자동', 'Auto')} · ${countryLabel(account.perks?.effective_country ?? resolvedDefaultCountry, lang)}`}</option>
              {hasCustomCountry && <option value={billingCountry}>{billingCountry}</option>}
              {COUNTRY_OPTIONS.map((c) => <option key={c.code} value={c.code}>{countryLabel(c.code, lang)}</option>)}
            </select>
            <p className="text-[11px] leading-relaxed" style={{ color: 'var(--ink-muted)' }}>
              {t('이 계정에만 적용되며 전역 지역 설정보다 우선합니다. 예: 한국 거주자가 미국 Google 계정으로 구독했다면 "미국"을 선택하세요.', 'Applies to this account only and overrides the global region. E.g. a Korea resident subscribed via a US Google account should pick "United States".')}
            </p>
          </Section>

          <Section className="space-y-2.5 border-t pt-3.5">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2">
                <h4 className="text-xs font-semibold">{t('재결제일 · 구독 갱신', 'Billing Renewal Date')}</h4>
                <Pill tone={badge.tone}>{ko ? badge.ko : badge.en}</Pill>
              </div>
              {(account.provider === 'antigravity' || canSyncClaudeBilling) && (
                <button
                  type="button" disabled={syncingBilling} onClick={handleSyncBilling}
                  className="inline-flex items-center gap-1 rounded-lg border px-2.5 py-1 text-[11px] font-semibold transition hover:opacity-85 cursor-pointer disabled:opacity-50"
                  style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border-strong)', color: 'var(--ink)' }}
                >
                  <RefreshCw className={`h-3 w-3 ${syncingBilling ? 'animate-spin' : ''}`} />
                  {syncBtnLabel}
                </button>
              )}
              {manualRenewal && !resetRenewal && (
                <button type="button" onClick={() => { setResetRenewal(true); setRenewalDay(''); setNextRenewalDate(''); setAutoRenew(savedBilling.auto_renew); }} className="text-[10.5px] font-medium underline hover:opacity-80 cursor-pointer" style={{ color: 'var(--ink-secondary)' }}>
                  {t('비우고 자동 동기화로 되돌리기', 'Reset to auto-sync')}
                </button>
              )}
            </div>

            <p className="text-[11px] leading-relaxed" style={{ color: 'var(--ink-muted)' }}>{renewalHelp}</p>

            <div className="grid grid-cols-2 gap-2.5">
              <LabeledInput label={t('매월 결제일 (1~31)', 'Monthly Renewal Day (1–31)')} type="number" min={1} max={31} placeholder="15" value={renewalDay} onChange={v => { setResetRenewal(false); setRenewalDay(v); }} />
              <LabeledInput label={t('다음 결제일 지정 (선택)', 'Next Renewal Date (optional)')} type="date" value={nextRenewalDate} onChange={v => { setResetRenewal(false); setNextRenewalDate(v); }} />
            </div>

            <label className="inline-flex items-center gap-2 text-xs cursor-pointer" style={{ color: 'var(--ink-secondary)' }}>
              <input type="checkbox" checked={autoRenew} onChange={(e) => { setResetRenewal(false); setAutoRenew(e.target.checked); }} />
              {t('구독 자동 갱신 중 (해지 예정이면 체크 해제)', 'Subscription auto-renews (uncheck if cancelling)')}
            </label>
            {!autoRenew && (
              <p className="rounded-xl border px-3 py-2 text-[11px] leading-relaxed" style={{ backgroundColor: `var(--${policy.tone}-bg)`, borderColor: `var(--${policy.tone}-border)`, color: `var(--${policy.tone}-ink)` }}>
                {policy[lang]}
              </p>
            )}
          </Section>

          <Section className="space-y-2.5 border-t pt-3.5">
            <h4 className="text-xs font-semibold">{t('선불 · 프로모션 크레딧 (선택)', 'Prepaid & Promo Credits (optional)')}</h4>
            <label className="flex cursor-pointer items-start gap-2 text-xs" style={{ color: 'var(--ink-secondary)' }}>
              <input type="checkbox" className="mt-0.5" checked={extraCreditsIsPrepaid} onChange={(e) => setExtraCreditsIsPrepaid(e.target.checked)} />
              {t('API 감지 Extra Usage/Credits를 선불·프로모션 잔액으로 취급 (구독 종료/만료 전 우선 소진 추천에 반영)', 'Treat API-detected Extra Usage/Credits as prepaid/promo balance (boost burn priority before expiry)')}
            </label>
            {!extraCreditsIsPrepaid && (
              <p className="text-[11px] leading-relaxed" style={{ color: 'var(--ink-muted)' }}>
                {t('후불 지출 한도는 우선 소진 추천에서 제외되며, 구독 종료 시 사용 제한을 확인하라는 경고만 표시됩니다.', 'Postpaid spend limits only trigger a warning to check for frozen access. They do not raise the priority of paid overage.')}
              </p>
            )}
            <div className="grid grid-cols-2 gap-2.5">
              <LabeledInput label={t('수동 크레딧 잔액 (USD)', 'Manual Promo Credits (USD)')} type="number" min={0} step="any" placeholder="50" value={manualPromoUsd} onChange={setManualPromoUsd} />
              <LabeledInput label={t('만료일 (선택)', 'Expiry Date (optional)')} type="date" value={manualPromoExp} onChange={setManualPromoExp} />
            </div>
          </Section>
        </Section>

        <Section>
          <h3 className="text-xs font-semibold">{t('Banked Reset (만료일)', 'Banked Resets (Expiry)')}</h3>
          {apiResets.length > 0 && (
            <div className="space-y-1 rounded-lg border p-3 text-xs" style={{ ...BORDER, backgroundColor: 'var(--surface-subtle)' }}>
              <div className="font-medium">{t(`API 자동 감지 (${apiResets.length}개)`, `Auto-detected via API (${apiResets.length})`)}</div>
              {apiResets.map((r) => (
                <div key={r.id} className="flex flex-wrap items-center justify-between gap-x-2 gap-y-1 text-[11px]" style={{ color: 'var(--ink-secondary)' }}>
                  <span>
                    {maskReset?.(r.label) ?? r.label}
                    {!autoRenew && r.survival_policy === 'survives_on_resubscribe' && (
                      <span className="ml-1 text-[10px]" style={{ color: 'var(--ink-muted)' }}>{t('(재구독 시 유지)', '(retained on resubscription)')}</span>
                    )}
                  </span>
                  {r.cutoff_by_subscription === true ? (
                    <span className="rounded-full px-2 py-0.5 font-mono-num text-[10px] font-semibold" style={{ backgroundColor: 'var(--danger-bg)', color: 'var(--danger-ink)' }}>
                      {t('구독 종료로 조기 만료', 'Expires early at subscription end')}
                      {r.effective_expires_at && ` · ${formatShortDate(r.effective_expires_at, lang, true)}`}
                    </span>
                  ) : (
                    <span className="font-mono-num">{r.expires_at ? `${t('만료 ', 'Exp ')}${formatShortDate(r.expires_at, lang, true)}` : t('만료 없음', 'No expiry')}</span>
                  )}
                </div>
              ))}
            </div>
          )}

          <div className="space-y-1.5">
            {manualResets.map((r) => (
              <div key={r.id} className="flex items-center justify-between rounded-lg border px-3 py-2 text-xs" style={BORDER}>
                <div>
                  <span className="font-medium">{maskReset?.(r.label) ?? r.label}</span>
                  <span className="ml-2 font-mono-num text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                    {r.expires_at ? formatShortDate(r.expires_at, lang, true) : t('만료 미지정', 'No expiry')}
                  </span>
                </div>
                <button type="button" onClick={() => setManualResets((prev) => prev.filter((x) => x.id !== r.id))} className="hover:text-red-500 cursor-pointer" style={{ color: 'var(--ink-muted)' }}>
                  <Trash2 className="h-3.5 w-3.5" />
                </button>
              </div>
            ))}
          </div>

          <div className="grid grid-cols-12 gap-2">
            <Input
              type="text" placeholder={t('리셋권 이름', 'Reset label')} value={newResetLabel} onChange={setNewResetLabel}
              onKeyDown={(e) => {
                if (e.key !== 'Enter') return;
                e.preventDefault();
                if (canAddResetOnEnter(e.nativeEvent, newResetLabel, newResetExpiry)) handleAddReset();
              }}
              className="col-span-5 rounded-lg border px-2.5 py-1.5 text-xs"
            />
            <Input ref={expiryInput} type="datetime-local" value={newResetExpiry} onChange={v => { setInvalidExpiry(false); setNewResetExpiry(v); }}
              onInvalid={() => setInvalidExpiry(true)} className="col-span-5 rounded-lg border px-2 py-1.5 text-[11px]" />
            <button type="button" onClick={handleAddReset} className="col-span-2 inline-flex items-center justify-center gap-1 rounded-lg border text-xs font-medium cursor-pointer" style={{ borderColor: 'var(--border-strong)', color: 'var(--ink)' }}>
              <Plus className="h-3.5 w-3.5" /> {t('추가', 'Add')}
            </button>
          </div>
          {invalidExpiry && <Notice tone="danger">{t('리셋권 만료 날짜와 시간을 확인해 주세요.', 'Check the reset expiry date and time.')}</Notice>}
        </Section>

        <Section className="space-y-2 border-t pt-4">
          <h3 className="text-xs font-semibold">{t('쿼터 수동 보정 (선택)', 'Manual Quota Override (optional)')}</h3>
          <div className="grid grid-cols-2 gap-2.5">
            {hideSessionOverride ? (
              <p className="self-center text-[11px] text-[var(--ink-muted)]">{t('이 플랜은 5시간 세션 한도가 없습니다', 'This plan has no 5-hour session limit')}</p>
            ) : (
              <Input type="number" min={0} max={100} placeholder={t('5h 잔여 %', '5h Remaining %')} value={sessionOverride} onChange={setSessionOverride} className="rounded-lg border px-2.5 py-2 text-xs" />
            )}
            <Input type="number" min={0} max={100} placeholder={t('주간 잔여 %', 'Weekly Remaining %')} value={weeklyOverride} onChange={setWeeklyOverride} className="rounded-lg border px-2.5 py-2 text-xs" />
          </div>
        </Section>

        </fieldset>

        <div className="flex shrink-0 justify-end gap-2 border-t border-dashed border-[var(--border)] bg-[var(--surface-subtle)]/55 px-5 py-3">
          <button type="button" disabled={saving} onClick={() => !saving && onClose()} className="te-key rounded-[6px] px-4 py-1.5 text-xs font-medium text-[var(--ink-secondary)] cursor-pointer disabled:opacity-50">
            {t('취소', 'Cancel')}
          </button>
          <button type="submit" disabled={saving} className="te-key-primary rounded-[6px] px-4 py-1.5 text-xs font-semibold cursor-pointer disabled:opacity-50">
            {saving ? t('저장 중...', 'Saving...') : t('저장', 'Save')}
          </button>
        </div>
      </form>
    </ModalShell>
  );
}
