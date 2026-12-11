import { memo, useMemo } from 'react';
import { AlertCircle, AppWindow, ArrowDownRight, ArrowLeftRight, ExternalLink, Flame, Plus, Radar, Ticket } from 'lucide-react';
import type { BurnRecommendation, ProviderKind, PublicAccount } from '../types';
import { TEXT, tr, type Lang } from '../i18n';
import { computeWindowPacePin, Countdown, formatTokens, is5hSessionWindow, isAggregateWeeklyWindow, maskIdentity, providerMeta, resolveSession5hMode } from '../utils';
import { HardwareLed, LedMeter } from './InstrumentPrimitives';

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
const neutralBtn = 'te-key inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-3 py-1.5 text-xs font-medium text-[var(--ink)]';
const primaryBtn = 'te-key-signal inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-3.5 py-1.5 text-xs font-bold disabled:opacity-50';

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
        <div className="te-well mb-3 inline-flex items-center gap-2 px-3 py-1">
          <HardwareLed tone="idle" size="sm" />
          <span className="te-label">STANDBY // NO CHANNELS</span>
        </div>
        <p className="text-sm font-bold tracking-tight">{t('연결된 계정이 없습니다', 'No accounts connected yet')}</p>
        <p className="mx-auto mt-1.5 max-w-md text-xs leading-relaxed text-[var(--ink-secondary)]">{txt.noAccounts}</p>
        <div className="mt-5 flex items-center justify-center gap-2.5">
          <button type="button" onClick={onDiscover} className={neutralBtn}>
            <Radar className="h-3.5 w-3.5" />{txt.discover}
          </button>
          <button type="button" onClick={onAddAccount} className={primaryBtn}>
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
      ? { label: t(`구독 종료 ${dStr}`, `Ends ${dStr}`), danger: true }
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
  const pacePin = computeWindowPacePin(weeklyWin);
  const weeklyPct = top.weekly_remaining !== null ? Math.max(0, Math.min(100, Math.round(top.weekly_remaining))) : null;
  const s5Summary = !s5Win || s5Win.remaining_percent === null ? null
    : (!s5Win.resets_at || Date.parse(s5Win.resets_at) <= Date.now()) && s5Win.remaining_percent >= 99
      ? t('5h 타이머 대기', '5h timer idle')
      : t(`5h 세션 ${Math.round(s5Win.remaining_percent)}%`, `5h ${Math.round(s5Win.remaining_percent)}%`);

  return (
    <section data-active={topAcc?.is_active_local ? 'true' : undefined} className="bento-hero te-module flex h-full flex-col justify-between overflow-hidden">
      {/* Hardware Faceplate Status Bar */}
      <div className="te-faceplate flex flex-wrap items-center justify-between gap-2 border-b border-dashed border-[var(--border)] bg-[var(--surface-subtle)]/55 px-4 py-2.5 sm:px-5">
        <div className="flex flex-wrap items-center gap-1.5">
          <span
            className="inline-flex items-center gap-1.5 rounded-[4px] px-2 py-0.5 font-mono-num text-[10.5px] font-bold tracking-wider uppercase"
            style={{ backgroundColor: 'var(--signal)', color: 'var(--signal-ink)' }}
          >
            <Flame className="h-3 w-3" />
            <span>CH-01 · {t('1순위 추천', txt.nextToBurn)}</span>
          </span>
          {isWeeklyOnly && (
            <span className="rounded-[4px] border border-[var(--border)] bg-[var(--surface)] px-2 py-0.5 font-mono-num text-[10.5px] font-medium text-[var(--ink-secondary)]">
              {t('5h 제한 없음', 'No 5h cap')}
            </span>
          )}
          {reasonChips.slice(0, 3).map(chip => (
            <span
              key={chip.label}
              data-tone={chip.danger ? 'danger' : undefined}
              className={`te-chip inline-flex items-center gap-1 rounded-[4px] border px-2 py-0.5 text-[10.5px] font-semibold ${chip.danger ? '' : 'border-[var(--border)] bg-[var(--surface)] text-[var(--ink-secondary)]'}`}
            >
              {chip.danger && <AlertCircle className="h-3 w-3 shrink-0" aria-hidden />}
              {chip.label}
            </span>
          ))}
        </div>

        {topAcc?.is_active_local ? (
          <span className="inline-flex items-center gap-1.5 rounded-[4px] border border-[var(--ok-border)] bg-[var(--ok-bg)] px-2 py-0.5 font-mono-num text-[10.5px] font-semibold text-[var(--ok-ink)]">
            <HardwareLed tone="ok" size="xs" />
            {t(`활성 ${switchLabel}`, `ACTIVE ${switchLabel}`)}
          </span>
        ) : activeAccount ? (
          <span className="max-w-full truncate font-mono-num text-[10.5px] text-[var(--ink-muted)]">
            {t('현재', 'ACTIVE')} {switchLabel}: {maskIdentity(activeAccount.label, privacy)}
          </span>
        ) : null}
      </div>

      {/* Main Instrument Deck */}
      <div className="flex flex-1 flex-col justify-between gap-5 px-4 py-4 sm:flex-row sm:items-center sm:px-5">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <span
              data-provider={top.provider}
              className="te-provider-chip inline-flex shrink-0 items-center gap-1.5 rounded-[4px] border px-2 py-0.5 font-mono-num text-[10.5px] font-bold tracking-wide text-[var(--ink)]"
            >
              <HardwareLed tone="custom" color={topMeta.dotColor} size="xs" />
              <span>{topMeta.short} · {topMeta.name}</span>
            </span>
            <button
              type="button"
              onClick={() => onSelectAccount(top.account_id)}
              className="cursor-pointer text-left text-xl font-bold tracking-tight text-[var(--ink)] transition-colors hover:text-[var(--signal)]"
            >
              {maskIdentity(top.label, privacy)}
            </button>
            <span className="rounded-[4px] border border-[var(--border)] bg-[var(--surface-subtle)] px-1.5 py-0.5 font-mono-num text-[10.5px] font-semibold text-[var(--ink-secondary)]">
              {top.tier_label}
            </span>
            {top.native_app_note && <span className="text-[11px] text-[var(--ink-muted)]">{top.native_app_note}</span>}
          </div>

          <p className="mt-2 text-[13.5px] font-semibold leading-snug text-[var(--ink)]">{top.headline}</p>
          <p className="mt-0.5 text-xs leading-relaxed text-[var(--ink-secondary)]">{top.action_tip}</p>

          <div className="mt-4 flex flex-wrap items-center gap-2">
            {canSwitch && topAcc && (
              <button type="button" disabled={switchingThis} onClick={() => onActivate?.(topAcc)} className={primaryBtn + ' gap-2'}>
                <ArrowLeftRight className="h-3.5 w-3.5" />
                <span>
                  {switchingThis
                    ? t(`${switchLabel} 전환 중...`, `Switching ${switchLabel}...`)
                    : t(`이 계정으로 ${switchLabel} 전환`, `Route ${switchLabel} to #1`)}
                </span>
                <kbd className="hidden rounded-[3px] bg-black/20 px-1.5 py-0.5 font-mono-num text-[10px] font-bold sm:inline-block">⌘↵</kbd>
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
              <button type="button" onClick={onJumpToValue} className={neutralBtn}>
                <span className="font-mono-num">{t(`가용 가치 ≈ $${Math.round(top.total_available_value_usd)}`, `≈ $${Math.round(top.total_available_value_usd)}`)}</span>
                <span className="text-[var(--ink-muted)]">·</span>
                <span>{t('본전 통계', 'Analytics')}</span>
                <ArrowDownRight className="h-3.5 w-3.5" />
              </button>
            )}
          </div>
        </div>

        {/* Recessed LED Fuel Display Well */}
        <button
          type="button"
          onClick={() => onSelectAccount(top.account_id)}
          className="te-well flex shrink-0 cursor-pointer flex-col justify-between gap-2.5 p-3.5 text-left transition-colors hover:border-[var(--border-strong)] sm:w-64"
        >
          <div className="flex items-baseline justify-between gap-2">
            <span className="te-label">{weeklyPct !== null ? t('주간 잔여 · 7D', '7D FUEL RESERVE') : t('가용량', 'AVAILABLE')}</span>
            <div className="flex items-baseline gap-1">
              {weeklyPct !== null ? (
                <>
                  <span className="font-mono-num text-3xl font-bold leading-none tracking-tight text-[var(--ink)]">{weeklyPct}</span>
                  <span className="font-mono-num text-xs font-semibold text-[var(--ink-muted)]">%</span>
                </>
              ) : top.total_available_tokens !== null ? (
                <>
                  <span className="font-mono-num text-2xl font-bold leading-none tracking-tight text-[var(--ink)]">~{formatTokens(top.total_available_tokens)}</span>
                  <span className="font-mono-num text-[11px] font-medium text-[var(--ink-muted)]">tok</span>
                </>
              ) : (
                <span className="font-mono-num text-2xl font-bold leading-none tracking-tight text-[var(--ink)]">—</span>
              )}
            </div>
          </div>

          {weeklyPct !== null && (
            <LedMeter
              pct={weeklyPct}
              pacePin={pacePin}
              provider={top.provider}
              segments={22}
              height="lg"
              glow={weeklyPct >= 40}
              paceTitle={pacePin !== null
                ? t(`권장 잔여선 ${pacePin}% (남은 시간 비율) · 현재 ${weeklyPct}%`, `Target remaining pace ${pacePin}% · Current ${weeklyPct}%`)
                : undefined}
            />
          )}

          <div className="flex w-full flex-wrap items-center justify-between gap-2 border-t border-dashed border-[var(--border)] pt-2 font-mono-num text-[10.5px] text-[var(--ink-secondary)]">
            <span>{s5Summary ?? (top.total_available_tokens !== null ? `~${formatTokens(top.total_available_tokens)} tok` : '—')}</span>
            <span>
              {weeklyWin?.resets_at
                ? <><Countdown iso={weeklyWin.resets_at} lang={lang} /> {t('남음', 'left')}</>
                : top.banked_count > 0 ? `${top.banked_count} ${t('리셋권', 'Resets')}` : ''}
            </span>
          </div>
        </button>
      </div>

      {/* Standby Queue Channels (#2, #3) */}
      {rest.length > 0 && (
        <div className="grid grid-cols-1 divide-y divide-[var(--border)] border-t border-dashed border-[var(--border)] bg-[var(--surface-subtle)]/70 sm:grid-cols-2 sm:divide-x sm:divide-y-0">
          {rest.map((rec, idx) => {
            const meta = providerMeta(rec.provider);
            return (
              <button
                key={rec.account_id}
                type="button"
                onClick={() => onSelectAccount(rec.account_id)}
                className="flex cursor-pointer items-center justify-between gap-2 px-4 py-2.5 text-left text-xs transition-colors hover:bg-[var(--surface-hover)] sm:px-5"
              >
                <div className="flex min-w-0 items-center gap-2">
                  <span className="font-mono-num text-[10px] font-bold text-[var(--ink-muted)]">CH-0{idx + 2}</span>
                  <HardwareLed tone="custom" color={meta.dotColor} size="xs" />
                  <span className="truncate font-semibold text-[var(--ink)]">{maskIdentity(rec.label, privacy)}</span>
                  <span className="shrink-0 font-mono-num text-[10.5px] text-[var(--ink-muted)]">{rec.tier_label.split('·')[0].trim()}</span>
                </div>
                <div className="flex shrink-0 items-center gap-2 font-mono-num text-[11px]">
                  {rec.auto_renew === false && rec.renewal_days_left !== null && rec.renewal_days_left <= 14 && (
                    <span data-tone="danger" className="te-chip rounded-[4px] border px-1.5 py-0.5 text-[10px] font-semibold">
                      {t('종료', 'Ends')} D-{rec.renewal_days_left}
                    </span>
                  )}
                  {rec.weekly_remaining !== null && <span className="font-bold text-[var(--ink)]">{t('주간', 'Wk')} {Math.round(rec.weekly_remaining)}%</span>}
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
