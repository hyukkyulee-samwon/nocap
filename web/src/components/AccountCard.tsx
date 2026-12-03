import { useState } from 'react';
import { Activity, AlertCircle, ArrowLeftRight, ChevronDown, ChevronUp, ExternalLink, Play, RefreshCw, Settings2, Trash2, WifiOff, Zap } from 'lucide-react';
import type { PublicAccount } from '../types';
import { TEXT, type Lang } from '../i18n';
import {
  formatCalendarDate,
  formatCountdown,
  formatMoney,
  formatRelativeTime,
  formatShortDate,
  formatTokens,
  formatUserFriendlyError,
  maskIdentity,
  providerMeta,
  quotaFillColor,
} from '../utils';

interface Props {
  account: PublicAccount;
  rank?: number;
  lang: Lang;
  privacy: boolean;
  refreshing: boolean;
  activating?: boolean;
  probingReset?: boolean;
  redeemingCreditId?: string | null;
  starting5hWindowId?: string | null;
  autoStart5hEnabled?: boolean;
  onRefresh: () => void;
  onEdit: () => void;
  onDelete: () => void;
  onActivateCodex?: () => void;
  onProbeReset?: () => void;
  onOpenUsage?: () => void;
  onUseBankedReset?: (creditId: string) => void;
  onStart5hWindow?: (windowId: string) => void;
}

const BROWSER_SHORT_NAMES: Record<string, string> = {
  comet: 'Comet',
  firefox: 'Firefox',
  chrome: 'Chrome',
  brave: 'Brave',
  safari: 'Safari',
  arc: 'Arc',
  dia: 'Dia',
  edge: 'Edge',
  zen: 'Zen',
};

