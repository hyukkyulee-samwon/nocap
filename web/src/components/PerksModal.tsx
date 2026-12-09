import { useEffect, useId, useMemo, useRef, useState } from 'react';
import type { CSSProperties, ReactNode } from 'react';
import {
  ArrowRight,
  Ban,
  CalendarClock,
  Check,
  ChevronDown,
  ChevronRight,
  CircleCheck,
  Copy,
  ExternalLink,
  Eye,
  Gift,
  Info,
  KeyRound,
  Loader2,
  Play,
  Repeat,
  Save,
  ShieldCheck,
  Terminal,
  Trash2,
  TriangleAlert,
  Users,
  Wallet,
  X,
} from 'lucide-react';
import type { Lang } from '../i18n';
import type {
  AccountPerksSummary,
  ApiCreditVaultMeta,
  InstalledBrowser,
  PublicAccount,
  SubscriptionPerk,
} from '../types';
import {
  apiCreditUsageGuide,
  COUNTRY_OPTIONS,
  countryOption,
  countryShortBadge,
  countrySourceLabel,
  isSafeHttpsUrl,
  perkCategoryLabel,
  type ApiCreditUsageGuide,
  type PerkActionTarget,
} from '../perksMeta';
import { maskIdentity, providerMeta } from '../utils';
import {
  fmtUsd,
  okPillStyle as okPill,
  perMonth,
  perkGroup,
  type PerkGroup,
  warnPillStyle as warnPill,
} from './AccountPerksStrip';

/* ──────────────────────────────────────────────────────────────────────────
   Shared helpers
   ────────────────────────────────────────────────────────────────────────── */

const QUICK_PREVIEW_CODES = ['KR', 'US', 'JP', 'UK', 'DE'] as const;

const inputStyle: CSSProperties = {
  backgroundColor: 'var(--surface)',
  borderColor: 'var(--border-strong)',
  color: 'var(--ink)',
};

const mutedPill: CSSProperties = {
  backgroundColor: 'var(--surface-subtle)',
  borderColor: 'var(--border)',
  color: 'var(--ink-muted)',
};

function normCountry(code: string | null | undefined): string {
  return countryOption(code).code;
}

function cadenceLabel(cadence: string, ko: boolean): string | null {
  switch (cadence) {
    case 'one_time_auto_renew':
      return ko ? '1회 연동 → 매달 자동' : 'Link once → auto monthly';
    case 'monthly_manual':
      return ko ? '매달 직접 수령' : 'Claim each month';
    case 'automatic':
      return ko ? '자동 적용' : 'Automatic';
    default:
      return null;
  }
}

function catalogAsOf(raw: string, ko: boolean): string {
  const ym = /^\d{4}-\d{2}/.exec(raw)?.[0] ?? raw;
  return ko ? `${ym} 기준` : `As of ${ym}`;
}

/** Action-needed perks first, then highest monthly value; otherwise catalog order. */
function sortPerks(items: SubscriptionPerk[]): SubscriptionPerk[] {
  return items
    .map((p, i) => ({ p, i }))
    .sort((a, b) => {
      const aNeeds = a.p.requires_claim && !a.p.claimed ? 1 : 0;
      const bNeeds = b.p.requires_claim && !b.p.claimed ? 1 : 0;
      if (aNeeds !== bNeeds) return bNeeds - aNeeds;
      const av = a.p.estimated_monthly_usd ?? 0;
      const bv = b.p.estimated_monthly_usd ?? 0;
      if (av !== bv) return bv - av;
      return a.i - b.i;
    })
    .map(({ p }) => p);
}

/* ──────────────────────────────────────────────────────────────────────────
   2. PerksModal — full inspection & action modal
   ────────────────────────────────────────────────────────────────────────── */

export interface PerksModalProps {
  account: PublicAccount | null;
  lang: Lang;
  privacy: boolean;
  browsers?: InstalledBrowser[];
  resolvedDefaultCountry?: string;
  claimingPerkId?: string | null;
  openingPerkId?: string | null;
  onClose: () => void;
  onToggleClaim: (accountId: string, perkId: string, claimed: boolean) => Promise<void>;
  onOpenPerk: (
    accountId: string,
    perkId: string,
    target?: PerkActionTarget,
    browser?: string,
  ) => Promise<void>;
  onChangeAccountCountry: (accountId: string, country: string | null) => Promise<void>;
  onChangeAccountBrowser?: (accountId: string, browser: string) => Promise<void>;
  onFetchPreviewPerks?: (accountId: string, country: string) => Promise<AccountPerksSummary | null>;
  onOpenApiStudio?: () => void;
  onSaveApiKey?: (accountId: string, apiKey: string) => Promise<void>;
  onDeleteApiKey?: (accountId: string) => Promise<void>;
}

export default function PerksModal(props: PerksModalProps) {
  const { account } = props;
  if (!account) return null;
  // Keyed so preview / expansion state never leaks between accounts.
  return <PerksModalInner key={account.id} {...props} account={account} />;
}

interface PreviewDiff {
  gained: SubscriptionPerk[];
  lost: SubscriptionPerk[];
  apiDelta: number;
}

