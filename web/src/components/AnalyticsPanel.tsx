import { useState } from 'react';
import { BarChart3, ChevronDown, ChevronUp, Database, Download, Flame, TrendingUp, Zap } from 'lucide-react';
import { api } from '../api';
import type { AnalyticsRange, UsageAnalytics } from '../types';
import type { Lang } from '../i18n';
import { formatCalendarDate, formatTokens, providerMeta } from '../utils';

interface Props {
  analytics: UsageAnalytics | null;
  range: AnalyticsRange;
  onChangeRange: (range: AnalyticsRange) => void;
  onToast?: (msg: string) => void;
  lang: Lang;
  privacy: boolean;
}

type ProviderSortMode = 'cost_per_session' | 'sessions' | 'roi';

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

export function AnalyticsPanel({ analytics, range, onChangeRange, onToast, lang, privacy }: Props) {
  const ko = lang === 'ko';
  const [expanded, setExpanded] = useState(true);
  const [tab, setTab] = useState<'providers' | 'projects' | 'models'>('providers');
  // Default to actual subscription cost per task (API-price-inflation proof!)
  const [providerSort, setProviderSort] = useState<ProviderSortMode>('cost_per_session');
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

  if (!analytics || (analytics.total_tokens_30d === 0 && (analytics.archive_days ?? 0) === 0)) {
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
  const maxProvUsd = Math.max(...analytics.by_provider.map((p) => p.api_usd), 0.1);
  const maxProvSessions = Math.max(...analytics.by_provider.map((p) => p.sessions), 1);

  const enrichedProviders = analytics.by_provider.map((p) => {
    const subUsd = p.period_subscription_usd ?? p.monthly_subscription_usd;
    const costPerSession =
      p.cost_per_session_usd !== undefined && p.cost_per_session_usd !== null
        ? p.cost_per_session_usd
        : subUsd > 0 && p.sessions > 0
          ? subUsd / p.sessions
          : null;
    const localTok = p.local_tokens ?? Math.max(0, p.tokens - p.remote_tokens);
    const tokensPerSession = p.sessions > 0 ? Math.round(localTok / p.sessions) : null;
    return { ...p, subUsd, localTok, costPerSession, tokensPerSession };
  });

  const validCosts = enrichedProviders
    .map((p) => p.costPerSession)
    .filter((v): v is number => v !== null);
  const minCostPerSession = validCosts.length > 0 ? Math.min(...validCosts) : null;

  const sortedProviders = [...enrichedProviders].sort((a, b) => {
    if (providerSort === 'cost_per_session') {
      const ca = a.costPerSession ?? Number.POSITIVE_INFINITY;
      const cb = b.costPerSession ?? Number.POSITIVE_INFINITY;
      if (ca !== cb) return ca - cb;
      return b.sessions - a.sessions;
    }
    if (providerSort === 'sessions') {
      if (b.sessions !== a.sessions) return b.sessions - a.sessions;
      return b.api_usd - a.api_usd;
    }
    const ra = a.roi_multiplier ?? -1;
    const rb = b.roi_multiplier ?? -1;
    if (rb !== ra) return rb - ra;
    return b.api_usd - a.api_usd;
  });

  const overallCostPerSession =
    periodSubUsd > 0 && analytics.total_sessions_30d > 0
      ? periodSubUsd / analytics.total_sessions_30d
      : null;

  const positiveRoi = analytics.net_savings_usd >= 0;
  const rangeLabel =
    RANGE_OPTIONS.find((r) => r.id === range)?.[ko ? 'ko' : 'en'] ?? (ko ? '30일' : '30d');
  const hasFastUsage = (analytics.fast_tokens ?? 0) > 0;

  const sortExplanation =
    providerSort === 'cost_per_session'
      ? ko
        ? '내 구독료 ÷ 이 Mac 작업 횟수 — API 정가 거품 없이, 작업 1회를 처리하는 데 실제로 든 구독 비용 (낮을수록 가성비 우수)'
        : 'Subscription cost ÷ local tasks — real out-of-pocket cost per task without inflated API list prices (lower is better)'
      : providerSort === 'sessions'
        ? ko
          ? '선택한 기간 동안 이 Mac에서 실제로 진행한 AI 작업(대화) 횟수 기준'
          : 'Total local AI coding/chat tasks completed during the selected period'
        : ko
          ? '같은 토큰을 종량제 API로 냈을 때의 추정 정가 ÷ 구독료 (Fast 2× · Ultrafast 3× · 272K 장문 · 캐시 할인 반영)'
          : 'Estimated pay-as-you-go API value ÷ subscription cost (includes Fast 2×, Ultrafast 3×, >272K long-context & cache discounts)';

  return (
    <section className="bento-card overflow-hidden">
      {/* Header + Period Selector + Headline Cost-Per-Task & ROI */}
      <div className="p-4 sm:p-5">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="min-w-0 flex-1">
            <div className="flex flex-wrap items-center gap-2">
              <span
                className="inline-flex items-center gap-1.5 text-xs font-bold tracking-tight"
                style={{ color: 'var(--ink)' }}
              >
                <BarChart3 className="h-3.5 w-3.5 opacity-75" />
                {ko ? `${rangeLabel} 구독 효율 & 사용 리포트` : `${rangeLabel} Subscription Efficiency & Usage`}
              </span>

              {/* Period Switcher (30d / 90d / 1y / All) */}
              <div
                className="inline-flex items-center gap-0.5 rounded-lg p-0.5 text-[10.5px]"
                style={{ backgroundColor: 'var(--surface-subtle)', border: '1px solid var(--border)' }}
              >
                {RANGE_OPTIONS.map((opt) => (
                  <button
                    key={opt.id}
                    type="button"
                    onClick={() => onChangeRange(opt.id)}
                    className="rounded-md px-2 py-0.5 font-medium transition cursor-pointer"
                    style={
                      range === opt.id
                        ? {
                            backgroundColor: 'var(--surface)',
                            color: 'var(--ink)',
                            boxShadow: '0 1px 2px rgba(0,0,0,0.06)',
                          }
                        : { color: 'var(--ink-muted)' }
                    }
                  >
                    {ko ? opt.ko : opt.en}
                  </button>
                ))}
              </div>
            </div>

            {/* Primary Headline Badges: Real Cost per Task FIRST, then API Multiplier */}
            <div className="mt-2 flex flex-wrap items-center gap-1.5">
              {overallCostPerSession !== null && (
                <span
                  title={
                    ko
                      ? `구독료 $${Math.round(periodSubUsd).toLocaleString()} ÷ 이 Mac 작업 ${analytics.total_sessions_30d}회`
                      : `$${Math.round(periodSubUsd).toLocaleString()} subscription ÷ ${analytics.total_sessions_30d} local tasks`
                  }
                  className="inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 font-mono-num text-[11px] font-bold"
                  style={{ backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }}
                >
                  {ko ? `작업 1회당 $${overallCostPerSession.toFixed(2)}` : `$${overallCostPerSession.toFixed(2)} / task`}
                </span>
              )}
              {analytics.roi_multiplier !== null && (
                <span
                  title={
                    ko
                      ? '종량제 API 정가 환산액 ÷ 구독료 (Fast·Ultrafast 배수 및 캐시 할인 반영)'
                      : 'Estimated API list value ÷ subscription cost (Fast/Ultrafast & cache-adjusted)'
                  }
                  className="inline-flex items-center gap-1 rounded-full border px-2 py-0.5 font-mono-num text-[10.5px] font-semibold"
                  style={{
                    backgroundColor: 'var(--surface-subtle)',
                    borderColor: 'var(--border)',
                    color: 'var(--ink)',
                  }}
                >
                  <TrendingUp className="h-3 w-3 opacity-75" />
                  {ko ? `API 정가 대비 ${analytics.roi_multiplier.toFixed(1)}×` : `${analytics.roi_multiplier.toFixed(1)}× API value`}
                </span>
              )}
              {sortedProviders.map((p) => {
                const meta = providerMeta(p.provider);
                const chipText =
                  providerSort === 'cost_per_session' && p.costPerSession !== null
                    ? `${shortProviderName(p.provider)} $${p.costPerSession.toFixed(2)}/${ko ? '회' : 'task'}`
                    : providerSort === 'sessions'
                      ? `${shortProviderName(p.provider)} ${p.sessions}${ko ? '회' : ''}`
                      : p.roi_multiplier !== null
                        ? `${shortProviderName(p.provider)} ${p.roi_multiplier.toFixed(1)}×`
                        : null;
                if (!chipText) return null;
                return (
                  <span
                    key={`hdr-${p.provider}`}
                    className="inline-flex items-center gap-1 rounded-full border px-2 py-0.5 font-mono-num text-[10.5px] font-medium"
                    style={{
                      backgroundColor: 'var(--surface-subtle)',
                      borderColor: 'var(--border)',
                      color: 'var(--ink-secondary)',
                    }}
                  >
                    <span
                      className="h-1.5 w-1.5 rounded-full"
                      style={{ backgroundColor: meta.dotColor }}
                    />
                    {chipText}
                  </span>
                );
              })}
            </div>

            {/* Plain-Language Summary */}
            <p className="mt-1.5 text-xs leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
              {ko ? (
                <>
                  이 Mac 작업{' '}
                  <strong className="font-mono-num" style={{ color: 'var(--ink)' }}>
                    {analytics.total_sessions_30d.toLocaleString()}회
                  </strong>{' '}
                  · 총{' '}
                  <strong className="font-mono-num" style={{ color: 'var(--ink)' }}>
                    ~{formatTokens(analytics.total_tokens_30d)} tok
                  </strong>{' '}
                  · API 정가 환산{' '}
                  <strong className="font-mono-num" style={{ color: 'var(--ink)' }}>
                    ~${Math.round(analytics.api_equivalent_usd_30d).toLocaleString()}
                  </strong>
                  {periodSubUsd > 0 && (
                    <>
                      {' '}
                      / {billedMonths > 1.05 ? `${billedMonths.toFixed(1)}개월 누적 ` : '월 '}구독{' '}
                      <strong className="font-mono-num" style={{ color: 'var(--ink)' }}>
                        ${Math.round(periodSubUsd).toLocaleString()}
                      </strong>
                      {positiveRoi && (
                        <span style={{ color: 'var(--ok-ink)' }}>
                          {' '}
                          (+${Math.round(analytics.net_savings_usd).toLocaleString()} 절약)
                        </span>
                      )}
                    </>
                  )}
                </>
              ) : (
                <>
                  <strong className="font-mono-num" style={{ color: 'var(--ink)' }}>
                    {analytics.total_sessions_30d.toLocaleString()}
                  </strong>{' '}
                  local tasks ·{' '}
                  <strong className="font-mono-num" style={{ color: 'var(--ink)' }}>
                    ~{formatTokens(analytics.total_tokens_30d)} tok
                  </strong>{' '}
                  · API value{' '}
                  <strong className="font-mono-num" style={{ color: 'var(--ink)' }}>
                    ~${Math.round(analytics.api_equivalent_usd_30d).toLocaleString()}
                  </strong>
                  {periodSubUsd > 0 && (
                    <>
                      {' '}
                      vs{' '}
                      <strong className="font-mono-num" style={{ color: 'var(--ink)' }}>
                        ${Math.round(periodSubUsd).toLocaleString()}
                      </strong>
                      {billedMonths > 1.05 ? ` (${billedMonths.toFixed(1)} mo)` : '/mo'}
                      {positiveRoi && (
                        <span style={{ color: 'var(--ok-ink)' }}>
                          {' '}
                          (+${Math.round(analytics.net_savings_usd).toLocaleString()} saved)
                        </span>
                      )}
                    </>
                  )}
                </>
              )}
            </p>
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
              aria-label={expanded ? 'Collapse analytics' : 'Expand analytics'}
            >
              {expanded ? <ChevronUp className="h-3.5 w-3.5" /> : <ChevronDown className="h-3.5 w-3.5" />}
            </button>
          </div>
        </div>

        {expanded && (
          <div className="mt-4">
            {/* Segmented Tab Switcher + Sort Controls */}
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-wrap items-center gap-2">
                <div
                  className="inline-flex items-center gap-0.5 rounded-lg p-0.5 text-[11px]"
                  style={{ backgroundColor: 'var(--surface-subtle)', border: '1px solid var(--border)' }}
                >
                  {(
                    [
                      { id: 'providers', label: ko ? '서비스별 가성비' : 'By Service' },
                      { id: 'models', label: ko ? '모델별 (Fast 반영)' : 'By Model' },
                      { id: 'projects', label: ko ? '프로젝트별' : 'By Project' },
                    ] as const
                  ).map((item) => (
                    <button
                      key={item.id}
                      type="button"
                      onClick={() => setTab(item.id)}
                      className="rounded-md px-2.5 py-1 font-medium transition cursor-pointer"
                      style={
                        tab === item.id
                          ? {
                              backgroundColor: 'var(--surface)',
                              color: 'var(--ink)',
                              boxShadow: '0 1px 2px rgba(0,0,0,0.06)',
                            }
                          : { color: 'var(--ink-muted)' }
                      }
                    >
                      {item.label}
                    </button>
                  ))}
                </div>

                {tab === 'providers' && (
                  <div
                    className="inline-flex items-center gap-0.5 rounded-lg p-0.5 text-[10.5px]"
                    style={{ backgroundColor: 'var(--surface-subtle)', border: '1px solid var(--border)' }}
                  >
                    {(
                      [
                        { id: 'cost_per_session', label: ko ? '작업당 구독비순' : 'Cost / Task' },
                        { id: 'sessions', label: ko ? '작업 횟수순' : 'Most Tasks' },
                        { id: 'roi', label: ko ? 'API 정가 대비' : 'API Value' },
                      ] as const
                    ).map((opt) => (
                      <button
                        key={opt.id}
                        type="button"
                        onClick={() => setProviderSort(opt.id)}
                        className="rounded-md px-2 py-0.5 font-medium transition cursor-pointer"
                        style={
                          providerSort === opt.id
                            ? {
                                backgroundColor: 'var(--surface)',
                                color: 'var(--ink)',
                                boxShadow: '0 1px 2px rgba(0,0,0,0.06)',
                              }
                            : { color: 'var(--ink-muted)' }
                        }
                      >
                        {opt.label}
                      </button>
                    ))}
                  </div>
                )}
              </div>

              <span className="text-[10.5px]" style={{ color: 'var(--ink-muted)' }}>
                {hasFastUsage
                  ? ko
                    ? `Fast·Ultrafast 배수 (+~${formatTokens(analytics.fast_tokens ?? 0)}) · 캐시 할인 반영`
                    : `Includes Fast/Ultrafast (+~${formatTokens(analytics.fast_tokens ?? 0)}) & cache pricing`
                  : ko
                    ? '2026 API 정가 · 캐시 할인 반영'
                    : '2026 API rates · cache-adjusted'}
              </span>
            </div>

            {/* Plain-Language Calculation Explainer (Visible inline, never hidden in tooltips!) */}
            {tab === 'providers' && (
              <p
                className="mt-2 rounded-lg px-2.5 py-1.5 text-[11px] leading-snug"
                style={{ backgroundColor: 'var(--surface-subtle)', color: 'var(--ink-secondary)' }}
              >
                💡 {sortExplanation}
              </p>
            )}

            {/* Breakdown Cards */}
            <div className="mt-3 grid grid-cols-1 gap-2 sm:grid-cols-2">
              {tab === 'providers' &&
                sortedProviders.map((p) => {
                  const meta = providerMeta(p.provider);
                  const provPositive = p.net_savings_usd >= 0;
                  const isBestCostPerSession =
                    p.costPerSession !== null &&
                    minCostPerSession !== null &&
                    Math.abs(p.costPerSession - minCostPerSession) < 0.005;

                  const barPct =
                    providerSort === 'sessions'
                      ? Math.max(6, Math.round((p.sessions / maxProvSessions) * 100))
                      : providerSort === 'cost_per_session'
                        ? p.costPerSession !== null && minCostPerSession !== null
                          ? Math.max(14, Math.round((minCostPerSession / p.costPerSession) * 100))
                          : 6
                        : Math.max(6, Math.round((p.api_usd / maxProvUsd) * 100));

                  return (
                    <div
                      key={p.provider}
                      className="rounded-xl border px-3 py-2.5"
                      style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
                    >
                      {/* Top row: Service Name + Primary Cost-Per-Task + Formula */}
                      <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                        <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                          <span
                            className="h-2 w-2 shrink-0 rounded-full"
                            style={{ backgroundColor: meta.dotColor }}
                          />
                          <span className="font-semibold">{p.provider_name}</span>
                          {p.costPerSession !== null && (
                            <span
                              className="rounded-full px-2 py-0.5 font-mono-num text-[10.5px] font-bold"
                              style={
                                isBestCostPerSession
                                  ? { backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }
                                  : {
                                      backgroundColor: 'var(--surface)',
                                      color: 'var(--ink)',
                                      border: '1px solid var(--border)',
                                    }
                              }
                            >
                              {ko
                                ? `작업당 $${p.costPerSession.toFixed(2)}`
                                : `$${p.costPerSession.toFixed(2)}/task`}
                              {isBestCostPerSession ? (ko ? ' · 최저' : ' · Best') : ''}
                            </span>
                          )}
                          {p.roi_multiplier !== null && (
                            <span
                              className="rounded-full px-1.5 py-0.5 font-mono-num text-[10px] font-semibold"
                              style={
                                provPositive
                                  ? {
                                      backgroundColor: 'var(--surface)',
                                      color: 'var(--ink-secondary)',
                                      border: '1px solid var(--border)',
                                    }
                                  : { backgroundColor: 'var(--warn-bg)', color: 'var(--warn-ink)' }
                              }
                            >
                              API {p.roi_multiplier.toFixed(1)}×
                            </span>
                          )}
                        </div>

                        <span className="shrink-0 font-mono-num text-[11px] font-bold">
                          ~${p.api_usd >= 10 ? Math.round(p.api_usd).toLocaleString() : p.api_usd.toFixed(1)}
                          {p.subUsd > 0 && (
                            <span className="font-normal" style={{ color: 'var(--ink-muted)' }}>
                              {' '}
                              / ${Math.round(p.subUsd).toLocaleString()}
                            </span>
                          )}
                        </span>
                      </div>

                      {/* Middle row: Explicit transparent math formula */}
                      {p.subUsd > 0 && p.sessions > 0 && (
                        <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 font-mono-num text-[10.5px]" style={{ color: 'var(--ink-secondary)' }}>
                          <span>
                            {ko
                              ? `구독 $${Math.round(p.subUsd).toLocaleString()} ÷ 이 Mac ${p.sessions}회`
                              : `$${Math.round(p.subUsd).toLocaleString()} ÷ ${p.sessions} local tasks`}
                          </span>
                          {p.tokensPerSession !== null && (
                            <span style={{ color: 'var(--ink-muted)' }}>
                              · {ko ? '평균 ' : 'avg '}
                              {formatTokens(p.tokensPerSession)}/{ko ? '회' : 'task'}
                            </span>
                          )}
                          {(p.fast_tokens ?? 0) > 0 && (
                            <span className="inline-flex items-center gap-0.5" style={{ color: 'var(--warn-ink)' }}>
                              <Zap className="h-2.5 w-2.5" />
                              Fast/Ultra {formatTokens(p.fast_tokens ?? 0)}
                            </span>
                          )}
                        </div>
                      )}

                      {/* Progress bar + total tokens / remote note */}
                      <div className="mt-1.5 flex items-center gap-2">
                        <div
                          className="h-1.5 flex-1 overflow-hidden rounded-full"
                          style={{ backgroundColor: 'var(--border)' }}
                        >
                          <div
                            className="h-full rounded-full transition-all"
                            style={{ width: `${barPct}%`, backgroundColor: meta.dotColor }}
                          />
                        </div>
                        <span className="shrink-0 font-mono-num text-[10px]" style={{ color: 'var(--ink-muted)' }}>
                          {ko ? '총 ' : ''}
                          {formatTokens(p.tokens)}
                          {p.remote_tokens > 0 && (
                            <span className="ml-1 opacity-85">
                              (+{ko ? '타기기/웹 ' : 'remote '}
                              {formatTokens(p.remote_tokens)})
                            </span>
                          )}
                        </span>
                      </div>
                    </div>
                  );
                })}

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
}
