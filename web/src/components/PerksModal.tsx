import { memo, useCallback, useEffect, useId, useMemo, useRef, useState } from 'react';
import type { CSSProperties, ReactNode } from 'react';
import {
  ArrowRight, Ban, CalendarClock, Check, ChevronDown, ChevronRight, CircleCheck, Copy, ExternalLink,
  Eye, EyeOff, Gift, Info, KeyRound, Loader2, Play, Repeat, Save, ShieldCheck, Terminal, Trash2, TriangleAlert, Users, Wallet, X,
} from 'lucide-react';
import type { Lang } from '../i18n';
import type { AccountPerksSummary, ApiCreditVaultMeta, InstalledBrowser, PublicAccount, SubscriptionPerk } from '../types';
import {
  apiCreditUsageGuide, COUNTRY_OPTIONS, countryOption, countryShortBadge, countrySourceLabel,
  isSafeHttpsUrl, perkCategoryLabel, type ApiCreditUsageGuide, type PerkActionTarget,
} from '../perksMeta';
import { maskIdentity, providerMeta } from '../utils';
import { fmtUsd, okPillStyle as okPill, perMonth, perkGroup, type PerkGroup, warnPillStyle as warnPill } from './AccountPerksStrip';
import { inputStyle, ModalShell, Notice, primaryStyle, tr, useEscape, useLatest } from './modalShared';

const EMPTY_PREVIEW = { country: null as string | null, summary: null as AccountPerksSummary | null, loading: false, error: null as string | null };

const S_INK: CSSProperties = { color: 'var(--ink)' };
const S_SEC: CSSProperties = { color: 'var(--ink-secondary)' };
const S_MUTED: CSSProperties = { color: 'var(--ink-muted)' };
const S_BORDER: CSSProperties = { borderColor: 'var(--border)' };
const S_CARD_SUBTLE: CSSProperties = { backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' };
const S_CARD_SURFACE: CSSProperties = { backgroundColor: 'var(--surface)', borderColor: 'var(--border)' };
const mutedPill: CSSProperties = { ...S_CARD_SUBTLE, ...S_MUTED };
const outlineBtn: CSSProperties = { backgroundColor: 'var(--surface)', borderColor: 'var(--border-strong)', color: 'var(--ink-secondary)' };
const primaryPill: CSSProperties = { ...primaryStyle, borderColor: 'var(--btn-primary-bg)' };
const surfaceOutline: CSSProperties = { backgroundColor: 'var(--surface)', color: 'var(--ink)', border: '1px solid var(--border-strong)' };

const BTN_VARIANTS = {
  primary: primaryStyle,
  outline: outlineBtn,
  subtle: { backgroundColor: 'var(--surface-subtle)', color: 'var(--ink)', border: '1px solid var(--border-strong)' } as CSSProperties,
  surface: surfaceOutline,
  ok: okPill,
  warn: warnPill,
  muted: { borderColor: 'var(--border-strong)', color: 'var(--ink-muted)' } as CSSProperties,
} as const;

const CADENCE_TEXT: Record<string, [string, string]> = {
  one_time_auto_renew: ['1회 연동 → 매달 자동', 'Link once → auto monthly'],
  monthly_manual: ['매달 직접 수령', 'Claim each month'],
  automatic: ['자동 적용', 'Automatic'],
};
const KEY_PLACEHOLDER: Record<string, string> = { openai_api_credits: 'sk-proj-...', claude_api_credits: 'sk-ant-api03-...' };
const TARGET_ICON: Record<Exclude<PerkActionTarget, 'claim'>, typeof KeyRound> = { keys: KeyRound, balance: Wallet, playground: Play };
const SECTIONS: readonly { key: PerkGroup; Icon: typeof CircleCheck; color: string; title: [string, string]; muted?: boolean }[] = [
  { key: 'available', Icon: CircleCheck, color: 'var(--ok-ink)', title: ['이용 가능', 'Available'] },
  { key: 'caveat', Icon: TriangleAlert, color: 'var(--warn-ink)', title: ['확인 필요 / 지역 주의', 'Caveats'] },
  { key: 'unavailable', Icon: Ban, color: 'var(--ink-muted)', title: ['현재 국가 미지원', 'Unavailable in region'], muted: true },
];

const normCountry = (code: string | null | undefined) => countryOption(code).code;
const catalogAsOf = (raw: string, ko: boolean) => { const ym = /^\d{4}-\d{2}/.exec(raw)?.[0] ?? raw; return ko ? `${ym} 기준` : `As of ${ym}`; };
const fmtSpent = (v: ApiCreditVaultMeta, monthlyUsd: number | null, ko: boolean) => {
  const spent = v.spent_usd > 0 && v.spent_usd < 0.01 ? `$${v.spent_usd.toFixed(4)}` : `$${v.spent_usd.toFixed(2)}`;
  return monthlyUsd && monthlyUsd > 0 ? `${spent} / ${fmtUsd(monthlyUsd)}` : `${spent} · ${v.request_count}${ko ? '회' : ' calls'}`;
};

const sortPerks = (items: SubscriptionPerk[]) =>
  items
    .map((p, i) => ({ p, i }))
    .sort((a, b) =>
      ((b.p.requires_claim && !b.p.claimed ? 1 : 0) - (a.p.requires_claim && !a.p.claimed ? 1 : 0)) ||
      ((b.p.estimated_monthly_usd ?? 0) - (a.p.estimated_monthly_usd ?? 0)) ||
      (a.i - b.i))
    .map(({ p }) => p);

function useTransientFlag(ms: number) {
  const [on, setOn] = useState(false);
  const timer = useRef<number | null>(null);
  const stop = () => { if (timer.current !== null) { window.clearTimeout(timer.current); timer.current = null; } };
  useEffect(() => stop, []);
  const clear = useCallback(() => { stop(); setOn(false); }, []);
  const arm = useCallback(() => { stop(); setOn(true); timer.current = window.setTimeout(() => { timer.current = null; setOn(false); }, ms); }, [ms]);
  return [on, arm, clear] as const;
}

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
  onOpenPerk: (accountId: string, perkId: string, target?: PerkActionTarget, browser?: string) => Promise<void>;
  onChangeAccountCountry: (accountId: string, country: string | null) => Promise<void>;
  onChangeAccountBrowser?: (accountId: string, browser: string) => Promise<void>;
  onFetchPreviewPerks?: (accountId: string, country: string) => Promise<AccountPerksSummary | null>;
  onOpenApiStudio?: () => void;
  onSaveApiKey?: (accountId: string, apiKey: string) => Promise<void>;
  onDeleteApiKey?: (accountId: string) => Promise<void>;
}

