import { memo } from 'react';
import type { DashboardSummary, UsageAnalytics } from '../types';
import { TEXT, type Lang } from '../i18n';
import { formatMoney, formatTokens } from '../utils';

interface Props {
  summary: DashboardSummary;
  analytics?: UsageAnalytics | null;
  lang: Lang;
  onJumpToValue?: () => void;
}

export const AlertsStrip = memo(function AlertsStrip({ summary, analytics, lang, onJumpToValue }: Props) {
  const t = TEXT[lang];
  const costParts: string[] = [];
  if (summary.monthly_cost_krw > 0) costParts.push(formatMoney(summary.monthly_cost_krw, 'KRW'));
  if (summary.monthly_cost_usd > 0) costParts.push(formatMoney(summary.monthly_cost_usd, 'USD'));
  const costText = costParts.length > 0 ? costParts.join(' + ') : '—';

  const expiringUrgent =
    summary.expiring_banked_resets_72h > 0 || summary.expiring_banked_resets_7d > 0;

  const avgUtilPct = analytics?.overall_utilization_pct ?? null;
  const usedUsd = analytics?.total_utilized_usd ?? null;

  const ending7d = summary.ending_subscriptions_7d ?? 0;
  const ending14d = summary.ending_subscriptions_14d ?? 0;
  const endingCount = ending7d > 0 ? ending7d : ending14d;
  const endingDays = ending7d > 0 ? 7 : 14;
  let endingSub = lang === 'ko'
    ? `${endingDays}일 내 구독 종료 ${endingCount}건`
    : `${endingCount} ending within ${endingDays} days`;
  if (ending7d > 0 && summary.upcoming_renewals_7d > 0) {
    endingSub += lang === 'ko'
      ? ` · 재결제 ${summary.upcoming_renewals_7d}건`
      : ` · ${summary.upcoming_renewals_7d} renewing`;
  }

  const cells = [
    {
      label:
        avgUtilPct !== null
          ? lang === 'ko'
            ? '이번 달 본전 달성률'
            : 'Quota Utilization'
          : t.monthlyCost,
      value: avgUtilPct !== null ? `${Math.round(avgUtilPct)}%` : costText,
      unit: '',
      sub:
        avgUtilPct !== null && usedUsd !== null
          ? lang === 'ko'
            ? `${costText} 중 $${Math.round(usedUsd)} 활용`
            : `$${Math.round(usedUsd)} of ${costText} used`
          : lang === 'ko'
            ? `활성 플랜 ${summary.total_accounts}개`
            : `${summary.total_accounts} active plans`,
      alert: false,
      positive: avgUtilPct !== null,
      clickable: Boolean(onJumpToValue),
    },
    {
      label: lang === 'ko' ? '리셋 전 남은 가치' : t.totalAvailable,
      value:
        summary.total_available_value_usd > 0
          ? `≈ $${Math.round(summary.total_available_value_usd)}`
          : summary.total_available_tokens > 0
            ? `~${formatTokens(summary.total_available_tokens)}`
            : '—',
      unit:
        summary.total_available_value_usd > 0
          ? ''
          : summary.total_available_tokens > 0
            ? 'tok'
            : '',
      sub:
        summary.total_available_tokens > 0
          ? lang === 'ko'
            ? `총 ~${formatTokens(summary.total_available_tokens)} tok 가용`
            : `~${formatTokens(summary.total_available_tokens)} tok available`
          : `${summary.total_accounts} ${lang === 'ko' ? '계정' : 'accounts'}`,
      alert: false,
      positive: false,
      clickable: false,
    },
    {
      label: t.bankedResets,
      value: `${summary.total_banked_resets}`,
      unit: lang === 'ko' ? '장' : '',
      sub:
        summary.expiring_banked_resets_72h > 0
          ? lang === 'ko'
            ? `72h 내 만료 ${summary.expiring_banked_resets_72h}장`
            : `${summary.expiring_banked_resets_72h} expiring <72h`
          : summary.expiring_banked_resets_7d > 0
            ? lang === 'ko'
              ? `7일 내 만료 ${summary.expiring_banked_resets_7d}장`
              : `${summary.expiring_banked_resets_7d} expiring <7d`
            : lang === 'ko'
              ? '임박 만료 없음'
              : 'None expiring soon',
      alert: expiringUrgent,
      positive: false,
      clickable: false,
    },
    endingCount > 0 ? {
      label: lang === 'ko' ? '해지 예정 · 재결제' : 'Ending · Renewals',
      value: `${endingCount}`,
      unit: lang === 'ko' ? '건' : 'ending',
      sub: endingSub,
      alert: true,
      positive: false,
      clickable: false,
    } : {
      label: t.renewals7d,
      value: `${summary.upcoming_renewals_7d}`,
      unit: lang === 'ko' ? '건' : '',
      sub:
        summary.upcoming_renewals_7d > 0
          ? lang === 'ko'
            ? '결제 전 잔여 확인'
            : 'Check unused quota'
          : `${costText} · ${lang === 'ko' ? `플랜 ${summary.total_accounts}개` : `${summary.total_accounts} plans`}`,
      alert: summary.upcoming_renewals_7d > 0,
      positive: false,
      clickable: false,
    },
  ];

  return (
    <section className="bento-card grid h-full grid-cols-2 overflow-hidden">
      {cells.map((cell, idx) => {
        const Tag = cell.clickable ? 'button' : 'div';
        return (
          <Tag
            key={cell.label}
            {...(cell.clickable ? { type: 'button' as const, onClick: onJumpToValue } : {})}
            className={`flex flex-col justify-between p-4 text-left sm:p-5 ${
              cell.clickable ? 'transition hover:opacity-80 cursor-pointer' : ''
            }`}
            style={{
              borderRight: idx % 2 === 0 ? '1px solid var(--border)' : undefined,
              borderBottom: idx < 2 ? '1px solid var(--border)' : undefined,
            }}
          >
            <div className="text-[11px] font-medium tracking-wide" style={{ color: 'var(--ink-muted)' }}>
              {cell.label}
            </div>
            <div className="mt-2">
              <div className="flex items-baseline gap-1">
                <span className="font-mono-num text-2xl font-bold tracking-tight">
                  {cell.value}
                </span>
                {cell.unit && (
                  <span className="text-xs font-medium" style={{ color: 'var(--ink-muted)' }}>
                    {cell.unit}
                  </span>
                )}
              </div>
              <div
                className="mt-1 inline-flex items-center gap-1.5 text-[11px] font-medium"
                style={{
                  color: cell.alert
                    ? 'var(--danger-ink)'
                    : cell.positive
                      ? 'var(--ok-ink)'
                      : 'var(--ink-secondary)',
                }}
              >
                {cell.alert && (
                  <span
                    className="h-1.5 w-1.5 rounded-full"
                    style={{ backgroundColor: 'var(--danger-ink)' }}
                  />
                )}
                <span>{cell.sub}</span>
              </div>
            </div>
          </Tag>
        );
      })}
    </section>
  );
});
