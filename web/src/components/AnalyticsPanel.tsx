import { memo, useMemo, useState, type ReactNode } from 'react';
import { BarChart3, Brain, ChevronDown, ChevronUp, Database, Download, Flame, Info, Loader2, Sparkles, Zap } from 'lucide-react';
import { api } from '../api';
import type { AccountEfficiencyRow, AnalyticsRange, ProviderKind, ProviderSpendRow, UsageAnalytics } from '../types';
import { tr, type Lang } from '../i18n';
import { formatCalendarDate, formatTokens, maskIdentity, providerMeta } from '../utils';
import { reportRange } from './AlertsStrip';
import { CollapsedSpectrumStrip, HardwareLed, HorizontalVuBar, LedMeter, SpectrumBarChart, ToneChip, SegmentedControl, type SpectrumBucket } from './InstrumentPrimitives';

interface Props {
  analytics: UsageAnalytics | null;
  range: AnalyticsRange;
  onChangeRange: (range: AnalyticsRange) => void;
  onOpenRecap?: () => void;
  onOpenVault?: () => void;
  onToast?: (msg: string) => void;
  lang: Lang;
  privacy: boolean;
}

type Tab = 'accounts' | 'providers' | 'models' | 'projects';
type Sort = 'utilization' | 'idle' | 'spend' | 'api';

const RANGE_OPTIONS: { id: AnalyticsRange; ko: string; en: string }[] = [
  { id: '30d', ko: '30일', en: '30d' }, { id: '90d', ko: '90일', en: '90d' },
  { id: '365d', ko: '1년', en: '1y' }, { id: 'all', ko: '전체', en: 'All' },
];
const usd = (n: number) => {
  if (n === 0) return '$0';
  if (n > 0 && n < 0.01) return '<$0.01';
  return `$${Math.abs(n) < 10 ? n.toFixed(2) : Math.round(n).toLocaleString('en-US')}`;
};
const approxUsd = (n: number) => `~${usd(n)}`;
const cardCls = 'min-w-0 rounded-[8px] border border-[var(--border)] bg-[var(--surface)] px-3.5 py-3 text-xs';
type ToneId = 'ok' | 'warn' | 'danger' | 'muted';

const bestUsed = (r: Pick<ProviderSpendRow, 'utilization_pct' | 'status'>) => (r.status === 'measuring' ? -1 : r.utilization_pct ?? -1);
const apiRef = (amt: number, mult: number | null, ko: boolean) =>
  `${ko ? 'API 환산' : 'API equivalent'} ~${usd(amt)}${mult == null ? '' : ` (${mult.toFixed(1)}×)`}`;

function efficiency(row: Pick<ProviderSpendRow, 'utilization_pct' | 'status'>, ko: boolean) {
  const measuring = row.status === 'measuring';
  const util = measuring ? null : row.utilization_pct;
  const barPct = row.utilization_pct ?? null;
  const map: Record<string, readonly [string, ToneId]> = {
    over_utilized: [ko ? '본전 초과' : 'Above quota', 'ok'],
    well_used: [ko ? '잘 썼어요' : 'Well used', 'ok'],
    moderate: [ko ? '적정' : 'Moderate', 'warn'],
    under_used: [ko ? '놀고 있음' : 'Underused', 'danger'],
    measuring: [ko ? '측정 중' : 'Measuring', 'muted'],
  };
  const fallback = util == null ? 'measuring' : util >= 100 ? 'over_utilized' : util >= 80 ? 'well_used' : util >= 50 ? 'moderate' : 'under_used';
  const status = util != null && row.status && Object.hasOwn(map, row.status) ? row.status : fallback;
  const [base, tone] = map[status];
  const label = util != null ? `${base} ${Math.round(util)}%`
    : measuring && barPct != null ? `${base} (${ko ? '현재' : 'so far'} ${Math.round(barPct)}%)` : base;
  return { util, barPct, tone, label };
}