export default function PerksModal(props: PerksModalProps) {
  return props.account ? <PerksModalInner key={props.account.id} {...props} account={props.account} /> : null;
}

interface PreviewDiff { gained: SubscriptionPerk[]; lost: SubscriptionPerk[]; gainedIds: Set<string>; apiDelta: number }
interface PerkRowCtx {
  lang: Lang; privacy: boolean; apiVault?: ApiCreditVaultMeta | null;
  onOpenApiStudio?: () => void; onSaveApiKey?: (apiKey: string) => Promise<void>; onDeleteApiKey?: () => Promise<void>;
  onToggleExpanded: (id: string) => void; onToggleGuide: (perk: SubscriptionPerk) => void;
  onToggleClaim: (perk: SubscriptionPerk) => void; onOpen: (perk: SubscriptionPerk, target?: PerkActionTarget) => void;
}

function PerksModalInner({
  account, lang, privacy, browsers, resolvedDefaultCountry, claimingPerkId, openingPerkId,
  onClose, onToggleClaim, onOpenPerk, onChangeAccountCountry, onChangeAccountBrowser,
  onFetchPreviewPerks, onOpenApiStudio, onSaveApiKey, onDeleteApiKey,
}: PerksModalProps & { account: PublicAccount }) {
  const ko = lang === 'ko';
  const t = tr(ko);
  const titleId = useId();
  const saved = account.perks ?? null;
  const effectiveCode = saved ? normCountry(saved.effective_country) : normCountry(resolvedDefaultCountry);
  const savedOverride = account.billing.country ? normCountry(account.billing.country) : '';

  const [preview, setPreview] = useState(EMPTY_PREVIEW);
  const [saving, setSaving] = useState<'country' | 'browser' | null>(null);
  const [browserDraft, setBrowserDraft] = useState<{ val: string; base: string | null | undefined } | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set());
  const [guideOverrides, setGuideOverrides] = useState<Record<string, boolean>>({});
  const [unlinkedOnly, setUnlinkedOnly] = useState(false);
  const [vaultOps, setVaultOps] = useState(0);
  const previewReq = useRef(0);

  const busy = saving !== null;
  const closeLocked = busy || vaultOps > 0; // never close mid Keychain save/delete
  useEscape(true, onClose, () => closeLocked);
  const trackVault = useCallback((p: Promise<void>) => { setVaultOps((n) => n + 1); return p.finally(() => setVaultOps((n) => n - 1)); }, []);

  const selectedBrowser = browserDraft && browserDraft.base === account.preferred_browser ? browserDraft.val : (account.preferred_browser ?? 'default');
  const browserRef = useLatest(selectedBrowser);
  const koRef = useLatest(ko);

  const previewActive = preview.country !== null && preview.summary !== null;
  const summary: AccountPerksSummary | null = previewActive ? preview.summary : saved;
  const clearPreview = () => { previewReq.current += 1; setPreview(EMPTY_PREVIEW); };

  const startPreview = async (code: string) => {
    if (!onFetchPreviewPerks) return;
    if (code === effectiveCode || (code === preview.country && preview.summary !== null)) { clearPreview(); return; }
    const req = ++previewReq.current;
    setPreview({ country: code, summary: null, loading: true, error: null });
    try {
      const res = await onFetchPreviewPerks(account.id, code);
      if (req !== previewReq.current) return;
      setPreview(res
        ? { country: code, summary: res, loading: false, error: null }
        : { ...EMPTY_PREVIEW, error: t('이 국가의 혜택 정보를 불러오지 못했습니다.', 'Could not load perks for this country.') });
    } catch {
      if (req === previewReq.current) setPreview({ ...EMPTY_PREVIEW, error: t('미리보기를 불러오지 못했습니다. 다시 시도해 주세요.', 'Preview failed. Please try again.') });
    }
  };

  const runAction = useCallback(async (fn: () => Promise<void>, koErr: string, enErr: string) => {
    setActionError(null);
    try { await fn(); return true; }
    catch { setActionError(tr(koRef.current)(koErr, enErr)); return false; }
  }, [koRef]);

  const saveCountry = async (country: string | null) => {
    setSaving('country');
    if (await runAction(() => onChangeAccountCountry(account.id, country), '계정 국가를 저장하지 못했습니다.', 'Could not save the account country.')) clearPreview();
    setSaving(null);
  };

  const changeBrowser = async (nextBrowser: string) => {
    setBrowserDraft({ val: nextBrowser, base: account.preferred_browser });
    if (!onChangeAccountBrowser) return;
    setSaving('browser');
    await runAction(() => onChangeAccountBrowser(account.id, nextBrowser), '브라우저 설정을 저장하지 못했습니다.', 'Could not save browser setting.');
    setBrowserDraft(null);
    setSaving(null);
  };

  const toggleClaim = useCallback(async (perk: SubscriptionPerk) => {
    const next = !perk.claimed;
    const ok = await runAction(() => onToggleClaim(account.id, perk.id, next), '연동 상태를 바꾸지 못했습니다.', 'Could not update the linked state.');
    if (ok && next && perk.category === 'api_credits') {
      setGuideOverrides((prev) => { if (!(perk.id in prev)) return prev; const c = { ...prev }; delete c[perk.id]; return c; });
    }
  }, [account.id, onToggleClaim, runAction]);

  const openPerk = useCallback(async (perk: SubscriptionPerk, target?: PerkActionTarget) => {
    await runAction(() => onOpenPerk(account.id, perk.id, target, browserRef.current), '페이지를 열지 못했습니다.', 'Could not open the page.');
  }, [account.id, onOpenPerk, browserRef, runAction]);

  const toggleGuide = useCallback((perk: SubscriptionPerk) => setGuideOverrides((p) => ({ ...p, [perk.id]: !(p[perk.id] ?? perk.claimed) })), []);
  const toggleExpanded = useCallback((id: string) => setExpanded((p) => { const n = new Set(p); if (n.has(id)) n.delete(id); else n.add(id); return n; }), []);

  const rowCtx = useMemo<PerkRowCtx>(() => ({
    lang, privacy, apiVault: account.api_credit_vault, onOpenApiStudio,
    onSaveApiKey: onSaveApiKey ? (key: string) => trackVault(onSaveApiKey(account.id, key)) : undefined,
    onDeleteApiKey: onDeleteApiKey ? () => trackVault(onDeleteApiKey(account.id)) : undefined,
    onToggleExpanded: toggleExpanded, onToggleGuide: toggleGuide, onToggleClaim: toggleClaim, onOpen: openPerk,
  }), [lang, privacy, account.api_credit_vault, account.id, onOpenApiStudio, onSaveApiKey, onDeleteApiKey, trackVault, toggleExpanded, toggleGuide, toggleClaim, openPerk]);

  const installedBrowsers = useMemo(() => (browsers ?? []).filter((b) => b.installed), [browsers]);

  const groups = useMemo(() => {
    const out: Record<PerkGroup, SubscriptionPerk[]> = { available: [], caveat: [], unavailable: [] };
    for (const p of summary?.items ?? []) {
      const g = perkGroup(p);
      if (!unlinkedOnly || (p.requires_claim && !p.claimed && g !== 'unavailable')) out[g].push(p);
    }
    return { available: sortPerks(out.available), caveat: sortPerks(out.caveat), unavailable: out.unavailable };
  }, [summary, unlinkedOnly]);

  const diff = useMemo<PreviewDiff | null>(() => {
    if (!previewActive || !preview.summary || !saved) return null;
    const savedById = new Map(saved.items.map((p) => [p.id, p]));
    const previewById = new Map(preview.summary.items.map((p) => [p.id, p]));
    const usable = (p: SubscriptionPerk | undefined) => p !== undefined && perkGroup(p) !== 'unavailable';
    const gained = preview.summary.items.filter((p) => usable(p) && !usable(savedById.get(p.id)));
    return {
      gained,
      lost: saved.items.filter((p) => usable(p) && !usable(previewById.get(p.id))),
      gainedIds: new Set(gained.map((p) => p.id)),
      apiDelta: preview.summary.monthly_api_credit_usd - saved.monthly_api_credit_usd,
    };
  }, [previewActive, preview.summary, saved]);

  const kpis = useMemo(() => {
    if (!summary) return [];
    const availSub = summary.caveat_count > 0
      ? t(`확인 필요 ${summary.caveat_count}`, `${summary.caveat_count} with caveats`)
      : summary.unclaimed_action_count > 0
        ? t(`미연동 ${summary.unclaimed_action_count}`, `${summary.unclaimed_action_count} unlinked`)
        : t('모두 적용됨', 'All set');
    const apiSub = summary.expiring_monthly_credit_usd > 0
      ? t(`${fmtUsd(summary.expiring_monthly_credit_usd)} 이월 불가 · 매달 소멸`, `${fmtUsd(summary.expiring_monthly_credit_usd)} doesn't roll over`)
      : summary.monthly_api_credit_usd > 0 ? t('매달 자동 지급', 'Granted monthly') : t('포함되지 않음', 'Not included');
    return [
      { label: t('이용 가능', 'Available'), value: String(summary.available_count + summary.caveat_count), sub: availSub, warn: summary.caveat_count > 0 || summary.unclaimed_action_count > 0 },
      { label: t('월 API 크레딧', 'Monthly API credits'), value: summary.monthly_api_credit_usd > 0 ? perMonth(summary.monthly_api_credit_usd, ko) : '—', sub: apiSub, warn: summary.expiring_monthly_credit_usd > 0 },
      { label: t('지역 미지원', 'Unavailable in region'), value: String(summary.unavailable_count), sub: countryShortBadge(summary.effective_country), warn: false, muted: summary.unavailable_count === 0 },
    ];
  }, [summary, ko, t]);

  const meta = providerMeta(account.provider);
  const tierLabel = account.token_estimate.tier_label || account.plan || '';
  const tierBanner = saved?.tier_ambiguous && saved.tier_hint ? saved.tier_hint : null;
  const previewOpt = preview.country ? countryOption(preview.country) : null;
  const actionsLocked = previewActive || preview.loading;
  const spin = <Loader2 className="h-3.5 w-3.5 animate-spin" style={S_MUTED} aria-hidden />;

  return (
    <ModalShell onClose={onClose} canClose={() => !closeLocked} className="flex max-h-[90vh] w-full max-w-2xl flex-col overflow-hidden rounded-2xl border shadow-xl text-[var(--ink)]">
      <div className="flex items-start justify-between gap-3 border-b px-5 pb-3.5 pt-4" style={S_BORDER}>
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            <Gift className="h-4 w-4 shrink-0" style={S_SEC} aria-hidden />
            <h2 id={titleId} className="text-base font-semibold">{t('구독 혜택', 'Subscription Perks')}</h2>
          </div>
          <div className="mt-1.5 flex flex-wrap items-center gap-1.5 text-[11px]">
            <span className="max-w-[16rem] truncate font-medium" style={S_SEC}>{maskIdentity(account.label, privacy)}</span>
            <Badge style={mutedPill}>
              <span className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: meta.dotColor }} aria-hidden />
              {account.provider_name || meta.name}
            </Badge>
            {tierLabel && <Badge style={mutedPill}>{tierLabel}{saved?.tier_ambiguous ? ' ?' : ''}</Badge>}
            {saved && (
              <Badge style={mutedPill}>
                <span className="font-mono-num">{countryShortBadge(saved.effective_country)}</span>
                <span>· {countrySourceLabel(saved.country_source, lang)}</span>
              </Badge>
            )}
            {previewActive && previewOpt && (
              <Badge style={warnPill}><Eye className="h-3 w-3" aria-hidden />{t(`${previewOpt.flag} ${previewOpt.code} 미리보기`, `Previewing ${previewOpt.flag} ${previewOpt.code}`)}</Badge>
            )}
          </div>
        </div>
        <button type="button" disabled={closeLocked} onClick={() => !closeLocked && onClose()} aria-label={t('닫기', 'Close')} className="cursor-pointer rounded-md p-1 transition hover:opacity-70 disabled:cursor-default disabled:opacity-40" style={S_MUTED}>
          <X className="h-4 w-4" />
        </button>
      </div>

      <div className="min-h-0 flex-1 space-y-4 overflow-y-auto px-5 py-4">
        <div className="space-y-2.5 rounded-xl border p-3" style={S_CARD_SUBTLE}>
          {onFetchPreviewPerks && (
            <div className="flex flex-wrap items-center gap-1.5">
              <span className="mr-1 inline-flex items-center gap-1 text-[11px] font-semibold" style={S_SEC}>
                <Eye className="h-3 w-3" aria-hidden />{t('다른 국가 미리보기', 'Preview country')}
              </span>
              {COUNTRY_OPTIONS.map((opt) => {
                const isCurrent = opt.code === effectiveCode;
                const isSelected = preview.country ? opt.code === preview.country : isCurrent;
                return (
                  <button
                    key={opt.code}
                    type="button"
                    onClick={() => void startPreview(opt.code)}
                    aria-pressed={isSelected}
                    disabled={busy}
                    className="inline-flex cursor-pointer items-center gap-1 rounded-full border px-2 py-0.5 font-mono-num text-[11px] font-semibold transition hover:opacity-85 disabled:cursor-default disabled:opacity-50"
                    style={isSelected ? primaryPill : outlineBtn}
                    title={isCurrent ? t('현재 적용 국가', 'Current country') : undefined}
                  >
                    <span aria-hidden>{opt.flag}</span>{opt.code}
                    {isCurrent && <span className="h-1 w-1 rounded-full bg-current" aria-hidden />}
                  </button>
                );
              })}
              {preview.loading && <span className="ml-1">{spin}</span>}
              {preview.country && !preview.loading && (
                <button type="button" onClick={clearPreview} className="ml-auto cursor-pointer text-[11px] font-medium underline-offset-2 hover:underline" style={S_SEC}>
                  {t('현재 국가로 돌아가기', 'Back to current')}
                </button>
              )}
            </div>
          )}

          <div className="flex flex-wrap items-center gap-2">
            <InlineSelect id={`${titleId}-country`} icon={<Save className="h-3 w-3" aria-hidden />} label={t('계정 결제 국가', 'Account billing country')} value={savedOverride} disabled={busy} loading={saving === 'country'} selectCls="min-w-[11rem]" onChange={(v) => void saveCountry(v || null)}>
              <option value="">{t('자동', 'Auto')}{effectiveCode ? ` · ${countryShortBadge(savedOverride ? resolvedDefaultCountry : effectiveCode)}` : ''}</option>
              {COUNTRY_OPTIONS.map((c) => <option key={c.code} value={c.code}>{c.flag} {ko ? c.ko : c.en}</option>)}
            </InlineSelect>

            {installedBrowsers.length > 0 && (
              <InlineSelect id={`${titleId}-browser`} icon={<ExternalLink className="h-3 w-3" aria-hidden />} label={t('열기 브라우저', 'Open with')} value={selectedBrowser} disabled={saving === 'browser'} loading={saving === 'browser'} onChange={(v) => void changeBrowser(v)}>
                <option value="default">{t('시스템 기본', 'System default')}</option>
                {installedBrowsers.map((b) => <option key={b.id} value={b.id}>{b.name}</option>)}
                {selectedBrowser !== 'default' && !installedBrowsers.some((b) => b.id === selectedBrowser) && <option value={selectedBrowser}>{selectedBrowser}</option>}
              </InlineSelect>
            )}

            {previewActive && previewOpt && preview.country !== savedOverride && (
              <ActionBtn variant="primary" disabled={busy} onClick={() => void saveCountry(preview.country)} icon={<Save className="h-3 w-3" aria-hidden />} className="ml-auto">
                {t(`${previewOpt.flag} 이 국가로 계정 설정 저장`, `Save ${previewOpt.flag} as account country`)}
              </ActionBtn>
            )}
          </div>
          {preview.error && <p className="text-[11px]" style={{ color: 'var(--danger-ink)' }}>{preview.error}</p>}
        </div>

        {diff && previewOpt && saved && (
          <PreviewComparison diff={diff} ko={ko} fromBadge={countryShortBadge(saved.effective_country)} toBadge={`${previewOpt.flag} ${previewOpt.code}`} />
        )}

        {tierBanner && (
          <div className="flex items-start gap-2 rounded-xl border px-3 py-2.5 text-[11.5px] leading-relaxed" style={{ ...S_CARD_SUBTLE, ...S_SEC }}>
            <Info className="mt-0.5 h-3.5 w-3.5 shrink-0" style={S_MUTED} aria-hidden />
            <div>
              <p>{tierBanner}</p>
              <p className="mt-0.5" style={S_MUTED}>
                {t('계정 설정 → "플랜 · 구독료"에서 정확한 플랜과 월 금액을 지정하면 혜택 금액이 정확하게 계산됩니다.', 'Set the exact plan and monthly cost under Edit Account → "Plan · Pricing" for precise perk amounts.')}
              </p>
            </div>
          </div>
        )}

        {actionError && <Notice tone="danger" className="rounded-xl text-[11.5px]">{actionError}</Notice>}

        {!summary ? (
          <div className="rounded-xl border px-4 py-8 text-center text-xs" style={{ ...S_BORDER, ...S_MUTED }}>
            {preview.loading ? t('혜택 정보를 불러오는 중…', 'Loading perks…') : t('이 계정의 플랜에 대한 혜택 정보가 아직 없습니다.', 'No perk information for this plan yet.')}
          </div>
        ) : (
          <div className={`space-y-4 transition-opacity ${preview.loading ? 'opacity-55' : ''}`}>
            <div className="grid grid-cols-3 gap-2">
              {kpis.map(({ label, value, sub, warn, muted }) => (
                <div key={label} className="min-w-0 rounded-xl border px-3 py-2.5" style={S_CARD_SUBTLE}>
                  <div className="truncate text-[10.5px] font-medium" style={S_MUTED}>{label}</div>
                  <div className="mt-0.5 truncate font-mono-num text-lg font-semibold tracking-tight" style={muted ? S_MUTED : S_INK}>{value}</div>
                  <div className="truncate text-[10.5px]" style={warn ? { color: 'var(--warn-ink)' } : S_MUTED} title={sub}>{sub}</div>
                </div>
              ))}
            </div>

            {(summary.unclaimed_action_count > 0 || unlinkedOnly) && (
              <button type="button" aria-pressed={unlinkedOnly} onClick={() => setUnlinkedOnly((v) => !v)}
                className="inline-flex cursor-pointer items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-semibold transition hover:opacity-85" style={unlinkedOnly ? primaryPill : outlineBtn}>
                {t('미연동만 보기', 'Unlinked only')}<span className="font-mono-num">{summary.unclaimed_action_count}</span>
              </button>
            )}

            {actionsLocked && previewActive && (
              <p className="flex items-center gap-1.5 text-[11px]" style={S_MUTED}>
                <Eye className="h-3 w-3 shrink-0" aria-hidden />
                {t('미리보기 중에는 연동 표시·페이지 열기가 비활성화됩니다. 이 국가로 저장하면 사용할 수 있습니다.', 'Linking and opening pages are disabled while previewing. Save this country to act on these perks.')}
              </p>
            )}

            {unlinkedOnly && groups.available.length === 0 && groups.caveat.length === 0 && (
              <p className="rounded-xl border px-4 py-6 text-center text-xs" style={{ ...S_BORDER, ...S_MUTED }}>
                {t('모든 연동 필요 혜택이 연결되었습니다.', 'All action-required perks are linked.')}
              </p>
            )}

            {SECTIONS.map(({ key, Icon, color, title, muted }) => {
              const items = groups[key];
              if (items.length === 0) return null;
              const isUnavail = key === 'unavailable';
              return (
                <section key={key} className="space-y-2">
                  <h3 className="flex items-center gap-1.5 text-xs font-semibold" style={muted ? S_SEC : S_INK}>
                    <Icon className="h-3.5 w-3.5" style={{ color }} aria-hidden />{t(title[0], title[1])}
                    <span className="font-mono-num text-[11px] font-medium" style={S_MUTED}>{items.length}</span>
                  </h3>
                  <ul className="space-y-1.5">
                    {items.map((p) => (
                      <PerkRow
                        key={p.id} perk={p} group={key} locked={isUnavail || actionsLocked}
                        claiming={!isUnavail && claimingPerkId === p.id} openingKey={isUnavail ? null : openingPerkId}
                        expanded={expanded.has(p.id)} guideOpen={!isUnavail && (guideOverrides[p.id] ?? p.claimed)}
                        gainedLabel={!isUnavail && diff?.gainedIds.has(p.id) && previewOpt ? `+ ${previewOpt.code}` : null}
                        ctx={rowCtx}
                      />
                    ))}
                  </ul>
                </section>
              );
            })}
          </div>
        )}
      </div>

      <div className="flex items-center justify-between gap-3 border-t px-5 py-3" style={S_BORDER}>
        <p className="min-w-0 text-[10.5px] leading-relaxed" style={S_MUTED}>
          {summary && (
            <span className="mr-1 inline-flex items-center gap-1 font-mono-num font-semibold" style={S_SEC}>
              <CalendarClock className="h-3 w-3" aria-hidden />{catalogAsOf(summary.catalog_updated, ko)}
            </span>
          )}
          {t('· 지역별 제공 정책은 예고 없이 바뀔 수 있으니 실제 적용 여부는 각 서비스에서 확인하세요.', '· Regional availability can change without notice — confirm on each provider’s page.')}
        </p>
        <button type="button" disabled={closeLocked} onClick={() => !closeLocked && onClose()} className="shrink-0 cursor-pointer rounded-lg border px-4 py-2 text-xs font-medium transition hover:opacity-80 disabled:cursor-default disabled:opacity-40" style={{ borderColor: 'var(--border-strong)', ...S_SEC }}>
          {t('닫기', 'Close')}
        </button>
      </div>
    </ModalShell>
  );
}