function PerksModalInner({
  account,
  lang,
  privacy,
  browsers,
  resolvedDefaultCountry,
  claimingPerkId,
  openingPerkId,
  onClose,
  onToggleClaim,
  onOpenPerk,
  onChangeAccountCountry,
  onChangeAccountBrowser,
  onFetchPreviewPerks,
  onOpenApiStudio,
  onSaveApiKey,
  onDeleteApiKey,
}: PerksModalProps & { account: PublicAccount }) {
  const ko = lang === 'ko';
  const titleId = useId();
  const saved = account.perks ?? null;
  const effectiveCode = saved ? normCountry(saved.effective_country) : normCountry(resolvedDefaultCountry);
  const savedOverride = account.billing.country ? normCountry(account.billing.country) : '';

  const [previewCountry, setPreviewCountry] = useState<string | null>(null);
  const [previewSummary, setPreviewSummary] = useState<AccountPerksSummary | null>(null);
  const [previewLoading, setPreviewLoading] = useState(false);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [savingCountry, setSavingCountry] = useState(false);
  const [selectedBrowser, setSelectedBrowser] = useState<string>(account.preferred_browser ?? 'default');
  const [savingBrowser, setSavingBrowser] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set());
  const [guideOverrides, setGuideOverrides] = useState<Record<string, boolean>>({});
  const previewReq = useRef(0);
  const backdropPressed = useRef(false);

  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const busy = savingCountry || savingBrowser;
  const busyRef = useRef(busy);
  busyRef.current = busy;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !busyRef.current) onCloseRef.current();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  // Re-sync browser dropdown when account.preferred_browser updates externally.
  useEffect(() => {
    if (!savingBrowser) {
      setSelectedBrowser(account.preferred_browser ?? 'default');
    }
  }, [account.preferred_browser, savingBrowser]);

  const previewActive = previewCountry !== null && previewSummary !== null;
  const summary: AccountPerksSummary | null = previewActive ? previewSummary : saved;

  const clearPreview = () => {
    previewReq.current += 1;
    setPreviewCountry(null);
    setPreviewSummary(null);
    setPreviewLoading(false);
    setPreviewError(null);
  };

  const startPreview = async (code: string) => {
    if (!onFetchPreviewPerks) return;
    if (code === effectiveCode || (code === previewCountry && previewSummary !== null)) {
      clearPreview();
      return;
    }
    const req = ++previewReq.current;
    setPreviewCountry(code);
    setPreviewSummary(null);
    setPreviewError(null);
    setPreviewLoading(true);
    try {
      const res = await onFetchPreviewPerks(account.id, code);
      if (req !== previewReq.current) return;
      if (res) {
        setPreviewSummary(res);
      } else {
        setPreviewCountry(null);
        setPreviewError(ko ? '이 국가의 혜택 정보를 불러오지 못했습니다.' : 'Could not load perks for this country.');
      }
    } catch {
      if (req !== previewReq.current) return;
      setPreviewCountry(null);
      setPreviewError(ko ? '미리보기를 불러오지 못했습니다. 다시 시도해 주세요.' : 'Preview failed. Please try again.');
    } finally {
      if (req === previewReq.current) setPreviewLoading(false);
    }
  };

  const saveCountry = async (country: string | null) => {
    setSavingCountry(true);
    setActionError(null);
    try {
      await onChangeAccountCountry(account.id, country);
      clearPreview();
    } catch {
      setActionError(ko ? '계정 국가를 저장하지 못했습니다.' : 'Could not save the account country.');
    } finally {
      setSavingCountry(false);
    }
  };

  const toggleClaim = async (perk: SubscriptionPerk) => {
    setActionError(null);
    const next = !perk.claimed;
    try {
      await onToggleClaim(account.id, perk.id, next);
      // When the user marks an API credit linked, automatically reveal its usage guide.
      if (next && perk.category === 'api_credits') {
        setGuideOverrides((prev) => {
          if (!(perk.id in prev)) return prev;
          const copy = { ...prev };
          delete copy[perk.id];
          return copy;
        });
      }
    } catch {
      setActionError(ko ? '연동 상태를 바꾸지 못했습니다.' : 'Could not update the linked state.');
    }
  };

  const openPerk = async (perk: SubscriptionPerk, target?: PerkActionTarget) => {
    setActionError(null);
    try {
      await onOpenPerk(account.id, perk.id, target, selectedBrowser);
    } catch {
      setActionError(ko ? '페이지를 열지 못했습니다.' : 'Could not open the page.');
    }
  };

  const changeBrowser = async (nextBrowser: string) => {
    const prevBrowser = selectedBrowser;
    setSelectedBrowser(nextBrowser);
    if (!onChangeAccountBrowser) return;
    setSavingBrowser(true);
    setActionError(null);
    try {
      await onChangeAccountBrowser(account.id, nextBrowser);
    } catch {
      setSelectedBrowser(prevBrowser);
      setActionError(ko ? '브라우저 설정을 저장하지 못했습니다.' : 'Could not save browser setting.');
    } finally {
      setSavingBrowser(false);
    }
  };

  const installedBrowsers = useMemo(() => (browsers ?? []).filter((b) => b.installed), [browsers]);

  const toggleGuide = (perk: SubscriptionPerk) => {
    const current = guideOverrides[perk.id] ?? perk.claimed;
    setGuideOverrides((prev) => ({ ...prev, [perk.id]: !current }));
  };

  const toggleExpanded = (id: string) =>
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });

  const groups = useMemo(() => {
    const out: Record<PerkGroup, SubscriptionPerk[]> = { available: [], caveat: [], unavailable: [] };
    for (const p of summary?.items ?? []) out[perkGroup(p)].push(p);
    return {
      available: sortPerks(out.available),
      caveat: sortPerks(out.caveat),
      unavailable: out.unavailable,
    };
  }, [summary]);

  const diff: PreviewDiff | null = useMemo(() => {
    if (!previewActive || !previewSummary || !saved) return null;
    const savedById = new Map(saved.items.map((p) => [p.id, p]));
    const previewById = new Map(previewSummary.items.map((p) => [p.id, p]));
    const usable = (p: SubscriptionPerk | undefined) => p !== undefined && perkGroup(p) !== 'unavailable';
    return {
      gained: previewSummary.items.filter((p) => usable(p) && !usable(savedById.get(p.id))),
      lost: saved.items.filter((p) => usable(p) && !usable(previewById.get(p.id))),
      apiDelta: previewSummary.monthly_api_credit_usd - saved.monthly_api_credit_usd,
    };
  }, [previewActive, previewSummary, saved]);

  const gainedIds = useMemo(() => new Set(diff?.gained.map((p) => p.id) ?? []), [diff]);

  const meta = providerMeta(account.provider);
  const tierLabel = account.token_estimate.tier_label || account.plan || '';
  const tierBanner = saved && saved.tier_ambiguous && saved.tier_hint ? saved.tier_hint : null;
  const previewOpt = previewCountry ? countryOption(previewCountry) : null;
  const actionsLocked = previewActive || previewLoading;

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/45 p-4 backdrop-blur-[2px]"
      onMouseDown={(e) => {
        backdropPressed.current = e.target === e.currentTarget;
      }}
      onClick={(e) => {
        if (backdropPressed.current && e.target === e.currentTarget && !busy) onClose();
        backdropPressed.current = false;
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        className="flex max-h-[90vh] w-full max-w-2xl flex-col overflow-hidden rounded-2xl border shadow-xl"
        style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)', color: 'var(--ink)' }}
      >
        {/* ── Header ─────────────────────────────────────────────── */}
        <div className="flex items-start justify-between gap-3 border-b px-5 pb-3.5 pt-4" style={{ borderColor: 'var(--border)' }}>
          <div className="min-w-0">
            <div className="flex items-center gap-2">
              <Gift className="h-4 w-4 shrink-0" style={{ color: 'var(--ink-secondary)' }} aria-hidden />
              <h2 id={titleId} className="text-base font-semibold">
                {ko ? '구독 혜택' : 'Subscription Perks'}
              </h2>
            </div>
            <div className="mt-1.5 flex flex-wrap items-center gap-1.5 text-[11px]">
              <span className="max-w-[16rem] truncate font-medium" style={{ color: 'var(--ink-secondary)' }}>
                {maskIdentity(account.label, privacy)}
              </span>
              <Badge style={mutedPill}>
                <span className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: meta.dotColor }} aria-hidden />
                {account.provider_name || meta.name}
              </Badge>
              {tierLabel && (
                <Badge style={mutedPill}>
                  {tierLabel}
                  {saved?.tier_ambiguous ? ' ?' : ''}
                </Badge>
              )}
              {saved && (
                <Badge style={mutedPill}>
                  <span className="font-mono-num">{countryShortBadge(saved.effective_country)}</span>
                  <span>· {countrySourceLabel(saved.country_source, lang)}</span>
                </Badge>
              )}
              {previewActive && previewOpt && (
                <Badge style={warnPill}>
                  <Eye className="h-3 w-3" aria-hidden />
                  {ko ? `${previewOpt.flag} ${previewOpt.code} 미리보기` : `Previewing ${previewOpt.flag} ${previewOpt.code}`}
                </Badge>
              )}
            </div>
          </div>
          <button
            type="button"
            disabled={busy}
            onClick={() => !busy && onClose()}
            aria-label={ko ? '닫기' : 'Close'}
            className="cursor-pointer rounded-md p-1 transition hover:opacity-70 disabled:cursor-default disabled:opacity-40"
            style={{ color: 'var(--ink-muted)' }}
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* ── Body ───────────────────────────────────────────────── */}
        <div className="min-h-0 flex-1 space-y-4 overflow-y-auto px-5 py-4">
          {/* Country control bar */}
          <div
            className="space-y-2.5 rounded-xl border p-3"
            style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
          >
            {onFetchPreviewPerks && (
              <div className="flex flex-wrap items-center gap-1.5">
                <span className="mr-1 inline-flex items-center gap-1 text-[11px] font-semibold" style={{ color: 'var(--ink-secondary)' }}>
                  <Eye className="h-3 w-3" aria-hidden />
                  {ko ? '다른 국가 미리보기' : 'Preview country'}
                </span>
                {QUICK_PREVIEW_CODES.map((code) => {
                  const opt = countryOption(code);
                  const isCurrent = code === effectiveCode;
                  const isSelected = previewCountry ? code === previewCountry : isCurrent;
                  return (
                    <button
                      key={code}
                      type="button"
                      onClick={() => void startPreview(code)}
                      aria-pressed={isSelected}
                      disabled={busy}
                      className="inline-flex cursor-pointer items-center gap-1 rounded-full border px-2 py-0.5 font-mono-num text-[11px] font-semibold transition hover:opacity-85 disabled:cursor-default disabled:opacity-50"
                      style={
                        isSelected
                          ? { backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)', borderColor: 'var(--btn-primary-bg)' }
                          : { backgroundColor: 'var(--surface)', color: 'var(--ink-secondary)', borderColor: 'var(--border-strong)' }
                      }
                      title={isCurrent ? (ko ? '현재 적용 국가' : 'Current country') : undefined}
                    >
                      <span aria-hidden>{opt.flag}</span>
                      {opt.code}
                      {isCurrent && (
                        <span className="h-1 w-1 rounded-full" style={{ backgroundColor: 'currentColor' }} aria-hidden />
                      )}
                    </button>
                  );
                })}
                {previewLoading && <Loader2 className="ml-1 h-3.5 w-3.5 animate-spin" style={{ color: 'var(--ink-muted)' }} aria-hidden />}
                {previewCountry && !previewLoading && (
                  <button
                    type="button"
                    onClick={clearPreview}
                    className="ml-auto cursor-pointer text-[11px] font-medium underline-offset-2 hover:underline"
                    style={{ color: 'var(--ink-secondary)' }}
                  >
                    {ko ? '현재 국가로 돌아가기' : 'Back to current'}
                  </button>
                )}
              </div>
            )}

            <div className="flex flex-wrap items-center gap-2">
              <label
                htmlFor={`${titleId}-country`}
                className="inline-flex items-center gap-1 text-[11px] font-semibold"
                style={{ color: 'var(--ink-secondary)' }}
              >
                <Save className="h-3 w-3" aria-hidden />
                {ko ? '계정 결제 국가' : 'Account billing country'}
              </label>
              <select
                id={`${titleId}-country`}
                value={savedOverride}
                disabled={busy}
                onChange={(e) => void saveCountry(e.target.value || null)}
                className="min-w-[11rem] rounded-lg border px-2 py-1 text-[11.5px] disabled:opacity-60"
                style={inputStyle}
              >
                <option value="">
                  {ko ? '자동' : 'Auto'}
                  {effectiveCode ? ` · ${countryShortBadge(savedOverride ? resolvedDefaultCountry : effectiveCode)}` : ''}
                </option>
                {COUNTRY_OPTIONS.map((c) => (
                  <option key={c.code} value={c.code}>
                    {c.flag} {ko ? c.ko : c.en}
                  </option>
                ))}
              </select>
              {savingCountry && <Loader2 className="h-3.5 w-3.5 animate-spin" style={{ color: 'var(--ink-muted)' }} aria-hidden />}
              {installedBrowsers.length > 0 && (
                <div className="flex items-center gap-1.5">
                  <label
                    htmlFor={`${titleId}-browser`}
                    className="inline-flex items-center gap-1 text-[11px] font-semibold"
                    style={{ color: 'var(--ink-secondary)' }}
                  >
                    <ExternalLink className="h-3 w-3" aria-hidden />
                    {ko ? '열기 브라우저' : 'Open with'}
                  </label>
                  <select
                    id={`${titleId}-browser`}
                    value={selectedBrowser}
                    disabled={savingBrowser}
                    onChange={(e) => void changeBrowser(e.target.value)}
                    className="rounded-lg border px-2 py-1 text-[11.5px] disabled:opacity-60"
                    style={inputStyle}
                  >
                    <option value="default">{ko ? '시스템 기본' : 'System default'}</option>
                    {installedBrowsers.map((b) => (
                      <option key={b.id} value={b.id}>
                        {b.name}
                      </option>
                    ))}
                    {selectedBrowser !== 'default' &&
                      !installedBrowsers.some((b) => b.id === selectedBrowser) && (
                        <option value={selectedBrowser}>{selectedBrowser}</option>
                      )}
                  </select>
                  {savingBrowser && (
                    <Loader2 className="h-3.5 w-3.5 animate-spin" style={{ color: 'var(--ink-muted)' }} aria-hidden />
                  )}
                </div>
              )}
              {previewActive && previewOpt && previewCountry !== savedOverride && (
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => void saveCountry(previewCountry)}
                  className="ml-auto inline-flex cursor-pointer items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-semibold transition hover:opacity-90 disabled:cursor-default disabled:opacity-50"
                  style={{ backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' }}
                >
                  <Save className="h-3 w-3" aria-hidden />
                  {ko ? `${previewOpt.flag} 이 국가로 계정 설정 저장` : `Save ${previewOpt.flag} as account country`}
                </button>
              )}
            </div>

            {previewError && (
              <p className="text-[11px]" style={{ color: 'var(--danger-ink)' }}>
                {previewError}
              </p>
            )}
          </div>

          {/* Preview comparison */}
          {diff && previewOpt && saved && (
            <PreviewComparison diff={diff} ko={ko} fromBadge={countryShortBadge(saved.effective_country)} toBadge={`${previewOpt.flag} ${previewOpt.code}`} />
          )}

          {tierBanner && (
            <div
              className="flex items-start gap-2 rounded-xl border px-3 py-2.5 text-[11.5px] leading-relaxed"
              style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)', color: 'var(--ink-secondary)' }}
            >
              <Info className="mt-0.5 h-3.5 w-3.5 shrink-0" style={{ color: 'var(--ink-muted)' }} aria-hidden />
              <div>
                <p>{tierBanner}</p>
                <p className="mt-0.5" style={{ color: 'var(--ink-muted)' }}>
                  {ko
                    ? '계정 설정 → "플랜 · 구독료"에서 정확한 플랜과 월 금액을 지정하면 혜택 금액이 정확하게 계산됩니다.'
                    : 'Set the exact plan and monthly cost under Edit Account → "Plan · Pricing" for precise perk amounts.'}
                </p>
              </div>
            </div>
          )}

          {actionError && (
            <p
              className="rounded-xl border px-3 py-2 text-[11.5px]"
              style={{ backgroundColor: 'var(--danger-bg)', borderColor: 'var(--danger-border)', color: 'var(--danger-ink)' }}
              role="alert"
            >
              {actionError}
            </p>
          )}

          {!summary ? (
            <div
              className="rounded-xl border px-4 py-8 text-center text-xs"
              style={{ borderColor: 'var(--border)', color: 'var(--ink-muted)' }}
            >
              {previewLoading
                ? (ko ? '혜택 정보를 불러오는 중…' : 'Loading perks…')
                : (ko ? '이 계정의 플랜에 대한 혜택 정보가 아직 없습니다.' : 'No perk information for this plan yet.')}
            </div>
          ) : (
            <div className={`space-y-4 transition-opacity ${previewLoading ? 'opacity-55' : ''}`}>
              {/* KPI strip */}
              <div className="grid grid-cols-3 gap-2">
                <Kpi
                  label={ko ? '이용 가능' : 'Available'}
                  value={String(summary.available_count + summary.caveat_count)}
                  sub={
                    summary.caveat_count > 0
                      ? ko ? `확인 필요 ${summary.caveat_count}` : `${summary.caveat_count} with caveats`
                      : summary.unclaimed_action_count > 0
                        ? ko ? `미연동 ${summary.unclaimed_action_count}` : `${summary.unclaimed_action_count} unlinked`
                        : ko ? '모두 적용됨' : 'All set'
                  }
                  subTone={summary.caveat_count > 0 || summary.unclaimed_action_count > 0 ? 'warn' : 'muted'}
                />
                <Kpi
                  label={ko ? '월 API 크레딧' : 'Monthly API credits'}
                  value={summary.monthly_api_credit_usd > 0 ? perMonth(summary.monthly_api_credit_usd, ko) : '—'}
                  sub={
                    summary.expiring_monthly_credit_usd > 0
                      ? ko
                        ? `${fmtUsd(summary.expiring_monthly_credit_usd)} 이월 불가 · 매달 소멸`
                        : `${fmtUsd(summary.expiring_monthly_credit_usd)} doesn't roll over`
                      : summary.monthly_api_credit_usd > 0
                        ? ko ? '매달 자동 지급' : 'Granted monthly'
                        : ko ? '포함되지 않음' : 'Not included'
                  }
                  subTone={summary.expiring_monthly_credit_usd > 0 ? 'warn' : 'muted'}
                />
                <Kpi
                  label={ko ? '지역 미지원' : 'Unavailable in region'}
                  value={String(summary.unavailable_count)}
                  sub={countryShortBadge(summary.effective_country)}
                  subTone="muted"
                  muted={summary.unavailable_count === 0}
                />
              </div>

              {actionsLocked && previewActive && (
                <p className="flex items-center gap-1.5 text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  <Eye className="h-3 w-3 shrink-0" aria-hidden />
                  {ko
                    ? '미리보기 중에는 연동 표시·페이지 열기가 비활성화됩니다. 이 국가로 저장하면 사용할 수 있습니다.'
                    : 'Linking and opening pages are disabled while previewing. Save this country to act on these perks.'}
                </p>
              )}

              {groups.available.length > 0 && (
                <PerkSection
                  icon={<CircleCheck className="h-3.5 w-3.5" style={{ color: 'var(--ok-ink)' }} aria-hidden />}
                  title={ko ? '이용 가능' : 'Available'}
                  count={groups.available.length}
                >
                  {groups.available.map((p) => (
                    <PerkRow
                      key={p.id}
                      perk={p}
                      group="available"
                      lang={lang}
                      privacy={privacy}
                      locked={actionsLocked}
                      claiming={claimingPerkId === p.id}
                      openingKey={openingPerkId}
                      expanded={expanded.has(p.id)}
                      guideOpen={guideOverrides[p.id] ?? p.claimed}
                      gainedLabel={gainedIds.has(p.id) && previewOpt ? `+ ${previewOpt.code}` : null}
                      apiVault={account.api_credit_vault}
                      onOpenApiStudio={onOpenApiStudio}
                      onSaveApiKey={onSaveApiKey ? (key) => onSaveApiKey(account.id, key) : undefined}
                      onDeleteApiKey={onDeleteApiKey ? () => onDeleteApiKey(account.id) : undefined}
                      onToggleExpanded={() => toggleExpanded(p.id)}
                      onToggleGuide={() => toggleGuide(p)}
                      onToggleClaim={() => void toggleClaim(p)}
                      onOpen={(target) => void openPerk(p, target)}
                    />
                  ))}
                </PerkSection>
              )}

              {groups.caveat.length > 0 && (
                <PerkSection
                  icon={<TriangleAlert className="h-3.5 w-3.5" style={{ color: 'var(--warn-ink)' }} aria-hidden />}
                  title={ko ? '확인 필요 / 지역 주의' : 'Caveats'}
                  count={groups.caveat.length}
                >
                  {groups.caveat.map((p) => (
                    <PerkRow
                      key={p.id}
                      perk={p}
                      group="caveat"
                      lang={lang}
                      privacy={privacy}
                      locked={actionsLocked}
                      claiming={claimingPerkId === p.id}
                      openingKey={openingPerkId}
                      expanded={expanded.has(p.id)}
                      guideOpen={guideOverrides[p.id] ?? p.claimed}
                      gainedLabel={gainedIds.has(p.id) && previewOpt ? `+ ${previewOpt.code}` : null}
                      apiVault={account.api_credit_vault}
                      onOpenApiStudio={onOpenApiStudio}
                      onSaveApiKey={onSaveApiKey ? (key) => onSaveApiKey(account.id, key) : undefined}
                      onDeleteApiKey={onDeleteApiKey ? () => onDeleteApiKey(account.id) : undefined}
                      onToggleExpanded={() => toggleExpanded(p.id)}
                      onToggleGuide={() => toggleGuide(p)}
                      onToggleClaim={() => void toggleClaim(p)}
                      onOpen={(target) => void openPerk(p, target)}
                    />
                  ))}
                </PerkSection>
              )}

              {groups.unavailable.length > 0 && (
                <PerkSection
                  icon={<Ban className="h-3.5 w-3.5" style={{ color: 'var(--ink-muted)' }} aria-hidden />}
                  title={ko ? '현재 국가 미지원' : 'Unavailable in region'}
                  count={groups.unavailable.length}
                  muted
                >
                  {groups.unavailable.map((p) => (
                    <PerkRow
                      key={p.id}
                      perk={p}
                      group="unavailable"
                      lang={lang}
                      privacy={privacy}
                      locked
                      claiming={false}
                      openingKey={null}
                      expanded={expanded.has(p.id)}
                      guideOpen={false}
                      gainedLabel={null}
                      onToggleExpanded={() => toggleExpanded(p.id)}
                      onToggleGuide={() => undefined}
                      onToggleClaim={() => undefined}
                      onOpen={() => undefined}
                    />
                  ))}
                </PerkSection>
              )}
            </div>
          )}
        </div>

        {/* ── Footer ─────────────────────────────────────────────── */}
        <div
          className="flex items-center justify-between gap-3 border-t px-5 py-3"
          style={{ borderColor: 'var(--border)' }}
        >
          <p className="min-w-0 text-[10.5px] leading-relaxed" style={{ color: 'var(--ink-muted)' }}>
            {summary && (
              <span className="mr-1 inline-flex items-center gap-1 font-mono-num font-semibold" style={{ color: 'var(--ink-secondary)' }}>
                <CalendarClock className="h-3 w-3" aria-hidden />
                {catalogAsOf(summary.catalog_updated, ko)}
              </span>
            )}
            {ko
              ? '· 지역별 제공 정책은 예고 없이 바뀔 수 있으니 실제 적용 여부는 각 서비스에서 확인하세요.'
              : '· Regional availability can change without notice — confirm on each provider’s page.'}
          </p>
          <button
            type="button"
            disabled={busy}
            onClick={() => !busy && onClose()}
            className="shrink-0 cursor-pointer rounded-lg border px-4 py-2 text-xs font-medium transition hover:opacity-80 disabled:cursor-default disabled:opacity-40"
            style={{ borderColor: 'var(--border-strong)', color: 'var(--ink-secondary)' }}
          >
            {ko ? '닫기' : 'Close'}
          </button>
        </div>
      </div>
    </div>
  );
}