function MetricBarRow({ provider, title, badge, amount, pct, detail, monoTitle }: {
  provider: ProviderKind; title: string; badge?: ReactNode; amount: string; pct: number; detail: string; monoTitle?: boolean;
}) {
  return (
    <div className="te-well px-3 py-2.5">
      <div className="flex items-center justify-between gap-2 text-xs">
        <div className="flex min-w-0 items-center gap-1.5">
          <HardwareLed tone="custom" color={providerMeta(provider).dotColor} size="xs" />
          <span className={`truncate font-semibold ${monoTitle ? 'font-mono-num' : ''}`}>{title}</span>
          {badge}
        </div>
        <span className="shrink-0 font-mono-num text-[11px] font-bold text-[var(--ink)]">{amount}</span>
      </div>
      <div className="mt-2 flex items-center gap-2.5">
        <div className="flex-1"><HorizontalVuBar pct={pct} provider={provider} height="sm" /></div>
        <span className="shrink-0 font-mono-num text-[11px] text-[var(--ink-muted)]">{detail}</span>
      </div>
    </div>
  );
}

export function fullBurnWeeksLabel(weeks: number, ko: boolean) {
  return ko ? `95% 이상 사용 ${weeks}주` : `95%+ used in ${weeks} wk`;
}

export function localSessionCount(count: number, lang: Lang) {
  return count.toLocaleString() + tr(lang)('회', count === 1 ? ' local session' : ' local sessions');
}

const AccountRow = memo(function AccountRow({ acc, ko, privacy }: { acc: AccountEfficiencyRow; ko: boolean; privacy: boolean }) {
  const { util, barPct, label, tone } = efficiency(acc, ko);
  const dot = providerMeta(acc.provider).dotColor;
  const tierChip = acc.tier_label.includes('$') ? acc.tier_label : `${acc.tier_label} · ${usd(acc.monthly_subscription_usd)}`;
  return (
    <article className={cardCls}>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex min-w-0 flex-wrap items-center gap-1.5">
          <span title={acc.provider_name} className="h-2 w-2 shrink-0 rounded-full" style={{ backgroundColor: dot }} />
          <strong className="break-all">{maskIdentity(acc.label, privacy)}</strong>
          <span className="rounded-md bg-[var(--surface-subtle)] px-1.5 py-0.5 text-[11px] text-[var(--ink-secondary)]">{tierChip}</span>
          <ToneChip tone={tone}>{label}</ToneChip>
        </div>
        {util != null && acc.idle_usd >= 5 ? (
          <strong className={acc.status === 'under_used' ? 'text-[var(--danger-ink)]' : 'text-[var(--warn-ink)]'}>
            {ko ? `남김 약 ${usd(acc.idle_usd)}` : `~${usd(acc.idle_usd)} idle`}
          </strong>
        ) : util != null && util >= 100 && acc.period_subscription_usd > 0 ? (
          <strong className="text-[var(--ok-ink)]">{ko ? '본전 100% 회수' : '100% recovered'}</strong>
        ) : null}
      </div>
      <LedMeter pct={barPct} provider={acc.provider} segments={18} height="sm" className="mt-1.5" />
      <div className="mt-2 flex flex-wrap items-center gap-x-1.5 gap-y-1 text-[11px] text-[var(--ink-secondary)]">
        <span>
          {ko ? `구독 ${usd(acc.period_subscription_usd)}` : `${usd(acc.period_subscription_usd)} subscription`}
          {util != null ? (ko ? ` 중 ${usd(acc.utilized_usd)} 활용` : ` · ${usd(acc.utilized_usd)} used`)
            : (ko ? ` · 데이터 누적 중 (${acc.tracked_days}일)` : ` · collecting (${acc.tracked_days}d)`)}
        </span>
        <span>· {ko ? `활성 ${acc.active_days}/${acc.tracked_days}일` : `Active ${acc.active_days}/${acc.tracked_days} days`}</span>
        <span>· {fullBurnWeeksLabel(acc.full_burn_weeks, ko)}</span>
        {acc.is_estimated && <span className="rounded bg-[var(--surface-subtle)] px-1.5 text-[var(--ink-muted)]">{ko ? '추정' : 'Estimated'}</span>}
      </div>
      {acc.status === 'under_used' && acc.tracked_days >= 5 && (
        <p className="mt-2 text-[11px] text-[var(--ink-secondary)]">
          {ko ? '→ 할당량 절반 미만 사용 중 — Cook Order 우선 사용 또는 플랜 점검을 권장합니다.' : '→ Less than half the quota used. Prioritize this account in Cook Order or review its plan.'}
        </p>
      )}
    </article>
  );
});

