import { memo, useMemo } from 'react';
import { AppWindow, ArrowDownRight, ArrowLeftRight, ExternalLink, Flame, Plus, Radar, Ticket } from 'lucide-react';
import type { BurnRecommendation, ProviderKind, PublicAccount, QuotaWindow } from '../types';
import { TEXT, tr, type Lang } from '../i18n';
import { Countdown, formatTokens, is5hSessionWindow, isAggregateWeeklyWindow, maskIdentity, providerMeta, resolveSession5hMode } from '../utils';

interface Props {
  recommendations: BurnRecommendation[];
  accounts: PublicAccount[];
  lang: Lang;
  privacy: boolean;
  activatingId?: string | null;
  onDiscover: () => void;
  onAddAccount: () => void;
  onSelectAccount: (id: string) => void;
  onActivateCodex?: (acc: PublicAccount) => void;
  onActivateClaude?: (acc: PublicAccount) => void;
  onOpenClaudeApp?: (acc: PublicAccount) => void;
  onActivateAntigravity?: (acc: PublicAccount) => void;
  onOpenUsage?: (acc: PublicAccount) => void;
  onJumpToValue?: () => void;
}

const SWITCH_LABEL: Record<ProviderKind, string> = { codex: 'Codex CLI', claude: 'Claude CLI', antigravity: 'Antigravity' };
const dangerChip = { backgroundColor: 'var(--danger-bg)', color: 'var(--danger-ink)', border: '1px solid var(--danger-border)' };
const neutralBtn = 'inline-flex cursor-pointer items-center gap-1.5 rounded-xl border border-[var(--border-strong)] bg-[var(--surface)] px-3.5 py-2 text-xs font-medium text-[var(--ink-secondary)] transition hover:opacity-80';
const primaryBtn = 'inline-flex cursor-pointer items-center gap-1.5 rounded-xl bg-[var(--btn-primary-bg)] px-3.5 py-2 text-xs font-semibold text-[var(--btn-primary-ink)] transition hover:opacity-90 disabled:opacity-50';

function computeWeeklyPacePin(wk?: QuotaWindow): number | null {
  if (!wk?.resets_at) return null;
  const totalSec = wk.window_seconds && wk.window_seconds >= 86400 ? wk.window_seconds : 7 * 86400;
  const remSec = (new Date(wk.resets_at).getTime() - Date.now()) / 1000;
  return Number.isFinite(remSec) && remSec > 0 && remSec < totalSec ? Math.max(3, Math.min(97, Math.round((remSec / totalSec) * 100))) : null;
}