/* ──────────────────────────────────────────────────────────────────────────
   Building blocks
   ────────────────────────────────────────────────────────────────────────── */

function Badge({ children, style }: { children: ReactNode; style: CSSProperties }) {
  return (
    <span
      className="inline-flex items-center gap-1 whitespace-nowrap rounded-full border px-1.5 py-0.5 text-[10.5px] font-semibold"
      style={style}
    >
      {children}
    </span>
  );
}

function Kpi({
  label,
  value,
  sub,
  subTone,
  muted = false,
}: {
  label: string;
  value: string;
  sub: string;
  subTone: 'warn' | 'muted';
  muted?: boolean;
}) {
  return (
    <div
      className="min-w-0 rounded-xl border px-3 py-2.5"
      style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
    >
      <div className="truncate text-[10.5px] font-medium" style={{ color: 'var(--ink-muted)' }}>
        {label}
      </div>
      <div
        className="mt-0.5 truncate font-mono-num text-lg font-semibold tracking-tight"
        style={{ color: muted ? 'var(--ink-muted)' : 'var(--ink)' }}
      >
        {value}
      </div>
      <div
        className="truncate text-[10.5px]"
        style={{ color: subTone === 'warn' ? 'var(--warn-ink)' : 'var(--ink-muted)' }}
        title={sub}
      >
        {sub}
      </div>
    </div>
  );
}

