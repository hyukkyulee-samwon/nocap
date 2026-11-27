import { ArrowUpRight, Plus, Radar } from 'lucide-react';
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

export function AdvisorHero({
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
      <section
        className="rounded-xl border px-6 py-8 text-center"
        style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}
      >
        <p className="text-sm font-semibold">
          {lang === 'ko' ? '연결된 계정이 없습니다' : 'No accounts connected yet'}
        </p>
        <p className="mx-auto mt-1 max-w-md text-xs leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
          {t.noAccounts}
        </p>
        <div className="mt-4 flex items-center justify-center gap-2">
          <button
            onClick={onDiscover}
            className="inline-flex items-center gap-1.5 rounded-lg border px-3.5 py-2 text-xs font-medium transition cursor-pointer"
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
            className="inline-flex items-center gap-1.5 rounded-lg px-3.5 py-2 text-xs font-medium transition cursor-pointer"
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

  const urgencyDot: Record<string, string> = {
    critical: '#dc2626',
    high: '#d97706',
    medium: '#16a34a',
    low: '#71717a',
  };

  return (
    <section
      className="overflow-hidden rounded-xl border"
      style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}
    >
      {/* Header strip + task filter */}
      <div
        className="flex flex-wrap items-center justify-between gap-2 border-b px-4 py-2"
        style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
      >
        <div className="flex items-center gap-2">
          <span
            className="h-2 w-2 rounded-full"
            style={{ backgroundColor: urgencyDot[top.urgency] || '#71717a' }}
          />
          <span className="text-xs font-semibold">{t.nextToBurn}</span>
        </div>

        {/* Task-fit filter */}
        <div className="flex flex-wrap items-center gap-1">
          {TASK_OPTIONS.map((opt) => {
            const active = taskFilter === opt.id;
            return (
              <button
                key={opt.id}
                type="button"
                onClick={() => onTaskFilterChange(opt.id)}
                className="rounded-md px-2 py-0.5 text-[11px] font-medium transition cursor-pointer"
                style={
                  active
                    ? {
                        backgroundColor: 'var(--btn-primary-bg)',
                        color: 'var(--btn-primary-ink)',
                      }
                    : { color: 'var(--ink-secondary)' }
                }
              >
                {opt[lang]}
              </button>
            );
          })}
        </div>
      </div>

      {/* Primary #1 recommendation */}
      <div
        onClick={() => onSelectAccount(top.account_id)}
        className="group cursor-pointer px-5 py-4 transition"
        style={{ backgroundColor: 'var(--surface)' }}
      >
        <div className="flex flex-col justify-between gap-4 sm:flex-row sm:items-start">
          <div className="min-w-0 flex-1">
            <div className="flex flex-wrap items-center gap-2 text-xs">
              <span className="font-mono-num font-semibold" style={{ color: 'var(--ink-muted)' }}>
                01
              </span>
              <span className="inline-flex items-center gap-1.5 font-medium">
                <span
                  className="h-2 w-2 rounded-full"
                  style={{ backgroundColor: topMeta.dotColor }}
                />
                {topMeta.name}
              </span>
              <span style={{ color: 'var(--border-strong)' }}>/</span>
              <span className="font-semibold">{maskIdentity(top.label, privacy)}</span>
              <span
                className="rounded border px-1.5 py-0.5 font-mono-num text-[11px] font-semibold"
                style={{ borderColor: 'var(--border-strong)', color: 'var(--ink)' }}
              >
                {top.tier_label}
              </span>
              <span
                className="rounded px-1.5 py-0.5 text-[11px]"
                style={{ backgroundColor: 'var(--surface-subtle)', color: 'var(--ink-secondary)' }}
              >
                {top.native_app_note}
              </span>
            </div>

            <h2 className="mt-2 text-base font-semibold tracking-tight sm:text-lg">
              {top.headline}
            </h2>
            <p className="mt-1 text-xs leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
              {top.action_tip}
            </p>

            {top.reasons.length > 0 && (
              <div
                className="mt-3 flex flex-wrap items-center gap-x-2.5 gap-y-1 text-[11px]"
                style={{ color: 'var(--ink-muted)' }}
              >
                {top.reasons.slice(0, 4).map((r, i) => (
                  <span key={i} className="inline-flex items-center gap-2.5">
                    {i > 0 && <span aria-hidden="true">·</span>}
                    <span>{r}</span>
                  </span>
                ))}
              </div>
            )}
          </div>

          <div className="flex shrink-0 items-center gap-4 sm:flex-col sm:items-end sm:gap-2">
            <div className="flex items-center gap-1.5">
              <span className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                {t.priority}
              </span>
              <span className="font-mono-num text-lg font-bold">{Math.round(top.score)}</span>
              <ArrowUpRight
                className="h-4 w-4 opacity-40 transition group-hover:opacity-100"
                style={{ color: 'var(--ink)' }}
              />
            </div>

            <div className="flex flex-wrap justify-end gap-2 text-[11px] font-mono-num">
              {top.total_available_tokens !== null && (
                <span
                  className="rounded border px-2 py-0.5 font-semibold"
                  style={{ borderColor: 'var(--border-strong)', color: 'var(--ink)' }}
                >
                  {lang === 'ko' ? '총 ' : 'Total '}~{formatTokens(top.total_available_tokens)} tok
                </span>
              )}
              {top.total_available_value_usd !== null && top.total_available_value_usd > 0 && (
                <span
                  className="rounded border px-2 py-0.5"
                  style={{ borderColor: 'var(--border)', color: 'var(--ink-secondary)' }}
                >
                  ≈ ${Math.round(top.total_available_value_usd)}
                </span>
              )}
              {top.weekly_remaining !== null && (
                <span
                  className="rounded border px-2 py-0.5"
                  style={{ borderColor: 'var(--border)', color: 'var(--ink-secondary)' }}
                >
                  {lang === 'ko' ? '주간' : 'Wk'} {Math.round(top.weekly_remaining)}%
                </span>
              )}
              {top.banked_count > 0 && (
                <span
                  className="rounded border px-2 py-0.5 font-semibold"
                  style={{
                    borderColor:
                      top.earliest_banked_expiry_hours !== null &&
                      top.earliest_banked_expiry_hours <= 120
                        ? '#fecaca'
                        : 'var(--border)',
                    color:
                      top.earliest_banked_expiry_hours !== null &&
                      top.earliest_banked_expiry_hours <= 120
                        ? '#dc2626'
                        : 'var(--ink)',
                  }}
                >
                  {lang === 'ko' ? `리셋권 ${top.banked_count}개` : `${top.banked_count} Resets`}
                </span>
              )}
            </div>
          </div>
        </div>
      </div>

      {/* #2 & #3 compact rows */}
      {rest.length > 0 && (
        <div className="divide-y border-t" style={{ borderColor: 'var(--border)' }}>
          {rest.map((rec, idx) => {
            const meta = providerMeta(rec.provider);
            return (
              <div
                key={rec.account_id}
                onClick={() => onSelectAccount(rec.account_id)}
                className="flex cursor-pointer flex-wrap items-center justify-between gap-2 px-5 py-2.5 text-xs transition hover:opacity-85"
                style={{ borderColor: 'var(--border)' }}
              >
                <div className="flex min-w-0 items-center gap-2.5">
                  <span className="font-mono-num text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                    0{idx + 2}
                  </span>
                  <span
                    className="h-1.5 w-1.5 shrink-0 rounded-full"
                    style={{ backgroundColor: meta.dotColor }}
                  />
                  <span className="font-medium truncate">{maskIdentity(rec.label, privacy)}</span>
                  <span
                    className="shrink-0 rounded px-1.5 py-0.5 font-mono-num text-[10px] font-medium"
                    style={{ backgroundColor: 'var(--surface-subtle)', color: 'var(--ink-secondary)' }}
                  >
                    {rec.tier_label}
                  </span>
                </div>
                <div className="flex items-center gap-3 font-mono-num text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {rec.total_available_tokens !== null && (
                    <span style={{ color: 'var(--ink-secondary)' }}>
                      ~{formatTokens(rec.total_available_tokens)} tok
                    </span>
                  )}
                  {rec.weekly_remaining !== null && <span>{Math.round(rec.weekly_remaining)}%</span>}
                  {rec.banked_count > 0 && <span>BR {rec.banked_count}</span>}
                  <span className="font-semibold" style={{ color: 'var(--ink)' }}>
                    {Math.round(rec.score)}
                  </span>
                </div>
              </div>
            );
          })}
        </div>
      )}
    </section>
  );
}
