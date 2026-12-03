import { memo } from 'react';
import type { DashboardSummary } from '../types';
import { TEXT, type Lang } from '../i18n';
import { formatMoney, formatTokens } from '../utils';

interface Props {
  summary: DashboardSummary;
  lang: Lang;
}

export const AlertsStrip = memo(function AlertsStrip({ summary, lang }: Props) {
  const t = TEXT[lang];
  const costParts: string[] = [];
  if (summary.monthly_cost_krw > 0) costParts.push(formatMoney(summary.monthly_cost_krw, 'KRW'));
  if (summary.monthly_cost_usd > 0) costParts.push(formatMoney(summary.monthly_cost_usd, 'USD'));
  const costText = costParts.length > 0 ? costParts.join(' + ') : '—';

  const expiringUrgent =
    summary.expiring_banked_resets_72h > 0 || summary.expiring_banked_resets_7d > 0;

  const cells = [
    {
      label: t.totalAvailable,
      value:
        summary.total_available_tokens > 0 ? `~${formatTokens(summary.total_available_tokens)}` : '—',
      unit: summary.total_available_tokens > 0 ? 'tok' : '',
      sub:
        summary.total_available_value_usd > 0
          ? `≈ $${Math.round(summary.total_available_value_usd)} ${lang === 'ko' ? '가치' : 'total value'}`
          : `${summary.total_accounts} ${lang === 'ko' ? '계정' : 'accounts'}`,
      alert: false,
    },
    {
      label: t.bankedResets,
      value: `${summary.total_banked_resets}`,
      unit: lang === 'ko' ? '개' : '',
      sub:
        summary.expiring_banked_resets_72h > 0
          ? lang === 'ko'
            ? `72h 내 만료 ${summary.expiring_banked_resets_72h}개`
            : `${summary.expiring_banked_resets_72h} expiring <72h`
          : summary.expiring_banked_resets_7d > 0
            ? lang === 'ko'
              ? `7일 내 만료 ${summary.expiring_banked_resets_7d}개`
              : `${summary.expiring_banked_resets_7d} expiring <7d`
            : lang === 'ko'
              ? '임박 만료 없음'
              : 'None expiring soon',
      alert: expiringUrgent,
    },
    {
      label: t.monthlyCost,
      value: costText,
      unit: '',
      sub:
        lang === 'ko'
          ? `활성 플랜 ${summary.total_accounts}개`
          : `${summary.total_accounts} active plans`,
      alert: false,
    },
    {
      label: t.renewals7d,
      value: `${summary.upcoming_renewals_7d}`,
      unit: lang === 'ko' ? '건' : '',
      sub:
        summary.upcoming_renewals_7d > 0
          ? lang === 'ko'
            ? '결제 전 잔여 확인'
            : 'Check unused quota'
          : lang === 'ko'
            ? '예정된 결제 없음'
            : 'All clear',
      alert: summary.upcoming_renewals_7d > 0,
    },
  ];

  return (
    <section className="bento-card grid h-full grid-cols-2 overflow-hidden">
      {cells.map((cell, idx) => (
        <div
          key={cell.label}
          className="flex flex-col justify-between p-4 sm:p-5"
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
              style={{ color: cell.alert ? 'var(--danger-ink)' : 'var(--ink-secondary)' }}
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
        </div>
      ))}
    </section>
  );
});