function Badge({ children, style }: { children: ReactNode; style: CSSProperties }) {
  return <span className="inline-flex items-center gap-1 whitespace-nowrap rounded-full border px-1.5 py-0.5 text-[10.5px] font-semibold" style={style}>{children}</span>;
}

function InlineSelect({ id, icon, label, value, disabled, loading, selectCls = '', onChange, children }: {
  id: string; icon: ReactNode; label: string; value: string; disabled: boolean; loading: boolean;
  selectCls?: string; onChange: (v: string) => void; children: ReactNode;
}) {
  return (
    <div className="flex items-center gap-1.5">
      <label htmlFor={id} className="inline-flex items-center gap-1 text-[11px] font-semibold" style={S_SEC}>{icon}{label}</label>
      <select id={id} value={value} disabled={disabled} onChange={(e) => onChange(e.target.value)} className={`rounded-lg border px-2 py-1 text-[11.5px] disabled:opacity-60 ${selectCls}`} style={inputStyle}>{children}</select>
      {loading && <Loader2 className="h-3.5 w-3.5 animate-spin" style={S_MUTED} aria-hidden />}
    </div>
  );
}

function ActionBtn({ variant, icon, busy, disabled, onClick, title, ariaPressed, className = '', children }: {
  variant: keyof typeof BTN_VARIANTS; icon?: ReactNode; busy?: boolean; disabled?: boolean;
  onClick: () => void; title?: string; ariaPressed?: boolean; className?: string; children: ReactNode;
}) {
  const bordered = variant === 'outline' || variant === 'ok' || variant === 'warn' || variant === 'muted';
  return (
    <button type="button" onClick={onClick} disabled={disabled || busy} aria-pressed={ariaPressed} title={title} className={`inline-flex cursor-pointer items-center gap-1 rounded-lg ${bordered ? 'border ' : ''}px-2.5 py-1 text-[11px] font-semibold transition hover:opacity-90 disabled:cursor-default disabled:opacity-55 ${className}`} style={BTN_VARIANTS[variant]}>
      {busy ? <Loader2 className="h-3 w-3 animate-spin" aria-hidden /> : icon}{children}
    </button>
  );
}