export const AdvisorHero = memo(function AdvisorHero({
  recommendations, accounts, lang, privacy, activatingId = null,
  onDiscover, onAddAccount, onSelectAccount, onActivateCodex, onActivateClaude,
  onOpenClaudeApp, onActivateAntigravity, onOpenUsage, onJumpToValue,
}: Props) {
  const txt = TEXT[lang];
  const t = tr(lang);

  const topId = recommendations[0]?.account_id;
  const { topAcc, activeByProvider } = useMemo(() => {
    let foundTop: PublicAccount | undefined;
    const active: Partial<Record<ProviderKind, PublicAccount>> = {};
    for (const a of accounts) {
      if (a.id === topId) foundTop = a;
      if (a.is_active_local && !active[a.provider]) active[a.provider] = a;
    }
    return { topAcc: foundTop, activeByProvider: active };
  }, [accounts, topId]);

  if (recommendations.length === 0) {
    return (
      <section className="bento-card flex h-full flex-col items-center justify-center px-6 py-10 text-center">
        <p className="text-sm font-semibold">{t('연결된 계정이 없습니다', 'No accounts connected yet')}</p>
        <p className="mx-auto mt-1.5 max-w-md text-xs leading-relaxed text-[var(--ink-secondary)]">{txt.noAccounts}</p>
        <div className="mt-5 flex items-center justify-center gap-2">
          <button type="button" onClick={onDiscover} className="inline-flex cursor-pointer items-center gap-1.5 rounded-lg border border-[var(--border-strong)] bg-[var(--surface)] px-3.5 py-2 text-xs font-medium text-[var(--ink)] transition hover:opacity-80">
            <Radar className="h-3.5 w-3.5" />{txt.discover}
          </button>
          <button type="button" onClick={onAddAccount} className="inline-flex cursor-pointer items-center gap-1.5 rounded-lg bg-[var(--btn-primary-bg)] px-3.5 py-2 text-xs font-semibold text-[var(--btn-primary-ink)] transition hover:opacity-90">
            <Plus className="h-3.5 w-3.5" />{txt.addAccount}
          </button>
        </div>
      </section>
    );
  }

  const top = recommendations[0];
  const rest = recommendations.slice(1, 3);
  const topMeta = providerMeta(top.provider);
  const activeAccount = activeByProvider[top.provider];
  const switchLabel = SWITCH_LABEL[top.provider];
  const onActivate = { codex: onActivateCodex, claude: onActivateClaude, antigravity: onActivateAntigravity }[top.provider];
  const canSwitch = Boolean(topAcc && !topAcc.is_active_local && topAcc.has_credentials && onActivate);
  const canSwitchCodex = canSwitch && topAcc?.provider === 'codex';
  const switchingThis = Boolean(topAcc && activatingId === topAcc.id);

  const reasonChips: { label: string; danger?: boolean }[] = [];
  if (top.weekly_remaining !== null) {
    reasonChips.push({ label: t(`주간 ${Math.round(top.weekly_remaining)}% 여유`, `${Math.round(top.weekly_remaining)}% weekly left`) });
  }
  const isEnding = top.auto_renew === false || topAcc?.billing.auto_renew === false;
  const daysLeft = topAcc?.renewal_days_left;
  if (daysLeft != null && daysLeft <= (isEnding ? 14 : 10)) {
    const dStr = daysLeft <= 0 ? 'D-Day' : `D-${daysLeft}`;
    reasonChips.push(isEnding
      ? { label: t(`🔴 구독 종료 ${dStr}`, `🔴 Ends ${dStr}`), danger: true }
      : { label: t(`${dStr} 재결제`, `Renews ${dStr}`) });
  }
  const surviving = top.surviving_banked_count ?? 0;
  if (topAcc?.banked_resets.some(r => r.cutoff_by_subscription === true)) {
    reasonChips.push({ label: t(`리셋권 ${top.banked_count}장 종료 시 소멸`, `${top.banked_count} Reset forfeits at end`), danger: true });
  } else if (isEnding && surviving > 0) {
    reasonChips.push({ label: t(`리셋권 ${surviving}장 재구독 시 유지`, `${surviving} Reset survives resubscribe`) });
  } else if (top.banked_count > 0) {
    const urgentBanked = top.earliest_banked_expiry_hours !== null && top.earliest_banked_expiry_hours <= 120;
    reasonChips.push({
      label: urgentBanked
        ? t(`리셋권 ${top.banked_count}장 만료 임박`, `${top.banked_count} Reset expiring soon`)
        : t(`리셋권 ${top.banked_count}장 보유`, `${top.banked_count} Banked Resets`),
    });
  }

  const isWeeklyOnly = (top.session_5h_mode ?? (topAcc && resolveSession5hMode(topAcc))) === 'weekly_only';
  const weeklyWin = topAcc?.windows.find(isAggregateWeeklyWindow);
  const s5Win = isWeeklyOnly ? undefined : topAcc?.windows.find(is5hSessionWindow);
  const pacePin = computeWeeklyPacePin(weeklyWin);
  const weeklyPct = top.weekly_remaining !== null ? Math.max(0, Math.min(100, Math.round(top.weekly_remaining))) : null;
  const s5Summary = !s5Win || s5Win.remaining_percent === null ? null
    : (!s5Win.resets_at || Date.parse(s5Win.resets_at) <= Date.now()) && s5Win.remaining_percent >= 99
      ? t('5h 타이머 대기', '5h timer idle')
      : t(`5h 세션 ${Math.round(s5Win.remaining_percent)}%`, `5h ${Math.round(s5Win.remaining_percent)}%`);

  return (
    <section
      className="bento-hero flex h-full flex-col justify-between overflow-hidden"
      style={{ borderColor: `${topMeta.dotColor}48`, backgroundImage: `linear-gradient(135deg, ${topMeta.dotColor}12 0%, transparent 58%)` }}
    >
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--border)] px-5 py-3">
        <div className="flex flex-wrap items-center gap-1.5">
          <span className="inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 text-[11px] font-semibold tracking-wide"
            style={{ backgroundColor: `${topMeta.dotColor}18`, color: topMeta.dotColor }}>
            <Flame className="h-3 w-3" />{t('지금 1순위 추천', txt.nextToBurn)}
          </span>
          {isWeeklyOnly && (
            <span className="rounded-full bg-[var(--surface-subtle)] px-2 py-0.5 text-[11px] font-medium text-[var(--ink-secondary)]">
              {t('5h 제한 없음', 'No 5h cap')}
            </span>
          )}
          {reasonChips.slice(0, 3).map(chip => (
            <span key={chip.label} className="rounded-md px-2 py-0.5 text-[11px] font-medium"
              style={chip.danger ? dangerChip : { backgroundColor: 'var(--surface-subtle)', color: 'var(--ink-secondary)' }}>
              {chip.label}
            </span>
          ))}
        </div>
        {topAcc?.is_active_local ? (
          <span className="inline-flex items-center gap-1.5 rounded-full bg-[var(--ok-bg)] px-2.5 py-0.5 text-[11px] font-semibold text-[var(--ok-ink)]">
            <span className="h-1.5 w-1.5 rounded-full bg-[var(--ok-ink)]" />
            {t(`현재 활성 ${switchLabel} 계정`, `Active ${switchLabel}`)}
          </span>
        ) : activeAccount ? (
          <span className="max-w-full truncate font-mono-num text-[11px] text-[var(--ink-muted)]">
            {t('현재', 'Current')} {switchLabel}: {maskIdentity(activeAccount.label, privacy)}
          </span>
        ) : null}
      </div>

      <div className="flex flex-1 flex-col justify-between gap-5 px-5 py-4 sm:flex-row sm:items-center">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <span className="inline-flex shrink-0 items-center gap-1.5 rounded-full px-2.5 py-0.5 text-xs font-semibold"
              style={{ backgroundColor: `${topMeta.dotColor}18`, color: topMeta.dotColor }}>
              <span className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: topMeta.dotColor }} />{topMeta.name}
            </span>
            <button type="button" onClick={() => onSelectAccount(top.account_id)}
              className="cursor-pointer text-left text-xl font-bold tracking-tight transition hover:opacity-80">
              {maskIdentity(top.label, privacy)}
            </button>
            <span className="rounded-md bg-[var(--surface-subtle)] px-2 py-0.5 font-mono-num text-[11px] font-semibold text-[var(--ink)]">
              {top.tier_label}
            </span>
            <span className="text-xs text-[var(--ink-muted)]">{top.native_app_note}</span>
          </div>

          <p className="mt-2 text-[13.5px] font-medium leading-snug text-[var(--ink)]">{top.headline}</p>
          <p className="mt-0.5 text-xs leading-relaxed text-[var(--ink-secondary)]">{top.action_tip}</p>

          <div className="mt-3.5 flex flex-wrap items-center gap-2">
            {canSwitch && topAcc && (
              <button type="button" disabled={switchingThis} onClick={() => onActivate?.(topAcc)} className={primaryBtn + ' gap-2'}>
                <ArrowLeftRight className="h-3.5 w-3.5" />
                <span>
                  {switchingThis
                    ? t(`${switchLabel} 전환 중...`, `Switching ${switchLabel}...`)
                    : t(`이 계정으로 ${switchLabel} 전환`, `Switch ${switchLabel} to #1`)}
                </span>
                <kbd className="hidden rounded bg-black/15 px-1.5 py-0.5 text-[10px] font-semibold opacity-80 sm:inline-block">⌘↵</kbd>
              </button>
            )}
            {!canSwitchCodex && topAcc && onOpenUsage && (
              <button type="button" onClick={() => onOpenUsage(topAcc)} className={canSwitch ? neutralBtn : primaryBtn}>
                <span>{t(`${topMeta.name} 공식 사용량 열기`, `Open ${topMeta.name} Usage`)}</span>
                <ExternalLink className="h-3.5 w-3.5" />
              </button>
            )}
            {topAcc?.provider === 'claude' && onOpenClaudeApp && (
              <button type="button" onClick={() => onOpenClaudeApp(topAcc)} className={neutralBtn}>
                <AppWindow className="h-3.5 w-3.5" />{t('전용 Claude 앱 열기', 'Open Claude App')}
              </button>
            )}
            {onJumpToValue && top.total_available_value_usd !== null && top.total_available_value_usd > 0 && (
              <button type="button" onClick={onJumpToValue} className={neutralBtn + ' px-3'}>
                <span>{t(`가용 가치 ≈ $${Math.round(top.total_available_value_usd)} · 본전 통계`, `≈ $${Math.round(top.total_available_value_usd)} value · Analytics`)}</span>
                <ArrowDownRight className="h-3.5 w-3.5" />
              </button>
            )}
          </div>
        </div>

        <button type="button" onClick={() => onSelectAccount(top.account_id)}
          className="flex shrink-0 cursor-pointer flex-col items-end gap-2 text-right sm:w-56">
          <div className="flex items-baseline gap-1.5">
            {weeklyPct !== null ? (
              <>
                <span className="font-mono-num text-4xl font-bold tracking-tight">{weeklyPct}%</span>
                <span className="text-xs font-medium text-[var(--ink-muted)]">{t('주간 잔여', 'weekly')}</span>
              </>
            ) : top.total_available_tokens !== null ? (
              <>
                <span className="font-mono-num text-3xl font-bold tracking-tight">~{formatTokens(top.total_available_tokens)}</span>
                <span className="text-xs font-medium text-[var(--ink-muted)]">tok</span>
              </>
            ) : (
              <span className="font-mono-num text-3xl font-bold tracking-tight">—</span>
            )}
          </div>

          {weeklyPct !== null && (
            <div className="relative mt-1 h-2.5 w-full overflow-visible rounded-full bg-[var(--surface-subtle)]">
              {pacePin !== null && weeklyPct < pacePin && (
                <div className="absolute top-0 bottom-0 rounded-r-full bg-[var(--warn-bg)]" style={{ left: `${weeklyPct}%`, width: `${pacePin - weeklyPct}%` }} />
              )}
              <div className="relative z-[1] h-full rounded-full transition-all duration-300" style={{ width: `${weeklyPct}%`, backgroundColor: topMeta.dotColor }} />
              {pacePin !== null && (
                <span className="pace-pin" style={{ left: `${pacePin}%` }}
                  title={t(`권장 잔여선 ${pacePin}% (남은 시간 비율) · 현재 ${weeklyPct}%`, `Target remaining pace ${pacePin}% · Current ${weeklyPct}%`)} />
              )}
            </div>
          )}

          <div className="flex w-full flex-wrap items-center justify-between gap-2 font-mono-num text-[11px] text-[var(--ink-secondary)]">
            <span>{s5Summary ?? (top.total_available_tokens !== null ? `~${formatTokens(top.total_available_tokens)} tok` : '')}</span>
            <span>
              {weeklyWin?.resets_at
                ? <><Countdown iso={weeklyWin.resets_at} lang={lang} /> {t('남음', 'left')}</>
                : top.banked_count > 0 ? `${top.banked_count} ${t('리셋권', 'Resets')}` : ''}
            </span>
          </div>
        </button>
      </div>

      {rest.length > 0 && (
        <div className="grid grid-cols-1 divide-y border-t border-[var(--border)] bg-[var(--surface-subtle)] sm:grid-cols-2 sm:divide-x sm:divide-y-0">
          {rest.map((rec, idx) => {
            const meta = providerMeta(rec.provider);
            return (
              <button key={rec.account_id} type="button" onClick={() => onSelectAccount(rec.account_id)}
                className="flex cursor-pointer items-center justify-between gap-2 border-[var(--border)] px-5 py-2.5 text-left text-xs transition hover:opacity-80">
                <div className="flex min-w-0 items-center gap-2">
                  <span className="font-mono-num text-[10.5px] font-bold text-[var(--ink-muted)]">#{idx + 2}</span>
                  <span className="h-2 w-2 shrink-0 rounded-full" style={{ backgroundColor: meta.dotColor }} />
                  <span className="truncate font-semibold">{maskIdentity(rec.label, privacy)}</span>
                  <span className="shrink-0 text-[11px] text-[var(--ink-muted)]">{rec.tier_label.split('·')[0].trim()}</span>
                </div>
                <div className="flex shrink-0 items-center gap-2 font-mono-num text-[11px]">
                  {rec.auto_renew === false && rec.renewal_days_left !== null && rec.renewal_days_left <= 14 && (
                    <span className="rounded-full px-1.5 py-0.5 text-[10px] font-semibold" style={dangerChip}>
                      {t('종료', 'Ends')} D-{rec.renewal_days_left}
                    </span>
                  )}
                  {rec.weekly_remaining !== null && <span className="font-semibold">{t('주간', 'Wk')} {Math.round(rec.weekly_remaining)}%</span>}
                  {rec.total_available_value_usd !== null && rec.total_available_value_usd > 0 ? (
                    <span className="text-[var(--ink-muted)]">≈ ${Math.round(rec.total_available_value_usd)}</span>
                  ) : rec.banked_count > 0 ? (
                    <span className="inline-flex items-center gap-0.5 text-[var(--ink-muted)]"><Ticket className="h-3 w-3" />{rec.banked_count}</span>
                  ) : null}
                </div>
              </button>
            );
          })}
        </div>
      )}
    </section>
  );
});
