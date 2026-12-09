import type { CSSProperties } from 'react';
import {
  Check,
  ChevronRight,
  ExternalLink,
  Gift,
  KeyRound,
  Loader2,
  TriangleAlert,
} from 'lucide-react';
import type { Lang } from '../i18n';
import type { AccountPerksSummary, PublicAccount, SubscriptionPerk } from '../types';
import { countryShortBadge, isSafeHttpsUrl } from '../perksMeta';

export type PerkGroup = 'available' | 'caveat' | 'unavailable';

export const warnPillStyle: CSSProperties = {
  backgroundColor: 'var(--warn-bg)',
  borderColor: 'var(--warn-border)',
  color: 'var(--warn-ink)',
};

export const okPillStyle: CSSProperties = {
  backgroundColor: 'var(--ok-bg)',
  borderColor: 'var(--ok-border)',
  color: 'var(--ok-ink)',
};

export function perkGroup(p: SubscriptionPerk): PerkGroup {
  if (p.availability === 'unavailable_in_region') return 'unavailable';
  if (p.availability === 'caveat') return 'caveat';
  return 'available';
}

export function fmtUsd(n: number): string {
  return `$${n.toLocaleString('en-US', { maximumFractionDigits: n < 10 ? 2 : 0 })}`;
}

export function perMonth(n: number, ko: boolean): string {
  return ko ? `${fmtUsd(n)}/월` : `${fmtUsd(n)}/mo`;
}

function findUnclaimedApiPerk(perks: AccountPerksSummary): SubscriptionPerk | null {
  return (
    perks.items.find(
      (p) =>
        p.category === 'api_credits' &&
        p.requires_claim &&
        !p.claimed &&
        perkGroup(p) !== 'unavailable',
    ) ?? null
  );
}

export interface AccountPerksStripProps {
  account: PublicAccount;
  lang: Lang;
  claimingPerkId?: string | null;
  openingPerkId?: string | null;
  onOpenModal: () => void;
  onOpenPerkUrl?: (perkId: string) => void;
}

export function AccountPerksStrip({
  account,
  lang,
  claimingPerkId,
  openingPerkId,
  onOpenModal,
  onOpenPerkUrl,
}: AccountPerksStripProps) {
  const perks = account.perks;
  if (!perks || perks.items.length === 0) return null;

  const ko = lang === 'ko';
  const usableCount = perks.available_count + perks.caveat_count;
  const monthlyApi = perks.monthly_api_credit_usd;
  const apiPerk = findUnclaimedApiPerk(perks);
  const apiUnlinked = monthlyApi > 0 && apiPerk !== null;
  const apiLinked = monthlyApi > 0 && !apiUnlinked;
  const canQuickLink =
    apiUnlinked && apiPerk !== null && Boolean(onOpenPerkUrl) && isSafeHttpsUrl(apiPerk.action_url);
  const opening = apiPerk !== null && openingPerkId === apiPerk.id;
  const claiming = apiPerk !== null && claimingPerkId === apiPerk.id;

  return (
    <div
      className="flex w-full min-w-0 items-center gap-1.5 overflow-hidden rounded-xl border px-2 py-1 text-[11px]"
      style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)', color: 'var(--ink)' }}
    >
      <button
        type="button"
        onClick={onOpenModal}
        aria-label={ko ? '구독 혜택 자세히 보기' : 'View subscription perks'}
        className="group flex min-w-0 flex-1 cursor-pointer select-none items-center gap-2 overflow-hidden whitespace-nowrap rounded-lg px-0.5 py-0.5 text-left transition hover:opacity-85"
      >
        <Gift className="h-3.5 w-3.5 shrink-0" style={{ color: 'var(--ink-secondary)' }} aria-hidden />
        <span className="shrink-0 font-mono-num text-[10.5px] font-semibold" style={{ color: 'var(--ink-secondary)' }}>
          {countryShortBadge(perks.effective_country)}
        </span>
        <span className="shrink-0 font-semibold">
          {ko ? `혜택 ${usableCount}` : `${usableCount} perk${usableCount === 1 ? '' : 's'}`}
        </span>
        {perks.unavailable_count > 0 && (
          <span className="shrink-0" style={{ color: 'var(--ink-muted)' }}>
            {ko ? `미지원 ${perks.unavailable_count}` : `${perks.unavailable_count} n/a`}
          </span>
        )}

        <span className="ml-auto flex min-w-0 items-center gap-1.5">
          {apiUnlinked && (
            <span
              className="inline-flex min-w-0 items-center gap-1 truncate rounded-full border px-2 py-0.5 text-[10.5px] font-semibold"
              style={warnPillStyle}
            >
              {claiming ? (
                <Loader2 className="h-3 w-3 shrink-0 animate-spin" aria-hidden />
              ) : (
                <TriangleAlert className="h-3 w-3 shrink-0" aria-hidden />
              )}
              <span className="truncate">
                {ko ? `API ${perMonth(monthlyApi, true)} 미연동` : `API ${perMonth(monthlyApi, false)} unlinked`}
              </span>
            </span>
          )}
          {apiLinked && (
            <span
              className="inline-flex min-w-0 items-center gap-1 truncate rounded-full border px-2 py-0.5 text-[10.5px] font-semibold"
              style={okPillStyle}
            >
              <Check className="h-3 w-3 shrink-0" aria-hidden />
              <span className="truncate">
                {ko ? `API ${perMonth(monthlyApi, true)} 자동 지급` : `API ${perMonth(monthlyApi, false)} auto`}
              </span>
            </span>
          )}
          {!canQuickLink && !apiLinked && (
            <ChevronRight
              className="h-3.5 w-3.5 shrink-0 opacity-60 transition group-hover:translate-x-0.5 group-hover:opacity-100"
              style={{ color: 'var(--ink-muted)' }}
              aria-hidden
            />
          )}
        </span>
      </button>

      {apiLinked && (
        <button
          type="button"
          onClick={onOpenModal}
          className="inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-md border px-2 py-0.5 text-[10.5px] font-semibold transition hover:opacity-85"
          style={{
            backgroundColor: 'var(--surface)',
            borderColor: 'var(--border-strong)',
            color: 'var(--ink)',
          }}
          title={ko ? 'API 키 발급 · 크레딧 사용 가이드 열기' : 'Open API key & credit usage guide'}
        >
          <KeyRound className="h-3 w-3" aria-hidden />
          {ko ? '사용법' : 'How to use'}
        </button>
      )}

      {canQuickLink && apiPerk && onOpenPerkUrl && (
        <button
          type="button"
          onClick={() => onOpenPerkUrl(apiPerk.id)}
          disabled={opening}
          className="inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-md px-2 py-0.5 text-[10.5px] font-semibold transition hover:opacity-85 disabled:cursor-default disabled:opacity-60"
          style={{ backgroundColor: 'var(--btn-primary-bg)', color: 'var(--btn-primary-ink)' }}
          title={apiPerk.title}
        >
          {opening ? (
            <Loader2 className="h-3 w-3 animate-spin" aria-hidden />
          ) : (
            <ExternalLink className="h-3 w-3" aria-hidden />
          )}
          {ko ? '연동 열기' : 'Link'}
        </button>
      )}
    </div>
  );
}
