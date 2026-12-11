import { memo } from 'react';
import { ArrowUpRight } from 'lucide-react';
import type { DashboardSummary, UsageAnalytics } from '../types';
import { TEXT, tr, type Lang } from '../i18n';
import { formatMoney, formatTokens } from '../utils';
import { HardwareLed } from './InstrumentPrimitives';

interface Props {
  summary: DashboardSummary;
  analytics?: UsageAnalytics | null;
  lang: Lang;
  onJumpToValue?: () => void;
}

export const AlertsStrip = memo(function AlertsStrip({ summary, analytics, lang, onJumpToValue }: Props) {
  const txt = TEXT[lang];
  const t = tr(lang);
  const costText = [
    summary.monthly_cost_krw > 0 && formatMoney(summary.monthly_cost_krw, 'KRW'),
    summary.monthly_cost_usd > 0 && formatMoney(summary.monthly_cost_usd, 'USD'),
  ].filter(Boolean).join(' + ') || '—';

  const avgUtil = analytics?.overall_utilization_pct ?? null;
  const usedUsd = analytics?.total_utilized_usd ?? null;
  const ending7d = summary.ending_subscriptions_7d ?? 0;
  const endingCount = ending7d > 0 ? ending7d : (summary.ending_subscriptions_14d ?? 0);
  const endingDays = ending7d > 0 ? 7 : 14;
  const endingSub = t(`${endingDays}일 내 구독 종료 ${endingCount}건`, `${endingCount} ending within ${endingDays} days`)
    + (ending7d > 0 && summary.upcoming_renewals_7d > 0
      ? t(` · 재결제 ${summary.upcoming_renewals_7d}건`, ` · ${summary.upcoming_renewals_7d} renewing`) : '');

  const cells = [
    {
      label: avgUtil !== null ? t('이번 달 본전 달성률', 'Quota Utilization') : txt.monthlyCost,
      value: avgUtil !== null ? `${Math.round(avgUtil)}%` : costText,
      unit: '',
      sub: avgUtil !== null && usedUsd !== null
        ? t(`${costText} 중 $${Math.round(usedUsd)} 활용`, `$${Math.round(usedUsd)} of ${costText} used`)
        : t(`활성 플랜 ${summary.total_accounts}개`, `${summary.total_accounts} active plans`),
      alert: false, positive: avgUtil !== null, clickable: Boolean(onJumpToValue),
    },
    {
      label: t('리셋 전 남은 가치', txt.totalAvailable),
      value: summary.total_available_value_usd > 0 ? `≈ $${Math.round(summary.total_available_value_usd)}`
        : summary.total_available_tokens > 0 ? `~${formatTokens(summary.total_available_tokens)}` : '—',
      unit: summary.total_available_value_usd <= 0 && summary.total_available_tokens > 0 ? 'tok' : '',
      sub: summary.total_available_tokens > 0
        ? t(`총 ~${formatTokens(summary.total_available_tokens)} tok 가용`, `~${formatTokens(summary.total_available_tokens)} tok available`)
        : `${summary.total_accounts} ${t('계정', 'accounts')}`,
      alert: false, positive: false, clickable: false,
    },
    {
      label: txt.bankedResets,
      value: `${summary.total_banked_resets}`,
      unit: t('장', ''),
      sub: summary.expiring_banked_resets_72h > 0
        ? t(`72h 내 만료 ${summary.expiring_banked_resets_72h}장`, `${summary.expiring_banked_resets_72h} expiring <72h`)
        : summary.expiring_banked_resets_7d > 0
          ? t(`7일 내 만료 ${summary.expiring_banked_resets_7d}장`, `${summary.expiring_banked_resets_7d} expiring <7d`)
          : t('임박 만료 없음', 'None expiring soon'),
      alert: summary.expiring_banked_resets_72h > 0 || summary.expiring_banked_resets_7d > 0,
      positive: false, clickable: false,
    },
    endingCount > 0 ? {
      label: t('해지 예정 · 재결제', 'Ending · Renewals'),
      value: `${endingCount}`, unit: t('건', 'ending'), sub: endingSub, alert: true, positive: false, clickable: false,
    } : {
      label: txt.renewals7d,
      value: `${summary.upcoming_renewals_7d}`, unit: t('건', ''),
      sub: summary.upcoming_renewals_7d > 0
        ? t('결제 전 잔여 확인', 'Check unused quota')
        : `${costText} · ${t(`플랜 ${summary.total_accounts}개`, `${summary.total_accounts} plans`)}`,
      alert: summary.upcoming_renewals_7d > 0, positive: false, clickable: false,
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
            className={`group flex flex-col justify-between p-4 text-left sm:p-4.5 ${cell.clickable ? 'cursor-pointer transition-colors hover:bg-[var(--surface-hover)]' : ''}`}
            style={{
              borderRight: idx % 2 === 0 ? '1px dashed var(--border)' : undefined,
              borderBottom: idx < 2 ? '1px dashed var(--border)' : undefined,
            }}
          >
            <div className="flex items-center justify-between gap-1.5">
              <span className="font-mono-num text-[10.5px] font-semibold tracking-wide text-[var(--ink-muted)]">{cell.label}</span>
              {cell.clickable && (
                <ArrowUpRight className="h-3 w-3 shrink-0 text-[var(--ink-muted)] transition-colors group-hover:text-[var(--signal)]" aria-hidden />
              )}
            </div>
            <div className="mt-2.5">
              <div className="flex items-baseline gap-1">
                <span className="font-mono-num text-2xl font-bold leading-none tracking-tight text-[var(--ink)]">{cell.value}</span>
                {cell.unit && <span className="font-mono-num text-[11px] font-medium text-[var(--ink-muted)]">{cell.unit}</span>}
              </div>
              <div
                className="mt-2 inline-flex items-center gap-1.5 text-[11px] font-medium leading-snug"
                style={{ color: cell.alert ? 'var(--danger-ink)' : cell.positive ? 'var(--ok-ink)' : 'var(--ink-secondary)' }}
              >
                {cell.alert && <HardwareLed tone="danger" size="xs" />}
                {!cell.alert && cell.positive && <HardwareLed tone="ok" size="xs" />}
                <span>{cell.sub}</span>
              </div>
            </div>
          </Tag>
        );
      })}
    </section>
  );
});