function Note({ tone, icon, children }: { tone: 'warn' | 'info' | 'muted'; icon: ReactNode; children: ReactNode }) {
  const style: CSSProperties = tone === 'warn'
    ? { backgroundColor: 'var(--warn-bg)', color: 'var(--warn-ink)' }
    : { backgroundColor: 'var(--surface-subtle)', color: tone === 'muted' ? 'var(--ink-muted)' : 'var(--ink-secondary)' };
  return (
    <p className="mt-2 flex items-start gap-1.5 whitespace-pre-line rounded-lg px-2.5 py-1.5 text-[11px] leading-relaxed" style={style}>
      <span className="mt-0.5 shrink-0 opacity-80">{icon}</span>
      <span className="min-w-0">{children}</span>
    </p>
  );
}

function PreviewComparison({ diff, ko, fromBadge, toBadge }: { diff: PreviewDiff; ko: boolean; fromBadge: string; toBadge: string }) {
  const t = tr(ko);
  const rows = [
    { tone: 'ok' as const, sign: '+', label: t(`추가로 이용 가능 ${diff.gained.length}`, `${diff.gained.length} more available`), items: diff.gained },
    { tone: 'warn' as const, sign: '−', label: t(`이용 불가로 바뀜 ${diff.lost.length}`, `${diff.lost.length} no longer available`), items: diff.lost },
  ].filter((r) => r.items.length > 0);
  return (
    <div className="rounded-xl border px-3 py-2.5 text-[11.5px]" style={{ borderColor: 'var(--border-strong)' }}>
      <div className="flex flex-wrap items-center gap-1.5 font-semibold">
        <span className="font-mono-num">{fromBadge}</span>
        <ChevronRight className="h-3 w-3" style={S_MUTED} aria-hidden />
        <span className="font-mono-num">{toBadge}</span>
        <span className="font-normal" style={S_MUTED}>{t('비교', 'comparison')}</span>
        {diff.apiDelta !== 0 && (
          <span className="ml-auto rounded-full border px-2 py-0.5 font-mono-num text-[10.5px] font-semibold" style={diff.apiDelta > 0 ? okPill : warnPill}>
            API {diff.apiDelta > 0 ? '+' : '−'}{perMonth(Math.abs(diff.apiDelta), ko)}
          </span>
        )}
      </div>
      {rows.length === 0 && diff.apiDelta === 0 ? (
        <p className="mt-1" style={S_MUTED}>{t('두 국가에서 이용 가능한 혜택이 같습니다.', 'Same perks are available in both countries.')}</p>
      ) : (
        <div className="mt-1.5 space-y-1">
          {rows.map((r) => (
            <p key={r.sign} className="leading-relaxed">
              <span className="font-mono-num font-semibold" style={{ color: `var(--${r.tone}-ink)` }}>{r.sign} {r.label}</span>
              <span style={S_SEC}> · {r.items.map((p) => p.title).join(', ')}</span>
            </p>
          ))}
        </div>
      )}
    </div>
  );
}