export function AccountCard({
  account,
  rank,
  lang,
  privacy,
  refreshing,
  activating = false,
  probingReset = false,
  redeemingCreditId = null,
  starting5hWindowId = null,
  autoStart5hEnabled = false,
  onRefresh,
  onEdit,
  onDelete,
  onActivateCodex,
  onProbeReset,
  onOpenUsage,
  onUseBankedReset,
  onStart5hWindow,
}: Props) {
  const [showResets, setShowResets] = useState(false);
  const t = TEXT[lang];
  const meta = providerMeta(account.provider);
  const browserLabel = account.preferred_browser
    ? (BROWSER_SHORT_NAMES[account.preferred_browser] ?? account.preferred_browser)
    : null;
  const primaryCodexAtZero =
    account.provider === 'codex' &&
    account.windows.some((w) => {
      const wl = w.label.toLowerCase();
      if (wl.includes('spark')) return false;
      const isWeekly =
        (w.window_seconds !== null && w.window_seconds >= 86400) ||
        wl.includes('weekly') ||
        wl.includes('7d');
      return isWeekly && w.remaining_percent !== null && w.remaining_percent <= 1;
    });

  const earliestReset = account.banked_resets[0] ?? null;
  const earliestUrgent =
    account.earliest_banked_expiry_hours !== null && account.earliest_banked_expiry_hours <= 120;

  const pace = account.token_estimate.burn_pace;
  const maxDaily = pace ? Math.max(...pace.daily_history.map((d) => d.tokens), 1) : 1;

  return (
    <article
      className={`bento-card flex flex-col justify-between overflow-hidden transition ${!account.enabled ? 'opacity-50' : ''}`}
    >
      <div className="p-4 sm:p-5">
        {/* Row 1: Identity & Actions */}
        <div className="flex items-start justify-between gap-2">
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-1.5">
              {rank !== undefined && (
                <span
                  className="font-mono-num text-[11px] font-bold"
                  style={{ color: 'var(--ink-muted)' }}
                >
                  #{rank}
                </span>
              )}
              <span
                className="inline-flex shrink-0 items-center gap-1.5 rounded-full px-2 py-0.5 text-[11px] font-semibold"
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
              <span
                className="rounded-md px-1.5 py-0.5 font-mono-num text-[10px] font-semibold"
                style={{ backgroundColor: 'var(--surface-subtle)', color: 'var(--ink)' }}
              >
                {account.token_estimate.tier_label}
              </span>
              {account.provider === 'codex' && account.is_active_local && (
                <span
                  className="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-semibold"
                  style={{ backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }}
                  title={
                    lang === 'ko'
                      ? '현재 ~/.codex/auth.json에 활성화된 Codex 계정입니다'
                      : 'Currently active account in ~/.codex/auth.json'
                  }
                >
                  <span className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: 'var(--ok-ink)' }} />
                  {lang === 'ko' ? '활성' : 'Active'}
                </span>
              )}
              {account.provider === 'codex' &&
                !account.is_active_local &&
                account.has_credentials &&
                onActivateCodex && (
                  <button
                    type="button"
                    disabled={activating}
                    onClick={onActivateCodex}
                    title={
                      lang === 'ko'
                        ? '~/.codex/auth.json을 이 계정으로 전환하고 로컬 Codex 백그라운드 서버를 재시작합니다 (새 Codex CLI 세션 즉시 적용 · Codex 앱은 재시작 필요)'
                        : 'Switch ~/.codex/auth.json and restart local Codex background daemon (new CLI sessions apply immediately · restart Codex App if open)'
                    }
                    className="inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[10px] font-semibold transition hover:opacity-80 cursor-pointer disabled:opacity-45"
                    style={{
                      backgroundColor: 'var(--surface)',
                      borderColor: 'var(--border-strong)',
                      color: 'var(--ink-secondary)',
                    }}
                  >
                    <ArrowLeftRight className="h-2.5 w-2.5" />
                    {activating
                      ? lang === 'ko'
                        ? '전환 중...'
                        : 'Switching...'
                      : lang === 'ko'
                        ? 'Codex CLI 전환'
                        : 'Switch CLI'}
                  </button>
                )}
            </div>
            <h3 className="mt-1.5 truncate text-sm font-semibold tracking-tight">
              {maskIdentity(account.label, privacy)}
            </h3>
            <div className="mt-0.5 flex flex-wrap items-center gap-1.5 text-[11px]" style={{ color: 'var(--ink-muted)' }}>
              <span className="truncate">{account.native_app_note}</span>
              {onOpenUsage && (
                <>
                  <span>·</span>
                  <button
                    type="button"
                    onClick={onOpenUsage}
                    className="inline-flex shrink-0 items-center gap-0.5 font-medium transition hover:underline cursor-pointer"
                    style={{ color: 'var(--ink-secondary)' }}
                    title={
                      lang === 'ko'
                        ? browserLabel
                          ? `${browserLabel}에서 이 계정의 공식 사용량 페이지를 엽니다`
                          : '기본 브라우저에서 공식 사용량 페이지를 엽니다 (설정에서 계정별 브라우저 지정 가능)'
                        : browserLabel
                          ? `Open official Usage page in ${browserLabel}`
                          : 'Open official Usage page in default browser (assign per-account browser in Edit)'
                    }
                  >
                    {browserLabel ? `${browserLabel} Usage` : 'Usage'}
                    <ExternalLink className="h-2.5 w-2.5" />
                  </button>
                </>
              )}
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-0.5">
            <span
              className="mr-1 rounded-md px-1.5 py-0.5 font-mono-num text-[11px] font-bold"
              style={{ backgroundColor: 'var(--surface-subtle)', color: 'var(--ink)' }}
              title={t.priority}
            >
              {Math.round(account.burn_score)}
            </span>
            <button
              onClick={onRefresh}
              disabled={refreshing}
              title={t.refresh}
              className="rounded-md p-1.5 transition hover:opacity-75 cursor-pointer disabled:opacity-40"
              style={{ color: 'var(--ink-muted)' }}
            >
              <RefreshCw className={`h-3.5 w-3.5 ${refreshing ? 'animate-spin' : ''}`} />
            </button>
            <button
              onClick={onEdit}
              title="Edit"
              className="rounded-md p-1.5 transition hover:opacity-75 cursor-pointer"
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
        {account.last_error && (() => {
          const friendly = formatUserFriendlyError(account.last_error, lang);
          return (
            <div
              className="mt-3 flex items-start justify-between gap-2 rounded-lg border px-2.5 py-2 text-[11px]"
              style={{
                borderColor: 'var(--danger-border)',
                backgroundColor: 'var(--danger-bg)',
                color: 'var(--danger-ink)',
              }}
              title={account.last_error}
            >
              <div className="flex min-w-0 items-start gap-1.5">
                {friendly.isNetwork ? (
                  <WifiOff className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                ) : (
                  <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                )}
                <div className="min-w-0">
                  <div className="font-semibold leading-snug">{friendly.title}</div>
                  {friendly.hint && (
                    <div className="mt-0.5 leading-snug opacity-85">{friendly.hint}</div>
                  )}
                </div>
              </div>
              <button
                type="button"
                onClick={onRefresh}
                disabled={refreshing}
                className="shrink-0 rounded-md border px-2 py-0.5 text-[10.5px] font-semibold transition hover:opacity-80 cursor-pointer disabled:opacity-40"
                style={{
                  backgroundColor: 'var(--surface)',
                  borderColor: 'var(--danger-border)',
                  color: 'var(--ink)',
                }}
              >
                {lang === 'ko' ? '다시 시도' : 'Retry'}
              </button>
            </div>
          );
        })()}

        {/* Row 2: Big Scannable Token Figure + Inline 7d Sparkline */}
        {account.token_estimate.total_available_tokens !== null && (
          <div className="mt-4 flex items-end justify-between gap-3">
            <div>
              <div className="flex items-baseline gap-1.5">
                <span className="font-mono-num text-2xl font-bold tracking-tight">
                  ~{formatTokens(account.token_estimate.total_available_tokens)}
                </span>
                <span className="text-xs font-medium" style={{ color: 'var(--ink-muted)' }}>
                  tok
                </span>
                {account.token_estimate.total_available_value_usd !== null &&
                  account.token_estimate.total_available_value_usd > 0 && (
                    <span
                      className="ml-1 font-mono-num text-xs font-medium"
                      style={{ color: 'var(--ink-secondary)' }}
                    >
                      ≈ ${Math.round(account.token_estimate.total_available_value_usd)}
                    </span>
                  )}
              </div>
              <div className="mt-0.5 font-mono-num text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                {account.token_estimate.banked_reset_tokens > 0 &&
                account.token_estimate.remaining_weekly_tokens !== null ? (
                  <>
                    {lang === 'ko' ? '현재' : 'Now'} ~{formatTokens(account.token_estimate.remaining_weekly_tokens)} +{' '}
                    {lang === 'ko' ? '리셋권' : 'Resets'} ~{formatTokens(account.token_estimate.banked_reset_tokens)}
                  </>
                ) : account.token_estimate.estimation_source === 'calibrated' ? (
                  lang === 'ko' ? '실측 보정됨' : 'Calibrated from usage'
                ) : (
                  lang === 'ko' ? '플랜 티어 기준 추정' : 'Estimated from tier'
                )}
              </div>
            </div>

            {pace && (
              <div className="flex flex-col items-end gap-1">
                <div className="flex h-7 items-end gap-0.5" title="7-day daily usage">
                  {pace.daily_history.map((b, idx) => {
                    const h = Math.max(16, Math.round((b.tokens / maxDaily) * 100));
                    const isLatest = idx === pace.daily_history.length - 1;
                    return (
                      <div
                        key={b.date}
                        title={`${b.date}: ${formatTokens(b.tokens)} tok`}
                        className="w-1.5 rounded-t-xs transition-all"
                        style={{
                          height: `${h}%`,
                          backgroundColor: isLatest ? meta.dotColor : 'var(--ink-muted)',
                          opacity: isLatest ? 0.95 : 0.45,
                        }}
                      />
                    );
                  })}
                </div>
                <span
                  className="font-mono-num text-[10px] font-medium"
                  style={{
                    color:
                      pace.status === 'under_burning'
                        ? 'var(--warn-ink)'
                        : pace.status === 'over_burning'
                          ? 'var(--danger-ink)'
                          : 'var(--ok-ink)',
                  }}
                >
                  {formatTokens(pace.avg_daily_tokens)}/d ·{' '}
                  {pace.status === 'under_burning'
                    ? t.underBurning
                    : pace.status === 'over_burning'
                      ? `${t.overBurning}${pace.projected_days_to_empty ? ` ~${pace.projected_days_to_empty}d` : ''}`
                      : t.onTrack}
                </span>
              </div>
            )}
          </div>
        )}

        {/* Row 3: Thick, Crisp Quota Progress Bars */}
        <div className="mt-4 space-y-2.5">
          {account.windows.length === 0 ? (
            <div className="py-1 text-xs" style={{ color: 'var(--ink-muted)' }}>
              {lang === 'ko' ? '조회된 쿼터 없음' : 'No quota windows'}
            </div>
          ) : (
            account.windows.map((w) => {
              const pct = w.remaining_percent !== null ? Math.round(w.remaining_percent) : null;
              const wl = w.label.toLowerCase();
              const is5hWin =
                ((w.window_seconds !== null && w.window_seconds <= 21600) ||
                  wl.includes('5h') ||
                  wl.includes('session')) &&
                !wl.includes('spark') &&
                !wl.includes('fable');
              const clockStopped = !w.resets_at || new Date(w.resets_at).getTime() <= Date.now();
              const hasWeeklyRoom = !account.windows.some((ow) => {
                const owl = ow.label.toLowerCase();
                if (owl.includes('spark') || owl.includes('fable')) return false;
                const isWk =
                  (ow.window_seconds !== null && ow.window_seconds >= 86400) ||
                  owl.includes('weekly') ||
                  owl.includes('7d');
                if (!isWk) return false;
                if (account.provider === 'antigravity') {
                  const targetIs3p = wl.includes('3p') || wl.includes('claude');
                  const owIs3p = owl.includes('3p') || owl.includes('claude');
                  if (targetIs3p !== owIs3p) return false;
                }
                return ow.remaining_percent !== null && ow.remaining_percent <= 1;
              });
              const canStart5h =
                is5hWin &&
                clockStopped &&
                hasWeeklyRoom &&
                (account.has_credentials || account.provider === 'antigravity') &&
                w.remaining_percent !== null &&
                w.remaining_percent >= 99 &&
                Boolean(onStart5hWindow);
              const startingThis = starting5hWindowId === w.id;
              const localResetTip = w.resets_at
                ? `${lang === 'ko' ? '리셋: ' : 'Resets '}${formatShortDate(w.resets_at, lang, true)}`
                : undefined;
              return (
                <div key={w.id} title={localResetTip}>
                  <div className="flex items-center justify-between gap-2 text-xs">
                    <span className="min-w-0 truncate font-medium" style={{ color: 'var(--ink-secondary)' }}>
                      {w.label}
                    </span>
                    <div className="flex shrink-0 items-center gap-2 font-mono-num">
                      {canStart5h ? (
                        <button
                          type="button"
                          disabled={startingThis}
                          onClick={(e) => {
                            e.stopPropagation();
                            onStart5hWindow?.(w.id);
                          }}
                          title={
                            autoStart5hEnabled
                              ? lang === 'ko'
                                ? '자동 시동이 켜져 있어 수 초 내 백그라운드에서 자동 시작됩니다 (클릭 시 즉시 실행)'
                                : 'Auto-start is enabled and will start automatically within seconds (click to run immediately)'
                              : lang === 'ko'
                                ? '최소 프롬프트(1토큰)를 전송해 5시간 롤링 리셋 시계를 지금 바로 시작합니다'
                                : 'Send a tiny 1-token ping to start this 5h rolling reset clock right now'
                          }
                          className="inline-flex items-center gap-1 rounded-full border px-2 py-0.5 font-sans text-[10px] font-semibold transition hover:opacity-80 cursor-pointer disabled:opacity-45"
                          style={
                            autoStart5hEnabled
                              ? {
                                  backgroundColor: 'var(--ok-bg)',
                                  borderColor: 'transparent',
                                  color: 'var(--ok-ink)',
                                }
                              : {
                                  backgroundColor: 'var(--surface)',
                                  borderColor: 'var(--border-strong)',
                                  color: 'var(--ink)',
                                }
                          }
                        >
                          {startingThis || autoStart5hEnabled ? (
                            <RefreshCw className="h-2.5 w-2.5 animate-spin" />
                          ) : (
                            <Play className="h-2.5 w-2.5 fill-current" />
                          )}
                          {startingThis
                            ? lang === 'ko'
                              ? '시동 중...'
                              : 'Starting...'
                            : autoStart5hEnabled
                              ? lang === 'ko'
                                ? '자동 시동 중...'
                                : 'Auto-starting...'
                              : lang === 'ko'
                                ? '5h 시동'
                                : 'Start 5h'}
                        </button>
                      ) : (
                        w.resets_at && (
                          <span className="text-[10.5px]" style={{ color: 'var(--ink-muted)' }}>
                            {formatCountdown(w.resets_at, lang)} · {formatShortDate(w.resets_at, lang)}
                          </span>
                        )
                      )}
                      <span className="w-9 text-right text-xs font-bold">
                        {pct !== null ? `${pct}%` : '—'}
                      </span>
                    </div>
                  </div>
                  <div
                    className="mt-1.5 h-2 w-full overflow-hidden rounded-full"
                    style={{ backgroundColor: 'var(--surface-subtle)' }}
                  >
                    <div
                      className="h-full rounded-full transition-all duration-300"
                      style={{
                        width: `${Math.max(0, Math.min(100, pct ?? 0))}%`,
                        backgroundColor: quotaFillColor(w.remaining_percent),
                      }}
                    />
                  </div>
                </div>
              );
            })
          )}
        </div>

        {/* Depleted Codex Reset-Check Action Strip (CLI untouched) */}
        {primaryCodexAtZero && account.has_credentials && onProbeReset && (
          <div className="mt-3 flex flex-wrap items-center justify-between gap-2 rounded-lg border px-2.5 py-1.5" style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}>
            <span className="text-[10.5px]" style={{ color: 'var(--ink-secondary)' }}>
              {lang === 'ko' ? 'CLI 미전환 · 리셋 반영 확인' : 'Check reset (CLI untouched)'}
            </span>
            <div className="flex items-center gap-1.5">
              {onOpenUsage && (
                <button
                  type="button"
                  onClick={onOpenUsage}
                  className="inline-flex items-center gap-1 rounded-md border px-2 py-0.5 text-[10px] font-medium transition hover:opacity-80 cursor-pointer"
                  style={{
                    backgroundColor: 'var(--surface)',
                    borderColor: 'var(--border-strong)',
                    color: 'var(--ink-secondary)',
                  }}
                  title={
                    lang === 'ko'
                      ? browserLabel
                        ? `${browserLabel}에서 공식 Usage 페이지 열기 (크레딧 차감 없음)`
                        : '브라우저에서 공식 Usage 페이지 열기 (크레딧 차감 없음)'
                      : browserLabel
                        ? `Open Usage page in ${browserLabel} (zero credits used)`
                        : 'Open Usage page in browser (zero credits used)'
                  }
                >
                  <ExternalLink className="h-2.5 w-2.5" />
                  {browserLabel ? `${browserLabel}` : 'Usage'}
                </button>
              )}
              <button
                type="button"
                disabled={probingReset}
                onClick={onProbeReset}
                className="inline-flex items-center gap-1 rounded-md border px-2 py-0.5 text-[10px] font-semibold transition hover:opacity-80 cursor-pointer disabled:opacity-45"
                style={{
                  backgroundColor: 'var(--surface)',
                  borderColor: 'var(--border-strong)',
                  color: 'var(--ink)',
                }}
                title={
                  lang === 'ko'
                    ? 'Codex CLI 계정은 바꾸지 않고 이 계정 토큰으로 1토큰(store:false) 확인 요청을 보내 리셋 반영 여부를 확인합니다'
                    : 'Send a 1-token direct probe (store:false) with this account token without switching Codex CLI'
                }
              >
                <Activity className={`h-2.5 w-2.5 ${probingReset ? 'animate-pulse' : ''}`} />
                {probingReset
                  ? lang === 'ko'
                    ? '확인 중...'
                    : 'Probing...'
                  : lang === 'ko'
                    ? '1토큰 리셋 확인'
                    : 'Probe Reset'}
              </button>
            </div>
          </div>
        )}

        {/* Row 4: Sleek Banked Reset Pill Bar (if any) */}
        {account.banked_resets.length > 0 && (
          <div
            className="mt-4 overflow-hidden rounded-xl border"
            style={{
              borderColor: earliestUrgent ? 'var(--danger-border)' : 'var(--border)',
              backgroundColor: earliestUrgent ? 'var(--danger-bg)' : 'var(--surface-subtle)',
            }}
          >
            <button
              type="button"
              onClick={() => setShowResets((v) => !v)}
              className="flex w-full items-center justify-between px-3 py-2 text-left text-xs cursor-pointer"
            >
              <div className="flex items-center gap-1.5 font-semibold">
                <span style={{ color: earliestUrgent ? 'var(--danger-ink)' : 'var(--ink)' }}>
                  {account.banked_resets.length}{' '}
                  {lang === 'ko'
                    ? 'Banked Reset'
                    : account.banked_resets.length === 1
                      ? 'Banked Reset'
                      : 'Banked Resets'}
                </span>
              </div>
              <div className="flex items-center gap-1 font-mono-num text-[11px]">
                <span
                  className="font-medium"
                  style={{ color: earliestUrgent ? 'var(--danger-ink)' : 'var(--ink-secondary)' }}
                >
                  {earliestReset?.expires_at
                    ? `${lang === 'ko' ? '최단' : 'Next'} ${formatCountdown(earliestReset.expires_at, lang)} (${formatShortDate(earliestReset.expires_at, lang)})`
                    : lang === 'ko'
                      ? '만료 미지정'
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
              <div
                className="space-y-1.5 border-t px-3 py-2"
                style={{
                  borderColor: earliestUrgent ? 'var(--danger-border)' : 'var(--border)',
                  backgroundColor: 'var(--surface)',
                }}
              >
                {account.banked_resets.map((br) => (
                  <div
                    key={br.id}
                    className="flex items-center justify-between gap-2 text-[11px]"
                    style={{ color: 'var(--ink-secondary)' }}
                  >
                    <span className="truncate font-medium" title={br.label}>
                      {br.label}
                    </span>
                    <div className="flex shrink-0 items-center gap-2">
                      <span className="font-mono-num" style={{ color: 'var(--ink-muted)' }}>
                        {br.expires_at
                          ? `${formatCountdown(br.expires_at, lang)} · ${formatShortDate(br.expires_at, lang, true)}`
                          : '—'}
                      </span>
                      {((account.provider === 'codex' && br.source === 'codex_api') ||
                        (account.provider === 'claude' &&
                          br.source === 'claude_api' &&
                          (br.usable_now === true || br.use_requires_limit === false))) &&
                        onUseBankedReset && (
                          <button
                            type="button"
                            disabled={redeemingCreditId === br.id}
                            onClick={() => onUseBankedReset(br.id)}
                            title={
                              lang === 'ko'
                                ? '이 Banked Reset 크레딧 1개를 즉시 사용하여 현재 한도를 초기화합니다'
                                : 'Redeem this Banked Reset credit now to reset current quota'
                            }
                            className="inline-flex items-center gap-0.5 rounded-md border px-1.5 py-0.5 text-[10px] font-semibold transition hover:opacity-80 cursor-pointer disabled:opacity-45"
                            style={
                              account.provider === 'claude'
                                ? {
                                    backgroundColor: 'var(--ok-bg)',
                                    borderColor: 'transparent',
                                    color: 'var(--ok-ink)',
                                  }
                                : {
                                    backgroundColor: 'var(--surface-subtle)',
                                    borderColor: 'var(--border-strong)',
                                    color: 'var(--ink)',
                                  }
                            }
                          >
                            <Zap className="h-2.5 w-2.5" />
                            {redeemingCreditId === br.id
                              ? lang === 'ko'
                                ? '적용 중...'
                                : 'Applying...'
                              : lang === 'ko'
                                ? '사용'
                                : 'Redeem'}
                          </button>
                        )}
                      {account.provider === 'claude' &&
                        br.source === 'claude_api' &&
                        br.usable_now !== true &&
                        br.use_requires_limit !== false && (
                          <span
                            title={
                              lang === 'ko'
                                ? '5시간 또는 주간 한도가 0%에 도달하면 자동으로 사용 버튼이 활성화됩니다'
                                : 'Unlocks automatically when your 5h or weekly quota hits 0%'
                            }
                            className="rounded-md border px-1.5 py-0.5 text-[9.5px] font-medium"
                            style={{
                              backgroundColor: 'var(--surface-subtle)',
                              borderColor: 'var(--border)',
                              color: 'var(--ink-muted)',
                            }}
                          >
                            {lang === 'ko' ? '한도 도달 시 사용' : 'At limit'}
                          </span>
                        )}
                    </div>
                  </div>
                ))}
              </div>
            )}
          </div>
        )}
      </div>

      {/* Minimal Footer */}
      <div
        className="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5 text-[11px] sm:px-5"
        style={{
          borderTop: '1px solid var(--border)',
          color: 'var(--ink-muted)',
        }}
      >
        <div className="flex items-center gap-2 font-mono-num">
          {account.next_renewal_iso ? (
            <button
              type="button"
              onClick={onEdit}
              className="hover:underline cursor-pointer text-left"
              title={
                account.billing.renewal_source === 'api'
                  ? lang === 'ko'
                    ? 'OpenAI 구독 API 자동 동기화 (클릭해서 편집)'
                    : 'Auto-synced from OpenAI subscription API (click to edit)'
                  : account.billing.renewal_source === 'api_anchor'
                    ? lang === 'ko'
                      ? 'Claude 구독 시작일 기준 자동 추정 (결제일이 다르면 클릭해서 수정)'
                      : 'Inferred from Claude subscription start date (click to edit)'
                    : account.billing.renewal_source === 'play_store'
                      ? lang === 'ko'
                        ? 'Google Play 정기 결제 자동 동기화 (클릭해서 편집)'
                        : 'Auto-synced from Google Play Subscriptions (click to edit)'
                      : undefined
              }
            >
              {(account.billing.renewal_source === 'api' ||
                account.billing.renewal_source === 'play_store') &&
              !account.billing.auto_renew
                ? lang === 'ko'
                  ? '구독 만료'
                  : 'Ends'
                : lang === 'ko'
                  ? '재결제'
                  : 'Renews'}{' '}
              {formatCalendarDate(account.next_renewal_iso, lang)}
              {account.renewal_days_left !== null && (
                <>
                  {' '}
                  <strong
                    style={{
                      color: account.renewal_days_left <= 5 ? 'var(--warn-ink)' : 'var(--ink)',
                    }}
                  >
                    {account.renewal_days_left <= 0 ? 'D-Day' : `D-${account.renewal_days_left}`}
                  </strong>
                </>
              )}
            </button>
          ) : account.provider === 'antigravity' &&
            typeof window !== 'undefined' &&
            window.webkit?.messageHandlers?.nocapGoogleBilling ? (
            <button
              type="button"
              onClick={() =>
                window.webkit?.messageHandlers?.nocapGoogleBilling?.postMessage({
                  accountId: account.id,
                  email: account.email ?? null,
                  interactive: true,
                })
              }
              className="hover:underline cursor-pointer"
              title={
                lang === 'ko'
                  ? 'Google 정기 결제 팝업을 열어 결제일을 자동으로 읽어 옵니다'
                  : 'Open Google Subscriptions popup to auto-detect renewal date'
              }
            >
              {lang === 'ko' ? '재결제일 자동 인식' : 'Auto-detect renewal'}
            </button>
          ) : (
            <button type="button" onClick={onEdit} className="hover:underline cursor-pointer">
              {lang === 'ko' ? '재결제일 설정' : 'Set renewal'}
            </button>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-2 font-mono-num">
          {account.extra_credits_balance !== null && account.extra_credits_balance > 0 && (() => {
            const primaryAtZero = account.windows.some((w) => {
              const wl = w.label.toLowerCase();
              if (wl.includes('spark') || wl.includes('fable') || wl.includes('oauth')) return false;
              const isPrimary =
                (w.window_seconds !== null && w.window_seconds >= 18000) ||
                wl.includes('weekly') ||
                wl.includes('5h') ||
                wl.includes('session');
              return isPrimary && w.remaining_percent !== null && w.remaining_percent <= 1;
            });
            const isClaudeUsd = account.provider === 'claude';
            const balanceLabel = isClaudeUsd
              ? `$${account.extra_credits_balance.toFixed(2)}`
              : `${Math.round(account.extra_credits_balance).toLocaleString()} cr`;
            return (
              <span
                className={primaryAtZero ? 'rounded-full border px-1.5 py-0.5 text-[10px] font-semibold' : undefined}
                style={
                  primaryAtZero
                    ? {
                        backgroundColor: 'var(--warn-bg)',
                        borderColor: 'var(--warn-border)',
                        color: 'var(--warn-ink)',
                      }
                    : { color: 'var(--ink-secondary)' }
                }
                title={
                  primaryAtZero
                    ? lang === 'ko'
                      ? isClaudeUsd
                        ? '한도 0% 도달 — 현재 Claude Extra Usage(USD)가 차감되고 있습니다!'
                        : '한도 0% 도달 — 현재 Extra Credits가 차감되고 있습니다!'
                      : isClaudeUsd
                        ? 'Quota at 0% — requests are currently drawing down Claude Extra Usage (USD)!'
                        : 'Quota at 0% — requests are currently drawing down Extra Credits!'
                    : undefined
                }
              >
                {primaryAtZero ? '💳 ' : ''}
                {balanceLabel}
                {primaryAtZero ? (lang === 'ko' ? ' 차감 중' : ' overage') : ''}
              </span>
            );
          })()}
          <span className="inline-flex items-center gap-1">
            {account.billing.monthly_cost !== null
              ? `${formatMoney(account.billing.monthly_cost, account.billing.currency)}/mo`
              : account.token_estimate.effective_monthly_usd > 0
                ? `~$${Math.round(account.token_estimate.effective_monthly_usd)}/mo`
                : ''}
            {(account.billing.monthly_cost !== null ||
              Boolean(account.billing.plan_name) ||
              account.billing.custom_weekly_tokens != null) && (
              <button
                type="button"
                onClick={onEdit}
                title={
                  lang === 'ko'
                    ? '플랜/가격 수동 고정 중 (클릭해 자동 감지로 전환 가능)'
                    : 'Manual plan/price override active (click to switch back to Auto)'
                }
                className="rounded px-1 py-0.5 text-[9.5px] font-semibold cursor-pointer hover:opacity-80"
                style={{ backgroundColor: 'var(--warn-bg)', color: 'var(--warn-ink)' }}
              >
                {lang === 'ko' ? '수동' : 'Manual'}
              </button>
            )}
          </span>
          <span>·</span>
          <span>{formatRelativeTime(account.last_synced_at, lang)}</span>
        </div>
      </div>
    </article>
  );
}