function PerkSection({
  icon,
  title,
  count,
  muted = false,
  children,
}: {
  icon: ReactNode;
  title: string;
  count: number;
  muted?: boolean;
  children: ReactNode;
}) {
  return (
    <section className="space-y-2">
      <h3 className="flex items-center gap-1.5 text-xs font-semibold" style={{ color: muted ? 'var(--ink-secondary)' : 'var(--ink)' }}>
        {icon}
        {title}
        <span className="font-mono-num text-[11px] font-medium" style={{ color: 'var(--ink-muted)' }}>
          {count}
        </span>
      </h3>
      <ul className="space-y-1.5">{children}</ul>
    </section>
  );
}

function PreviewComparison({
  diff,
  ko,
  fromBadge,
  toBadge,
}: {
  diff: PreviewDiff;
  ko: boolean;
  fromBadge: string;
  toBadge: string;
}) {
  const nothing = diff.gained.length === 0 && diff.lost.length === 0 && diff.apiDelta === 0;
  return (
    <div className="rounded-xl border px-3 py-2.5 text-[11.5px]" style={{ borderColor: 'var(--border-strong)' }}>
      <div className="flex flex-wrap items-center gap-1.5 font-semibold">
        <span className="font-mono-num">{fromBadge}</span>
        <ChevronRight className="h-3 w-3" style={{ color: 'var(--ink-muted)' }} aria-hidden />
        <span className="font-mono-num">{toBadge}</span>
        <span className="font-normal" style={{ color: 'var(--ink-muted)' }}>
          {ko ? '비교' : 'comparison'}
        </span>
        {diff.apiDelta !== 0 && (
          <span
            className="ml-auto rounded-full border px-2 py-0.5 font-mono-num text-[10.5px] font-semibold"
            style={diff.apiDelta > 0 ? okPill : warnPill}
          >
            API {diff.apiDelta > 0 ? '+' : '−'}
            {perMonth(Math.abs(diff.apiDelta), ko)}
          </span>
        )}
      </div>
      {nothing ? (
        <p className="mt-1" style={{ color: 'var(--ink-muted)' }}>
          {ko ? '두 국가에서 이용 가능한 혜택이 같습니다.' : 'Same perks are available in both countries.'}
        </p>
      ) : (
        <div className="mt-1.5 space-y-1">
          {diff.gained.length > 0 && (
            <DiffLine tone="ok" sign="+" label={ko ? `추가로 이용 가능 ${diff.gained.length}` : `${diff.gained.length} more available`} items={diff.gained} />
          )}
          {diff.lost.length > 0 && (
            <DiffLine tone="warn" sign="−" label={ko ? `이용 불가로 바뀜 ${diff.lost.length}` : `${diff.lost.length} no longer available`} items={diff.lost} />
          )}
        </div>
      )}
    </div>
  );
}