const PerkRow = memo(function PerkRow({ perk, group, locked, claiming, openingKey, expanded, guideOpen, gainedLabel, ctx }: {
  perk: SubscriptionPerk; group: PerkGroup; locked: boolean; claiming: boolean;
  openingKey: string | null | undefined; expanded: boolean; guideOpen: boolean; gainedLabel: string | null; ctx: PerkRowCtx;
}) {
  const ko = ctx.lang === 'ko';
  const t = tr(ko);
  const unavailable = group === 'unavailable';
  const needsAction = perk.requires_claim && !perk.claimed && !unavailable;
  const cadencePair = CADENCE_TEXT[perk.claim_cadence];
  const cadence = cadencePair ? t(cadencePair[0], cadencePair[1]) : null;
  const safeUrl = isSafeHttpsUrl(perk.action_url);
  const showActions = !unavailable && !locked && (perk.requires_claim || safeUrl);
  const usageGuide = useMemo(() => (unavailable ? null : apiCreditUsageGuide(perk.id, ctx.lang)), [unavailable, perk.id, ctx.lang]);

  const availabilityNote = perk.availability_note?.trim() || null;
  const setupNote = perk.setup_note?.trim() || null;
  const availabilityInline = availabilityNote !== null && group !== 'available';
  const setupInline = setupNote !== null && needsAction;
  const hiddenNotes = [!availabilityInline ? availabilityNote : null, !setupInline ? setupNote : null].filter((n): n is string => n !== null);
  const openLabel = usageGuide && perk.claimed ? t('연동 관리', 'Manage link') : perk.action_label?.trim() || t('설정/연동 열기', 'Open page');

  const metaBadges = !unavailable
    ? [
        perk.requires_claim && cadence ? { key: 'cad', style: mutedPill, Icon: Repeat, text: cadence } : null,
        perk.resets_monthly ? { key: 'rst', style: warnPill, Icon: CalendarClock, text: t('매달 소멸', 'Resets monthly') } : null,
        perk.family_shareable ? { key: 'fam', style: mutedPill, Icon: Users, text: t('가족 공유', 'Family shareable') } : null,
      ].filter((b): b is NonNullable<typeof b> => b !== null)
    : [];

  return (
    <li className="rounded-xl border px-3 py-2.5" style={{ backgroundColor: unavailable ? 'transparent' : 'var(--surface)', borderColor: needsAction ? 'var(--warn-border)' : 'var(--border)', borderStyle: unavailable ? 'dashed' : 'solid' }}>
      <div className="flex items-start gap-3">
        <div className={`min-w-0 flex-1 ${unavailable ? 'opacity-70' : ''}`}>
          <div className="flex flex-wrap items-center gap-1.5">
            <Badge style={mutedPill}>{perkCategoryLabel(perk.category, ctx.lang)}</Badge>
            <span className="text-[12.5px] font-semibold" style={{ color: unavailable ? 'var(--ink-secondary)' : 'var(--ink)', textDecoration: unavailable ? 'line-through' : undefined, textDecorationColor: 'var(--border-strong)' }}>
              {perk.title}
            </span>
            {gainedLabel && <Badge style={okPill}>{gainedLabel}</Badge>}
          </div>
          <p className="mt-1 text-[11.5px] leading-relaxed" style={S_SEC}>{perk.summary}</p>
          {metaBadges.length > 0 && (
            <div className="mt-1.5 flex flex-wrap items-center gap-1">
              {metaBadges.map(({ key, style, Icon, text }) => <Badge key={key} style={style}><Icon className="h-2.5 w-2.5" aria-hidden />{text}</Badge>)}
            </div>
          )}
        </div>
        {perk.estimated_monthly_usd != null && perk.estimated_monthly_usd > 0 && (
          <div className="shrink-0 text-right font-mono-num text-[12px] font-semibold" style={unavailable ? S_MUTED : S_INK}>~{perMonth(perk.estimated_monthly_usd, ko)}</div>
        )}
      </div>

      {availabilityInline && availabilityNote && (
        <Note tone={unavailable ? 'muted' : 'warn'} icon={unavailable ? <Ban className="h-3 w-3" aria-hidden /> : <TriangleAlert className="h-3 w-3" aria-hidden />}>{availabilityNote}</Note>
      )}
      {setupInline && setupNote && <Note tone="info" icon={<Info className="h-3 w-3" aria-hidden />}>{setupNote}</Note>}
      {expanded && hiddenNotes.map((n, i) => <Note key={i} tone="info" icon={<Info className="h-3 w-3" aria-hidden />}>{n}</Note>)}

      {(showActions || hiddenNotes.length > 0 || usageGuide) && (
        <div className="mt-2 flex flex-wrap items-center gap-2">
          {hiddenNotes.length > 0 && (
            <button type="button" onClick={() => ctx.onToggleExpanded(perk.id)} aria-expanded={expanded} className="inline-flex cursor-pointer items-center gap-0.5 text-[11px] font-medium transition hover:opacity-80" style={S_MUTED}>
              <ChevronDown className={`h-3 w-3 transition-transform ${expanded ? 'rotate-180' : ''}`} aria-hidden />
              {expanded ? t('연동 조건 접기', 'Hide link tips') : t('연동 조건 보기', 'Link tips')}
            </button>
          )}
          {usageGuide && (
            <button type="button" onClick={() => ctx.onToggleGuide(perk)} aria-expanded={guideOpen} className="inline-flex cursor-pointer items-center gap-1 text-[11px] font-semibold transition hover:opacity-80" style={{ color: perk.claimed ? 'var(--ok-ink)' : 'var(--ink-secondary)' }}>
              <KeyRound className="h-3 w-3" aria-hidden />
              {guideOpen ? t('API 사용법 접기', 'Hide usage guide') : t('API 크레딧 사용법 보기', 'How to use API credits')}
              <ChevronDown className={`h-3 w-3 transition-transform ${guideOpen ? 'rotate-180' : ''}`} aria-hidden />
            </button>
          )}
          {showActions && (
            <span className="ml-auto flex flex-wrap items-center gap-1.5">
              {perk.requires_claim && (
                <ActionBtn variant={perk.claimed ? 'ok' : 'outline'} busy={claiming} ariaPressed={perk.claimed} onClick={() => ctx.onToggleClaim(perk)} title={perk.claimed ? t('클릭하면 미연동으로 되돌립니다', 'Click to mark as not linked') : undefined} icon={perk.claimed ? <Check className="h-3 w-3" aria-hidden /> : <span className="h-2.5 w-2.5 rounded-[3px] border border-current" aria-hidden />}>
                  {perk.claimed ? t('연동 완료', 'Linked') : t('연동 완료로 표시', 'Mark linked')}
                </ActionBtn>
              )}
              {safeUrl && <ActionBtn variant={needsAction ? 'primary' : 'subtle'} busy={openingKey === perk.id} onClick={() => ctx.onOpen(perk, 'claim')} icon={<ExternalLink className="h-3 w-3" aria-hidden />}>{openLabel}</ActionBtn>}
            </span>
          )}
        </div>
      )}

      {usageGuide && guideOpen && <ApiCreditUsagePanel perk={perk} guide={usageGuide} locked={locked} openingKey={openingKey} ctx={ctx} />}
    </li>
  );
});

