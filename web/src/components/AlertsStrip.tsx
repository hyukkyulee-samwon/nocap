import type { DashboardSummary } from '../types';
import { TEXT, type Lang } from '../i18n';
import { formatMoney, formatTokens } from '../utils';

interface Props {
  summary: DashboardSummary;
  lang: Lang;
}

export function AlertsStrip({ summary, lang }: Props) {
  const t = TEXT[lang];
  const costParts: string[] = [];
  if (summary.monthly_cost_krw > 0) costParts.push(formatMoney(summary.monthly_cost_krw, 'KRW'));
  if (summary.monthly_cost_usd > 0) costParts.push(formatMoney(summary.monthly_cost_usd, 'USD'));
  const costText = costParts.length > 0 ? costParts.join(' + ') : '—';

  const hasBankedTokens = summary.total_banked_tokens > 0;

  const items = [
    {
      label: t.totalAvailable,
      value:
        summary.total_available_tokens > 0 ? `~${formatTokens(summary.total_available_tokens)}` : '—',
      unit: summary.total_available_tokens > 0 ? 'tok' : '',
      sub: hasBankedTokens
        ? lang === 'ko'
          ? `현재 ~${formatTokens(summary.total_remaining_tokens)} + 리셋권 ~${formatTokens(summary.total_banked_tokens)} (≈ $${Math.round(summary.total_available_value_usd)})`
          : `Now ~${formatTokens(summary.total_remaining_tokens)} + Resets ~${formatTokens(summary.total_banked_tokens)} (≈ $${Math.round(summary.total_available_value_usd)})`
        : summary.total_remaining_weekly_value_usd > 0
          ? `≈ $${Math.round(summary.total_remaining_weekly_value_usd)}/wk`
          : `${summary.total_accounts}`,
      alert: false,
    },
    {
      label: t.bankedResets,
      value: `${summary.total_banked_resets}`,
      unit: lang === 'ko' ? '개' : '',
      sub:
        summary.expiring_banked_resets_72h > 0
          ? lang === 'ko'
            ? `72시간 내 만료 ${summary.expiring_banked_resets_72h}개`
            : `${summary.expiring_banked_resets_72h} expiring <72h`
          : summary.expiring_banked_resets_7d > 0
            ? lang === 'ko'
              ? `7일 내 만료 ${summary.expiring_banked_resets_7d}개`
              : `${summary.expiring_banked_resets_7d} expiring <7d`
            : lang === 'ko'
              ? `연동 계정 ${summary.total_accounts}개`
              : `${summary.total_accounts} accounts`,
      alert: summary.expiring_banked_resets_72h > 0 || summary.expiring_banked_resets_7d > 0,
    },
    {
      label: t.renewals7d,
      value: `${summary.upcoming_renewals_7d}`,
      unit: lang === 'ko' ? '건' : '',
      sub:
        summary.upcoming_renewals_7d > 0
          ? lang === 'ko'
            ? '결제 전 잔여량 확인'
            : 'Check unused quota'
          : lang === 'ko'
            ? '예정된 임박 결제 없음'
            : 'No imminent renewals',
      alert: summary.upcoming_renewals_7d > 0,
    },
    {
      label: t.monthlyCost,
      value: costText,
      unit: '',
      sub: lang === 'ko' ? '플랜 티어 기준 자동 합산' : 'Auto-summed from tiers',
      alert: false,
    },
  ];

  return (
    <section
      className="grid grid-cols-2 divide-y sm:grid-cols-4 sm:divide-x sm:divide-y-0 rounded-xl border"
      style={{
        backgroundColor: 'var(--surface)',
        borderColor: 'var(--border)',
      }}
    >
      {items.map((item) => (
        <div key={item.label} className="px-4 py-3.5" style={{ borderColor: 'var(--border)' }}>
          <div className="text-[11px] font-medium" style={{ color: 'var(--ink-muted)' }}>
            {item.label}
          </div>
          <div className="mt-1 flex items-baseline gap-1">
            <span className="font-mono-num text-xl font-semibold tracking-tight">{item.value}</span>
            {item.unit && (
              <span className="text-xs" style={{ color: 'var(--ink-muted)' }}>
                {item.unit}
              </span>
            )}
          </div>
          {item.sub && (
            <div
              className="mt-0.5 text-[11px] font-medium"
              style={{ color: item.alert ? '#dc2626' : 'var(--ink-muted)' }}
            >
              {item.sub}
            </div>
          )}
        </div>
      ))}
    </section>
  );
}
