import { memo } from 'react';
import { ArrowUpRight, Flame, Plus, Radar } from 'lucide-react';
import type { BurnRecommendation } from '../types';
import { TASK_OPTIONS, TEXT, type Lang } from '../i18n';
import { formatTokens, maskIdentity, providerMeta } from '../utils';

interface Props {
  recommendations: BurnRecommendation[];
  taskFilter: string;
  onTaskFilterChange: (task: string) => void;
  lang: Lang;
  privacy: boolean;
  onDiscover: () => void;
  onAddAccount: () => void;
  onSelectAccount: (id: string) => void;
}

export const AdvisorHero = memo(function AdvisorHero({
  recommendations,
  taskFilter,
  onTaskFilterChange,
  lang,
  privacy,
  onDiscover,
  onAddAccount,
  onSelectAccount,
}: Props) {
  const t = TEXT[lang];

  const filtered =
    taskFilter === 'all'
      ? recommendations
      : recommendations.filter((r) => r.task_tags.includes(taskFilter));

  if (recommendations.length === 0) {
    return (
      <section className="bento-card flex h-full flex-col items-center justify-center px-6 py-10 text-center">
        <p className="text-sm font-semibold">
          {lang === 'ko' ? '연결된 계정이 없습니다' : 'No accounts connected yet'}
        </p>
        <p className="mx-auto mt-1.5 max-w-md text-xs leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
          {t.noAccounts}
        </p>
        <div className="mt-5 flex items-center justify-center gap-2">
          <button
            onClick={onDiscover}
            className="inline-flex items-center gap-1.5 rounded-lg border px-3.5 py-2 text-xs font-medium transition hover:opacity-80 cursor-pointer"
            style={{
              backgroundColor: 'var(--surface)',
              borderColor: 'var(--border-strong)',
              color: 'var(--ink)',
            }}
          >
            <Radar className="h-3.5 w-3.5" />
            {t.discover}
          </button>
          <button
            onClick={onAddAccount}
            className="inline-flex items-center gap-1.5 rounded-lg px-3.5 py-2 text-xs font-semibold transition hover:opacity-90 cursor-pointer"
            style={{
              backgroundColor: 'var(--btn-primary-bg)',
              color: 'var(--btn-primary-ink)',
            }}
          >
            <Plus className="h-3.5 w-3.5" />
            {t.addAccount}
          </button>
        </div>
      </section>
    );
  }

  const top = filtered[0] ?? recommendations[0];
  const rest = filtered.slice(1, 3);
  const topMeta = providerMeta(top.provider);

  const isCritical = top.urgency === 'critical';
  const isHigh = top.urgency === 'high';
  const badgeStyle = isCritical
    ? { backgroundColor: 'var(--danger-bg)', color: 'var(--danger-ink)', borderColor: 'var(--danger-border)' }
    : isHigh
      ? { backgroundColor: 'var(--warn-bg)', color: 'var(--warn-ink)', borderColor: 'var(--warn-border)' }
      : { backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)', borderColor: 'transparent' };

  const urgentReset =
    top.earliest_banked_expiry_hours !== null && top.earliest_banked_expiry_hours <= 120;

  return (
    <section className="bento-card flex h-full flex-col justify-between overflow-hidden">
      {/* Top Bar: Status Badge + Task-Fit Pill Switcher */}
      <div
        className="flex flex-wrap items-center justify-between gap-2 px-5 py-3"
        style={{ borderBottom: '1px solid var(--border)' }}
      >
        <div className="flex items-center gap-2">
          <span
            className="inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-[11px] font-semibold tracking-wide"
            style={badgeStyle}
          >
            <Flame className="h-3 w-3" />
            {t.nextToBurn}
          </span>
          <span className="font-mono-num text-[11px] font-medium" style={{ color: 'var(--ink-muted)' }}>
            {t.priority} {Math.round(top.score)}
          </span>
        </div>

        <div
          className="flex flex-wrap items-center gap-0.5 rounded-lg p-0.5"
          style={{ backgroundColor: 'var(--surface-subtle)' }}
        >
          {TASK_OPTIONS.map((opt) => {
            const active = taskFilter === opt.id;
            return (
              <button
                key={opt.id}
                type="button"
                onClick={() => onTaskFilterChange(opt.id)}
                className="rounded-md px-2.5 py-1 text-[11px] font-medium transition cursor-pointer"
                style={
                  active
                    ? {
                        backgroundColor: 'var(--surface)',
                        color: 'var(--ink)',
                        boxShadow: '0 1px 2px rgba(0,0,0,0.06)',
                      }
                    : { color: 'var(--ink-muted)' }
                }
              >
                {opt[lang]}
              </button>
            );
          })}
        </div>
      </div>

      {/* Main #1 Spotlight */}
      <div
        onClick={() => onSelectAccount(top.account_id)}
        className="group flex flex-1 cursor-pointer flex-col justify-between gap-4 px-5 py-4 transition sm:flex-row sm:items-center"
      >
        <div className="min-w-0 flex-1">
          {/* Identity line */}
          <div className="flex flex-wrap items-center gap-2">
            <span
              className="inline-flex shrink-0 items-center gap-1.5 rounded-full px-2.5 py-0.5 text-xs font-semibold"
              style={{
                backgroundColor: `${topMeta.dotColor}18`,
                color: topMeta.dotColor,
              }}
            >
              <span
                className="h-1.5 w-1.5 rounded-full"
                style={{ backgroundColor: topMeta.dotColor }}
              />
              {topMeta.name}
            </span>
            <span className="text-lg font-bold tracking-tight">
              {maskIdentity(top.label, privacy)}
            </span>
            <span
              className="rounded-md px-2 py-0.5 font-mono-num text-[11px] font-semibold"
              style={{ backgroundColor: 'var(--surface-subtle)', color: 'var(--ink)' }}
            >
              {top.tier_label}
            </span>
            <span className="text-xs" style={{ color: 'var(--ink-muted)' }}>
              {top.native_app_note}
            </span>
          </div>

          {/* Punchy Headline & Tip */}
          <p className="mt-2 text-sm font-medium leading-snug" style={{ color: 'var(--ink)' }}>
            {top.headline}
          </p>
          <p className="mt-1 text-xs leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
            {top.action_tip}
          </p>
        </div>

        {/* Hero Right Metric */}
        <div className="flex shrink-0 items-end justify-between gap-4 sm:flex-col sm:items-end sm:gap-1.5">
          <div className="flex items-baseline gap-1.5">
            {top.total_available_tokens !== null ? (
              <>
                <span className="font-mono-num text-3xl font-bold tracking-tight">
                  ~{formatTokens(top.total_available_tokens)}
                </span>
                <span className="text-xs font-medium" style={{ color: 'var(--ink-muted)' }}>
                  tok
                </span>
              </>
            ) : (
              <span className="font-mono-num text-3xl font-bold tracking-tight">
                {top.weekly_remaining !== null ? `${Math.round(top.weekly_remaining)}%` : '—'}
              </span>
            )}
            <ArrowUpRight
              className="ml-0.5 h-4 w-4 opacity-30 transition group-hover:translate-x-0.5 group-hover:-translate-y-0.5 group-hover:opacity-100"
              style={{ color: 'var(--ink)' }}
            />
          </div>

          <div className="flex flex-wrap items-center justify-end gap-1.5 font-mono-num text-[11px]">
            {top.total_available_value_usd !== null && top.total_available_value_usd > 0 && (
              <span style={{ color: 'var(--ink-secondary)' }}>
                ≈ ${Math.round(top.total_available_value_usd)}
              </span>
            )}
            {top.weekly_remaining !== null && (
              <>
                {top.total_available_value_usd !== null && top.total_available_value_usd > 0 && (
                  <span style={{ color: 'var(--border-strong)' }}>·</span>
                )}
                <span style={{ color: 'var(--ink-secondary)' }}>
                  {lang === 'ko' ? '주간' : 'Wk'} {Math.round(top.weekly_remaining)}%
                </span>
              </>
            )}
            {top.banked_count > 0 && (
              <span
                className="ml-1 rounded-full px-2 py-0.5 font-semibold"
                style={
                  urgentReset
                    ? { backgroundColor: 'var(--danger-bg)', color: 'var(--danger-ink)' }
                    : { backgroundColor: 'var(--surface-subtle)', color: 'var(--ink)' }
                }
              >
                {top.banked_count} {lang === 'ko' ? '리셋권' : top.banked_count === 1 ? 'Reset' : 'Resets'}
              </span>
            )}
          </div>
        </div>
      </div>

      {/* Compact Up Next (#2 & #3) inline bar */}
      {rest.length > 0 && (
        <div
          className="grid grid-cols-1 divide-y sm:grid-cols-2 sm:divide-x sm:divide-y-0"
          style={{
            borderTop: '1px solid var(--border)',
            backgroundColor: 'var(--surface-subtle)',
          }}
        >
          {rest.map((rec, idx) => {
            const meta = providerMeta(rec.provider);
            return (
              <button
                key={rec.account_id}
                type="button"
                onClick={() => onSelectAccount(rec.account_id)}
                className="flex items-center justify-between gap-2 px-5 py-2.5 text-left text-xs transition hover:opacity-80 cursor-pointer"
                style={{ borderColor: 'var(--border)' }}
              >
                <div className="flex min-w-0 items-center gap-2">
                  <span
                    className="font-mono-num text-[10px] font-semibold"
                    style={{ color: 'var(--ink-muted)' }}
                  >
                    #{idx + 2}
                  </span>
                  <span
                    className="inline-flex shrink-0 items-center gap-1 rounded-full px-1.5 py-0.5 text-[10px] font-semibold"
                    style={{
                      backgroundColor: `${meta.dotColor}18`,
                      color: meta.dotColor,
                    }}
                  >
                    <span
                      className="h-1.5 w-1.5 rounded-full"
                      style={{ backgroundColor: meta.dotColor }}
                    />
                    {meta.name}
                  </span>
                  <span className="truncate font-medium">
                    {maskIdentity(rec.label, privacy)}
                  </span>
                  <span
                    className="hidden shrink-0 font-mono-num text-[10px] md:inline"
                    style={{ color: 'var(--ink-muted)' }}
                  >
                    {rec.tier_label}
                  </span>
                </div>
                <div className="flex shrink-0 items-center gap-2 font-mono-num text-[11px]">
                  {rec.total_available_tokens !== null && (
                    <span style={{ color: 'var(--ink-secondary)' }}>
                      ~{formatTokens(rec.total_available_tokens)}
                    </span>
                  )}
                  {rec.weekly_remaining !== null && (
                    <span style={{ color: 'var(--ink-muted)' }}>
                      {Math.round(rec.weekly_remaining)}%
                    </span>
                  )}
                  <span className="font-semibold" style={{ color: 'var(--ink)' }}>
                    {Math.round(rec.score)}
                  </span>
                </div>
              </button>
            );
          })}
        </div>
      )}
    </section>
  );
});
