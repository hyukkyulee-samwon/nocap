import { useState } from 'react';
import { BarChart3, ChevronDown, ChevronUp, TrendingUp } from 'lucide-react';
import type { UsageAnalytics } from '../types';
import type { Lang } from '../i18n';
import { formatCalendarDate, formatTokens, providerMeta } from '../utils';

interface Props {
  analytics: UsageAnalytics | null;
  lang: Lang;
  privacy: boolean;
}

type ProviderSortMode = 'roi' | 'cost_per_session' | 'sessions';

export function AnalyticsPanel({ analytics, lang, privacy }: Props) {
  const ko = lang === 'ko';
  const [expanded, setExpanded] = useState(true);
  const [tab, setTab] = useState<'providers' | 'projects' | 'models'>('providers');
  const [providerSort, setProviderSort] = useState<ProviderSortMode>('roi');

  if (!analytics || analytics.total_tokens_30d === 0) return null;

  const maxDailyUsd = Math.max(...analytics.daily_14d.map((d) => d.api_usd), 0.1);
  const maxProjUsd = Math.max(...analytics.top_projects.map((p) => p.api_usd), 0.1);
  const maxModelUsd = Math.max(...analytics.top_models.map((m) => m.api_usd), 0.1);
  const maxProvUsd = Math.max(...analytics.by_provider.map((p) => p.api_usd), 0.1);
  const maxProvSessions = Math.max(...analytics.by_provider.map((p) => p.sessions), 1);

  const enrichedProviders = analytics.by_provider.map((p) => {
    const costPerSession =
      p.monthly_subscription_usd > 0 && p.sessions > 0
        ? p.monthly_subscription_usd / p.sessions
        : null;
    const tokensPerSession = p.sessions > 0 ? Math.round(p.tokens / p.sessions) : null;
    return { ...p, costPerSession, tokensPerSession };
  });

  const validCosts = enrichedProviders
    .map((p) => p.costPerSession)
    .filter((v): v is number => v !== null);
  const minCostPerSession = validCosts.length > 0 ? Math.min(...validCosts) : null;
  const maxCostPerSession = validCosts.length > 0 ? Math.max(...validCosts) : null;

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
    // 'roi': sort by API savings multiplier descending, fallback to api_usd
    const ra = a.roi_multiplier ?? -1;
    const rb = b.roi_multiplier ?? -1;
    if (rb !== ra) return rb - ra;
    return b.api_usd - a.api_usd;
  });

  const overallCostPerSession =
    analytics.monthly_subscription_usd > 0 && analytics.total_sessions_30d > 0
      ? analytics.monthly_subscription_usd / analytics.total_sessions_30d
      : null;

  const positiveRoi = analytics.net_savings_usd >= 0;

  return (
    <section className="bento-card overflow-hidden">
      {/* Header + Headline Subscription ROI */}
      <div className="p-4 sm:p-5">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-2">
              <span
                className="inline-flex items-center gap-1.5 text-xs font-bold tracking-tight"
                style={{ color: 'var(--ink)' }}
              >
                <BarChart3 className="h-3.5 w-3.5 opacity-75" />
                {ko ? '30일 구독 ROI & 사용 리포트' : '30-Day Subscription ROI & Usage'}
              </span>
              {analytics.roi_multiplier !== null && (
                <span
                  title={
                    ko
                      ? 'API 종량제 정가 대비 구독 절약 배수 (API 단가가 비싼 모델일수록 높게 표시됩니다)'
                      : 'Pay-as-you-go API list value divided by subscription cost (higher for pricier API tiers)'
                  }
                  className="inline-flex items-center gap-1 rounded-full px-2 py-0.5 font-mono-num text-[11px] font-bold"
                  style={
                    positiveRoi
                      ? { backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }
                      : { backgroundColor: 'var(--surface-subtle)', color: 'var(--ink-secondary)' }
                  }
                >
                  <TrendingUp className="h-3 w-3" />
                  {ko ? 'API 절약 ' : 'API Value '}
                  {analytics.roi_multiplier.toFixed(1)}×
                </span>
              )}
              {overallCostPerSession !== null && (
                <span
                  title={
                    ko
                      ? `월 구독료 $${Math.round(analytics.monthly_subscription_usd).toLocaleString()} ÷ 30일 작업 ${analytics.total_sessions_30d}세션 (API 단가와 무관한 실제 작업 1건당 원가)`
                      : `$${Math.round(analytics.monthly_subscription_usd).toLocaleString()}/mo ÷ ${analytics.total_sessions_30d} sessions — real cost per task regardless of API list prices`
                  }
                  className="inline-flex items-center gap-1 rounded-full border px-2 py-0.5 font-mono-num text-[10.5px] font-semibold"
                  style={{
                    backgroundColor: 'var(--surface-subtle)',
                    borderColor: 'var(--border)',
                    color: 'var(--ink)',
                  }}
                >
                  ${overallCostPerSession.toFixed(2)}/{ko ? '세션' : 'task'}
                </span>
              )}
              {enrichedProviders.map((p) => {
                if (p.roi_multiplier === null) return null;
                const meta = providerMeta(p.provider);
                const shortName =
                  p.provider === 'codex'
                    ? 'Codex'
                    : p.provider === 'claude'
                      ? 'Claude'
                      : 'Antigravity';
                return (
                  <span
                    key={`hdr-roi-${p.provider}`}
                    title={
                      ko
                        ? `${p.provider_name}: API 절약 ${p.roi_multiplier.toFixed(1)}× (~$${Math.round(p.api_usd).toLocaleString()} / $${Math.round(p.monthly_subscription_usd).toLocaleString()})${p.costPerSession !== null ? ` · 작업 원가 $${p.costPerSession.toFixed(2)}/세션 (${p.sessions}세션)` : ''}`
                        : `${p.provider_name}: ${p.roi_multiplier.toFixed(1)}× API value (~$${Math.round(p.api_usd).toLocaleString()} / $${Math.round(p.monthly_subscription_usd).toLocaleString()})${p.costPerSession !== null ? ` · $${p.costPerSession.toFixed(2)}/task (${p.sessions} sessions)` : ''}`
                    }
                    className="inline-flex items-center gap-1 rounded-full border px-2 py-0.5 font-mono-num text-[10.5px] font-semibold"
                    style={{
                      backgroundColor: 'var(--surface-subtle)',
                      borderColor: 'var(--border)',
                      color: p.roi_multiplier >= 1 ? 'var(--ink)' : 'var(--ink-muted)',
                    }}
                  >
                    <span
                      className="h-1.5 w-1.5 rounded-full"
                      style={{ backgroundColor: meta.dotColor }}
                    />
                    {shortName} {p.roi_multiplier.toFixed(1)}×
                  </span>
                );
              })}
            </div>
            <p className="mt-1 text-xs" style={{ color: 'var(--ink-secondary)' }}>
              {ko ? (
                <>
                  로컬 세션 {analytics.total_sessions_30d}건 ·{' '}
                  <strong className="font-mono-num" style={{ color: 'var(--ink)' }}>
                    ~{formatTokens(analytics.total_tokens_30d)} tok
                  </strong>{' '}
                  사용 (API 환산{' '}
                  <strong className="font-mono-num" style={{ color: 'var(--ink)' }}>
                    ~${Math.round(analytics.api_equivalent_usd_30d).toLocaleString()}
                  </strong>
                  {analytics.monthly_subscription_usd > 0 && (
                    <>
                      {' '}
                      / 월 구독 ${Math.round(analytics.monthly_subscription_usd).toLocaleString()}
                      {positiveRoi && (
                        <span style={{ color: 'var(--ok-ink)' }}>
                          {' '}
                          · +${Math.round(analytics.net_savings_usd).toLocaleString()} 절약
                        </span>
                      )}
                    </>
                  )}
                  )
                </>
              ) : (
                <>
                  {analytics.total_sessions_30d} local sessions ·{' '}
                  <strong className="font-mono-num" style={{ color: 'var(--ink)' }}>
                    ~{formatTokens(analytics.total_tokens_30d)} tok
                  </strong>{' '}
                  (API value{' '}
                  <strong className="font-mono-num" style={{ color: 'var(--ink)' }}>
                    ~${Math.round(analytics.api_equivalent_usd_30d).toLocaleString()}
                  </strong>
                  {analytics.monthly_subscription_usd > 0 && (
                    <>
                      {' '}
                      vs ${Math.round(analytics.monthly_subscription_usd).toLocaleString()}/mo plan
                      {positiveRoi && (
                        <span style={{ color: 'var(--ok-ink)' }}>
                          {' '}
                          · +${Math.round(analytics.net_savings_usd).toLocaleString()} saved
                        </span>
                      )}
                    </>
                  )}
                  )
                </>
              )}
            </p>
          </div>

          <div className="flex items-center gap-3">
            {/* Compact 14-day spend sparkline */}
            <div className="hidden items-end gap-0.5 sm:flex" style={{ height: 28 }} title={ko ? '최근 14일 일별 API 환산 사용량' : 'Last 14 days API-equivalent usage'}>
              {analytics.daily_14d.map((b, i) => {
                const h = b.api_usd > 0 ? Math.max(14, Math.round((b.api_usd / maxDailyUsd) * 100)) : 8;
                const isToday = i === analytics.daily_14d.length - 1;
                return (
                  <div
                    key={b.date}
                    title={`${formatCalendarDate(b.date, lang)}: ~${formatTokens(b.tokens)} tok (≈ $${b.api_usd.toFixed(1)})`}
                    className="w-1.5 rounded-t-xs transition-all"
                    style={{
                      height: `${h}%`,
                      backgroundColor:
                        b.api_usd === 0
                          ? 'var(--border)'
                          : isToday
                            ? 'var(--ok-ink)'
                            : 'var(--ink-secondary)',
                      opacity: b.api_usd === 0 ? 0.5 : isToday ? 1 : 0.65,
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
            {/* Segmented Switcher + Provider Sort Controls */}
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-wrap items-center gap-2">
                <div
                  className="inline-flex items-center gap-0.5 rounded-lg p-0.5 text-[11px]"
                  style={{ backgroundColor: 'var(--surface-subtle)', border: '1px solid var(--border)' }}
                >
                  {(
                    [
                      { id: 'providers', label: ko ? '서비스별 효율' : 'By Service' },
                      { id: 'projects', label: ko ? '프로젝트별' : 'By Project' },
                      { id: 'models', label: ko ? '모델별' : 'By Model' },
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
                    title={ko ? '서비스별 카드 정렬 기준 선택' : 'Sort services by metric'}
                  >
                    {(
                      [
                        { id: 'roi', label: ko ? 'API 절약순' : 'API Value' },
                        { id: 'cost_per_session', label: ko ? '세션당 원가순' : 'Cost/Task' },
                        { id: 'sessions', label: ko ? '작업량순' : 'Sessions' },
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
                {analytics.remote_tokens_30d > 0
                  ? ko
                    ? `로컬 + 타기기/웹 보정 (+~${formatTokens(analytics.remote_tokens_30d)} tok) · 캐시 할인 반영`
                    : `Local + cross-device delta (+~${formatTokens(analytics.remote_tokens_30d)} tok)`
                  : ko
                    ? '로컬 로그 기준 · 캐시 할인 반영'
                    : 'Local logs · cache-adjusted API pricing'}
              </span>
            </div>

            {/* Breakdown Bars */}
            <div className="mt-3 grid grid-cols-1 gap-2 sm:grid-cols-2">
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
                            className="shrink-0 rounded px-1 py-0.2 text-[9.5px] font-medium"
                            style={{ backgroundColor: 'var(--surface)', color: 'var(--ink-muted)' }}
                          >
                            {p.provider === 'codex'
                              ? 'Codex'
                              : p.provider === 'claude'
                                ? 'Claude'
                                : 'Antigravity'}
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
                          {ko ? '세션' : ' sess'}
                        </span>
                      </div>
                    </div>
                  );
                })}

              {tab === 'models' &&
                analytics.top_models.map((m) => {
                  const meta = providerMeta(m.provider);
                  const pct = Math.max(4, Math.round((m.api_usd / maxModelUsd) * 100));
                  return (
                    <div
                      key={`${m.provider}-${m.model}`}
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
                        </span>
                      </div>
                    </div>
                  );
                })}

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
                      ? Math.max(4, Math.round((p.sessions / maxProvSessions) * 100))
                      : providerSort === 'cost_per_session'
                        ? p.costPerSession !== null && minCostPerSession !== null && maxCostPerSession !== null
                          ? Math.max(12, Math.round((minCostPerSession / p.costPerSession) * 100))
                          : 4
                        : Math.max(4, Math.round((p.api_usd / maxProvUsd) * 100));

                  return (
                    <div
                      key={p.provider}
                      className="rounded-xl border px-3 py-2.5"
                      style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
                    >
                      <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                        <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                          <span
                            className="h-2 w-2 shrink-0 rounded-full"
                            style={{ backgroundColor: meta.dotColor }}
                          />
                          <span className="font-semibold">{p.provider_name}</span>
                          {p.roi_multiplier !== null && (
                            <span
                              title={
                                ko
                                  ? 'API 종량제 정가 대비 절약 배수 (API 단가가 높을수록 크게 표시됩니다)'
                                  : 'API list value divided by subscription cost (higher for pricier API models)'
                              }
                              className="rounded-full px-1.5 py-0.2 font-mono-num text-[10px] font-bold"
                              style={
                                provPositive
                                  ? { backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }
                                  : { backgroundColor: 'var(--warn-bg)', color: 'var(--warn-ink)' }
                              }
                            >
                              {p.roi_multiplier.toFixed(1)}× {ko ? 'API 절약' : 'API'}
                            </span>
                          )}
                          {p.costPerSession !== null && (
                            <span
                              title={
                                ko
                                  ? `구독료 $${Math.round(p.monthly_subscription_usd).toLocaleString()} ÷ ${p.sessions}세션 — API 단가와 무관한 실제 작업 1건당 원가`
                                  : `$${Math.round(p.monthly_subscription_usd).toLocaleString()} ÷ ${p.sessions} sessions — real cost per task independent of API list price`
                              }
                              className="rounded-full border px-1.5 py-0.2 font-mono-num text-[10px] font-semibold"
                              style={
                                isBestCostPerSession
                                  ? {
                                      backgroundColor: 'var(--ok-bg)',
                                      borderColor: 'transparent',
                                      color: 'var(--ok-ink)',
                                    }
                                  : {
                                      backgroundColor: 'var(--surface)',
                                      borderColor: 'var(--border)',
                                      color: 'var(--ink-secondary)',
                                    }
                              }
                            >
                              ${p.costPerSession.toFixed(2)}/{ko ? '세션' : 'task'}
                            </span>
                          )}
                        </div>
                        <span className="shrink-0 font-mono-num text-[11px] font-bold">
                          ~${p.api_usd >= 10 ? Math.round(p.api_usd).toLocaleString() : p.api_usd.toFixed(1)}
                          {p.monthly_subscription_usd > 0 && (
                            <span className="font-normal" style={{ color: 'var(--ink-muted)' }}>
                              {' '}
                              / ${Math.round(p.monthly_subscription_usd).toLocaleString()}
                            </span>
                          )}
                        </span>
                      </div>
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
                          {p.sessions}
                          {ko ? '세션' : ' sess'}
                          {p.tokensPerSession !== null && (
                            <span>
                              {' '}
                              · {ko ? '평균 ' : 'avg '}
                              {formatTokens(p.tokensPerSession)}/
                              {ko ? '세션' : 'sess'}
                            </span>
                          )}
                          {' · '}
                          {formatTokens(p.tokens)}
                          {p.remote_tokens > 0 && (
                            <span className="ml-1 opacity-80">
                              (+{ko ? '타기기 ' : 'remote '}
                              {formatTokens(p.remote_tokens)})
                            </span>
                          )}
                        </span>
                      </div>
                    </div>
                  );
                })}
            </div>
          </div>
        )}
      </div>
    </section>
  );
}
