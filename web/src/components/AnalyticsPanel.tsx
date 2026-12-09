import { memo, useState } from 'react';
import { BarChart3, ChevronDown, ChevronUp, Database, Download, Flame, Zap } from 'lucide-react';
import { api } from '../api';
import type { AccountEfficiencyRow, AnalyticsRange, ProviderSpendRow, UsageAnalytics } from '../types';
import type { Lang } from '../i18n';
import { formatCalendarDate, formatTokens, maskIdentity, providerMeta } from '../utils';

interface Props {
  analytics: UsageAnalytics | null;
  range: AnalyticsRange;
  onChangeRange: (range: AnalyticsRange) => void;
  onToast?: (msg: string) => void;
  lang: Lang;
  privacy: boolean;
}

type Tab = 'accounts' | 'providers' | 'models' | 'projects';
type Sort = 'utilization' | 'idle' | 'spend' | 'api';

const RANGE_OPTIONS: { id: AnalyticsRange; ko: string; en: string }[] = [
  { id: '30d', ko: '30일', en: '30d' },
  { id: '90d', ko: '90일', en: '90d' },
  { id: '365d', ko: '1년', en: '1y' },
  { id: 'all', ko: '전체', en: 'All' },
];

function shortProviderName(provider: string): string {
  if (provider === 'codex') return 'Codex';
  if (provider === 'claude') return 'Claude';
  return 'Antigravity';
}

const usd = (amount: number) => `$${Math.round(amount).toLocaleString()}`;
const cardClass = 'min-w-0 rounded-xl border border-[var(--border)] bg-[var(--surface)] px-3 py-3 text-xs';
const badgeClass = 'inline-flex items-center rounded-full px-2 py-0.5 font-mono-num text-[11px] font-semibold';