function ApiCreditUsagePanel({ perk, guide, locked, openingKey, ctx }: {
  perk: SubscriptionPerk; guide: ApiCreditUsageGuide; locked: boolean; openingKey: string | null | undefined; ctx: PerkRowCtx;
}) {
  const ko = ctx.lang === 'ko';
  const t = tr(ko);
  const { apiVault, privacy, onOpenApiStudio, onSaveApiKey, onDeleteApiKey } = ctx;
  const [copied, armCopied] = useTransientFlag(1800);
  const [copyFailed, armCopyFailed] = useTransientFlag(3500);
  const [reveal, setReveal] = useState(false);
  const [confirmDelete, armConfirmDelete, clearConfirmDelete] = useTransientFlag(3500);
  const [keyDraft, setKeyDraft] = useState('');
  const [keyOp, setKeyOp] = useState<'save' | 'del' | null>(null);
  const [vaultError, setVaultError] = useState<string | null>(null);

  const runVaultOp = async (op: 'save' | 'del', fn: () => Promise<void>, koErr: string, enErr: string) => {
    setKeyOp(op); setVaultError(null);
    try { await fn(); return true; }
    catch (e) { setVaultError(!privacy && e instanceof Error && e.message ? e.message : t(koErr, enErr)); return false; }
    finally { setKeyOp(null); }
  };

  const handleSaveKey = async () => {
    const trimmed = keyDraft.trim();
    if (onSaveApiKey && trimmed && await runVaultOp('save', () => onSaveApiKey(trimmed), 'API 키를 저장/검증하지 못했습니다.', 'Could not save/verify API key.')) setKeyDraft('');
  };

  const handleDeleteKey = async () => {
    if (!onDeleteApiKey) return;
    if (!confirmDelete) { armConfirmDelete(); return; }
    clearConfirmDelete();
    await runVaultOp('del', onDeleteApiKey, 'API 키를 삭제하지 못했습니다.', 'Could not remove API key.');
  };

  const handleCopy = async () => { try { await navigator.clipboard.writeText(guide.snippet); armCopied(); } catch { armCopyFailed(); } };

  const scopeLists = [
    { key: 'covers', Icon: Check, color: 'var(--ok-ink)', textStyle: S_SEC, title: t('사용 가능', 'Covered'), items: guide.covers },
    { key: 'excludes', Icon: Ban, color: 'var(--warn-ink)', textStyle: S_MUTED, title: t('제외 · 주의', 'Excluded / Note'), items: guide.excludes },
  ];

  return (
    <div className="mt-2.5 space-y-2.5 rounded-xl border p-3" style={{ backgroundColor: 'var(--surface-subtle)', borderColor: perk.claimed ? 'var(--ok-border)' : 'var(--border-strong)' }}>
      <div className="space-y-0.5">
        <div className="flex flex-wrap items-center gap-1.5">
          <Terminal className="h-3.5 w-3.5 shrink-0" style={{ color: perk.claimed ? 'var(--ok-ink)' : 'var(--ink-secondary)' }} aria-hidden />
          <span className="text-[11.5px] font-semibold" style={S_INK}>{guide.headline}</span>
          {!perk.claimed && <Badge style={mutedPill}>{t('연동 후 바로 사용', 'Ready after linking')}</Badge>}
        </div>
        <p className="text-[10.5px] leading-relaxed" style={S_MUTED}>{guide.spendOrder}</p>
      </div>

      {!locked && (
        <div className="flex flex-wrap items-center gap-1.5">
          {guide.actions.map((act, idx) => {
            const TargetIcon = TARGET_ICON[act.target];
            return (
              <ActionBtn key={act.target} variant={perk.claimed && idx === 0 && !apiVault?.has_key ? 'primary' : 'surface'} busy={openingKey === `${perk.id}:${act.target}`} onClick={() => ctx.onOpen(perk, act.target)} icon={<TargetIcon className="h-3 w-3" aria-hidden />}>
                {act.label}<ExternalLink className="h-2.5 w-2.5 opacity-65" aria-hidden />
              </ActionBtn>
            );
          })}
        </div>
      )}

      {!locked && (onSaveApiKey || onOpenApiStudio) && (
        <div className="space-y-2 rounded-lg border p-2.5" style={{ backgroundColor: 'var(--surface)', borderColor: apiVault?.has_key ? 'var(--ok-border)' : 'var(--border-strong)' }}>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex flex-wrap items-center gap-1.5">
              <ShieldCheck className="h-3.5 w-3.5 shrink-0" style={{ color: apiVault?.has_key ? (apiVault.exhausted ? 'var(--warn-ink)' : 'var(--ok-ink)') : 'var(--ink-secondary)' }} aria-hidden />
              <span className="text-[11px] font-semibold" style={S_INK}>{t('nocap에서 바로 쓰기 (macOS Keychain)', 'Use directly inside nocap (macOS Keychain)')}</span>
              {apiVault?.has_key && apiVault.exhausted && <Badge style={warnPill}>{t('이번 주기 소진', 'Exhausted')}</Badge>}
              {apiVault?.has_key && apiVault.key_hint && !privacy && <Badge style={apiVault.exhausted ? warnPill : okPill}><span className="font-mono-num">{apiVault.key_hint}</span></Badge>}
            </div>
            {apiVault?.has_key && <span className="font-mono-num text-[10.5px]" style={S_MUTED}>{fmtSpent(apiVault, perk.estimated_monthly_usd ?? null, ko)}</span>}
          </div>

          {apiVault?.has_key ? (
            <div className="flex flex-wrap items-center justify-between gap-2">
              <p className="text-[10.5px] leading-relaxed" style={apiVault.exhausted ? { color: 'var(--warn-ink)' } : S_SEC}>
                {apiVault.exhausted
                  ? t('이번 주기 한도에 도달했거나 429 소진이 감지되어 자동 로테이션에서 제외되었습니다.', 'This key reached its cycle allowance or hit exhaustion and is paused from auto-routing.')
                  : t('API 스튜디오 · 로컬 프록시(127.0.0.1:4747/v1) · 통합 세션에서 이 키로 바로 크레딧을 소진할 수 있습니다.', 'Ready to spend in API Studio, local proxy (127.0.0.1:4747/v1), and Claude Sessions.')}
              </p>
              <div className="flex items-center gap-1.5">
                {onOpenApiStudio && <ActionBtn variant="primary" onClick={onOpenApiStudio}>{t('API 스튜디오에서 쓰기', 'Open API Studio')}<ArrowRight className="h-3 w-3" aria-hidden /></ActionBtn>}
                {onDeleteApiKey && (
                  <ActionBtn variant={confirmDelete ? 'warn' : 'muted'} busy={keyOp === 'del'} onClick={() => void handleDeleteKey()} title={t('Keychain에서 키 삭제', 'Remove key from Keychain')} icon={<Trash2 className="h-3 w-3" aria-hidden />} className="px-2 text-[10.5px] font-medium">
                    {confirmDelete ? t('정말 삭제?', 'Confirm?') : t('삭제', 'Remove')}
                  </ActionBtn>
                )}
              </div>
            </div>
          ) : (
            <div className="space-y-1.5">
              <p className="text-[10.5px] leading-relaxed" style={S_MUTED}>
                {t('위에서 열기 브라우저를 선택해 키를 발급받은 뒤 아래에 붙여넣으면 macOS Keychain에만 암호화 저장(store.json 미저장)되고 nocap에서 바로 호출할 수 있습니다.', 'Choose the browser above to open the key page, then paste your key below to store it exclusively in macOS Keychain (never in store.json).')}
              </p>
              <div className="flex flex-wrap items-center gap-1.5">
                {onSaveApiKey && (
                  <>
                    <input
                      type={reveal && !privacy ? 'text' : 'password'} aria-label={t('API 키 입력', 'API key input')} value={keyDraft}
                      onChange={(e) => { setKeyDraft(e.target.value); if (vaultError) setVaultError(null); }}
                      onKeyDown={(e) => { if (e.key === 'Enter' && keyDraft.trim() && keyOp !== 'save') { e.preventDefault(); void handleSaveKey(); } }}
                      autoComplete="off" spellCheck={false} placeholder={KEY_PLACEHOLDER[perk.id] ?? 'AIzaSy...'}
                      className="min-w-[12rem] flex-1 rounded-lg border px-2.5 py-1 font-mono text-[11px]" style={inputStyle}
                    />
                    {!privacy && (
                      <button type="button" onClick={() => setReveal((v) => !v)} aria-pressed={reveal} aria-label={reveal ? t('키 숨기기', 'Hide key') : t('키 보기', 'Show key')}
                        className="cursor-pointer rounded-md p-1 transition hover:opacity-70" style={S_MUTED}>
                        {reveal ? <EyeOff className="h-3.5 w-3.5" aria-hidden /> : <Eye className="h-3.5 w-3.5" aria-hidden />}
                      </button>
                    )}
                    <ActionBtn variant="primary" busy={keyOp === 'save'} disabled={!keyDraft.trim()} onClick={() => void handleSaveKey()} icon={<KeyRound className="h-3 w-3" aria-hidden />}>{t('Keychain 저장 · 테스트', 'Save & verify')}</ActionBtn>
                  </>
                )}
                {onOpenApiStudio && <ActionBtn variant="outline" onClick={onOpenApiStudio} className="px-2 font-medium">{t('API 스튜디오', 'API Studio')}<ArrowRight className="h-3 w-3" aria-hidden /></ActionBtn>}
              </div>
            </div>
          )}
          {vaultError && <p className="text-[10.5px]" style={{ color: 'var(--danger-ink)' }}>{vaultError}</p>}
        </div>
      )}

      <ol className="space-y-1 text-[11px] leading-relaxed" style={S_SEC}>
        {guide.steps.map((step, i) => (
          <li key={i} className="flex items-start gap-2">
            <span className="mt-0.5 inline-flex h-4 w-4 shrink-0 items-center justify-center rounded-full font-mono-num text-[10px] font-semibold" style={surfaceOutline}>{i + 1}</span>
            <span className="min-w-0">{step}</span>
          </li>
        ))}
      </ol>

      <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
        {scopeLists.map(({ key, Icon, color, textStyle, title, items }) => (
          <div key={key} className="rounded-lg border px-2.5 py-2" style={S_CARD_SURFACE}>
            <div className="flex items-center gap-1 text-[10.5px] font-semibold" style={{ color }}><Icon className="h-3 w-3 shrink-0" aria-hidden />{title}</div>
            <ul className="mt-1 space-y-0.5 text-[10.5px] leading-relaxed" style={textStyle}>{items.map((item, i) => <li key={i}>· {item}</li>)}</ul>
          </div>
        ))}
      </div>

      <div className="overflow-hidden rounded-lg border" style={S_CARD_SURFACE}>
        <div className="flex items-center justify-between gap-2 border-b px-2.5 py-1 text-[10px] font-medium" style={{ ...S_BORDER, ...S_MUTED }}>
          <span className="truncate">{guide.snippetLabel}</span>
          <button type="button" onClick={() => void handleCopy()} className="inline-flex shrink-0 cursor-pointer items-center gap-1 rounded px-1.5 py-0.5 text-[10px] font-semibold transition hover:opacity-80" style={{ color: copied ? 'var(--ok-ink)' : copyFailed ? 'var(--danger-ink)' : 'var(--ink-secondary)' }}>
            {copied ? <Check className="h-2.5 w-2.5" aria-hidden /> : <Copy className="h-2.5 w-2.5" aria-hidden />}
            {copied ? t('복사됨', 'Copied') : copyFailed ? t('복사 실패 — 직접 선택해 복사하세요', 'Copy failed — select & copy manually') : t('복사', 'Copy')}
          </button>
        </div>
        <pre className="overflow-x-auto px-2.5 py-2 font-mono text-[10.5px] leading-relaxed" style={S_INK}><code>{guide.snippet}</code></pre>
      </div>
    </div>
  );
}
