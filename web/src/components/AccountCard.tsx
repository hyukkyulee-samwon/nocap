import { useState } from 'react';
import { ChevronDown, ChevronUp, RefreshCw, Settings2, Trash2 } from 'lucide-react';
import type { PublicAccount } from '../types';
import { taskLabel, TEXT, type Lang } from '../i18n';
import {
  formatCountdown,
  formatMoney,
  formatRelativeTime,
  formatShortDate,
  formatTokens,
  maskIdentity,
  providerMeta,
  quotaFillColor,
} from '../utils';

interface Props {
  account: PublicAccount;
  lang: Lang;
  privacy: boolean;
  refreshing: boolean;
  onRefresh: () => void;
  onEdit: () => void;
  onDelete: () => void;
}

export function AccountCard({
  account,
  lang,
  privacy,
  refreshing,
  onRefresh,
  onEdit,
  onDelete,
}: Props) {
  const [showResets, setShowResets] = useState(false);
  const t = TEXT[lang];
  const meta = providerMeta(account.provider);
  const sourceText =
    account.source === 'oauth' || (account.source as string) === 'o_auth'
      ? 'OAuth'
      : account.source === 'local_auto'
        ? lang === 'ko'
          ? '로컬'
          : 'Local'
        : lang === 'ko'
          ? '수동'
          : 'Manual';

  const earliestReset = account.banked_resets[0] ?? null;
  const earliestUrgent =
    account.earliest_banked_expiry_hours !== null && account.earliest_banked_expiry_hours <= 120;

  const pace = account.token_estimate.burn_pace;
  const maxDaily = pace
    ? Math.max(...pace.daily_history.map((d) => d.tokens), 1)
    : 1;

  return (
    <article
      className={`overflow-hidden rounded-xl border transition ${!account.enabled ? 'opacity-50' : ''}`}
      style={{
        backgroundColor: 'var(--surface)',
        borderColor: 'var(--border)',
      }}
    >
      {/* Top Row */}
      <div className="flex items-start justify-between gap-3 px-4 pt-4 pb-3">
        <div className="min-w-0">
          <div className="flex flex-wrap items-center gap-1.5">
            <span
              className="h-2 w-2 shrink-0 rounded-full"
              style={{ backgroundColor: meta.dotColor }}
            />
            <span className="text-xs font-medium" style={{ color: 'var(--ink-secondary)' }}>
              {meta.name}
            </span>
            <span
              className="rounded border px-1.5 py-0.5 font-mono-num text-[10px] font-semibold"
              style={{
                borderColor: 'var(--border-strong)',
                backgroundColor: 'var(--surface-subtle)',
                color: 'var(--ink)',
              }}
            >
              {account.token_estimate.tier_label}
            </span>
            <span className="text-[10px]" style={{ color: 'var(--ink-muted)' }}>
              {sourceText}
            </span>
          </div>

          <h3 className="mt-1 truncate text-sm font-semibold">
            {maskIdentity(account.label, privacy)}
          </h3>
          <div className="mt-0.5 flex flex-wrap items-center gap-1.5 text-[11px]" style={{ color: 'var(--ink-muted)' }}>
            <span className="truncate">{account.native_app_note}</span>
            {account.task_tags.slice(0, 3).map((tag) => (
              <span
                key={tag}
                className="rounded px-1.5 py-0.2 text-[10px]"
                style={{ backgroundColor: 'var(--surface-subtle)', color: 'var(--ink-secondary)' }}
              >
                {taskLabel(tag, lang)}
              </span>
            ))}
          </div>
        </div>

        <div className="flex shrink-0 items-center gap-0.5">
          <span
            className="mr-1.5 font-mono-num text-xs font-semibold"
            style={{ color: 'var(--ink-secondary)' }}
            title={t.priority}
          >
            {Math.round(account.burn_score)}
            {lang === 'ko' ? '점' : ''}
          </span>
          <button
            onClick={onRefresh}
            disabled={refreshing}
            title={t.refresh}
            className="rounded-md p-1.5 transition hover:opacity-80 cursor-pointer disabled:opacity-40"
            style={{ color: 'var(--ink-muted)' }}
          >
            <RefreshCw className={`h-3.5 w-3.5 ${refreshing ? 'animate-spin' : ''}`} />
          </button>
          <button
            onClick={onEdit}
            title="Edit"
            className="rounded-md p-1.5 transition hover:opacity-80 cursor-pointer"
            style={{ color: 'var(--ink-muted)' }}
          >
            <Settings2 className="h-3.5 w-3.5" />
          </button>
          <button
            onClick={onDelete}
            title="Delete"
            className="rounded-md p-1.5 transition hover:text-red-500 cursor-pointer"
            style={{ color: 'var(--ink-muted)' }}
          >
            <Trash2 className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      {/* Error */}
      {account.last_error && (
        <div
          className="mx-4 mb-3 rounded-lg border px-2.5 py-1.5 text-[11px]"
          style={{ borderColor: '#fecaca', backgroundColor: 'rgba(220,38,38,0.06)', color: '#dc2626' }}
        >
          {account.last_error}
        </div>
      )}

      {/* Quota Progress Rows */}
      <div className="space-y-3 px-4 pb-3.5">
        {account.windows.length === 0 ? (
          <div className="py-2 text-xs" style={{ color: 'var(--ink-muted)' }}>
            {lang === 'ko' ? '조회된 쿼터 없음 · 설정에서 수동 입력 가능' : 'No quota windows'}
          </div>
        ) : (
          account.windows.map((w) => {
            const pct = w.remaining_percent !== null ? Math.round(w.remaining_percent) : null;
            return (
              <div key={w.id}>
                <div className="flex items-baseline justify-between gap-2 text-xs">
                  <span className="font-medium" style={{ color: 'var(--ink-secondary)' }}>
                    {w.label}
                  </span>
                  <div className="flex items-baseline gap-2.5 font-mono-num">
                    {w.resets_at && (
                      <span
                        className="text-[11px]"
                        style={{ color: 'var(--ink-muted)' }}
                        title={formatShortDate(w.resets_at, lang)}
                      >
                        {formatCountdown(w.resets_at, lang)}
                      </span>
                    )}
                    <span className="w-9 text-right font-semibold">
                      {pct !== null ? `${pct}%` : '—'}
                    </span>
                  </div>
                </div>
                <div
                  className="mt-1.5 h-1.5 w-full overflow-hidden rounded-full"
                  style={{ backgroundColor: 'var(--surface-subtle)' }}
                >
                  <div
                    className="h-full rounded-full transition-all duration-300"
                    style={{
                      width: `${pct ?? 0}%`,
                      backgroundColor: quotaFillColor(w.remaining_percent),
                    }}
                  />
                </div>
              </div>
            );
          })
        )}

        {/* Estimated Remaining Tokens & Value (incl. Banked Resets) */}
        {account.token_estimate.total_available_tokens !== null && (
          <div
            className="space-y-1.5 rounded-lg border px-2.5 py-2 text-[11px]"
            style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div>
                <span style={{ color: 'var(--ink-muted)' }}>
                  {account.token_estimate.banked_reset_tokens > 0
                    ? lang === 'ko'
                      ? '총 가용(리셋권 포함) '
                      : 'Total (incl. resets) '
                    : lang === 'ko'
                      ? '예상 잔여 '
                      : 'Est. remaining '}
                </span>
                <strong className="font-mono-num">
                  ~{formatTokens(account.token_estimate.total_available_tokens)} tok
                </strong>
                <span className="ml-1.5 text-[10px]" style={{ color: 'var(--ink-muted)' }}>
                  (
                  {account.token_estimate.estimation_source === 'calibrated'
                    ? lang === 'ko'
                      ? '실측 보정'
                      : 'calibrated'
                    : account.token_estimate.estimation_source === 'custom'
                      ? lang === 'ko'
                        ? '직접 지정'
                        : 'custom'
                      : lang === 'ko'
                        ? '플랜 기준'
                        : 'baseline'}
                  )
                </span>
              </div>
              {account.token_estimate.total_available_value_usd !== null &&
                account.token_estimate.total_available_value_usd > 0 && (
                  <span className="font-mono-num font-medium" style={{ color: 'var(--ink-secondary)' }}>
                    ≈ ${Math.round(account.token_estimate.total_available_value_usd)}
                  </span>
                )}
            </div>

            {account.token_estimate.banked_reset_tokens > 0 &&
              account.token_estimate.remaining_weekly_tokens !== null && (
                <div className="font-mono-num text-[10px]" style={{ color: 'var(--ink-muted)' }}>
                  {lang === 'ko' ? '현재' : 'Now'} ~{formatTokens(account.token_estimate.remaining_weekly_tokens)} +{' '}
                  {lang === 'ko' ? '리셋권' : 'Resets'} ~{formatTokens(account.token_estimate.banked_reset_tokens)}
                </div>
              )}

            {/* 7-day Sparkline + Burn Pace Forecast */}
            {pace && (
              <div
                className="flex items-end justify-between gap-3 border-t pt-1.5"
                style={{ borderColor: 'var(--border)' }}
              >
                <div className="min-w-0 text-[10px] leading-snug">
                  <div className="font-mono-num" style={{ color: 'var(--ink-secondary)' }}>
                    {lang === 'ko' ? '일평균' : 'Avg'} {formatTokens(pace.avg_daily_tokens)}/d ·{' '}
                    {lang === 'ko' ? '권장' : 'Need'} {formatTokens(pace.required_daily_tokens)}/d
                  </div>
                  <div
                    className="font-medium"
                    style={{
                      color:
                        pace.status === 'under_burning'
                          ? '#d97706'
                          : pace.status === 'over_burning'
                            ? '#dc2626'
                            : '#16a34a',
                    }}
                  >
                    {pace.status === 'under_burning'
                      ? `${t.underBurning} (~${formatTokens(pace.projected_waste_tokens)} tok)`
                      : pace.status === 'over_burning'
                        ? `${t.overBurning}${pace.projected_days_to_empty ? ` (~${pace.projected_days_to_empty}d)` : ''}`
                        : t.onTrack}
                  </div>
                </div>

                {/* Tiny crisp 7-bar sparkline */}
                <div className="flex h-6 shrink-0 items-end gap-0.5" title="7-day daily token usage">
                  {pace.daily_history.map((b) => {
                    const h = Math.max(15, Math.round((b.tokens / maxDaily) * 100));
                    return (
                      <div
                        key={b.date}
                        title={`${b.date}: ${formatTokens(b.tokens)} tok`}
                        className="w-1.5 rounded-t-xs"
                        style={{
                          height: `${h}%`,
                          backgroundColor: 'var(--ink-secondary)',
                          opacity: 0.75,
                        }}
                      />
                    );
                  })}
                </div>
              </div>
            )}
          </div>
        )}

        {account.extra_credits_balance !== null && (
          <div className="flex items-center justify-between text-xs pt-0.5">
            <span style={{ color: 'var(--ink-muted)' }}>Extra Usage</span>
            <span className="font-mono-num font-medium">
              {account.extra_credits_balance.toLocaleString()} credits
            </span>
          </div>
        )}
      </div>

      {/* Banked Reset Inline Row */}
      {account.banked_resets.length > 0 && (
        <div className="border-t px-4 py-2.5" style={{ borderColor: 'var(--border)' }}>
          <button
            type="button"
            onClick={() => setShowResets((v) => !v)}
            className="flex w-full items-center justify-between text-left text-xs cursor-pointer"
          >
            <div className="flex items-center gap-2">
              <span className="font-medium">Banked Reset</span>
              <span className="font-mono-num font-semibold">
                {account.banked_resets.length}
                {lang === 'ko' ? '개' : ''}
              </span>
            </div>
            <div className="flex items-center gap-1.5 font-mono-num text-[11px]">
              <span style={{ color: earliestUrgent ? '#dc2626' : 'var(--ink-muted)' }}>
                {earliestReset?.expires_at
                  ? `${lang === 'ko' ? '최단 만료' : 'Soonest'} ${formatCountdown(earliestReset.expires_at, lang)}`
                  : lang === 'ko'
                    ? '만료일 미지정'
                    : 'No expiry'}
              </span>
              {showResets ? (
                <ChevronUp className="h-3.5 w-3.5" style={{ color: 'var(--ink-muted)' }} />
              ) : (
                <ChevronDown className="h-3.5 w-3.5" style={{ color: 'var(--ink-muted)' }} />
              )}
            </div>
          </button>

          {showResets && (
            <div className="mt-2 space-y-1 border-t pt-2" style={{ borderColor: 'var(--border)' }}>
              {account.banked_resets.map((br) => (
                <div
                  key={br.id}
                  className="flex items-center justify-between text-[11px]"
                  style={{ color: 'var(--ink-secondary)' }}
                >
                  <span className="truncate">{br.label}</span>
                  <span className="font-mono-num shrink-0" style={{ color: 'var(--ink-muted)' }}>
                    {br.expires_at
                      ? `${formatCountdown(br.expires_at, lang)} (${formatShortDate(br.expires_at, lang)})`
                      : '—'}
                  </span>
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {/* Footer */}
      <div
        className="flex items-center justify-between gap-2 border-t px-4 py-2.5 text-[11px]"
        style={{
          borderColor: 'var(--border)',
          backgroundColor: 'var(--surface-subtle)',
          color: 'var(--ink-muted)',
        }}
      >
        <div className="flex items-center gap-2">
          {account.next_renewal_iso ? (
            <span className="font-mono-num">
              {lang === 'ko' ? '재결제' : 'Renew'} {account.next_renewal_iso}{' '}
              <strong
                style={{
                  color: (account.renewal_days_left ?? 99) <= 5 ? '#d97706' : 'var(--ink)',
                }}
              >
                D-{account.renewal_days_left}
              </strong>
            </span>
          ) : (
            <button onClick={onEdit} className="hover:underline cursor-pointer">
              {lang === 'ko' ? '재결제일 입력' : 'Set renewal'}
            </button>
          )}
        </div>

        <div className="flex items-center gap-2.5 font-mono-num">
          {account.billing.monthly_cost !== null ? (
            <span style={{ color: 'var(--ink-secondary)' }}>
              {formatMoney(account.billing.monthly_cost, account.billing.currency)}/mo
            </span>
          ) : (
            account.token_estimate.effective_monthly_usd > 0 && (
              <span style={{ color: 'var(--ink-muted)' }}>
                ~${Math.round(account.token_estimate.effective_monthly_usd)}/mo
              </span>
            )
          )}
          <span>{formatRelativeTime(account.last_synced_at, lang)}</span>
        </div>
      </div>
    </article>
  );
}