const tones = {
  ok: { backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' },
  warn: { backgroundColor: 'var(--warn-bg)', color: 'var(--warn-ink)' },
  danger: { backgroundColor: 'var(--danger-bg)', color: 'var(--danger-ink)' },
  muted: { backgroundColor: 'var(--surface-subtle)', color: 'var(--ink-muted)' },
};

function utilizationStatus(util: number | null | undefined) {
  if (util == null) return 'measuring';
  if (util >= 100) return 'over_utilized';
  if (util >= 80) return 'well_used';
  if (util >= 50) return 'moderate';
  return 'under_used';
}

function efficiency(row: Pick<ProviderSpendRow, 'utilization_pct' | 'status'>, ko: boolean) {
  const isMeasuring = row.status === 'measuring';
  const util = isMeasuring ? null : row.utilization_pct;
  const barPct = row.utilization_pct ?? null;
  const statuses = {
    over_utilized: [ko ? '🔥 본전 초과' : '🔥 Above quota', tones.ok],
    well_used: [ko ? '잘 썼어요' : 'Well used', tones.ok],
    moderate: [ko ? '적정' : 'Moderate', tones.warn],
    under_used: [ko ? '놀고 있음' : 'Underused', tones.danger],
    measuring: [ko ? '측정 중' : 'Measuring', tones.muted],
  } as const;
  const fallback = utilizationStatus(util);
  const status = util != null && row.status && Object.hasOwn(statuses, row.status)
    ? row.status as keyof typeof statuses
    : fallback;
  const [label, style] = statuses[status];
  const badgeLabel = util != null
    ? `${label} ${Math.round(util)}%`
    : isMeasuring && barPct != null
      ? `${label} (${ko ? '현재' : 'so far'} ${Math.round(barPct)}%)`
      : label;
  return { util, barPct, style, label: badgeLabel };
}

function bestUsed(row: Pick<ProviderSpendRow, 'utilization_pct' | 'status'>) {
  return row.status === 'measuring' ? -1 : row.utilization_pct ?? -1;
}

function apiReference(amount: number, multiplier: number | null, ko: boolean) {
  const ratio = multiplier == null ? '' : ` (${multiplier.toFixed(1)}×)`;
  return `${ko ? 'API 환산' : 'API equivalent'} ~${usd(amount)}${ratio}`;
}

function ReportSelector<T extends string>({ label, options, value, onChange }: {
  label: string;
  options: { id: T; label: string }[];
  value: T;
  onChange: (id: T) => void;
}) {
  return (
    <div role="group" aria-label={label} className="inline-flex flex-wrap gap-0.5 rounded-lg border border-[var(--border)] bg-[var(--surface-subtle)] p-0.5 text-[11px]">
      {options.map((option) => (
        <button
          type="button"
          key={option.id}
          aria-pressed={value === option.id}
          onClick={() => onChange(option.id)}
          className="cursor-pointer rounded-md px-2 py-1 font-medium text-[var(--ink-muted)] transition aria-pressed:bg-[var(--surface)] aria-pressed:text-[var(--ink)] aria-pressed:shadow-sm"
        >
          {option.label}
        </button>
      ))}
    </div>
  );
}

function UtilizationBar({ value, color }: { value: number | null | undefined; color: string }) {
  return (
    <div
      aria-hidden="true"
      className="mt-2.5 h-1.5 overflow-hidden rounded-full"
      style={{ backgroundColor: `color-mix(in srgb, ${color} 14%, var(--surface-subtle))` }}
    >
      <div className="h-full rounded-full" style={{ width: `${Math.max(0, Math.min(100, value ?? 0))}%`, backgroundColor: color }} />
    </div>
  );
}

function AccountCard({ acc, ko, privacy }: { acc: AccountEfficiencyRow; ko: boolean; privacy: boolean }) {
  const { util, barPct, label, style } = efficiency(acc, ko);
  const tierChip = acc.tier_label.includes('$')
    ? acc.tier_label
    : `${acc.tier_label} · ${usd(acc.monthly_subscription_usd)}`;
  return (
    <article className={cardClass}>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex min-w-0 flex-wrap items-center gap-1.5">
          <span title={acc.provider_name} className="h-2 w-2 shrink-0 rounded-full" style={{ backgroundColor: providerMeta(acc.provider).dotColor }} />
          <strong className="break-all">{maskIdentity(acc.label, privacy)}</strong>
          <span className="rounded-md bg-[var(--surface-subtle)] px-1.5 py-0.5 text-[10.5px] text-[var(--ink-secondary)]">
            {tierChip}
          </span>
          <span className={badgeClass} style={style}>{label}</span>
        </div>
        {util != null && acc.idle_usd >= 5 ? (
          <strong className={acc.status === 'under_used' ? 'text-[var(--danger-ink)]' : 'text-[var(--warn-ink)]'}>
            {ko ? `남김 약 ${usd(acc.idle_usd)}` : `~${usd(acc.idle_usd)} idle`}
          </strong>
        ) : util != null && util >= 100 && acc.period_subscription_usd > 0 ? (
          <strong className="text-[var(--ok-ink)]">{ko ? '본전 100% 회수' : '100% recovered'}</strong>
        ) : null}
      </div>
      <UtilizationBar value={barPct} color={providerMeta(acc.provider).dotColor} />
      <div className="mt-2 flex flex-wrap items-center gap-x-1.5 gap-y-1 text-[11px] text-[var(--ink-secondary)]">
        <span>{ko ? `구독 ${usd(acc.period_subscription_usd)}` : `${usd(acc.period_subscription_usd)} subscription`}
          {util != null
            ? (ko ? ` 중 ${usd(acc.utilized_usd)} 활용` : ` · ${usd(acc.utilized_usd)} used`)
            : (ko ? ` · 데이터 누적 중 (${acc.tracked_days}일)` : ` · collecting (${acc.tracked_days}d)`)}
        </span>
        <span>· {ko ? `활성 ${acc.active_days}/${acc.tracked_days}일` : `Active ${acc.active_days}/${acc.tracked_days} days`}</span>
        <span>· {ko ? `100% 풀소진 ${acc.full_burn_weeks}주` : `Full quota used in ${acc.full_burn_weeks} wk`}</span>
        {acc.is_estimated && <span className="rounded bg-[var(--surface-subtle)] px-1.5 text-[var(--ink-muted)]">{ko ? '추정' : 'Estimated'}</span>}
      </div>
      {acc.status === 'under_used' && acc.tracked_days >= 5 && (
        <p className="mt-2 text-[11px] text-[var(--ink-secondary)]">
          {ko ? '→ 할당량 절반 미만 사용 중 — Cook Order 우선 사용 또는 플랜 점검을 권장합니다.' : '→ Less than half the quota used. Prioritize this account in Cook Order or review its plan.'}
        </p>
      )}
    </article>
  );
}

function ServiceCard({ row, ko }: { row: ProviderSpendRow; ko: boolean }) {
  const { util, label, style } = efficiency(row, ko);
  const localTokens = row.local_tokens ?? Math.max(0, row.tokens - row.remote_tokens);
  return (
    <article className={cardClass}>
      <div className="flex flex-wrap items-center gap-1.5">
        <span className="h-2 w-2 rounded-full" style={{ backgroundColor: providerMeta(row.provider).dotColor }} />
        <strong>{row.provider_name}</strong>
        <span className={badgeClass} style={style}>{label}</span>
      </div>
      <UtilizationBar value={util} color={providerMeta(row.provider).dotColor} />
      <p className="mt-2 font-medium">
        {ko ? '구독 ' : 'Subscription '}{usd(row.period_subscription_usd ?? row.monthly_subscription_usd)}
        {util != null && row.utilized_usd != null && (ko ? ` 중 ${usd(row.utilized_usd)} 활용` : ` · ${usd(row.utilized_usd)} used`)}
        {util != null && row.idle_usd != null && (ko ? ` · ${usd(row.idle_usd)} 남김` : ` · ${usd(row.idle_usd)} idle`)}
      </p>
      <div className="mt-1 flex flex-wrap items-center gap-x-1.5 text-[11px] text-[var(--ink-secondary)]">
        <span>{row.sessions.toLocaleString()}{ko ? '회' : ' sessions'}</span>
        {row.sessions > 0 && <span>· {ko ? '평균' : 'Avg.'} {formatTokens(Math.round(localTokens / row.sessions))} tok/{ko ? '회' : 'session'}</span>}
        {row.active_days != null && <span>· {ko ? `활성 ${row.active_days}일` : `${row.active_days} active days`}</span>}
        {row.fast_tokens != null && <span>· Fast/Ultra {formatTokens(row.fast_tokens)} tok</span>}
      </div>
      <p className="mt-1 text-[10.5px] text-[var(--ink-muted)]">{apiReference(row.api_usd, row.roi_multiplier, ko)}</p>
    </article>
  );
}

export default memo(function AnalyticsPanel({ analytics, range, onChangeRange, onToast, lang, privacy }: Props) {
  const ko = lang === 'ko';
  const [expanded, setExpanded] = useState(true);
  const [selectedTab, setTab] = useState<Tab | null>(null);
  const [accountSort, setAccountSort] = useState<Sort>('utilization');
  const [serviceSort, setServiceSort] = useState<Sort>('utilization');
  const [exporting, setExporting] = useState<'csv' | 'json' | null>(null);

  const handleExport = async (format: 'csv' | 'json') => {
    setExporting(format);
    try {
      const res = await api.exportAnalyticsFile(range, format);
      onToast?.(
        ko
          ? `Downloads 폴더에 "${res.filename}" 저장 완료`
          : `Saved "${res.filename}" to Downloads`,
      );
    } catch (e) {
      onToast?.(e instanceof Error ? e.message : ko ? '내보내기 실패' : 'Export failed');
    } finally {
      setExporting(null);
    }
  };

  const accounts = analytics?.by_account ?? [];
  if (!analytics || (accounts.length === 0 && !analytics.by_provider.length &&
      analytics.overall_utilization_pct == null && analytics.total_tokens_30d === 0 && !analytics.archive_days)) {
    return null;
  }

  const periodSubUsd = analytics.period_subscription_usd ?? analytics.monthly_subscription_usd;
  const billedMonths = analytics.billed_months ?? 1.0;
  const chartBuckets =
    analytics.chart_buckets && analytics.chart_buckets.length > 0
      ? analytics.chart_buckets
      : analytics.daily_14d.map((d) => ({
          key: d.date,
          label: d.date.slice(5),
          tokens: d.tokens,
          api_usd: d.api_usd,
          granularity: 'day' as const,
        }));

  const maxBucketUsd = Math.max(...chartBuckets.map((b) => b.api_usd), 0.1);
  const maxProjUsd = Math.max(...analytics.top_projects.map((p) => p.api_usd), 0.1);
  const maxModelUsd = Math.max(...analytics.top_models.map((m) => m.api_usd), 0.1);
  const tab = selectedTab ?? (accounts.length ? 'accounts' : 'providers');
  const sort = tab === 'accounts' ? accountSort : serviceSort;
  const sortedAccounts = [...accounts].sort((a, b) => {
    if (accountSort === 'spend') return b.monthly_subscription_usd - a.monthly_subscription_usd;
    if (accountSort === 'idle') return b.idle_usd - a.idle_usd;
    return bestUsed(b) - bestUsed(a);
  });
  const sortedProviders = [...analytics.by_provider].sort((a, b) => {
    if (serviceSort === 'api') return b.api_usd - a.api_usd;
    if (serviceSort === 'idle') return (b.idle_usd ?? -1) - (a.idle_usd ?? -1);
    return bestUsed(b) - bestUsed(a);
  });
  const rangeLabel = RANGE_OPTIONS.find((r) => r.id === range)?.[ko ? 'ko' : 'en'];
  const overall = analytics.overall_utilization_pct;
  const measuringSubUsd = Math.max(
    0,
    Math.round(periodSubUsd - (analytics.total_utilized_usd ?? 0) - (analytics.total_idle_usd ?? 0)),
  );
  const overallTone = overall == null ? tones.muted : overall >= 80 ? tones.ok : overall >= 50 ? tones.warn : tones.danger;
  const months = billedMonths.toLocaleString(undefined, { maximumFractionDigits: 1 });
  const periodLabel = billedMonths === 1 ? (ko ? '월' : 'Monthly') : (ko ? `${months}개월 누적` : `${months} mo total`);
  const sortGuides = {
    utilization: ko
      ? '매주 지급되는 할당량(모델·Fast 가중치 반영) 중 실제로 알뜰하게 소진한 비율 — 짧은 작업 여러 번이나 API 정가 거품 없이 진짜 본전 여부를 보여줍니다'
      : 'The share of your weekly quota used, weighted for model and Fast usage. Session count and API list prices do not affect this ranking.',
    idle: ko
      ? `월 구독료 × 미사용 할당량 비율 — 가장 많은 돈이 놀고 있는 ${tab === 'accounts' ? '계정' : '서비스'}부터 맨 위에 표시합니다`
      : 'Subscription cost × unused quota share. The largest unused subscription amounts appear first.',
    spend: ko ? '월 구독료가 가장 큰 계정부터 표시합니다' : 'Accounts with the highest monthly subscription cost appear first.',
    api: ko
      ? '같은 토큰을 종량제 API로 냈을 때의 추정 정가 참고치 (Fast 2× · Ultrafast 3× · 272K 장문 · 캐시 할인 반영)'
      : 'Estimated pay-as-you-go price for the same tokens, including Fast 2×, Ultrafast 3×, 272K long context and cache discounts.',
  };

  return (
    <section className="bento-card overflow-hidden">
      <div className="p-4 sm:p-5">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="min-w-0 flex-1">
            <div className="flex flex-wrap items-center gap-2">
              <h2
                className="inline-flex items-center gap-1.5 text-sm font-bold tracking-tight"
                style={{ color: 'var(--ink)' }}
              >
                <BarChart3 className="h-3.5 w-3.5 opacity-75" />
                {ko ? `${rangeLabel} 구독 본전 & 사용 리포트` : `${rangeLabel} Subscription Value & Usage`}
              </h2>

              <ReportSelector
                label={ko ? '리포트 기간' : 'Report period'}
                value={range}
                onChange={onChangeRange}
                options={RANGE_OPTIONS.map((opt) => ({ id: opt.id, label: ko ? opt.ko : opt.en }))}
              />
            </div>

            <div className="mt-2.5 flex flex-wrap items-center gap-x-2 gap-y-1.5">
              <span className="rounded-full px-2.5 py-1 font-mono-num text-xs font-bold" style={overallTone}>
                {overall == null
                  ? (ko ? '구독 활용률 측정 중' : 'Measuring subscription utilization')
                  : `${ko ? '구독 활용률' : 'Subscription utilization'} ${Math.round(overall)}%`}
              </span>
              <span className="text-xs font-semibold text-[var(--ink)]">
                {periodLabel} {usd(periodSubUsd)}
                {overall != null && analytics.total_utilized_usd != null && (ko ? ` 중 ${usd(analytics.total_utilized_usd)} 알뜰 사용` : ` · ${usd(analytics.total_utilized_usd)} used`)}
                {overall != null && analytics.total_idle_usd != null && (ko ? ` · ${usd(analytics.total_idle_usd)} 남김` : ` · ${usd(analytics.total_idle_usd)} idle`)}
                {overall != null && measuringSubUsd > 0 && (ko ? ` · ${usd(measuringSubUsd)} 측정 중` : ` · ${usd(measuringSubUsd)} measuring`)}
              </span>
            </div>
            <div className="mt-1.5 flex flex-wrap items-center gap-x-2 gap-y-1 text-[10.5px] text-[var(--ink-muted)]">
              <span className="rounded-full bg-[var(--surface-subtle)] px-2 py-0.5">
                {ko ? '참고' : 'Reference'} · {apiReference(analytics.api_equivalent_usd_30d, analytics.roi_multiplier, ko)}
              </span>
              <span>{analytics.total_sessions_30d.toLocaleString()}{ko ? '회' : ' local sessions'} · {formatTokens(analytics.total_tokens_30d)} tok</span>
            </div>
          </div>

          <div className="flex items-center gap-3">
            {/* Adaptive Trend Sparkline (Daily for 30d, Weekly for 90d, Monthly for 1y / All) */}
            <div
              className="hidden items-end gap-0.5 sm:flex"
              style={{ height: 30 }}
              title={
                range === '30d'
                  ? ko
                    ? '최근 14일 일별 API 환산 추이'
                    : 'Last 14 days API-equivalent trend'
                  : range === '90d'
                    ? ko
                      ? '최근 13주 주별 API 환산 추이'
                      : 'Last 13 weeks API-equivalent trend'
                    : ko
                      ? '월별 API 환산 추이 (로컬 영구 아카이브)'
                      : 'Monthly API-equivalent trend (permanent archive)'
              }
            >
              {chartBuckets.map((b, i) => {
                const h = b.api_usd > 0 ? Math.max(14, Math.round((b.api_usd / maxBucketUsd) * 100)) : 8;
                const isLatest = i === chartBuckets.length - 1;
                const tipDate =
                  b.granularity === 'day' ? formatCalendarDate(b.key, lang) : b.label;
                return (
                  <div
                    key={b.key}
                    title={`${tipDate}: ~${formatTokens(b.tokens)} tok (≈ $${Math.round(b.api_usd).toLocaleString()})`}
                    className="w-1.5 rounded-t-xs transition-all"
                    style={{
                      height: `${h}%`,
                      backgroundColor:
                        b.api_usd === 0
                          ? 'var(--border)'
                          : isLatest
                            ? 'var(--ok-ink)'
                            : 'var(--ink-secondary)',
                      opacity: b.api_usd === 0 ? 0.5 : isLatest ? 1 : 0.65,
                    }}
                  />
                );
              })}
            </div>

            <button
              type="button"
              onClick={() => setExpanded((v) => !v)}
              className="rounded-lg border p-1.5 transition hover:opacity-80 cursor-pointer"
              style={{
                backgroundColor: 'var(--surface-subtle)',
                borderColor: 'var(--border)',
                color: 'var(--ink-secondary)',
              }}
              aria-expanded={expanded}
              aria-label={expanded ? (ko ? '리포트 접기' : 'Collapse analytics') : (ko ? '리포트 펼치기' : 'Expand analytics')}
            >
              {expanded ? <ChevronUp className="h-3.5 w-3.5" /> : <ChevronDown className="h-3.5 w-3.5" />}
            </button>
          </div>
        </div>

        {expanded && (
          <div className="mt-4">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <ReportSelector<Tab>
                label={ko ? '분석 기준' : 'Breakdown'}
                value={tab}
                onChange={setTab}
                options={[
                  { id: 'accounts', label: ko ? '계정별 본전' : 'By Account' },
                  { id: 'providers', label: ko ? '서비스별 요약' : 'By Service' },
                  { id: 'models', label: ko ? '모델별 (Fast 반영)' : 'By Model' },
                  { id: 'projects', label: ko ? '프로젝트별' : 'By Project' },
                ]}
              />
              {(tab === 'accounts' || tab === 'providers') && (
                <ReportSelector<Sort>
                  label={ko ? '정렬' : 'Sort by'}
                  value={sort}
                  onChange={tab === 'accounts' ? setAccountSort : setServiceSort}
                  options={[
                    { id: 'utilization', label: ko ? '잘 쓴 순' : 'Best Used' },
                    { id: 'idle', label: ko ? '남긴 돈 큰 순' : 'Most Idle $' },
                    tab === 'accounts'
                      ? { id: 'spend', label: ko ? '구독료 큰 순' : 'By Spend' }
                      : { id: 'api', label: ko ? 'API 환산순' : 'API Value' },
                  ]}
                />
              )}
            </div>

            {(tab === 'accounts' || tab === 'providers') && (
              <p
                className="mt-2 rounded-lg px-2.5 py-1.5 text-[11px] leading-snug"
                style={{ backgroundColor: 'var(--surface-subtle)', color: 'var(--ink-secondary)' }}
              >
                💡 {sortGuides[sort]}
              </p>
            )}

            {/* Breakdown Cards */}
            <div className="mt-3 grid grid-cols-1 gap-2 sm:grid-cols-2">
              {tab === 'accounts' && sortedAccounts.map((acc) => (
                <AccountCard key={acc.account_id} acc={acc} ko={ko} privacy={privacy} />
              ))}
              {tab === 'accounts' && accounts.length === 0 && (
                <p className="col-span-full py-2 text-xs text-[var(--ink-muted)]">
                  {ko ? '이 기간에 계정별 할당량 기록이 없습니다.' : 'No account quota history for this period.'}
                </p>
              )}
              {tab === 'providers' && sortedProviders.map((row) => (
                <ServiceCard key={row.provider} row={row} ko={ko} />
              ))}

              {tab === 'models' &&
                analytics.top_models.map((m) => {
                  const meta = providerMeta(m.provider);
                  const pct = Math.max(4, Math.round((m.api_usd / maxModelUsd) * 100));
                  const isUltra = m.speed_tier?.toLowerCase().includes('ultra');
                  const isFast = !isUltra && m.speed_tier?.toLowerCase().includes('fast');
                  const perM = m.tokens > 0 ? m.api_usd / (m.tokens / 1_000_000) : null;
                  return (
                    <div
                      key={`${m.provider}-${m.model}-${m.speed_tier ?? 'std'}`}
                      className="rounded-xl border px-3 py-2"
                      style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
                    >
                      <div className="flex items-center justify-between gap-2 text-xs">
                        <div className="flex min-w-0 items-center gap-1.5">
                          <span
                            className="h-1.5 w-1.5 shrink-0 rounded-full"
                            style={{ backgroundColor: meta.dotColor }}
                          />
                          <span className="truncate font-mono-num font-semibold">{m.model}</span>
                          {m.speed_tier && (
                            <span
                              className="inline-flex shrink-0 items-center gap-0.5 rounded-full px-1.5 py-0.5 font-mono-num text-[9.5px] font-bold"
                              style={
                                isUltra
                                  ? { backgroundColor: 'var(--danger-bg)', color: 'var(--danger-ink)' }
                                  : isFast
                                    ? { backgroundColor: 'var(--warn-bg)', color: 'var(--warn-ink)' }
                                    : { backgroundColor: 'var(--surface)', color: 'var(--ink-muted)' }
                              }
                            >
                              {isUltra ? (
                                <Flame className="h-2.5 w-2.5" />
                              ) : isFast ? (
                                <Zap className="h-2.5 w-2.5" />
                              ) : null}
                              {m.speed_tier}
                            </span>
                          )}
                        </div>
                        <span className="shrink-0 font-mono-num text-[11px] font-bold">
                          ~${m.api_usd >= 10 ? Math.round(m.api_usd).toLocaleString() : m.api_usd.toFixed(1)}
                        </span>
                      </div>
                      <div className="mt-1.5 flex items-center gap-2">
                        <div
                          className="h-1.5 flex-1 overflow-hidden rounded-full"
                          style={{ backgroundColor: 'var(--border)' }}
                        >
                          <div
                            className="h-full rounded-full"
                            style={{ width: `${pct}%`, backgroundColor: meta.dotColor }}
                          />
                        </div>
                        <span className="shrink-0 font-mono-num text-[10px]" style={{ color: 'var(--ink-muted)' }}>
                          {formatTokens(m.tokens)} tok
                          {perM !== null && Number.isFinite(perM) ? ` · $${perM.toFixed(2)}/M` : ''}
                        </span>
                      </div>
                    </div>
                  );
                })}

              {tab === 'projects' &&
                analytics.top_projects.map((p, idx) => {
                  const meta = providerMeta(p.provider);
                  const pct = Math.max(4, Math.round((p.api_usd / maxProjUsd) * 100));
                  return (
                    <div
                      key={`${p.provider}-${p.project}`}
                      className="rounded-xl border px-3 py-2"
                      style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
                    >
                      <div className="flex items-center justify-between gap-2 text-xs">
                        <div className="flex min-w-0 items-center gap-1.5">
                          <span
                            className="h-1.5 w-1.5 shrink-0 rounded-full"
                            style={{ backgroundColor: meta.dotColor }}
                          />
                          <span className="truncate font-semibold">
                            {privacy ? `project-${idx + 1}` : p.project}
                          </span>
                          <span
                            className="shrink-0 rounded px-1 py-0.5 text-[9.5px] font-medium"
                            style={{ backgroundColor: 'var(--surface)', color: 'var(--ink-muted)' }}
                          >
                            {shortProviderName(p.provider)}
                          </span>
                        </div>
                        <span className="shrink-0 font-mono-num text-[11px] font-bold">
                          ~${p.api_usd >= 10 ? Math.round(p.api_usd).toLocaleString() : p.api_usd.toFixed(1)}
                        </span>
                      </div>
                      <div className="mt-1.5 flex items-center gap-2">
                        <div
                          className="h-1.5 flex-1 overflow-hidden rounded-full"
                          style={{ backgroundColor: 'var(--border)' }}
                        >
                          <div
                            className="h-full rounded-full"
                            style={{ width: `${pct}%`, backgroundColor: meta.dotColor }}
                          />
                        </div>
                        <span className="shrink-0 font-mono-num text-[10px]" style={{ color: 'var(--ink-muted)' }}>
                          {formatTokens(p.tokens)} · {p.sessions}
                          {ko ? '회' : ' tasks'}
                        </span>
                      </div>
                    </div>
                  );
                })}
            </div>

            {/* Permanent Local Archive Status + CSV/JSON Export Strip */}
            <div
              className="mt-3 flex flex-wrap items-center justify-between gap-2 border-t pt-2.5 text-[10.5px]"
              style={{ borderColor: 'var(--border)', color: 'var(--ink-muted)' }}
            >
              <span className="inline-flex items-center gap-1.5">
                <Database className="h-3 w-3 opacity-75" />
                {analytics.archive_since
                  ? ko
                    ? `로컬 영구 보관 중 (history.json · ${analytics.archive_since}부터 ${analytics.archive_days ?? 0}일 누적 · 원본 로그 삭제 후에도 유지)`
                    : `Archived locally (history.json · ${analytics.archive_days ?? 0}d since ${analytics.archive_since} · persists after log rotation)`
                  : ko
                    ? '로컬 영구 보관 활성 (history.json)'
                    : 'Permanent local archive active (history.json)'}
              </span>
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  disabled={exporting !== null}
                  onClick={() => handleExport('csv')}
                  className="inline-flex items-center gap-1 rounded-md border px-2 py-0.5 font-medium transition hover:opacity-80 cursor-pointer disabled:opacity-45"
                  style={{
                    backgroundColor: 'var(--surface)',
                    borderColor: 'var(--border)',
                    color: 'var(--ink-secondary)',
                  }}
                >
                  <Download className="h-2.5 w-2.5" />
                  {exporting === 'csv' ? '...' : 'CSV'}
                </button>
                <button
                  type="button"
                  disabled={exporting !== null}
                  onClick={() => handleExport('json')}
                  className="inline-flex items-center gap-1 rounded-md border px-2 py-0.5 font-medium transition hover:opacity-80 cursor-pointer disabled:opacity-45"
                  style={{
                    backgroundColor: 'var(--surface)',
                    borderColor: 'var(--border)',
                    color: 'var(--ink-secondary)',
                  }}
                >
                  <Download className="h-2.5 w-2.5" />
                  {exporting === 'json' ? '...' : 'JSON'}
                </button>
              </div>
            </div>
          </div>
        )}
      </div>
    </section>
  );
});