const ServiceRow = memo(function ServiceRow({ row, ko }: { row: ProviderSpendRow; ko: boolean }) {
  const { util, barPct, label, tone } = efficiency(row, ko);
  const dot = providerMeta(row.provider).dotColor;
  const localTokens = row.local_tokens ?? Math.max(0, row.tokens - row.remote_tokens);
  return (
    <article className={cardCls}>
      <div className="flex flex-wrap items-center gap-1.5">
        <span className="h-2 w-2 rounded-full" style={{ backgroundColor: dot }} />
        <strong>{row.provider_name}</strong>
        <ToneChip tone={tone}>{label}</ToneChip>
      </div>
      <LedMeter pct={barPct} provider={row.provider} segments={18} height="sm" className="mt-1.5" />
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
      <p className="mt-1 text-[11px] text-[var(--ink-muted)]">{apiRef(row.api_usd, row.roi_multiplier, ko)}</p>
    </article>
  );
});

export default memo(function AnalyticsPanel({ analytics, range: selectedRange, onChangeRange, onOpenRecap, onOpenVault, onToast, lang, privacy }: Props) {
  const t = tr(lang);
  const ko = lang === 'ko';
  const range = reportRange(analytics?.range);
  const busy = selectedRange !== range;
  const [expanded, setExpanded] = useState(true);
  const [selectedTab, setTab] = useState<Tab | null>(null);
  const [accountSort, setAccountSort] = useState<Sort>('utilization');
  const [serviceSort, setServiceSort] = useState<Sort>('utilization');
  const [exporting, setExporting] = useState<'csv' | 'json' | null>(null);

  const accounts = analytics?.by_account ?? [];
  const { chartBuckets, maxBucketUsd, avgBucketUsd, maxProjUsd, maxModelUsd } = useMemo(() => {
    const buckets = analytics?.chart_buckets?.length
      ? analytics.chart_buckets
      : (analytics?.daily_14d ?? []).map(d => ({ key: d.date, label: d.date.slice(5), tokens: d.tokens, api_usd: d.api_usd, granularity: 'day' as const }));
    const activeVals = buckets.filter(b => b.api_usd > 0).map(b => b.api_usd);
    const avg = activeVals.length > 0 ? activeVals.reduce((s, v) => s + v, 0) / activeVals.length : 0;
    return {
      chartBuckets: buckets,
      maxBucketUsd: Math.max(...buckets.map(b => b.api_usd), 0),
      avgBucketUsd: avg,
      maxProjUsd: Math.max(...(analytics?.top_projects ?? []).map(p => p.api_usd), 0),
      maxModelUsd: Math.max(...(analytics?.top_models ?? []).map(m => m.api_usd), 0),
    };
  }, [analytics]);

  const spectrumBuckets = useMemo<SpectrumBucket[]>(() => chartBuckets.map(b => ({
    key: b.key,
    axisLabel: b.granularity === 'day' ? b.key.slice(5) : b.label,
    fullLabel: b.granularity === 'day' ? formatCalendarDate(b.key, lang) : b.label,
    value: b.api_usd,
    valueText: b.api_usd > 0 ? `≈ ${usd(b.api_usd)}` : '$0',
    subText: b.tokens > 0 ? `~${formatTokens(b.tokens)} tok` : undefined,
  })), [chartBuckets, lang]);

  const sortedAccounts = useMemo(() => [...accounts].sort((a, b) =>
    accountSort === 'spend' ? b.monthly_subscription_usd - a.monthly_subscription_usd
      : accountSort === 'idle' ? b.idle_usd - a.idle_usd : bestUsed(b) - bestUsed(a),
  ), [accounts, accountSort]);

  const sortedProviders = useMemo(() => [...(analytics?.by_provider ?? [])].sort((a, b) =>
    serviceSort === 'api' ? b.api_usd - a.api_usd
      : serviceSort === 'idle' ? (b.idle_usd ?? -1) - (a.idle_usd ?? -1) : bestUsed(b) - bestUsed(a),
  ), [analytics?.by_provider, serviceSort]);

  const handleExport = async (format: 'csv' | 'json') => {
    setExporting(format);
    try {
      const res = await api.exportAnalyticsFile(range, format);
      onToast?.(t(`Downloads 폴더에 "${res.filename}" 저장 완료`, `Saved "${res.filename}" to Downloads`));
    } catch (e) {
      onToast?.(e instanceof Error ? e.message : t('내보내기 실패', 'Export failed'));
    } finally { setExporting(null); }
  };

  if (!analytics || (accounts.length === 0 && !analytics.by_provider.length &&
    analytics.overall_utilization_pct == null && analytics.total_tokens_30d === 0 && !analytics.archive_days)) {
    return null;
  }

  const periodSubUsd = analytics.period_subscription_usd ?? analytics.monthly_subscription_usd;
  const billedMonths = analytics.billed_months ?? 1;
  const tab = selectedTab ?? (accounts.length ? 'accounts' : 'providers');
  const sort = tab === 'accounts' ? accountSort : serviceSort;
  const rangeLabel = RANGE_OPTIONS.find(r => r.id === range)?.[ko ? 'ko' : 'en'];
  const overall = analytics.overall_utilization_pct;
  const measuringSubUsd = Math.max(0, periodSubUsd - (analytics.total_utilized_usd ?? 0) - (analytics.total_idle_usd ?? 0));
  const overallTone: ToneId = overall == null ? 'muted' : overall >= 80 ? 'ok' : overall >= 50 ? 'warn' : 'danger';
  const months = billedMonths.toLocaleString(undefined, { maximumFractionDigits: 1 });
  const periodLabel = billedMonths === 1 ? t('월', 'Monthly') : t(`${months}개월 누적`, `${months} mo total`);
  const sortGuides: Record<Sort, string> = {
    utilization: t('매주 지급되는 할당량(모델·Fast 가중치 반영) 중 실제로 알뜰하게 소진한 비율 — 짧은 작업 여러 번이나 API 정가 거품 없이 진짜 본전 여부를 보여줍니다',
      'The share of your weekly quota used, weighted for model and Fast usage. Session count and API list prices do not affect this ranking.'),
    idle: t(`월 구독료 × 미사용 할당량 비율 — 가장 많은 돈이 놀고 있는 ${tab === 'accounts' ? '계정' : '서비스'}부터 맨 위에 표시합니다`,
      'Subscription cost × unused quota share. The largest unused subscription amounts appear first.'),
    spend: t('월 구독료가 가장 큰 계정부터 표시합니다', 'Accounts with the highest monthly subscription cost appear first.'),
    api: t('같은 토큰을 종량제 API로 냈을 때의 추정 정가 참고치 (Fast 2× · Ultrafast 3× · 272K 장문 · 캐시 할인 반영)',
      'Estimated pay-as-you-go price for the same tokens, including Fast 2×, Ultrafast 3×, 272K long context and cache discounts.'),
  };

  return (
    <section aria-busy={busy} className="bento-card overflow-hidden">
      <div className="p-4 sm:p-5">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="min-w-0 flex-1">
            <div className="flex flex-wrap items-center gap-2">
              <h2 className="inline-flex items-center gap-1.5 text-sm font-bold tracking-tight text-[var(--ink)]">
                <BarChart3 className="h-3.5 w-3.5 opacity-75" />
                {t(`${rangeLabel} 구독 본전 & 사용 리포트`, `${rangeLabel} Subscription Value & Usage`)}
              </h2>
              <SegmentedControl ariaLabel={t('리포트 기간', 'Report period')} value={selectedRange} onChange={onChangeRange}
                options={RANGE_OPTIONS.map(o => ({ id: o.id, label: ko ? o.ko : o.en }))} />
              {busy && <Loader2 role="status" aria-label={t('불러오는 중', 'Loading')} className="h-3.5 w-3.5 animate-spin text-[var(--ink-muted)]" />}
              {onOpenRecap && (
                <button
                  type="button"
                  onClick={onOpenRecap}
                  className="te-key-signal inline-flex cursor-pointer items-center gap-1 rounded-[5px] px-2.5 py-1 text-[11px] font-bold"
                >
                  <Sparkles className="h-3 w-3" />
                  {t('AI 결산 카드', 'AI Recap')}
                </button>
              )}
            </div>

            <div className="mt-2.5 flex flex-wrap items-center gap-x-2 gap-y-1.5">
              <ToneChip tone={overallTone}>
                {overall == null ? t('구독 활용률 측정 중', 'Measuring subscription utilization') : `${t('구독 활용률', 'Subscription utilization')} ${Math.round(overall)}%`}
              </ToneChip>
              <span className="text-xs font-semibold text-[var(--ink)]">
                {periodLabel} {usd(periodSubUsd)}
                {overall != null && analytics.total_utilized_usd != null && t(` 중 ${usd(analytics.total_utilized_usd)} 알뜰 사용`, ` · ${usd(analytics.total_utilized_usd)} used`)}
                {overall != null && analytics.total_idle_usd != null && t(` · ${usd(analytics.total_idle_usd)} 남김`, ` · ${usd(analytics.total_idle_usd)} idle`)}
                {overall != null && measuringSubUsd > 0 && t(` · ${usd(measuringSubUsd)} 측정 중`, ` · ${usd(measuringSubUsd)} measuring`)}
              </span>
            </div>
            <div className="mt-1.5 flex flex-wrap items-center gap-x-2 gap-y-1 text-[11px] text-[var(--ink-muted)]">
              <span className="rounded-[4px] border border-[var(--border)] bg-[var(--surface-subtle)] px-2 py-0.5 font-mono-num">
                {t('참고', 'Reference')} · {apiRef(analytics.api_equivalent_usd_30d, analytics.roi_multiplier, ko)}
              </span>
              <span className="font-mono-num">{localSessionCount(analytics.total_sessions_30d, lang)} · {formatTokens(analytics.total_tokens_30d)} tok</span>
            </div>
          </div>

          <div className="flex items-center gap-2">
            {!expanded && chartBuckets.length > 0 && (
              <CollapsedSpectrumStrip items={chartBuckets.slice(-14).map(b => ({ key: b.key, value: b.api_usd }))} maxValue={maxBucketUsd} />
            )}
            <button type="button" onClick={() => setExpanded(v => !v)} aria-expanded={expanded}
              aria-label={expanded ? t('리포트 접기', 'Collapse analytics') : t('리포트 펼치기', 'Expand analytics')}
              className="te-key cursor-pointer rounded-[6px] p-1.5 text-[var(--ink-secondary)]">
              {expanded ? <ChevronUp className="h-3.5 w-3.5" /> : <ChevronDown className="h-3.5 w-3.5" />}
            </button>
          </div>
        </div>

        {expanded && (
          <div className="mt-4 space-y-3.5">
            {spectrumBuckets.length > 0 && (
              <SpectrumBarChart
                title={range === '30d' ? t('최근 14일 API 환산 추이 · 14D SPECTRUM', '14D DAILY API-EQUIV SPECTRUM')
                  : range === '90d' ? t('최근 13주 API 환산 추이 · 13W SPECTRUM', '13W WEEKLY API-EQUIV SPECTRUM')
                  : t('월별 영구 아카이브 추이 · MONTHLY SPECTRUM', 'MONTHLY ARCHIVE SPECTRUM')}
                buckets={spectrumBuckets}
                maxLabel={usd(maxBucketUsd)}
                midLabel={usd(maxBucketUsd / 2)}
                peakLabel={maxBucketUsd > 0 ? usd(maxBucketUsd) : undefined}
                avgLabel={avgBucketUsd > 0 ? `${usd(avgBucketUsd)}/${range === '30d' ? (ko ? '일' : 'd') : range === '90d' ? (ko ? '주' : 'w') : (ko ? '월' : 'm')}` : undefined}
              />
            )}
            <div className="flex flex-wrap items-center justify-between gap-2">
              <SegmentedControl<Tab> ariaLabel={t('분석 기준', 'Breakdown')} value={tab} onChange={setTab} options={[
                { id: 'accounts', label: t('계정별 본전', 'By Account') },
                { id: 'providers', label: t('서비스별 요약', 'By Service') },
                { id: 'models', label: t('모델별 (Fast 반영)', 'By Model') },
                { id: 'projects', label: t('프로젝트별', 'By Project') },
              ]} />
              {(tab === 'accounts' || tab === 'providers') && (
                <SegmentedControl<Sort> ariaLabel={t('정렬', 'Sort by')} value={sort}
                  onChange={tab === 'accounts' ? setAccountSort : setServiceSort} options={[
                    { id: 'utilization', label: t('잘 쓴 순', 'Best Used') },
                    { id: 'idle', label: t('남긴 돈 큰 순', 'Most Idle $') },
                    tab === 'accounts' ? { id: 'spend', label: t('구독료 큰 순', 'By Spend') } : { id: 'api', label: t('API 환산순', 'API Value') },
                  ]} />
              )}
            </div>

            {(tab === 'accounts' || tab === 'providers') && (
              <p className="te-well mt-2 flex items-start gap-1.5 px-2.5 py-1.5 text-[11px] leading-snug text-[var(--ink-secondary)]">
                <Info className="mt-0.5 h-3.5 w-3.5 shrink-0 text-[var(--ink-muted)]" aria-hidden />
                <span>{sortGuides[sort]}</span>
              </p>
            )}

            <div className="mt-3 grid grid-cols-1 gap-2 sm:grid-cols-2">
              {tab === 'accounts' && sortedAccounts.map(acc => <AccountRow key={acc.account_id} acc={acc} ko={ko} privacy={privacy} />)}
              {tab === 'accounts' && accounts.length === 0 && (
                <p className="col-span-full py-2 text-xs text-[var(--ink-muted)]">{t('이 기간에 계정별 할당량 기록이 없습니다.', 'No account quota history for this period.')}</p>
              )}
              {tab === 'providers' && sortedProviders.map(row => <ServiceRow key={row.provider} row={row} ko={ko} />)}
              {tab === 'models' && analytics.top_models.map(m => {
                const tier = m.speed_tier?.toLowerCase();
                const isUltra = Boolean(tier?.includes('ultra'));
                const isFast = !isUltra && Boolean(tier?.includes('fast'));
                const perM = m.tokens > 0 ? m.api_usd / (m.tokens / 1e6) : null;
                return (
                  <MetricBarRow key={`${m.provider}-${m.model}-${m.speed_tier ?? 'std'}`} monoTitle
                    provider={m.provider} title={m.model}
                    amount={approxUsd(m.api_usd)} pct={maxModelUsd > 0 ? (m.api_usd / maxModelUsd) * 100 : 0}
                    detail={`${formatTokens(m.tokens)} tok${perM !== null && Number.isFinite(perM) ? ` · $${perM.toFixed(2)}/M` : ''}`}
                    badge={m.speed_tier && (
                      <span data-tone={isUltra ? 'danger' : isFast ? 'warn' : 'muted'} className="te-chip inline-flex shrink-0 items-center gap-0.5 rounded-full px-1.5 py-0.5 font-mono-num text-[11px] font-bold">
                        {isUltra ? <Flame className="h-2.5 w-2.5" /> : isFast ? <Zap className="h-2.5 w-2.5" /> : null}{m.speed_tier}
                      </span>
                    )} />
                );
              })}
              {tab === 'projects' && analytics.top_projects.map((p, idx) => (
                <MetricBarRow key={`${p.provider}-${p.project}`}
                  provider={p.provider} title={privacy ? `project-${idx + 1}` : p.project}
                  amount={approxUsd(p.api_usd)} pct={maxProjUsd > 0 ? (p.api_usd / maxProjUsd) * 100 : 0}
                  detail={`${formatTokens(p.tokens)} · ${p.sessions}${t('회', ' tasks')}`}
                  badge={<span className="shrink-0 rounded bg-[var(--surface)] px-1 py-0.5 text-[11px] font-medium text-[var(--ink-muted)]">{providerMeta(p.provider).name}</span>} />
              ))}
            </div>

            <div className="mt-3 flex flex-wrap items-center justify-between gap-2 border-t border-dashed border-[var(--border)] pt-2.5 text-[11px] text-[var(--ink-muted)]">
              <span className="inline-flex items-center gap-1.5">
                <Database className="h-3 w-3 opacity-75" />
                {analytics.archive_since
                  ? t(`로컬 영구 보관 중 (history.json · ${analytics.archive_since}부터 ${analytics.archive_days ?? 0}일 누적 · 원본 로그 삭제 후에도 유지)`,
                    `Archived locally (history.json · ${analytics.archive_days ?? 0}d since ${analytics.archive_since} · persists after log rotation)`)
                  : t('로컬 영구 보관 활성 (history.json)', 'Permanent local archive active (history.json)')}
              </span>
              <div className="flex items-center gap-1.5">
                {onOpenVault && (
                  <button
                    type="button"
                    onClick={onOpenVault}
                    data-tone="ok"
                    className="te-key inline-flex cursor-pointer items-center gap-1 rounded-[5px] px-2 py-0.5 font-semibold"
                  >
                    <Brain className="h-2.5 w-2.5" />
                    {t('개인 AI 볼트', 'AI Vault')}
                  </button>
                )}
                {(['csv', 'json'] as const).map(fmt => (
                  <button key={fmt} type="button" disabled={busy || exporting !== null} onClick={() => handleExport(fmt)}
                    className="te-key inline-flex cursor-pointer items-center gap-1 rounded-[5px] px-2 py-0.5 font-mono-num font-semibold text-[var(--ink-secondary)] disabled:opacity-45">
                    <Download className="h-2.5 w-2.5" />{exporting === fmt ? '...' : fmt.toUpperCase()}
                  </button>
                ))}
              </div>
            </div>
          </div>
        )}
      </div>
    </section>
  );
});
