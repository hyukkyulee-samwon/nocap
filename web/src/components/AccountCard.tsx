import { useEffect, useRef, useState } from 'react';
import {
  Activity,
  AlertCircle,
  AppWindow,
  ArrowLeftRight,
  ChevronDown,
  ChevronUp,
  ExternalLink,
  LoaderCircle,
  MoreHorizontal,
  Play,
  RefreshCw,
  Settings2,
  Ticket,
  Trash2,
  WifiOff,
  Zap,
} from 'lucide-react';
import type { PublicAccount, QuotaWindow } from '../types';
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
  onActivateClaude?: () => void;
  onOpenClaudeApp?: () => void;
  onActivateAntigravity?: () => void;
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

function computeWindowPacePin(w: QuotaWindow): number | null {
  const wl = w.label.toLowerCase();
  if (wl.includes('spark') || wl.includes('fable')) return null;
  const isLongWindow =
    (w.window_seconds !== null && w.window_seconds >= 86400) ||
    wl.includes('weekly') ||
    wl.includes('7d');
  if (!isLongWindow || !w.resets_at) return null;
  const totalSec = w.window_seconds && w.window_seconds >= 86400 ? w.window_seconds : 7 * 86400;
  const remSec = (new Date(w.resets_at).getTime() - Date.now()) / 1000;
  if (!Number.isFinite(remSec) || remSec <= 0 || remSec >= totalSec) return null;
  return Math.max(3, Math.min(97, Math.round((remSec / totalSec) * 100)));
}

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
  onActivateClaude,
  onOpenClaudeApp,
  onActivateAntigravity,
  onProbeReset,
  onOpenUsage,
  onUseBankedReset,
  onStart5hWindow,
}: Props) {
  const [showResets, setShowResets] = useState(false);
  const [menuOpen, setMenuOpen] = useState(false);
  const menuRef = useRef<HTMLDivElement | null>(null);

  const t = TEXT[lang];
  const ko = lang === 'ko';
  const meta = providerMeta(account.provider);
  const browserLabel = account.preferred_browser
    ? (BROWSER_SHORT_NAMES[account.preferred_browser] ?? account.preferred_browser)
    : null;

  useEffect(() => {
    if (!menuOpen) return;
    const onDown = (e: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) {
        setMenuOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setMenuOpen(false);
    };
    document.addEventListener('mousedown', onDown);
    window.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('mousedown', onDown);
      window.removeEventListener('keydown', onKey);
    };
  }, [menuOpen]);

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
  const valUsd = account.token_estimate.total_available_value_usd;
  const totalTok = account.token_estimate.total_available_tokens;

  const canSwitchCodex =
    account.provider === 'codex' &&
    account.enabled &&
    !account.is_active_local &&
    account.has_credentials &&
    Boolean(onActivateCodex);
  const isClaude = account.provider === 'claude';
  const canOpenClaudeApp = isClaude && onOpenClaudeApp;
  const canSwitchClaude =
    isClaude && account.enabled && !account.is_active_local && account.has_credentials && Boolean(onActivateClaude);
  const isAgy = account.provider === 'antigravity';
  const canSwitchAgy =
    isAgy && account.enabled && !account.is_active_local && account.has_credentials && Boolean(onActivateAntigravity);
  const switchLabel = { codex: 'Codex CLI', claude: 'Claude CLI', antigravity: 'Antigravity' }[account.provider];
  const onActivate = { codex: onActivateCodex, claude: onActivateClaude, antigravity: onActivateAntigravity }[account.provider];
  const activeLabel = `${switchLabel} ${ko ? '활성' : 'Active'}`;

  return (
    <article
      className={`bento-card flex flex-col justify-between transition ${!account.enabled ? 'opacity-50' : ''}`}
    >
      <div className="p-4 sm:p-5">
        {/* Layer 1: Clean Identity & Primary Action */}
        <div className="flex flex-wrap items-start justify-between gap-2">
          <div className="min-w-0 flex-[1_1_10rem]">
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
              {account.is_active_local && (
                <span
                  className="inline-flex shrink-0 items-center gap-1 whitespace-nowrap rounded-full px-2 py-0.5 text-[10px] font-semibold"
                  style={{ backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }}
                  title={ko ? `현재 활성 ${switchLabel} 계정` : `Currently active in ${switchLabel}`}
                >
                  <span className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: 'var(--ok-ink)' }} />
                  {activeLabel}
                </span>
              )}
            </div>
            <h3 className="mt-1.5 truncate text-[15px] font-bold tracking-tight">
              {maskIdentity(account.label, privacy)}
            </h3>
          </div>

          <div className="ml-auto flex shrink-0 items-center gap-1">
            {(canSwitchCodex || canSwitchClaude || canSwitchAgy) && (
              <button
                type="button"
                disabled={activating}
                onClick={onActivate}
                title={
                  isClaude || isAgy
                    ? ko ? `이 계정으로 ${switchLabel} 전환` : `Switch ${switchLabel} to this account`
                    : ko
                    ? '~/.codex/auth.json을 이 계정으로 전환하고 로컬 Codex 백그라운드 서버를 재시작합니다'
                    : 'Switch ~/.codex/auth.json and restart local Codex background daemon'
                }
                className="inline-flex items-center gap-1 whitespace-nowrap rounded-lg border px-2.5 py-1 text-[11px] font-semibold transition hover:opacity-80 cursor-pointer disabled:opacity-45"
                style={{
                  backgroundColor: 'var(--surface-subtle)',
                  borderColor: 'var(--border-strong)',
                  color: 'var(--ink)',
                }}
              >
                {activating ? <LoaderCircle className="h-3 w-3 animate-spin" /> : <ArrowLeftRight className="h-3 w-3" />}
                {activating
                  ? ko
                    ? '전환 중...'
                    : 'Switching...'
                  : ko
                    ? `${switchLabel} 전환`
                    : `Switch ${switchLabel}`}
              </button>
            )}

            {canOpenClaudeApp && (
              <button
                type="button"
                onClick={onOpenClaudeApp}
                title={ko
                  ? '이 계정 전용 독립 프로필로 Claude 데스크톱 앱 열기 (기존 앱 로그아웃 없음)'
                  : 'Open Claude Desktop in a dedicated profile for this account and keep other accounts signed in'}
                className="inline-flex items-center gap-1 whitespace-nowrap rounded-lg border px-2 py-1 text-[11px] font-medium transition hover:opacity-80 cursor-pointer"
                style={{
                  backgroundColor: 'var(--surface)',
                  borderColor: 'var(--border-strong)',
                  color: 'var(--ink-secondary)',
                }}
              >
                <AppWindow className="h-3 w-3" />
                {ko ? '앱 열기' : 'App'}
              </button>
            )}

            <button
              type="button"
              onClick={onRefresh}
              disabled={refreshing}
              title={t.refresh}
              className="rounded-lg p-1.5 transition hover:opacity-75 cursor-pointer disabled:opacity-40"
              style={{ color: 'var(--ink-muted)' }}
            >
              <RefreshCw className={`h-3.5 w-3.5 ${refreshing ? 'animate-spin' : ''}`} />
            </button>

            <div className="relative" ref={menuRef}>
              <button
                type="button"
                onClick={() => setMenuOpen((v) => !v)}
                title={ko ? '계정 메뉴' : 'Account options'}
                className="rounded-lg p-1.5 transition hover:opacity-75 cursor-pointer"
                style={{ color: 'var(--ink-muted)' }}
              >
                <MoreHorizontal className="h-3.5 w-3.5" />
              </button>

              {menuOpen && (
                <div
                  className="absolute right-0 top-8 z-20 w-44 overflow-hidden rounded-xl border py-1 text-xs shadow-lg"
                  style={{
                    backgroundColor: 'var(--surface)',
                    borderColor: 'var(--border-strong)',
                  }}
                >
                  {canOpenClaudeApp && (
                    <button
                      type="button"
                      onClick={() => {
                        setMenuOpen(false);
                        onOpenClaudeApp();
                      }}
                      className="flex w-full items-center justify-between gap-1 px-3 py-2 text-left font-medium transition hover:opacity-80 cursor-pointer"
                      style={{ color: 'var(--ink)' }}
                    >
                      <span>{ko ? '전용 Claude 앱 열기 (독립 프로필)' : 'Open Dedicated Claude App'}</span>
                      <AppWindow className="h-3 w-3 shrink-0 opacity-60" />
                    </button>
                  )}
                  {onOpenUsage && (
                    <button
                      type="button"
                      onClick={() => {
                        setMenuOpen(false);
                        onOpenUsage();
                      }}
                      className="flex w-full items-center justify-between px-3 py-2 text-left font-medium transition hover:opacity-80 cursor-pointer"
                      style={{ color: 'var(--ink)' }}
                    >
                      <span>{browserLabel ? `${browserLabel} Usage` : ko ? '공식 Usage 열기' : 'Open Usage'}</span>
                      <ExternalLink className="h-3 w-3 opacity-60" />
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={() => {
                      setMenuOpen(false);
                      onEdit();
                    }}
                    className="flex w-full items-center justify-between px-3 py-2 text-left font-medium transition hover:opacity-80 cursor-pointer"
                    style={{ color: 'var(--ink)' }}
                  >
                    <span>{ko ? '계정 설정 편집' : 'Edit account'}</span>
                    <Settings2 className="h-3 w-3 opacity-60" />
                  </button>
                  <div className="my-1 border-t" style={{ borderColor: 'var(--border)' }} />
                  <button
                    type="button"
                    onClick={() => {
                      setMenuOpen(false);
                      onDelete();
                    }}
                    className="flex w-full items-center justify-between px-3 py-2 text-left font-medium transition hover:opacity-80 cursor-pointer"
                    style={{ color: 'var(--danger-ink)' }}
                  >
                    <span>{ko ? '계정 삭제' : 'Delete account'}</span>
                    <Trash2 className="h-3 w-3" />
                  </button>
                </div>
              )}
            </div>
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
                {ko ? '다시 시도' : 'Retry'}
              </button>
            </div>
          );
        })()}

        {/* Layer 2: Scannable Value ($) + Token Readout & 7d Sparkline */}
        {totalTok !== null && (
          <div
            className="mt-3.5 flex items-end justify-between gap-3 pb-3"
            style={{ borderBottom: '1px solid var(--border)' }}
          >
            <div>
              <div className="flex items-baseline gap-1.5">
                {valUsd !== null && valUsd > 0 ? (
                  <>
                    <span className="font-mono-num text-2xl font-bold tracking-tight">
                      ≈ ${Math.round(valUsd)}
                    </span>
                    <span className="font-mono-num text-xs" style={{ color: 'var(--ink-muted)' }}>
                      (~{formatTokens(totalTok)} tok)
                    </span>
                  </>
                ) : (
                  <>
                    <span className="font-mono-num text-2xl font-bold tracking-tight">
                      ~{formatTokens(totalTok)}
                    </span>
                    <span className="text-xs font-medium" style={{ color: 'var(--ink-muted)' }}>
                      tok
                    </span>
                  </>
                )}
              </div>
              <div className="mt-0.5 text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                {pace ? (
                  <span
                    className="font-mono-num"
                    title={
                      ko
                        ? `최근 7일 로컬 로그 평균(${formatTokens(pace.avg_daily_tokens)}/d)과 이번 주 남은 한도를 리셋 전까지 다 쓰기 위한 일일 권장량(${formatTokens(pace.required_daily_tokens)}/d) 비교입니다. 막대 위 ▼ 핀은 이번 주 남은 시간 비율(%)을 뜻합니다.`
                        : `Compares your 7-day actual daily average (${formatTokens(pace.avg_daily_tokens)}/d) against the daily burn needed (${formatTokens(pace.required_daily_tokens)}/d) to finish this weekly window before reset.`
                    }
                  >
                    <span
                      className="font-sans font-medium"
                      style={{
                        color:
                          pace.status === 'under_burning'
                            ? 'var(--warn-ink)'
                            : pace.status === 'over_burning'
                              ? 'var(--danger-ink)'
                              : 'var(--ok-ink)',
                      }}
                    >
                      {pace.status === 'under_burning'
                        ? ko
                          ? `7일 평균 ${formatTokens(pace.avg_daily_tokens)}/d`
                          : `7d avg ${formatTokens(pace.avg_daily_tokens)}/d`
                        : pace.status === 'over_burning'
                          ? ko
                            ? `7일 평균 ${formatTokens(pace.avg_daily_tokens)}/d · ${pace.projected_days_to_empty ? `~${pace.projected_days_to_empty}일 뒤 소진` : '조기 소진'}`
                            : `7d avg ${formatTokens(pace.avg_daily_tokens)}/d · ${pace.projected_days_to_empty ? `~${pace.projected_days_to_empty}d left` : 'fast'}`
                          : ko
                            ? `7일 평균 ${formatTokens(pace.avg_daily_tokens)}/d · 적정`
                            : `7d avg ${formatTokens(pace.avg_daily_tokens)}/d · on pace`}
                    </span>
                    {pace.status === 'under_burning' && pace.required_daily_tokens > 0 && (
                      <span style={{ color: 'var(--ink-muted)' }}>
                        {' '}
                        · {ko ? `권장 ${formatTokens(pace.required_daily_tokens)}/d` : `target ${formatTokens(pace.required_daily_tokens)}/d`}
                      </span>
                    )}
                  </span>
                ) : (
                  <span>{account.native_app_note}</span>
                )}
              </div>
            </div>

            {pace && (
              <div className="flex h-6 items-end gap-0.5 shrink-0" title="7-day daily usage">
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
                        opacity: isLatest ? 0.95 : 0.3,
                      }}
                    />
                  );
                })}
              </div>
            )}
          </div>
        )}

        {/* Layer 3: Crisp Quota Progress Bars with Pace Marker */}
        <div className="mt-3 space-y-2.5">
          {account.windows.length === 0 ? (
            <div className="py-1 text-xs" style={{ color: 'var(--ink-muted)' }}>
              {ko ? '조회된 쿼터 없음' : 'No quota windows'}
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
              const pacePin = computeWindowPacePin(w);
              const paceDiff = pacePin !== null && pct !== null ? pct - pacePin : null;
              const localResetTip = w.resets_at
                ? `${ko ? '리셋: ' : 'Resets '}${formatShortDate(w.resets_at, lang, true)}${
                    pacePin !== null && pct !== null
                      ? ko
                        ? ` · 이번 주 남은 시간 ${pacePin}% vs 남은 쿼터 ${pct}% (${
                            paceDiff! >= 0
                              ? `시간 대비 +${paceDiff}% 여유`
                              : `시간 대비 ${Math.abs(paceDiff!)}% 먼저 사용`
                          })`
                        : ` · Time left ${pacePin}% vs Quota left ${pct}% (${paceDiff! >= 0 ? `+${paceDiff}%` : `${paceDiff}%`})`
                      : ''
                  }`
                : undefined;

              return (
                <div key={w.id} title={localResetTip}>
                  <div className="flex items-center justify-between gap-2 text-xs">
                    <span className="min-w-0 truncate font-medium" style={{ color: 'var(--ink-secondary)' }}>
                      {w.label}
                    </span>
                    <div className="flex shrink-0 items-center gap-1.5 font-mono-num">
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
                              ? ko
                                ? '자동 시동이 켜져 있어 수 초 내 백그라운드에서 자동 시작됩니다 (클릭 시 즉시 실행)'
                                : 'Auto-start is enabled and will start automatically within seconds (click to run immediately)'
                              : ko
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
                            ? ko
                              ? '시동 중...'
                              : 'Starting...'
                            : autoStart5hEnabled
                              ? ko
                                ? '자동 시동 중...'
                                : 'Auto-starting...'
                              : ko
                                ? '5h 시동'
                                : 'Start 5h'}
                        </button>
                      ) : (
                        <>
                          {paceDiff !== null && Math.abs(paceDiff) >= 8 && (
                            <span
                              className="rounded px-1.5 py-0.2 font-sans text-[10px] font-semibold"
                              style={
                                paceDiff >= 8
                                  ? { backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }
                                  : { backgroundColor: 'var(--warn-bg)', color: 'var(--warn-ink)' }
                              }
                            >
                              {paceDiff >= 8
                                ? ko
                                  ? `시간 대비 +${paceDiff}% 여유`
                                  : `+${paceDiff}% vs time`
                                : ko
                                  ? `시간 대비 ${paceDiff}%`
                                  : `${paceDiff}% vs time`}
                            </span>
                          )}
                          {w.resets_at && (
                            <span className="text-[10.5px]" style={{ color: 'var(--ink-muted)' }}>
                              {formatCountdown(w.resets_at, lang)}
                            </span>
                          )}
                        </>
                      )}
                      <span className="w-9 text-right text-xs font-bold">
                        {pct !== null ? `${pct}%` : '—'}
                      </span>
                    </div>
                  </div>
                  <div
                    className={`relative mt-2 w-full overflow-visible rounded-full ${is5hWin ? 'h-1.5' : 'h-2'}`}
                    style={{ backgroundColor: 'var(--surface-subtle)' }}
                  >
                    {pacePin !== null && pct !== null && pct < pacePin && (
                      <div
                        className="absolute top-0 bottom-0 rounded-r-full"
                        style={{
                          left: `${Math.max(0, pct)}%`,
                          width: `${Math.min(100, pacePin) - Math.max(0, pct)}%`,
                          backgroundColor: 'var(--warn-bg)',
                        }}
                      />
                    )}
                    <div
                      className="relative z-[1] h-full rounded-full transition-all duration-300"
                      style={{
                        width: `${Math.max(0, Math.min(100, pct ?? 0))}%`,
                        backgroundColor: quotaFillColor(w.remaining_percent),
                      }}
                    />
                    {pacePin !== null && (
                      <span
                        className="pace-pin"
                        style={{ left: `${pacePin}%` }}
                      />
                    )}
                  </div>
                </div>
              );
            })
          )}
        </div>

        {/* Depleted Codex Reset-Check Action Strip (CLI untouched) */}
        {primaryCodexAtZero && account.has_credentials && onProbeReset && (
          <div
            className="mt-3 flex flex-wrap items-center justify-between gap-2 rounded-lg border px-2.5 py-1.5"
            style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
          >
            <span className="text-[10.5px]" style={{ color: 'var(--ink-secondary)' }}>
              {ko ? 'CLI 미전환 · 리셋 반영 확인' : 'Check reset (CLI untouched)'}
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
                >
                  <ExternalLink className="h-2.5 w-2.5" />
                  {browserLabel ? browserLabel : 'Usage'}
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
              >
                <Activity className={`h-2.5 w-2.5 ${probingReset ? 'animate-pulse' : ''}`} />
                {probingReset ? (ko ? '확인 중...' : 'Probing...') : ko ? '1토큰 리셋 확인' : 'Probe Reset'}
              </button>
            </div>
          </div>
        )}

        {/* Expandable Banked Reset Capsule (if any) */}
        {account.banked_resets.length > 0 && (
          <div
            className="mt-3.5 overflow-hidden rounded-xl border"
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
                <Ticket
                  className="h-3.5 w-3.5 shrink-0"
                  style={{ color: earliestUrgent ? 'var(--danger-ink)' : 'var(--ink-secondary)' }}
                />
                <span style={{ color: earliestUrgent ? 'var(--danger-ink)' : 'var(--ink)' }}>
                  {ko
                    ? `리셋권 ${account.banked_resets.length}장`
                    : `${account.banked_resets.length} ${
                        account.banked_resets.length === 1 ? 'Banked Reset' : 'Banked Resets'
                      }`}
                </span>
              </div>
              <div className="flex items-center gap-1 font-mono-num text-[11px]">
                <span
                  className="font-medium"
                  style={{ color: earliestUrgent ? 'var(--danger-ink)' : 'var(--ink-secondary)' }}
                >
                  {earliestReset?.expires_at
                    ? `${ko ? '최단' : 'Next'} ${formatCountdown(earliestReset.expires_at, lang)}`
                    : ko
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
                              ko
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
                              ? ko
                                ? '적용 중...'
                                : 'Applying...'
                              : ko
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
                              ko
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
                            {ko ? '한도 도달 시 사용' : 'At limit'}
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

      {/* Clean 1-line Footer */}
      <div
        className="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5 text-[11px] sm:px-5"
        style={{
          borderTop: '1px solid var(--border)',
          color: 'var(--ink-muted)',
        }}
      >
        <div className="flex items-center gap-1.5 font-mono-num">
          {account.next_renewal_iso ? (
            <button
              type="button"
              onClick={onEdit}
              className="hover:underline cursor-pointer text-left"
              title={
                account.billing.renewal_source === 'api'
                  ? ko
                    ? 'OpenAI 구독 API 자동 동기화 (클릭해서 편집)'
                    : 'Auto-synced from OpenAI subscription API (click to edit)'
                  : account.billing.renewal_source === 'api_anchor'
                    ? ko
                      ? 'Claude 구독 시작일 기준 자동 추정 (결제일이 다르면 클릭해서 수정)'
                      : 'Inferred from Claude subscription start date (click to edit)'
                    : account.billing.renewal_source === 'play_store'
                      ? ko
                        ? 'Google Play 정기 결제 자동 동기화 (클릭해서 편집)'
                        : 'Auto-synced from Google Play Subscriptions (click to edit)'
                      : undefined
              }
            >
              {(account.billing.renewal_source === 'api' ||
                account.billing.renewal_source === 'play_store') &&
              !account.billing.auto_renew
                ? ko
                  ? '구독 만료'
                  : 'Ends'
                : ko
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
            >
              {ko ? '재결제일 자동 인식' : 'Auto-detect renewal'}
            </button>
          ) : (
            <button type="button" onClick={onEdit} className="hover:underline cursor-pointer">
              {ko ? '재결제일 설정' : 'Set renewal'}
            </button>
          )}

          {(account.billing.monthly_cost !== null ||
            Boolean(account.billing.plan_name) ||
            account.billing.custom_weekly_tokens != null) && (
            <button
              type="button"
              onClick={onEdit}
              title={
                ko
                  ? '플랜/가격 수동 고정 중 (클릭해 자동 감지로 전환 가능)'
                  : 'Manual plan/price override active (click to switch back to Auto)'
              }
              className="rounded px-1 py-0.5 font-sans text-[9.5px] font-semibold cursor-pointer hover:opacity-80"
              style={{ backgroundColor: 'var(--warn-bg)', color: 'var(--warn-ink)' }}
            >
              {ko ? '수동' : 'Manual'}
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
            if (!primaryAtZero) return null;
            const isClaudeUsd = account.provider === 'claude';
            const balanceLabel = isClaudeUsd
              ? `$${account.extra_credits_balance.toFixed(2)}`
              : `${Math.round(account.extra_credits_balance).toLocaleString()} cr`;
            return (
              <span
                className="rounded-full border px-1.5 py-0.5 text-[10px] font-semibold"
                style={{
                  backgroundColor: 'var(--warn-bg)',
                  borderColor: 'var(--warn-border)',
                  color: 'var(--warn-ink)',
                }}
                title={
                  ko
                    ? `한도 0% 도달 — 현재 ${isClaudeUsd ? 'Claude Extra Usage(USD)' : 'Extra Credits'}가 차감되고 있습니다!`
                    : 'Quota at 0% — drawing down Extra Credits!'
                }
              >
                💳 {balanceLabel} {ko ? '차감 중' : 'overage'}
              </span>
            );
          })()}

          {account.billing.monthly_cost !== null && account.billing.currency !== 'USD' && (
            <span>{formatMoney(account.billing.monthly_cost, account.billing.currency)}/mo ·</span>
          )}

          {onOpenUsage && (
            <>
              <button
                type="button"
                onClick={onOpenUsage}
                className="inline-flex items-center gap-0.5 font-sans font-medium transition hover:underline cursor-pointer"
                style={{ color: 'var(--ink-secondary)' }}
                title={
                  ko
                    ? browserLabel
                      ? `${browserLabel}에서 공식 사용량 페이지 열기`
                      : '기본 브라우저에서 공식 사용량 페이지 열기'
                    : 'Open official Usage page'
                }
              >
                {browserLabel ? browserLabel : 'Usage'}
                <ExternalLink className="h-2.5 w-2.5" />
              </button>
              <span>·</span>
            </>
          )}
          <span>{formatRelativeTime(account.last_synced_at, lang)}</span>
        </div>
      </div>
    </article>
  );
}