function DiffLine({
  tone,
  sign,
  label,
  items,
}: {
  tone: 'ok' | 'warn';
  sign: string;
  label: string;
  items: SubscriptionPerk[];
}) {
  return (
    <p className="leading-relaxed">
      <span className="font-mono-num font-semibold" style={{ color: `var(--${tone}-ink)` }}>
        {sign} {label}
      </span>
      <span style={{ color: 'var(--ink-secondary)' }}> · {items.map((p) => p.title).join(', ')}</span>
    </p>
  );
}

function PerkRow({
  perk,
  group,
  lang,
  privacy,
  locked,
  claiming,
  openingKey,
  expanded,
  guideOpen,
  gainedLabel,
  apiVault,
  onOpenApiStudio,
  onSaveApiKey,
  onDeleteApiKey,
  onToggleExpanded,
  onToggleGuide,
  onToggleClaim,
  onOpen,
}: {
  perk: SubscriptionPerk;
  group: PerkGroup;
  lang: Lang;
  privacy: boolean;
  locked: boolean;
  claiming: boolean;
  openingKey: string | null | undefined;
  expanded: boolean;
  guideOpen: boolean;
  gainedLabel: string | null;
  apiVault?: ApiCreditVaultMeta | null;
  onOpenApiStudio?: () => void;
  onSaveApiKey?: (apiKey: string) => Promise<void>;
  onDeleteApiKey?: () => Promise<void>;
  onToggleExpanded: () => void;
  onToggleGuide: () => void;
  onToggleClaim: () => void;
  onOpen: (target?: PerkActionTarget) => void;
}) {
  const ko = lang === 'ko';
  const unavailable = group === 'unavailable';
  const needsAction = perk.requires_claim && !perk.claimed && !unavailable;
  const cadence = cadenceLabel(perk.claim_cadence, ko);
  const safeUrl = isSafeHttpsUrl(perk.action_url);
  const showActions = !unavailable && !locked && (perk.requires_claim || safeUrl);
  const opening = openingKey === perk.id;
  const usageGuide = !unavailable ? apiCreditUsageGuide(perk.id, lang) : null;

  // Availability notes are the reason a perk sits in Caveat / Unavailable: always visible there.
  // Setup notes are shown inline while the perk still needs linking, otherwise behind a disclosure.
  const availabilityNote = perk.availability_note?.trim() || null;
  const setupNote = perk.setup_note?.trim() || null;
  const availabilityInline = availabilityNote !== null && group !== 'available';
  const setupInline = setupNote !== null && needsAction;
  const hiddenNotes = [
    !availabilityInline ? availabilityNote : null,
    !setupInline ? setupNote : null,
  ].filter((n): n is string => n !== null);
  const notesVisible = expanded || hiddenNotes.length === 0;
  const openLabel =
    usageGuide && perk.claimed
      ? ko ? '연동 관리' : 'Manage link'
      : perk.action_label?.trim() || (ko ? '설정/연동 열기' : 'Open page');

  return (
    <li
      className="rounded-xl border px-3 py-2.5"
      style={{
        backgroundColor: unavailable ? 'transparent' : 'var(--surface)',
        borderColor: needsAction ? 'var(--warn-border)' : 'var(--border)',
        borderStyle: unavailable ? 'dashed' : 'solid',
      }}
    >
      <div className="flex items-start gap-3">
        <div className={`min-w-0 flex-1 ${unavailable ? 'opacity-70' : ''}`}>
          <div className="flex flex-wrap items-center gap-1.5">
            <Badge style={mutedPill}>{perkCategoryLabel(perk.category, lang)}</Badge>
            <span
              className="text-[12.5px] font-semibold"
              style={{ color: unavailable ? 'var(--ink-secondary)' : 'var(--ink)', textDecoration: unavailable ? 'line-through' : undefined, textDecorationColor: 'var(--border-strong)' }}
            >
              {perk.title}
            </span>
            {gainedLabel && <Badge style={okPill}>{gainedLabel}</Badge>}
          </div>
          <p className="mt-1 text-[11.5px] leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
            {perk.summary}
          </p>

          {(perk.resets_monthly || perk.family_shareable || cadence) && !unavailable && (
            <div className="mt-1.5 flex flex-wrap items-center gap-1">
              {perk.requires_claim && cadence && (
                <Badge style={mutedPill}>
                  <Repeat className="h-2.5 w-2.5" aria-hidden />
                  {cadence}
                </Badge>
              )}
              {perk.resets_monthly && (
                <Badge style={warnPill}>
                  <CalendarClock className="h-2.5 w-2.5" aria-hidden />
                  {ko ? '매달 소멸' : 'Resets monthly'}
                </Badge>
              )}
              {perk.family_shareable && (
                <Badge style={mutedPill}>
                  <Users className="h-2.5 w-2.5" aria-hidden />
                  {ko ? '가족 공유' : 'Family shareable'}
                </Badge>
              )}
            </div>
          )}
        </div>

        {perk.estimated_monthly_usd != null && perk.estimated_monthly_usd > 0 && (
          <div
            className="shrink-0 text-right font-mono-num text-[12px] font-semibold"
            style={{ color: unavailable ? 'var(--ink-muted)' : 'var(--ink)' }}
          >
            ~{perMonth(perk.estimated_monthly_usd, ko)}
          </div>
        )}
      </div>

      {/* Notes */}
      {availabilityInline && availabilityNote && (
        <Note tone={unavailable ? 'muted' : 'warn'} icon={unavailable ? <Ban className="h-3 w-3" aria-hidden /> : <TriangleAlert className="h-3 w-3" aria-hidden />}>
          {availabilityNote}
        </Note>
      )}
      {setupInline && setupNote && (
        <Note tone="info" icon={<Info className="h-3 w-3" aria-hidden />}>
          {setupNote}
        </Note>
      )}
      {hiddenNotes.length > 0 && notesVisible &&
        hiddenNotes.map((n, i) => (
          <Note key={i} tone="info" icon={<Info className="h-3 w-3" aria-hidden />}>
            {n}
          </Note>
        ))}

      {(showActions || hiddenNotes.length > 0 || usageGuide) && (
        <div className="mt-2 flex flex-wrap items-center gap-2">
          {hiddenNotes.length > 0 && (
            <button
              type="button"
              onClick={onToggleExpanded}
              aria-expanded={expanded}
              className="inline-flex cursor-pointer items-center gap-0.5 text-[11px] font-medium transition hover:opacity-80"
              style={{ color: 'var(--ink-muted)' }}
            >
              <ChevronDown className={`h-3 w-3 transition-transform ${expanded ? 'rotate-180' : ''}`} aria-hidden />
              {expanded ? (ko ? '연동 조건 접기' : 'Hide link tips') : (ko ? '연동 조건 보기' : 'Link tips')}
            </button>
          )}
          {usageGuide && (
            <button
              type="button"
              onClick={onToggleGuide}
              aria-expanded={guideOpen}
              className="inline-flex cursor-pointer items-center gap-1 text-[11px] font-semibold transition hover:opacity-80"
              style={{ color: perk.claimed ? 'var(--ok-ink)' : 'var(--ink-secondary)' }}
            >
              <KeyRound className="h-3 w-3" aria-hidden />
              {guideOpen
                ? ko ? 'API 사용법 접기' : 'Hide usage guide'
                : ko ? 'API 크레딧 사용법 보기' : 'How to use API credits'}
              <ChevronDown className={`h-3 w-3 transition-transform ${guideOpen ? 'rotate-180' : ''}`} aria-hidden />
            </button>
          )}
          {showActions && (
            <span className="ml-auto flex flex-wrap items-center gap-1.5">
              {perk.requires_claim && (
                <button
                  type="button"
                  onClick={onToggleClaim}
                  disabled={claiming}
                  aria-pressed={perk.claimed}
                  className="inline-flex cursor-pointer items-center gap-1 rounded-lg border px-2.5 py-1 text-[11px] font-semibold transition hover:opacity-85 disabled:cursor-default disabled:opacity-60"
                  style={
                    perk.claimed
                      ? okPill
                      : { backgroundColor: 'var(--surface)', borderColor: 'var(--border-strong)', color: 'var(--ink-secondary)' }
                  }
                  title={perk.claimed ? (ko ? '클릭하면 미연동으로 되돌립니다' : 'Click to mark as not linked') : undefined}
                >
                  {claiming ? (
                    <Loader2 className="h-3 w-3 animate-spin" aria-hidden />
                  ) : perk.claimed ? (
                    <Check className="h-3 w-3" aria-hidden />
                  ) : (
                    <span className="h-2.5 w-2.5 rounded-[3px] border" style={{ borderColor: 'currentColor' }} aria-hidden />
                  )}
                  {perk.claimed ? (ko ? '연동 완료' : 'Linked') : (ko ? '연동 완료로 표시' : 'Mark linked')}
                </button>
              )}
              {safeUrl && (
                <button
                  type="button"
                  onClick={() => onOpen('claim')}
                  disabled={opening}
                  className="inline-flex cursor-pointer items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-semibold transition hover:opacity-90 disabled:cursor-default disabled:opacity-60"
                  style={
                    needsAction
                      ? { backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' }
                      : { backgroundColor: 'var(--surface-subtle)', color: 'var(--ink)', border: '1px solid var(--border-strong)' }
                  }
                >
                  {opening ? <Loader2 className="h-3 w-3 animate-spin" aria-hidden /> : <ExternalLink className="h-3 w-3" aria-hidden />}
                  {openLabel}
                </button>
              )}
            </span>
          )}
        </div>
      )}

      {usageGuide && guideOpen && (
        <ApiCreditUsagePanel
          perkId={perk.id}
          claimed={perk.claimed}
          monthlyCreditUsd={perk.estimated_monthly_usd ?? null}
          guide={usageGuide}
          lang={lang}
          privacy={privacy}
          locked={locked}
          openingKey={openingKey}
          apiVault={apiVault}
          onOpenTarget={(target) => onOpen(target)}
          onOpenApiStudio={onOpenApiStudio}
          onSaveApiKey={onSaveApiKey}
          onDeleteApiKey={onDeleteApiKey}
        />
      )}
    </li>
  );
}

function ApiCreditUsagePanel({
  perkId,
  claimed,
  monthlyCreditUsd,
  guide,
  lang,
  privacy,
  locked,
  openingKey,
  apiVault,
  onOpenTarget,
  onOpenApiStudio,
  onSaveApiKey,
  onDeleteApiKey,
}: {
  perkId: string;
  claimed: boolean;
  monthlyCreditUsd: number | null;
  guide: ApiCreditUsageGuide;
  lang: Lang;
  privacy: boolean;
  locked: boolean;
  openingKey: string | null | undefined;
  apiVault?: ApiCreditVaultMeta | null;
  onOpenTarget: (target: Exclude<PerkActionTarget, 'claim'>) => void;
  onOpenApiStudio?: () => void;
  onSaveApiKey?: (apiKey: string) => Promise<void>;
  onDeleteApiKey?: () => Promise<void>;
}) {
  const ko = lang === 'ko';
  const [copied, setCopied] = useState(false);
  const [keyDraft, setKeyDraft] = useState('');
  const [savingKey, setSavingKey] = useState(false);
  const [deletingKey, setDeletingKey] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [vaultError, setVaultError] = useState<string | null>(null);
  const copyTimer = useRef<number | null>(null);
  const confirmTimer = useRef<number | null>(null);

  useEffect(
    () => () => {
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
      if (confirmTimer.current !== null) window.clearTimeout(confirmTimer.current);
    },
    [],
  );

  const handleSaveKey = async () => {
    if (!onSaveApiKey) return;
    const trimmed = keyDraft.trim();
    if (!trimmed) return;
    setSavingKey(true);
    setVaultError(null);
    try {
      await onSaveApiKey(trimmed);
      setKeyDraft('');
    } catch (e) {
      setVaultError(
        !privacy && e instanceof Error && e.message
          ? e.message
          : ko
            ? 'API 키를 저장/검증하지 못했습니다.'
            : 'Could not save/verify API key.',
      );
    } finally {
      setSavingKey(false);
    }
  };

  const handleDeleteKey = async () => {
    if (!onDeleteApiKey) return;
    if (!confirmDelete) {
      setConfirmDelete(true);
      if (confirmTimer.current !== null) window.clearTimeout(confirmTimer.current);
      confirmTimer.current = window.setTimeout(() => setConfirmDelete(false), 3500);
      return;
    }
    setConfirmDelete(false);
    setDeletingKey(true);
    setVaultError(null);
    try {
      await onDeleteApiKey();
    } catch (e) {
      setVaultError(
        !privacy && e instanceof Error && e.message
          ? e.message
          : ko
            ? 'API 키를 삭제하지 못했습니다.'
            : 'Could not remove API key.',
      );
    } finally {
      setDeletingKey(false);
    }
  };

  const handleCopy = async () => {
    try {
      await navigator.clipboard.writeText(guide.snippet);
      setCopied(true);
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
      copyTimer.current = window.setTimeout(() => setCopied(false), 1800);
    } catch {
      // Clipboard may be restricted in non-secure contexts; ignore cleanly.
    }
  };

  const targetIcon = (target: Exclude<PerkActionTarget, 'claim'>) => {
    switch (target) {
      case 'keys':
        return <KeyRound className="h-3 w-3" aria-hidden />;
      case 'balance':
        return <Wallet className="h-3 w-3" aria-hidden />;
      case 'playground':
        return <Play className="h-3 w-3" aria-hidden />;
    }
  };

  return (
    <div
      className="mt-2.5 space-y-2.5 rounded-xl border p-3"
      style={{
        backgroundColor: 'var(--surface-subtle)',
        borderColor: claimed ? 'var(--ok-border)' : 'var(--border-strong)',
      }}
    >
      {/* Header + Spend order */}
      <div className="space-y-0.5">
        <div className="flex flex-wrap items-center gap-1.5">
          <Terminal className="h-3.5 w-3.5 shrink-0" style={{ color: claimed ? 'var(--ok-ink)' : 'var(--ink-secondary)' }} aria-hidden />
          <span className="text-[11.5px] font-semibold" style={{ color: 'var(--ink)' }}>
            {guide.headline}
          </span>
          {!claimed && (
            <Badge style={mutedPill}>{ko ? '연동 후 바로 사용' : 'Ready after linking'}</Badge>
          )}
        </div>
        <p className="text-[10.5px] leading-relaxed" style={{ color: 'var(--ink-muted)' }}>
          {guide.spendOrder}
        </p>
      </div>

      {/* 1-click browser shortcuts */}
      {!locked && (
        <div className="flex flex-wrap items-center gap-1.5">
          {guide.actions.map((act, idx) => {
            const busy = openingKey === `${perkId}:${act.target}`;
            const primary = claimed && idx === 0 && !apiVault?.has_key;
            return (
              <button
                key={act.target}
                type="button"
                onClick={() => onOpenTarget(act.target)}
                disabled={busy}
                className="inline-flex cursor-pointer items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-semibold transition hover:opacity-90 disabled:cursor-default disabled:opacity-60"
                style={
                  primary
                    ? { backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' }
                    : {
                        backgroundColor: 'var(--surface)',
                        color: 'var(--ink)',
                        border: '1px solid var(--border-strong)',
                      }
                }
              >
                {busy ? <Loader2 className="h-3 w-3 animate-spin" aria-hidden /> : targetIcon(act.target)}
                {act.label}
                <ExternalLink className="h-2.5 w-2.5 opacity-65" aria-hidden />
              </button>
            );
          })}
        </div>
      )}

      {/* Inline macOS Keychain API key vault & direct nocap API Studio handoff */}
      {!locked && (onSaveApiKey || onOpenApiStudio) && (
        <div
          className="space-y-2 rounded-lg border p-2.5"
          style={{
            backgroundColor: 'var(--surface)',
            borderColor: apiVault?.has_key ? 'var(--ok-border)' : 'var(--border-strong)',
          }}
        >
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex flex-wrap items-center gap-1.5">
              <ShieldCheck
                className="h-3.5 w-3.5 shrink-0"
                style={{ color: apiVault?.has_key ? (apiVault.exhausted ? 'var(--warn-ink)' : 'var(--ok-ink)') : 'var(--ink-secondary)' }}
                aria-hidden
              />
              <span className="text-[11px] font-semibold" style={{ color: 'var(--ink)' }}>
                {ko ? 'nocap에서 바로 쓰기 (macOS Keychain)' : 'Use directly inside nocap (macOS Keychain)'}
              </span>
              {apiVault?.has_key && apiVault.exhausted && (
                <Badge style={warnPill}>{ko ? '이번 주기 소진' : 'Exhausted'}</Badge>
              )}
              {apiVault?.has_key && apiVault.key_hint && !privacy && (
                <Badge style={apiVault.exhausted ? warnPill : okPill}>
                  <span className="font-mono-num">{apiVault.key_hint}</span>
                </Badge>
              )}
            </div>
            {apiVault?.has_key && (
              <span className="font-mono-num text-[10.5px]" style={{ color: 'var(--ink-muted)' }}>
                {(() => {
                  const s = apiVault.spent_usd;
                  const spentStr = s > 0 && s < 0.01 ? `$${s.toFixed(4)}` : `$${s.toFixed(2)}`;
                  return monthlyCreditUsd && monthlyCreditUsd > 0
                    ? `${spentStr} / ${fmtUsd(monthlyCreditUsd)}`
                    : `${spentStr} · ${apiVault.request_count}${ko ? '회' : ' calls'}`;
                })()}
              </span>
            )}
          </div>

          {apiVault?.has_key ? (
            <div className="flex flex-wrap items-center justify-between gap-2">
              <p className="text-[10.5px] leading-relaxed" style={{ color: apiVault.exhausted ? 'var(--warn-ink)' : 'var(--ink-secondary)' }}>
                {apiVault.exhausted
                  ? ko
                    ? '이번 주기 한도에 도달했거나 429 소진이 감지되어 자동 로테이션에서 제외되었습니다.'
                    : 'This key reached its cycle allowance or hit exhaustion and is paused from auto-routing.'
                  : ko
                    ? 'API 스튜디오 · 로컬 프록시(127.0.0.1:4747/v1) · 통합 세션에서 이 키로 바로 크레딧을 소진할 수 있습니다.'
                    : 'Ready to spend in API Studio, local proxy (127.0.0.1:4747/v1), and Claude Sessions.'}
              </p>
              <div className="flex items-center gap-1.5">
                {onOpenApiStudio && (
                  <button
                    type="button"
                    onClick={onOpenApiStudio}
                    className="inline-flex cursor-pointer items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-semibold transition hover:opacity-90"
                    style={{ backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' }}
                  >
                    {ko ? 'API 스튜디오에서 쓰기' : 'Open API Studio'}
                    <ArrowRight className="h-3 w-3" aria-hidden />
                  </button>
                )}
                {onDeleteApiKey && (
                  <button
                    type="button"
                    disabled={deletingKey}
                    onClick={() => void handleDeleteKey()}
                    className="inline-flex cursor-pointer items-center gap-1 rounded-lg border px-2 py-1 text-[10.5px] font-medium transition hover:opacity-80 disabled:opacity-50"
                    style={
                      confirmDelete
                        ? warnPill
                        : { borderColor: 'var(--border-strong)', color: 'var(--ink-muted)' }
                    }
                    title={ko ? 'Keychain에서 키 삭제' : 'Remove key from Keychain'}
                  >
                    {deletingKey ? <Loader2 className="h-3 w-3 animate-spin" aria-hidden /> : <Trash2 className="h-3 w-3" aria-hidden />}
                    {confirmDelete
                      ? ko ? '정말 삭제?' : 'Confirm?'
                      : ko ? '삭제' : 'Remove'}
                  </button>
                )}
              </div>
            </div>
          ) : (
            <div className="space-y-1.5">
              <p className="text-[10.5px] leading-relaxed" style={{ color: 'var(--ink-muted)' }}>
                {ko
                  ? '위에서 열기 브라우저를 선택해 키를 발급받은 뒤 아래에 붙여넣으면 macOS Keychain에만 암호화 저장(store.json 미저장)되고 nocap에서 바로 호출할 수 있습니다.'
                  : 'Choose the browser above to open the key page, then paste your key below to store it exclusively in macOS Keychain (never in store.json).'}
              </p>
              <div className="flex flex-wrap items-center gap-1.5">
                {onSaveApiKey && (
                  <>
                    <input
                      type="password"
                      aria-label={ko ? 'API 키 입력' : 'API key input'}
                      value={keyDraft}
                      onChange={(e) => {
                        setKeyDraft(e.target.value);
                        if (vaultError) setVaultError(null);
                      }}
                      onKeyDown={(e) => {
                        if (e.key === 'Enter' && keyDraft.trim() && !savingKey) {
                          e.preventDefault();
                          void handleSaveKey();
                        }
                      }}
                      autoComplete="off"
                      spellCheck={false}
                      placeholder={
                        perkId === 'openai_api_credits'
                          ? 'sk-proj-...'
                          : perkId === 'claude_api_credits'
                            ? 'sk-ant-api03-...'
                            : 'AIzaSy...'
                      }
                      className="min-w-[12rem] flex-1 rounded-lg border px-2.5 py-1 font-mono text-[11px]"
                      style={inputStyle}
                    />
                    <button
                      type="button"
                      disabled={!keyDraft.trim() || savingKey}
                      onClick={() => void handleSaveKey()}
                      className="inline-flex cursor-pointer items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-semibold transition hover:opacity-90 disabled:cursor-default disabled:opacity-45"
                      style={{ backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' }}
                    >
                      {savingKey ? <Loader2 className="h-3 w-3 animate-spin" aria-hidden /> : <KeyRound className="h-3 w-3" aria-hidden />}
                      {ko ? 'Keychain 저장 · 테스트' : 'Save & verify'}
                    </button>
                  </>
                )}
                {onOpenApiStudio && (
                  <button
                    type="button"
                    onClick={onOpenApiStudio}
                    className="inline-flex cursor-pointer items-center gap-1 rounded-lg border px-2 py-1 text-[11px] font-medium transition hover:opacity-80"
                    style={{ borderColor: 'var(--border-strong)', color: 'var(--ink-secondary)' }}
                  >
                    {ko ? 'API 스튜디오' : 'API Studio'}
                    <ArrowRight className="h-3 w-3" aria-hidden />
                  </button>
                )}
              </div>
            </div>
          )}

          {vaultError && (
            <p className="text-[10.5px]" style={{ color: 'var(--danger-ink)' }}>
              {vaultError}
            </p>
          )}
        </div>
      )}

      {/* 3-step quickstart */}
      <ol className="space-y-1 text-[11px] leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
        {guide.steps.map((step, i) => (
          <li key={i} className="flex items-start gap-2">
            <span
              className="mt-0.5 inline-flex h-4 w-4 shrink-0 items-center justify-center rounded-full font-mono-num text-[10px] font-semibold"
              style={{ backgroundColor: 'var(--surface)', color: 'var(--ink)', border: '1px solid var(--border-strong)' }}
            >
              {i + 1}
            </span>
            <span className="min-w-0">{step}</span>
          </li>
        ))}
      </ol>

      {/* Covers vs Excludes */}
      <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
        <div
          className="rounded-lg border px-2.5 py-2"
          style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}
        >
          <div className="flex items-center gap-1 text-[10.5px] font-semibold" style={{ color: 'var(--ok-ink)' }}>
            <Check className="h-3 w-3 shrink-0" aria-hidden />
            {ko ? '사용 가능' : 'Covered'}
          </div>
          <ul className="mt-1 space-y-0.5 text-[10.5px] leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
            {guide.covers.map((c, i) => (
              <li key={i}>· {c}</li>
            ))}
          </ul>
        </div>
        <div
          className="rounded-lg border px-2.5 py-2"
          style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}
        >
          <div className="flex items-center gap-1 text-[10.5px] font-semibold" style={{ color: 'var(--warn-ink)' }}>
            <Ban className="h-3 w-3 shrink-0" aria-hidden />
            {ko ? '제외 · 주의' : 'Excluded / Note'}
          </div>
          <ul className="mt-1 space-y-0.5 text-[10.5px] leading-relaxed" style={{ color: 'var(--ink-muted)' }}>
            {guide.excludes.map((e, i) => (
              <li key={i}>· {e}</li>
            ))}
          </ul>
        </div>
      </div>

      {/* Copyable quickstart snippet */}
      <div
        className="overflow-hidden rounded-lg border"
        style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}
      >
        <div
          className="flex items-center justify-between gap-2 border-b px-2.5 py-1 text-[10px] font-medium"
          style={{ borderColor: 'var(--border)', color: 'var(--ink-muted)' }}
        >
          <span className="truncate">{guide.snippetLabel}</span>
          <button
            type="button"
            onClick={() => void handleCopy()}
            className="inline-flex shrink-0 cursor-pointer items-center gap-1 rounded px-1.5 py-0.5 text-[10px] font-semibold transition hover:opacity-80"
            style={{ color: copied ? 'var(--ok-ink)' : 'var(--ink-secondary)' }}
          >
            {copied ? <Check className="h-2.5 w-2.5" aria-hidden /> : <Copy className="h-2.5 w-2.5" aria-hidden />}
            {copied ? (ko ? '복사됨' : 'Copied') : ko ? '복사' : 'Copy'}
          </button>
        </div>
        <pre
          className="overflow-x-auto px-2.5 py-2 font-mono text-[10.5px] leading-relaxed"
          style={{ color: 'var(--ink)' }}
        >
          <code>{guide.snippet}</code>
        </pre>
      </div>
    </div>
  );
}

function Note({ tone, icon, children }: { tone: 'warn' | 'info' | 'muted'; icon: ReactNode; children: ReactNode }) {
  const style: CSSProperties =
    tone === 'warn'
      ? { backgroundColor: 'var(--warn-bg)', color: 'var(--warn-ink)' }
      : { backgroundColor: 'var(--surface-subtle)', color: tone === 'muted' ? 'var(--ink-muted)' : 'var(--ink-secondary)' };
  return (
    <p className="mt-2 flex items-start gap-1.5 whitespace-pre-line rounded-lg px-2.5 py-1.5 text-[11px] leading-relaxed" style={style}>
      <span className="mt-0.5 shrink-0 opacity-80">{icon}</span>
      <span className="min-w-0">{children}</span>
    </p>
  );
}
