import { createContext, memo, useCallback, useContext, useEffect, useId, useMemo, useState, type ButtonHTMLAttributes, type PointerEvent } from 'react';
import { ArrowLeftRight, CalendarDays, ChartGantt, ChevronDown, Clock, CreditCard, Gift, List, LoaderCircle, Pause, Play, Zap } from 'lucide-react';
import type { AutoRedeemStatusSummary, ProviderKind, PublicAccount, TimelineEvent } from '../types';
import { TEXT, pick, tr, type Lang } from '../i18n';
import {
  computeHeatLevel, Countdown, formatBurnDeadlineReason, formatCalendarDate, formatMoney, formatShortDate,
  formatTokens, getLocalTimeZoneShort, maskIdentity, providerMeta, RelativeTime, TIMELINE_HEAT_STEPS, useNow,
} from '../utils';
import { SegmentedControl, ToneChip } from './InstrumentPrimitives';
import { accountQuota, CHANNELS, channelAliases, offsetLabel, percent, projectQuota, setPlayhead, usePlayhead } from './ThreeChannelMixer';

interface Props {
  previewOffsetMins?: number | null;
  onPreviewOffsetChange?: (mins: number | null) => void;
  presentationMode?: boolean;
  events: TimelineEvent[]; accounts: PublicAccount[]; lang: Lang; privacy: boolean; autoRedeem?: AutoRedeemStatusSummary | null;
  onSelectAccount: (id: string) => void; onToggleAutoRenew?: (acc: PublicAccount) => void;
  activatingId?: string | null; onActivateAccount?: (acc: PublicAccount) => void;
}

// Store all horizons as days to retain existing 7/14/30 preferences.
const horizons = [0.25, 1, 7, 14, 30] as const;
const SelectedEvent = createContext<string | undefined>(undefined);
type Horizon = (typeof horizons)[number];
type SortMode = 'heat' | 'deadline';
const STORAGE_KEY = 'nocap-timeline-horizon', SORT_KEY = 'nocap-timeline-sort', DAY_MS = 86_400_000;
const LABEL_COL = 'w-[228px] sm:w-[272px] shrink-0', TRACK_OFFSET = 'left-[228px] sm:left-[272px]';
const PILL = 'inline-flex items-center gap-1.5 rounded-[4px] border border-(--border) bg-(--surface) px-2 py-0.5 font-mono-num text-[11px] font-semibold leading-4';
const DANGER = 'var(--danger-ink)', WARN = 'var(--warn-ink)', MUTED = 'var(--ink-muted)', BLUE = 'var(--tone-info-ink)';
const SWITCH_TARGET: Record<ProviderKind, string> = { codex: 'Codex CLI', claude: 'Claude CLI', antigravity: 'Antigravity' };

type Item = TimelineEvent & { time: number; day: string; value: string; quota: string };
interface BurnSummary {
  mustBurnUsd: number; mustBurnTokens: number; firmUsd: number; conditionalUsd: number; bankedIncluded: number;
  pressureUsdPerDay: number; deadlineDay: string | null; deadlineKind: string | null;
  burnScore: number; heatLevel: 0 | 1 | 2 | 3 | 4; barHeight: number;
}
interface Lane {
  id: string; name: string; provider: ProviderKind | null; account?: PublicAccount;
  tier: string; items: Item[]; deadline: number; burn: BurnSummary;
}
type SwitchProps = Pick<Props, 'activatingId' | 'onActivateAccount'>;
type Inspect = (id: string) => void;
type Position = (time: number) => number;

const readStored = <T,>(key: string, parse: (v: string | null) => T, fallback: T): T => {
  try { return parse(localStorage.getItem(key)); } catch { return fallback; }
};
const dateOnly = /^\d{4}-\d{2}-\d{2}$/;
function timestamp(iso: string, now: number) {
  if (!dateOnly.test(iso)) return Date.parse(iso);
  const m = new Date(iso + 'T00:00:00');
  return m.toDateString() === new Date(now).toDateString() ? now : m.getTime();
}
const calendarDay = (time: number) => { const d = new Date(time); return Date.UTC(d.getFullYear(), d.getMonth(), d.getDate()) / DAY_MS; };
const localDate = (time: number) => {
  const d = new Date(time);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
};
const when = (iso: string, lang: Lang) => (dateOnly.test(iso) ? formatCalendarDate(iso, lang) : formatShortDate(iso, lang, true));
const isGuide = (e: TimelineEvent) => e.kind === 'global_reset' || e.kind === 'promo_expiry';

const POLICY_LABELS: Record<string, [string, string]> = {
  forfeit_on_cancel: ['종료 시 소멸', 'Forfeited at end'],
  survives_on_resubscribe: ['재구독 시 유지', 'Survives resubscribe'],
  credits_locked: ['동결 주의', 'Credits locked'],
  prepaid_at_risk: ['선불 잔액 주의', 'Prepaid at risk'],
  auto_renew: ['자동 갱신', 'Auto-renews'],
};
const policyLabel = (tag: TimelineEvent['policy_tag'], lang: Lang) => {
  const pair = tag ? POLICY_LABELS[tag] : undefined;
  return pair ? pick(lang, pair[0], pair[1]) : '';
};

const POLICY_NOTES: Record<string, [string, string]> = {
  forfeit_on_cancel: ['구독이 끝나면 남은 한도가 소멸하므로 종료 전에 사용하세요.', 'Use the remaining quota before the subscription ends. Unused quota is forfeited at that point.'],
  survives_on_resubscribe: ['구독이 끝나도 리셋권은 원래 만료일까지 유지됩니다. 만료 전에 재구독하면 다시 사용할 수 있습니다.', 'The reset keeps its original expiry. Resubscribe before that date to use it again.'],
  credits_locked: ['구독이 끝나면 남은 크레딧 사용이 동결될 수 있습니다.', 'Remaining credits may be locked when the subscription ends.'],
  prepaid_at_risk: ['표시된 기한이 지나면 선불 잔액을 사용하지 못할 수 있습니다.', 'Unused prepaid credit may become unavailable after this deadline.'],
};
function policyNote(event: TimelineEvent, lang: Lang) {
  if (event.policy_note) return event.policy_note;
  const pair = event.policy_tag ? POLICY_NOTES[event.policy_tag] : undefined;
  return pair ? pick(lang, pair[0], pair[1]) : '';
}

function colorFor(item: Item) {
  if (item.kind === 'promo_expiry') return BLUE;
  if (item.kind === 'perk_credit_expiry') return item.urgent ? DANGER : WARN;
  if (item.policy_tag === 'survives_on_resubscribe') return 'var(--ok-ink)';
  if (item.policy_tag === 'credits_locked') return WARN;
  if (item.kind === 'global_reset' || item.kind === 'subscription_end' || item.policy_tag === 'forfeit_on_cancel') return DANGER;
  if (item.kind === 'banked_expiry' || item.kind === 'credit_expiry') return item.urgent ? DANGER : WARN;
  return MUTED;
}

function textMasker(events: TimelineEvent[], accounts: PublicAccount[], privacy: boolean, aliases?: Map<string, string>) {
  if (!privacy && !aliases) return (s: string) => s;
  const labels = [...accounts.flatMap(a => [a.label, a.email]), ...events.map(e => e.account_label)];
  const replacements = new Map<string, string>();
  if (aliases) {
    for (const account of accounts) {
      for (const label of [account.label, account.email]) {
        if (label) replacements.set(label.toLowerCase(), aliases.get(account.id)!);
      }
    }
    for (const event of events) {
      if (event.account_id && event.account_label) replacements.set(event.account_label.toLowerCase(), aliases.get(event.account_id) ?? 'CH');
    }
  }
  return notificationMasker(labels, aliases ? replacements : undefined);
}

export function notificationMasker(labels: (string | null | undefined)[], aliases?: Map<string, string>) {
  const names = [...new Set(labels)].filter((s): s is string => !!s?.trim()).sort((a, b) => b.length - a.length)
    .map(s => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'));
  const pattern = new RegExp([String.raw`[^\s@<>()\[\],;:"·—]+@[^\s@<>()\[\],;:"·—]+`, ...names].join('|'), 'gi');
  return (s: string) => s.replace(pattern, m => aliases ? aliases.get(m.toLowerCase()) ?? 'CH' : maskIdentity(m, true));
}

function formatBurnBreakdown(burn: BurnSummary, lang: Lang, includeScore = false): string {
  const t = tr(lang);
  const reason = formatBurnDeadlineReason(burn.deadlineKind, lang);
  const suffix = reason ? ` (${reason})` : '';
  const split = burn.conditionalUsd >= 1
    ? t(` · 확정 $${Math.round(burn.firmUsd)} + ${includeScore ? '재구독 조건부 리셋권' : '조건부'} $${Math.round(burn.conditionalUsd)}`,
      ` · firm $${Math.round(burn.firmUsd)} + ${includeScore ? 'resubscribe-conditional' : 'cond.'} $${Math.round(burn.conditionalUsd)}`)
    : burn.bankedIncluded > 0
      ? t(` · 리셋권 ${burn.bankedIncluded}장 포함`, ` · incl. ${burn.bankedIncluded} ${includeScore ? 'banked ' : ''}resets`)
      : '';
  const dl = burn.deadlineDay ? t(`${burn.deadlineDay}${includeScore ? suffix : ''}까지 `, `By ${burn.deadlineDay}${includeScore ? suffix : ''}: `) : '';
  const rate = includeScore
    ? t(` · 하루 필요량 $${burn.pressureUsdPerDay.toFixed(1)}/일 · 어드바이저 점수 ${Math.round(burn.burnScore)}`,
      ` · $${burn.pressureUsdPerDay.toFixed(1)}/day · Score ${Math.round(burn.burnScore)}`)
    : t(` · $${Math.round(burn.pressureUsdPerDay)}/일${suffix}`, ` · $${Math.round(burn.pressureUsdPerDay)}/d${suffix}`);
  return `${dl}${t('소진 대상', 'Burn target')} ≈ $${Math.round(burn.mustBurnUsd)} (~${formatTokens(burn.mustBurnTokens)} tok${split})${rate}`;
}

function buildTimeline(
  events: TimelineEvent[], accounts: PublicAccount[] | undefined, now: number,
  horizon: Horizon, sortMode: SortMode, lang: Lang, privacy: boolean, presentationMode: boolean,
) {
  const roster = new Map(accounts?.map(a => [a.id, a]));
  const aliases = presentationMode ? channelAliases(accounts ?? []) : undefined;
  const safeText = textMasker(events, accounts ?? [], privacy, aliases);
  const candidates = events.filter(e => !e.account_id || !accounts || roster.get(e.account_id)?.enabled);
  const ends = new Map<string, TimelineEvent>();
  const renewals = new Map<string, TimelineEvent>();
  for (const ev of candidates) {
    if (!ev.account_id || !Number.isFinite(timestamp(ev.at, now))) continue;
    if (ev.kind === 'subscription_end') ends.set(ev.account_id, ev);
    if (ev.kind === 'renewal') renewals.set(ev.account_id, ev);
  }
  for (const acc of roster.values()) {
    if (!acc.enabled || acc.billing.auto_renew || ends.has(acc.id)) continue;
    const days = acc.renewal_days_left;
    const at = acc.next_renewal_iso ?? acc.billing.next_renewal_date ?? renewals.get(acc.id)?.at
      ?? (days != null && days >= 0 ? localDate(now + days * DAY_MS) : null);
    if (!at) continue;
    const end: TimelineEvent = {
      id: 'subscription-end-' + acc.id, kind: 'subscription_end', at, days_from_now: days ?? 0,
      provider: acc.provider, account_id: acc.id, account_label: acc.label,
      title: pick(lang, '구독 종료', 'Subscription ends'), detail: '', urgent: true,
    };
    ends.set(acc.id, end);
    candidates.push(end);
  }

  const items: Item[] = [];
  const itemById = new Map<string, Item>();
  const nowDay = calendarDay(now);
  for (const ev of candidates) {
    const acc = ev.account_id ? roster.get(ev.account_id) : undefined;
    if (ev.kind === 'renewal' && acc && !acc.billing.auto_renew) continue;
    let { at, nominal_at } = ev;
    const end = ev.account_id ? ends.get(ev.account_id) : undefined;
    if (end && !acc?.billing.auto_renew && ev.policy_tag === 'forfeit_on_cancel' && timestamp(end.at, now) < timestamp(at, now)) {
      nominal_at ??= at;
      at = end.at;
    }
    const time = timestamp(at, now);
    if (!Number.isFinite(time) || time < now || time > now + horizon * DAY_MS) continue;
    const weekly = ev.kind === 'weekly_reset';
    const est = acc?.token_estimate;
    const tokens = ev.tokens ?? (weekly ? est?.remaining_weekly_tokens : null);
    const usd = ev.value_usd ?? (weekly ? est?.remaining_weekly_value_usd : null);
    const pct = ev.remaining_percent;
    const quota = [pct != null && `${Math.round(pct)}%`, tokens != null && `~${formatTokens(tokens)}`].filter(Boolean).join(' · ');
    const value = [quota && quota + (tokens != null ? ' tok' : ''), usd != null && `≈ ${formatMoney(usd, 'USD')}`].filter(Boolean).join(' · ');
    const item: Item = {
      ...ev, at, nominal_at, time, day: 'D-' + (calendarDay(time) - nowDay),
      urgent: ev.urgent || (ev.kind === 'banked_expiry' && time - now <= 5 * DAY_MS),
      title: safeText(ev.title), detail: safeText(ev.detail), policy_note: safeText(policyNote(ev, lang)),
      provider: acc?.provider ?? ev.provider, account_label: aliases
        ? (ev.account_id ? aliases.get(ev.account_id) ?? 'CH' : '') : maskIdentity(acc?.label ?? ev.account_label, privacy),
      quota: quota || (weekly ? safeText(ev.detail) : ''), value,
    };
    items.push(item);
    itemById.set(item.id, item);
  }
  items.sort((a, b) => a.time - b.time || a.id.localeCompare(b.id));

  const laneById = new Map<string, Lane>();
  for (const item of items) {
    if (!item.account_id || isGuide(item)) continue;
    const acc = roster.get(item.account_id);
    let lane = laneById.get(item.account_id);
    if (!lane) {
      lane = {
        id: item.account_id, name: item.account_label, provider: item.provider, account: acc,
        tier: safeText(acc?.token_estimate.tier_label.split('·')[0].trim() ?? ''), items: [], deadline: Infinity,
        burn: { mustBurnUsd: 0, mustBurnTokens: 0, firmUsd: 0, conditionalUsd: 0, bankedIncluded: 0, pressureUsdPerDay: 0, deadlineDay: null, deadlineKind: null, burnScore: 0, heatLevel: 0, barHeight: 14 },
      };
      laneById.set(lane.id, lane);
    }
    lane.items.push(item);
    if (item.urgent || item.kind === 'subscription_end' || item.policy_tag === 'forfeit_on_cancel') {
      lane.deadline = Math.min(lane.deadline, item.time);
    }
  }

  const lanes = [...laneById.values()];
  for (const lane of lanes) {
    const acc = lane.account;
    const est = acc?.token_estimate;
    const bp = est?.burn_plan;
    const weeklyItem = lane.items.find(e => e.kind === 'weekly_reset');
    const subEndItem = !acc?.billing.auto_renew ? lane.items.find(e => e.kind === 'subscription_end') : undefined;
    const burnScore = acc?.burn_score ?? 0;

    let mustBurnUsd: number, mustBurnTokens: number, firmUsd: number, conditionalUsd: number, bankedIncluded: number, pressureUsdPerDay: number;
    let deadlineDay: string | null = null;
    let deadlineKind: string | null = null;

    if (bp) {
      ({ must_burn_usd: mustBurnUsd, must_burn_tokens: mustBurnTokens, firm_usd: firmUsd,
        conditional_usd: conditionalUsd, banked_included: bankedIncluded, pressure_usd_per_day: pressureUsdPerDay } = bp);
      deadlineKind = bp.deadline_kind ?? null;
      if (bp.deadline_at) {
        const dlMs = timestamp(bp.deadline_at, now);
        if (Number.isFinite(dlMs)) {
          deadlineDay = 'D-' + Math.max(0, calendarDay(dlMs) - nowDay);
          if (!deadlineKind) {
            deadlineKind = subEndItem && Math.abs(subEndItem.time - dlMs) < 60_000 ? 'subscription_end'
              : bp.banked_included > 0 ? 'banked_expiry'
              : lane.items.some(e => e.kind === 'credit_expiry' && Math.abs(e.time - dlMs) < 60_000) ? 'credit_expiry'
              : 'weekly_reset';
          }
        }
      }
    } else {
      const weeklyUsd = weeklyItem?.value_usd ?? est?.remaining_weekly_value_usd ?? 0;
      const days = weeklyItem ? Math.max(0.5, (weeklyItem.time - now) / DAY_MS) : horizon;
      mustBurnUsd = Math.round(weeklyUsd * 10) / 10;
      mustBurnTokens = weeklyItem?.tokens ?? est?.remaining_weekly_tokens ?? 0;
      firmUsd = mustBurnUsd; conditionalUsd = 0; bankedIncluded = 0;
      pressureUsdPerDay = Math.round((weeklyUsd / days) * 10) / 10;
      deadlineDay = weeklyItem?.day ?? null;
      deadlineKind = weeklyItem ? (subEndItem && weeklyItem.time >= subEndItem.time ? 'subscription_end' : 'weekly_reset') : null;
    }

    const urgentRed = lane.items.some(i =>
      (i.kind === 'banked_expiry' && (i.urgent || i.policy_tag === 'forfeit_on_cancel'))
      || (i.kind === 'credit_expiry' && i.policy_tag === 'prepaid_at_risk' && i.urgent)
      || (i.kind === 'perk_credit_expiry' && i.urgent),
    );
    lane.burn = {
      mustBurnUsd, mustBurnTokens, firmUsd, conditionalUsd, bankedIncluded, pressureUsdPerDay,
      deadlineDay, deadlineKind, burnScore, heatLevel: computeHeatLevel(burnScore, urgentRed), barHeight: 14,
    };
  }

  const maxPressure = Math.max(...lanes.map(l => l.burn.pressureUsdPerDay), 20);
  for (const lane of lanes) {
    lane.burn.barHeight = Math.round(14 + 20 * Math.min(1, Math.max(0, lane.burn.pressureUsdPerDay / maxPressure)));
  }
  lanes.sort((a, b) => sortMode === 'heat'
    ? (b.burn.burnScore - a.burn.burnScore) || (b.burn.pressureUsdPerDay - a.burn.pressureUsdPerDay) || (a.deadline - b.deadline) || a.id.localeCompare(b.id)
    : (a.deadline - b.deadline) || (b.burn.burnScore - a.burn.burnScore) || (a.items[0].time - b.items[0].time) || a.id.localeCompare(b.id));

  return { items, itemById, guides: items.filter(isGuide), lanes, laneById, hasFinalCycle: lanes.some(l => l.items.some(i => i.kind === 'final_cycle')) };
}

function ProviderBadge({ provider }: { provider: ProviderKind | null }) {
  if (!provider) return null;
  const meta = providerMeta(provider);
  return (
    <span className="inline-flex shrink-0 items-center gap-1 rounded-[4px] border border-(--border) bg-(--surface-subtle) px-1.5 py-px font-mono-num text-[11px] font-bold tracking-wide text-(--ink)" title={meta.name}>
      <span className="size-1.5 rounded-full" style={{ background: meta.dotColor }} />{meta.short}
    </span>
  );
}

const canSwitch = (acc: PublicAccount | undefined, onActivate: Props['onActivateAccount']): acc is PublicAccount =>
  !!acc && acc.provider in SWITCH_TARGET && acc.enabled && !acc.is_active_local && acc.has_credentials && !!onActivate;

function ActivePill({ acc, lang }: { acc: PublicAccount; lang: Lang }) {
  const target = SWITCH_TARGET[acc.provider];
  return (
    <ToneChip tone="ok" title={pick(lang, `현재 활성 ${target} 계정`, `Currently active in ${target}`)}>
      <span aria-hidden="true" className="size-1.5 rounded-full bg-(--ok-ink)" />
      {pick(lang, '활성', 'ACTIVE')}<span className="sr-only"> · {target}</span>
    </ToneChip>
  );
}

function SwitchButton({ acc, name, lang, activatingId, onActivateAccount, verbose }: { acc: PublicAccount; name: string; lang: Lang; verbose?: boolean } & SwitchProps) {
  const t = tr(lang);
  const target = SWITCH_TARGET[acc.provider];
  const busy = activatingId === acc.id;
  const baseTitle = acc.provider === 'codex'
    ? t(`${name} 계정으로 전환 · ~/.codex/auth.json 교체 후 로컬 Codex 백그라운드 서버 재시작`, `Switch Codex CLI to ${name} · rewrites ~/.codex/auth.json and restarts the local daemon`)
    : acc.provider === 'claude'
      ? t(`${name} 계정으로 Claude CLI 전환 (CLI 전용)`, `Switch Claude CLI to ${name} (CLI only)`)
      : t(`${name} 계정으로 Antigravity 전환 (앱/CLI 재시작 시 반영)`, `Switch Antigravity to ${name} (restart app/CLI to apply)`);
  const title = baseTitle + (activatingId && !busy ? t(' (다른 계정 전환 중)', ' (another switch in progress)') : '');
  return (
    <button type="button" disabled={Boolean(activatingId)} onClick={() => onActivateAccount?.(acc)}
      title={title} aria-label={busy ? t(`${name} 계정으로 ${target} 전환 중`, `Switching ${target} to ${name}`) : title}
      aria-busy={busy || undefined}
      className="te-key inline-flex min-h-6 shrink-0 cursor-pointer items-center gap-1 whitespace-nowrap rounded-[5px] px-1.5 py-px text-[11px] font-semibold disabled:cursor-not-allowed disabled:opacity-45">
      {busy ? <LoaderCircle aria-hidden="true" className="size-3 animate-spin" /> : <ArrowLeftRight aria-hidden="true" className="size-3" />}
      {verbose ? (busy ? t('전환 중', 'Switching') : t(`${target} 전환`, `Switch ${target}`)) : <span className="hidden sm:inline">{t('전환', 'Switch')}</span>}
    </button>
  );
}

const Legend = memo(function Legend({ lang, hasFinalCycle }: { lang: Lang; hasFinalCycle: boolean }) {
  const t = tr(lang);
  return (
    <div className="flex flex-wrap items-center gap-1.5 text-(--ink-secondary)">
      <span className={PILL} title={t('색 진하기: 어드바이저 소진 우선순위 점수', 'Color depth: advisor burn priority rank')}>
        <span>{t('여유', 'Calm')}</span>
        <span className="flex items-center gap-0.5" aria-hidden="true">
          {TIMELINE_HEAT_STEPS.map((mix, idx) => (
            <i key={mix} className="h-2.5 w-2.5 rounded-[2px] border" style={{
              background: `color-mix(in srgb, var(--ink) ${mix}%, var(--surface))`,
              borderColor: `color-mix(in srgb, var(--ink) ${Math.min(100, mix + 20)}%, var(--surface))`,
              opacity: 0.85 + idx * 0.03,
            }} />
          ))}
        </span>
        <strong className="font-semibold text-(--ink)">{t('진할수록 우선순위 높음', 'Deeper = Higher priority')}</strong>
      </span>
      <span className={PILL} title={t('바 두께 = 하루 소진 필요량($/일) · 길이 = 남은 기간 · 면적 = 총 소진 대상($)', 'Bar thickness = required daily burn ($/day) · length = days left · area = total $ to burn')}>
        <span className="flex items-end gap-0.5" aria-hidden="true">
          <i className="h-[4px] w-2 rounded-[1px] bg-(--ink-muted) opacity-65" />
          <i className="h-[8px] w-2 rounded-[1px] bg-(--ink-secondary) opacity-85" />
          <i className="h-[12px] w-2 rounded-[1px] bg-(--signal)" />
        </span>
        <span>{t('두께 = 하루 소진량($/일) · 면적 = 총액', 'Thickness = $/day · Area = Total $')}</span>
      </span>
      <span className={PILL}><i className="size-2 rotate-45 bg-(--warn-ink)" />{t('리셋권 만료', 'Banked reset')}</span>
      <span className={PILL}><i className="h-3 w-0.5 bg-(--danger-ink)" />{t('구독 종료', 'Ends')}</span>
      <span className={PILL}><i className="size-2 rotate-45 border-2 border-(--ok-ink)" />{t('재구독 시 유지', 'Survives resubscribe')}</span>
      {hasFinalCycle && (
        <span className={PILL} title={t('주간 리셋 직후 새로 충전되었다가 구독 종료로 소멸하는 마지막 구간', 'Fresh weekly refill unlocking at reset before subscription cutoff')}>
          <i className="h-2.5 w-3.5 rounded-[2px] border border-dashed border-(--ink-secondary)"
            style={{ backgroundImage: 'repeating-linear-gradient(-45deg, color-mix(in srgb, var(--ink-secondary) 28%, var(--surface)) 0px 2px, transparent 2px 4px)' }} />
          {t('마지막 충전분', 'Final refill')}
        </span>
      )}
      <span className={PILL}><Gift className="size-3 text-(--warn-ink)" />{t('API 크레딧 소멸', 'API credits reset')}</span>
    </div>
  );
});

function EventButton({ item, inspect, lang, className, ...props }: ButtonHTMLAttributes<HTMLButtonElement> & {
  item: Item; inspect: Inspect; lang: Lang; 'data-graph'?: string; 'data-graph-provider'?: ProviderKind;
}) {
  const desc = useMemo(() => {
    const original = item.nominal_at && pick(lang, '원래 만료 ', 'Original expiry ') + when(item.nominal_at, lang);
    return [item.provider && providerMeta(item.provider).name, item.account_label, item.title,
      when(item.at, lang), item.day, item.value || item.detail, original, item.policy_note].filter(Boolean).join(' · ');
  }, [item, lang]);
  const selected = useContext(SelectedEvent) === item.id;
  const select = () => inspect(item.id);
  return <button {...props} type="button" data-selected={selected} aria-pressed={selected} title={desc} aria-label={desc} onPointerEnter={select} onFocus={select} onClick={select}
    className={'te-timeline-item absolute cursor-pointer hover:brightness-95 focus-visible:z-30 ' + (className ?? '')} />;
}

function stack<T>(values: T[], bounds: (value: T) => [number, number]) {
  const levels: [number, number][][] = [];
  const placed = values.map(value => {
    const iv = bounds(value);
    let row = levels.findIndex(lvl => lvl.every(([l, r]) => iv[1] < l || r < iv[0]));
    if (row < 0) { row = levels.length; levels.push([]); }
    levels[row].push(iv);
    return { value, row };
  });
  return { placed, rows: levels.length };
}

const Axis = memo(function Axis({ now, horizon, guides, position, inspect, lang }: {
  now: number; horizon: Horizon; guides: Item[]; position: Position; inspect: Inspect; lang: Lang;
}) {
  const t = tr(lang);
  const step = horizon === 7 ? 2 : horizon === 14 ? 3 : 5;
  const ticks = Array.from({ length: Math.floor((horizon - 1) / step) }, (_, i) => (i + 1) * step);
  const flags = stack(guides, item => { const x = position(item.time); return x > 50 ? [x - 31, x] : [x, x + 31]; });
  return (
    <div className="relative z-10 flex border-b border-(--border-strong) bg-(--surface-subtle)">
      <div className={LABEL_COL + ' sticky left-0 z-20 flex items-center justify-between border-r border-(--border) bg-(--surface-subtle) px-4 py-2 font-mono-num text-[11px] font-bold tracking-wider uppercase text-(--ink-muted)'}>
        <span>{t('채널 / 계정', 'CHANNEL / ACCOUNT')}</span>
        <span>TAPE</span>
      </div>
      <div className="relative mr-4 min-w-0 flex-1 font-mono-num text-[11px] tabular-nums text-(--ink-muted)" style={{ height: 36 + flags.rows * 23 }}>
        {/* Precision tape ruler micro-ticks along bottom edge */}
        <div
          aria-hidden="true"
          className="pointer-events-none absolute inset-x-0 bottom-0 h-[5px] opacity-45"
          style={{ backgroundImage: 'repeating-linear-gradient(to right, var(--border-strong) 0px 1px, transparent 1px 10px)' }}
        />
        <span
          className="absolute top-1.5 left-0 inline-flex items-center gap-1 rounded-[3px] px-1.5 py-0.5 text-[11px] font-bold leading-none"
          style={{ backgroundColor: 'var(--signal)', color: 'var(--signal-ink)' }}
        >
          {t('오늘', 'NOW')} · D-0
        </span>
        {ticks.map(day => {
          const d = new Date(now + day * DAY_MS);
          return (
            <span key={day} className="absolute top-2 -translate-x-1/2 font-semibold" style={{ left: (day / horizon) * 100 + '%' }}>
              {d.getMonth() + 1}/{d.getDate()}
            </span>
          );
        })}
        <span className="absolute top-2 right-0 font-bold text-(--ink-secondary)">D+{horizon}</span>
        {flags.placed.map(({ value: item, row }) => {
          const x = position(item.time);
          return (
            <div key={item.id} className="pointer-events-none absolute bottom-0 border-l border-dashed" style={{ left: x + '%', top: 32 + row * 23, color: colorFor(item) }}>
              <EventButton item={item} inspect={inspect} lang={lang}
                className={'pointer-events-auto top-0 rounded-[4px] border bg-(--surface) px-2 py-px font-mono-num text-[11px] font-bold whitespace-nowrap ' + (x > 50 ? '-translate-x-full' : '')}>
                {item.kind === 'global_reset' ? t('글로벌 리셋', 'Global reset') : t('프로모션 종료', 'Promo ends')} {item.day}
              </EventButton>
            </div>
          );
        })}
      </div>
    </div>
  );
});

const LaneTrack = memo(function LaneTrack({ lane, position, lang, inspect, onSelectAccount, onToggleAutoRenew, horizon, activatingId, onActivateAccount }: {
  lane: Lane; position: Position; lang: Lang; inspect: Inspect; horizon: Horizon;
} & Pick<Props, 'onSelectAccount' | 'onToggleAutoRenew'> & SwitchProps) {
  const t = tr(lang);
  const acc = lane.account;
  const end = !acc?.billing.auto_renew ? lane.items.find(e => e.kind === 'subscription_end') : undefined;
  const wall = end ? position(end.time) : null;
  const bars = lane.items.filter(e => e.kind === 'weekly_reset');
  const finalCycles = lane.items.filter(e => e.kind === 'final_cycle');
  const dots = lane.items.filter(e => e.kind !== 'weekly_reset' && e.kind !== 'final_cycle' && e !== end);
  const accent = lane.provider ? providerMeta(lane.provider).dotColor : MUTED;
  const days = acc?.renewal_days_left;
  const ending = acc ? !acc.billing.auto_renew : !!end;
  const statusDay = days != null && (ending || days <= horizon) ? 'D-' + Math.max(0, days) : end?.day;
  const { barHeight, heatLevel, mustBurnUsd, mustBurnTokens, pressureUsdPerDay, deadlineDay, deadlineKind } = lane.burn;
  const barSlot = barHeight + 6;
  const barRows = Math.max(bars.length, finalCycles.length > 0 ? 1 : 0);
  const placed = stack(dots, item => {
    const x = position(item.time);
    const ghost = item.policy_tag === 'forfeit_on_cancel' && item.nominal_at ? position(Date.parse(item.nominal_at)) : x;
    const kept = item.policy_tag === 'survives_on_resubscribe';
    return [x - (kept && x > 50 ? 11 : 3), Math.max(x + (kept && x <= 50 ? 11 : 3), ghost + 3)];
  });
  const top = wall != null ? 22 : placed.rows === 0 && barRows === 1 ? Math.max(8, Math.round((58 - barHeight) / 2)) : 6;
  const markerTop = top + barRows * barSlot;
  const fillMix = TIMELINE_HEAT_STEPS[heatLevel];
  const borderMix = Math.min(100, fillMix + 22);
  const usdRounded = Math.round(mustBurnUsd);
  const perDayRounded = Math.round(pressureUsdPerDay);
  const reason = formatBurnDeadlineReason(deadlineKind, lang);
  const poolAmount = mustBurnUsd >= 1
    ? `$${usdRounded} · ${perDayRounded >= 1 ? `$${perDayRounded}/${t('일', 'd')}` : `<$1/${t('일', 'd')}`}`
    : mustBurnTokens > 0 ? `~${formatTokens(mustBurnTokens)}` : '';
  const poolBadge = poolAmount ? `${deadlineDay ? t(`${deadlineDay}까지 `, `By ${deadlineDay} · `) : ''}${poolAmount}${reason ? ` (${reason})` : ''}` : '';
  const hasFinalCycle = finalCycles.length > 0;
  const statusCls = 'shrink-0 rounded-[4px] border px-1.5 py-px font-mono-num text-[11px] font-semibold '
    + (ending ? 'border-(--danger-border) bg-(--danger-bg) text-(--danger-ink)' : 'border-(--border) bg-(--surface-subtle) text-(--ink-secondary)');
  const statusText = `${ending ? t('해지 예정', 'Ends') : t('재결제', 'Renews')} ${statusDay}`;

  return (
    <div className="relative flex border-b border-dashed border-(--border) last:border-b-0"
      style={{ background: heatLevel >= 3 ? `color-mix(in srgb, ${accent} ${heatLevel === 4 ? 5 : 2.5}%, transparent)` : undefined }}>
      <div
        className={LABEL_COL + ' sticky left-0 z-20 flex flex-col items-start justify-center gap-1 border-r border-(--border) py-2 pr-3 pl-4 text-left transition-colors hover:bg-(--surface-hover)'}
        style={acc?.is_active_local
          ? { backgroundColor: 'color-mix(in srgb, var(--ok-ink) 7%, var(--surface))', boxShadow: 'inset 3px 0 0 var(--ok-ink)' }
          : { backgroundColor: 'var(--surface)' }}
      >
        <div className="flex w-full min-w-0 items-center gap-1.5">
          <button type="button" onClick={() => onSelectAccount(lane.id)} title={t(`${lane.name} 계정 설정`, `Account settings · ${lane.name}`)}
            className="group flex min-h-6 min-w-0 flex-1 cursor-pointer items-center gap-1.5 text-left">
            <ProviderBadge provider={lane.provider} />
            <span className={'min-w-0 truncate text-xs group-hover:underline ' + (acc?.is_active_local ? 'font-bold' : 'font-semibold')}>{lane.name}</span>
          </button>
          {acc?.is_active_local ? <ActivePill acc={acc} lang={lang} />
            : canSwitch(acc, onActivateAccount) && <SwitchButton acc={acc} name={lane.name} lang={lang} activatingId={activatingId} onActivateAccount={onActivateAccount} />}
        </div>
        <span className="flex w-full flex-wrap items-center gap-1 text-[11px]">
          {statusDay && (acc && onToggleAutoRenew ? (
            <button type="button" onClick={() => onToggleAutoRenew(acc)} className={statusCls + ' cursor-pointer transition-colors hover:bg-(--surface-hover)'}
              title={ending ? t('클릭해서 자동 갱신으로 전환', 'Click to switch back to auto-renew') : t('클릭해서 해지 예정(미갱신)으로 전환', 'Click to mark as non-renewing')}>
              {statusText}
            </button>
          ) : <span className={statusCls}>{statusText}</span>)}
          {poolBadge ? (
            <span title={formatBurnBreakdown(lane.burn, lang, true)}
              className="max-w-full truncate rounded-[4px] border px-1.5 py-px font-mono-num text-[11px] font-semibold text-(--ink-secondary)"
              style={{
                borderColor: `color-mix(in srgb, ${accent} ${Math.max(18, Math.round(fillMix * 0.36))}%, var(--border))`,
                background: `color-mix(in srgb, ${accent} ${Math.max(9, Math.round(fillMix * 0.18))}%, var(--surface-subtle))`,
              }}>
              {poolBadge}
            </span>
          ) : lane.tier && <span className="truncate font-mono-num text-(--ink-muted)">{lane.tier}</span>}
        </span>
      </div>

      <div className="relative mr-4 min-h-[60px] min-w-0 flex-1 bg-(--surface-subtle)/25" style={{ minHeight: Math.max(60, markerTop + placed.rows * 22 + 8) }}>
        {end && wall != null && (
          <>
            <div aria-hidden="true" className="pointer-events-none absolute inset-y-0 right-0"
              style={{ left: wall + '%', backgroundImage: 'repeating-linear-gradient(-45deg, var(--danger-bg) 0px 3px, transparent 3px 8px)' }} />
            <EventButton item={end} lang={lang} inspect={inspect} className="z-[2] inset-y-0 w-2 -translate-x-1/2" style={{ left: wall + '%' }}>
              <i className="absolute inset-y-0 left-1/2 w-0.5 -translate-x-1/2 bg-(--danger-ink)" />
              <span className={'absolute top-0.5 left-1/2 rounded-[3px] bg-(--danger-ink) px-1.5 font-mono-num text-[11px] font-bold whitespace-nowrap text-(--surface) ' + (wall > 50 ? '-translate-x-full' : '')}>
                {t('종료', 'End')} {end.day}
              </span>
            </EventButton>
          </>
        )}
        {bars.map((item, i) => {
          const x = position(item.time);
          const nominal = item.nominal_at ? position(Date.parse(item.nominal_at)) : x;
          const y = top + i * barSlot;
          const pctStr = item.remaining_percent != null ? `${Math.round(item.remaining_percent)}%` : '';
          const barLabel = mustBurnUsd >= 1
            ? [pctStr, `$${usdRounded}${(!hasFinalCycle || x >= 24) && perDayRounded >= 1 ? ` ($${perDayRounded}/${t('일', 'd')})` : ''}`].filter(Boolean).join(' · ')
            : item.quota;
          const showInside = !(hasFinalCycle && x < 16) && x >= 24;
          const barColor = 'var(--graph-fill)';
          return (
            <div key={item.id}>
              {nominal > x && nominal <= 100 && <span aria-hidden="true" className="absolute border-t border-dashed opacity-70" style={{ left: x + '%', width: nominal - x + '%', top: y + barHeight / 2, borderColor: accent }} />}
              <EventButton item={item} lang={lang} inspect={inspect}
                data-graph="timeline-bar"
                data-graph-provider={lane.provider ?? undefined}
                className={
                  'te-bar-h z-10 left-0 overflow-visible border transition-shadow '
                  + (hasFinalCycle ? 'rounded-l-[4px] rounded-r-[2px] ' : 'rounded-[4px] ')
                }
                style={{
                  width: `max(1px, ${x}%)`, height: barHeight, top: y,
                  backgroundColor: `color-mix(in srgb, ${barColor} ${Math.max(22, Math.round(fillMix * 0.78))}%, var(--surface))`,
                  borderColor: `color-mix(in srgb, ${barColor} ${borderMix}%, var(--border-strong))`,
                  boxShadow: 'inset 0 1px 0 rgba(255, 255, 255, 0.24)',
                }}>
                <span className={
                  'absolute top-1/2 -translate-y-1/2 rounded-[3px] px-1.5 py-[1px] font-mono-num font-bold whitespace-nowrap tabular-nums '
                  + (barHeight >= 24 ? 'text-[11px] leading-4 ' : 'text-[11px] leading-3.5 ')
                  + (showInside
                    ? 'left-2 border border-(--border) bg-(--surface)/92 text-(--ink) shadow-xs'
                    : 'left-full ml-2 border border-(--border) bg-(--surface) text-(--ink)')
                }>
                  {hasFinalCycle && x < 16 ? (pctStr || `$${usdRounded}`) : barLabel}
                </span>
                {/* Machined OP-1 tape end-stop marker (Signal Orange cap on peak priority) */}
                <i
                  aria-hidden="true"
                  className="absolute top-1/2 right-0 translate-x-1/2 -translate-y-1/2 rounded-[1.5px] border border-(--surface)"
                  style={{ width: 5, height: Math.max(12, barHeight - 2), background: heatLevel === 4 ? 'var(--signal)' : barColor }}
                />
              </EventButton>
            </div>
          );
        })}
        {finalCycles.map(fc => {
          const startMs = fc.nominal_at ? Date.parse(fc.nominal_at) : fc.time;
          const startX = Math.max(0, Math.min(100, position(startMs)));
          const endX = Math.max(startX, Math.min(100, position(fc.time)));
          const segW = endX - startX;
          const hrs = Math.max(1, (fc.time - startMs) / 3_600_000);
          const span = hrs >= 48 ? `${(hrs / 24).toFixed(1)}${t('일', 'd')}` : `${Math.round(hrs)}h`;
          const fcUsd = fc.value_usd != null && fc.value_usd >= 1 ? `≈ $${Math.round(fc.value_usd)}` : '';
          const fits = segW >= 22;
          return (
            <EventButton key={fc.id} item={fc} lang={lang} inspect={inspect}
              data-graph="timeline-refill"
              data-graph-provider={lane.provider ?? undefined}
              className="z-[9] rounded-r-[4px] border border-dashed transition-colors"
              style={{
                left: startX + '%', width: `max(1px, ${segW}%)`, height: barHeight, top,
                backgroundImage: 'repeating-linear-gradient(-45deg, color-mix(in srgb, var(--graph-fill) 34%, var(--surface)) 0px 4px, color-mix(in srgb, var(--graph-fill) 10%, var(--surface)) 4px 8px)',
                borderColor: 'color-mix(in srgb, var(--graph-fill) 82%, var(--surface))',
              }}>
              <span className={'absolute top-1/2 -translate-y-1/2 rounded-md px-1.5 py-0.5 text-[11px] font-semibold whitespace-nowrap tabular-nums '
                + (fits ? 'left-2 bg-(--surface)/90 text-(--ink)' : (endX <= 74 ? 'left-full ml-1.5' : 'right-full mr-2') + ' border border-(--border-strong) bg-(--surface) text-(--ink) shadow-xs')}>
                {t(`마지막 충전 ${fcUsd} · ${span}`, `Final refill ${fcUsd} · ${span}`)}
              </span>
            </EventButton>
          );
        })}
        {placed.placed.map(({ value: item, row }) => {
          const x = position(item.time);
          const y = markerTop + row * 22 + 10;
          const kept = item.policy_tag === 'survives_on_resubscribe';
          const forced = item.policy_tag === 'forfeit_on_cancel';
          const nominal = forced && item.nominal_at ? position(Date.parse(item.nominal_at)) : x;
          const ghost = nominal > 100 ? Math.max(x, 98) : nominal;
          return (
            <div key={item.id} style={{ color: colorFor(item) }}>
              {nominal > x && (
                <>
                  <span aria-hidden="true" className="pointer-events-none absolute border-t border-dashed border-(--danger-ink) opacity-65"
                    style={{ top: y, left: x + '%', width: ghost - x + '%' }} />
                  <EventButton item={item} lang={lang} inspect={inspect} className="z-10 grid size-4 -translate-x-1/2 -translate-y-1/2 place-items-center" style={{ top: y, left: ghost + '%' }}>
                    <i className="size-2 rotate-45 border border-(--danger-ink) bg-(--danger-bg) opacity-65" />
                    {nominal > 100 && <span className="absolute left-3 text-[11px]">→</span>}
                  </EventButton>
                </>
              )}
              <EventButton item={item} lang={lang} inspect={inspect} className="z-10 grid size-5 -translate-x-1/2 -translate-y-1/2 place-items-center rounded" style={{ top: y, left: x + '%' }}>
                {item.kind === 'credit_expiry' ? <CreditCard className={'size-4 rounded border bg-(--surface) p-px ' + (item.policy_tag === 'prepaid_at_risk' ? 'bg-(--danger-bg)' : '')} />
                  : item.kind === 'perk_credit_expiry' ? <Gift className="size-4 bg-(--surface)" />
                  : item.kind === 'renewal' ? <><i className="absolute inset-y-0 border-l border-(--border-strong)" /><CalendarDays className="relative size-3.5 bg-(--surface)" /></>
                  : <i className={'size-2.5 rotate-45 border-2 ' + (kept ? 'border-(--ok-ink) bg-(--surface)' : 'border-current bg-current') + (forced && item.urgent ? ' ring-2 ring-(--danger-border) ring-offset-1 ring-offset-(--surface)' : '')} />}
                {kept && <span className={'absolute whitespace-nowrap rounded-full bg-(--ok-bg) px-1.5 py-px text-[11px] font-bold text-(--ok-ink) ' + (x > 50 ? 'right-full mr-1' : 'left-full ml-1')}>{t('유지', 'Kept')}</span>}
              </EventButton>
            </div>
          );
        })}
      </div>
    </div>
  );
});

const Inspector = memo(function Inspector({ item, lane, lang, activatingId, onActivateAccount }: { item: Item; lane?: Lane; lang: Lang } & SwitchProps) {
  const t = tr(lang);
  const acc = lane?.account;
  const policy = policyLabel(item.policy_tag, lang);
  const burn = lane?.burn;
  return (
    <div aria-live="polite" aria-atomic="true" className="border-t border-(--border-strong) bg-(--surface-subtle) px-4 py-3">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs">
        <span className="inline-flex shrink-0 items-center gap-1.5">
          <ProviderBadge provider={item.provider} />
          <span className="font-medium wrap-anywhere text-(--ink-secondary)">{lane?.name ?? item.account_label}</span>
          {acc?.is_active_local ? <ActivePill acc={acc} lang={lang} />
            : canSwitch(acc, onActivateAccount) && <SwitchButton acc={acc} name={lane?.name ?? item.account_label} lang={lang} verbose activatingId={activatingId} onActivateAccount={onActivateAccount} />}
        </span>
        <span className="font-semibold wrap-anywhere">{item.title}</span>
        {policy && <span className={PILL} style={{ color: colorFor(item) }}>{policy}</span>}
        {burn && burn.mustBurnUsd >= 1 && (
          <span className={PILL + ' ml-auto font-mono-num text-(--ink-secondary)'}>{formatBurnBreakdown(burn, lang)}</span>
        )}
      </div>
      <div className="mt-1 flex flex-wrap gap-x-3 gap-y-1 text-[11px] tabular-nums text-(--ink-secondary)">
        <span>{item.day} · <time dateTime={item.at}>{when(item.at, lang)}</time></span>
        {(item.value || item.detail) && <strong className="font-semibold wrap-anywhere">{item.value || item.detail}</strong>}
      </div>
      {item.nominal_at && (item.kind === 'final_cycle' ? (
        <p className="mt-1 text-[11px] text-(--ink-secondary)">
          {t('주간 충전 시작', 'Refill starts')} · {when(item.nominal_at, lang)} → {t('구독 종료', 'Subscription ends')} · {when(item.at, lang)}
        </p>
      ) : (
        <p className="mt-1 text-[11px] text-(--danger-ink)">
          {t('원래 만료', 'Original expiry')} · {when(item.nominal_at, lang)} → {t('구독 종료로 단축', 'Shortened by subscription end')}
        </p>
      ))}
      {item.policy_note && <p className="mt-1 text-xs leading-relaxed wrap-anywhere text-(--ink-secondary)">{item.policy_note}</p>}
    </div>
  );
});

const Agenda = memo(function Agenda({ items, lang, onSelectAccount }: { items: Item[]; lang: Lang } & Pick<Props, 'onSelectAccount'>) {
  const [expanded, setExpanded] = useState(false);
  const id = useId();
  const t = tr(lang);
  return (
    <div className="border-t border-(--border)">
      <button type="button" aria-expanded={expanded} aria-controls={id} onClick={() => setExpanded(o => !o)}
        className="flex w-full cursor-pointer items-center gap-2 rounded-b-[9px] px-4 py-3 text-left text-xs font-semibold transition-colors hover:bg-(--surface-hover)">
        <List className="size-4 text-(--ink-muted)" />
        {t(`상세 일정 목록 (${items.length}건) ${expanded ? '접기' : '보기'}`, `${expanded ? 'Hide' : 'Show'} detailed agenda (${items.length})`)}
        <ChevronDown className={'ml-auto size-4 text-(--ink-muted) ' + (expanded ? 'rotate-180' : '')} />
      </button>
      <ol id={id} hidden={!expanded} className="divide-y divide-(--border) border-t border-(--border)">
        {expanded && items.map(item => {
          const policy = policyLabel(item.policy_tag, lang);
          return (
            <li key={item.id} className="flex items-start gap-3 px-4 py-2.5">
              <span className="min-w-10 rounded-md bg-(--surface-subtle) px-1 py-1 text-center text-[11px] font-bold tabular-nums" style={{ color: colorFor(item) }}>{item.day}</span>
              <div className="min-w-0 flex-1">
                <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs">
                  <ProviderBadge provider={item.provider} />
                  {item.account_id
                    ? <button type="button" onClick={() => onSelectAccount(item.account_id!)} className="cursor-pointer font-medium wrap-anywhere text-(--ink-secondary) hover:underline">{item.account_label}</button>
                    : <span className="wrap-anywhere text-(--ink-secondary)">{item.account_label}</span>}
                  <span className="font-semibold wrap-anywhere">{item.title}</span>
                  {policy && <span className={PILL} style={{ color: colorFor(item) }}>{policy}</span>}
                </div>
                <div className="mt-1 flex flex-wrap gap-x-3 text-[11px] tabular-nums text-(--ink-secondary)">
                  <time dateTime={item.at}>{when(item.at, lang)}</time>
                  <span className="font-medium wrap-anywhere">{item.value || item.detail}</span>
                </div>
              </div>
            </li>
          );
        })}
      </ol>
    </div>
  );
});

export function demoAutoRedeem(s: AutoRedeemStatusSummary, lang: Lang): AutoRedeemStatusSummary {
  return {
    ...s, next_account_label: '', next_credit_label: '', last_attempt_account_label: '',
    last_attempt_credit_label: '', last_attempt_detail: '', last_attempt_error: '',
    next_skip_reason: s.next_skip_reason ? tr(lang)('사용 조건 미충족', 'Requirements not met') : '',
  };
}

function attemptResult(outcome: string | null | undefined, lang: Lang) {
  const t = tr(lang);
  switch (outcome) {
    case 'redeemed': return { tone: 'ok', icon: '✅', label: t('자동 사용 완료', 'Auto-redeemed') } as const;
    case 'failed': return { tone: 'danger', icon: '⚠️', label: t('자동 사용 실패', 'Auto-redeem failed') } as const;
    case 'missed': return { tone: 'danger', icon: '❌', label: t('자동 사용 놓침', 'Auto-redeem missed') } as const;
    case 'skipped': return { tone: 'warn', icon: '⏭️', label: t('자동 사용 건너뜀', 'Auto-redeem skipped') } as const;
    case 'deferred': return { tone: 'warn', icon: '⏳', label: t('재확인 대기', 'Recheck pending') } as const;
    case 'retrying': return { tone: 'warn', icon: '⏳', label: t('재시도 중', 'Retrying') } as const;
    default: return { tone: 'info', icon: '🎟️', label: t('최근 시도', 'Last attempt') } as const;
  }
}

export function autoRedeemAttempt(s: AutoRedeemStatusSummary, lang: Lang, privacy: boolean) {
  const result = attemptResult(s.last_attempt_outcome, lang);
  const safe = privacy ? notificationMasker([s.last_attempt_account_label, s.next_account_label]) : (v: string) => v;
  const body = [
    s.last_attempt_provider && providerMeta(s.last_attempt_provider).name,
    maskIdentity(s.last_attempt_account_label, privacy),
    safe(s.last_attempt_credit_label || ''), safe(s.last_attempt_detail || s.last_attempt_error || ''),
  ].filter(Boolean).join(' · ');
  return { ...result, title: result.icon + tr(lang)(' 리셋권 ', ' Banked reset · ') + result.label, body };
}

export const AutoRedeemStatusPill = memo(function AutoRedeemStatusPill({ status: s, lang, privacy }: { status?: AutoRedeemStatusSummary | null; lang: Lang; privacy: boolean }) {
  const now = useNow();
  if (!s) return null;
  const armed = s.armed_count > 0;
  const recent = Boolean(s.last_attempt_at && now - Date.parse(s.last_attempt_at) <= DAY_MS);
  if (!armed && !recent) return null;
  const t = tr(lang);
  const who = [s.next_provider && providerMeta(s.next_provider).name, maskIdentity(s.next_account_label, privacy)].filter(Boolean).join(' · ');
  const ready = !s.next_skip_reason && s.next_usable_now && s.next_has_usage;
  const last = recent && s.last_attempt_at ? autoRedeemAttempt(s, lang, privacy) : null;
  return (
    <div role="status" className="space-y-1.5 rounded-lg border border-(--border) bg-(--surface-subtle) px-2.5 py-2 text-[11px] text-(--ink-secondary)">
      {armed && <>
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
          <Zap aria-hidden="true" className="size-3.5" style={{ color: WARN }} />
          <span className="font-semibold text-(--ink)">{t(`리셋권 자동 사용 대기 ${s.armed_count}건`, `Auto-redeem armed ×${s.armed_count}`)}</span>
          {s.next_trigger_at && <time dateTime={s.next_trigger_at} className="font-mono-num tabular-nums">
            <Countdown iso={s.next_trigger_at} lang={lang} tickMs={5_000} /> ({formatShortDate(s.next_trigger_at, lang, true)})
          </time>}
          {who && <span className="wrap-anywhere">{who}</span>}
          {ready && <ToneChip tone="ok">{t('준비 완료', 'Ready')}</ToneChip>}
          {s.next_skip_reason && <>
            <ToneChip tone="warn">{t('건너뜀 예정', 'Will skip')}</ToneChip>
            <span className="wrap-anywhere" style={{ color: WARN }}>
              {privacy ? notificationMasker([s.next_account_label])(s.next_skip_reason) : s.next_skip_reason}
            </span>
          </>}
        </div>
        <div className="font-semibold" style={{ color: s.keep_awake_active ? WARN : DANGER }}>
          {s.keep_awake_active ? t('Mac 유휴 절전 방지 중 · 덮개를 닫거나 전원을 끄지 마세요', 'Keeping Mac awake · Leave the lid open and power on') : t('만료 전 Mac 켜짐·잠자기 해제 필요', 'Keep Mac on & awake until expiry')}
        </div>
      </>}
      {last && <div className={'flex flex-wrap items-center gap-x-2 gap-y-1' + (armed ? ' border-t border-dashed border-(--border) pt-1.5' : '')}>
        <ToneChip tone={last.tone} style={last.tone === 'ok' ? { color: 'var(--ok-ink, #15803d)' } : undefined}>{last.label}</ToneChip>
        {last.body && <span className="wrap-anywhere">{last.body}</span>}
        <span className="text-(--ink-muted)"><RelativeTime iso={s.last_attempt_at} lang={lang} /></span>
      </div>}
    </div>
  );
});

export const TimelineStrip = memo(function TimelineStrip({ events, accounts, lang, privacy, autoRedeem, onSelectAccount, onToggleAutoRenew, activatingId, onActivateAccount,
  previewOffsetMins, onPreviewOffsetChange, presentationMode = false }: Props) {
  const txt = TEXT[lang];
  const t = tr(lang);
  const offset = usePlayhead(previewOffsetMins);
  const [horizon, setHorizon] = useState<Horizon>(() => offset > 0 ? (offset > 360 ? 1 : 0.25)
    : readStored(STORAGE_KEY, v => horizons.find(d => d === Number(v)) ?? 0.25, 0.25));
  const short = horizon <= 1;
  const preview = useCallback((mins: number | null) => {
    if (previewOffsetMins === undefined) setPlayhead(mins);
    onPreviewOffsetChange?.(mins);
  }, [previewOffsetMins, onPreviewOffsetChange]);
  useEffect(() => () => setPlayhead(null), []);
  const [sortMode, setSortMode] = useState<SortMode>(() => readStored(SORT_KEY, v => (v === 'deadline' ? 'deadline' : 'heat'), 'heat'));
  const now = useNow(60_000);
  const [inspectedId, inspect] = useState<string | null>(null);
  const heading = useId();
  const redeemStatus = useMemo(() => presentationMode && autoRedeem ? demoAutoRedeem(autoRedeem, lang) : autoRedeem,
    [presentationMode, autoRedeem, lang]);

  const { items, itemById, lanes, laneById, guides, hasFinalCycle } = useMemo(
    () => buildTimeline(events, accounts, now, horizon, sortMode, lang, privacy, presentationMode),
    [events, accounts, now, horizon, sortMode, lang, privacy, presentationMode],
  );
  const inspected = (inspectedId ? itemById.get(inspectedId) : undefined) ?? lanes[0]?.items[0] ?? items[0];
  const inspectedLane = inspected && !isGuide(inspected) && inspected.account_id ? laneById.get(inspected.account_id) : undefined;
  const position = useCallback<Position>(time => ((time - now) / (DAY_MS * horizon)) * 100, [now, horizon]);
  const choose = (days: Horizon) => {
    if (offset > 0) preview(null);
    setHorizon(days);
    try { localStorage.setItem(STORAGE_KEY, String(days)); } catch { /* ignore */ }
  };
  const chooseSort = (mode: SortMode) => { setSortMode(mode); try { localStorage.setItem(SORT_KEY, mode); } catch { /* ignore */ } };

  return (
    <section data-swimlane-timeline="" aria-labelledby={heading} className="bento-card col-span-full w-full min-w-0 text-(--ink)">
      <header className="space-y-3 border-b border-dashed border-(--border) bg-(--surface-subtle)/45 px-4 py-3">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-2">
            <ChartGantt aria-hidden="true" className="size-4 text-(--signal)" />
            <h2 id={heading} className="text-sm font-bold tracking-tight">{txt.timelineTitle}</h2>
            <span className="rounded-[4px] border border-(--border) bg-(--surface) px-1.5 py-0.5 font-mono-num text-[11px] font-bold tabular-nums text-(--ink-secondary)">{items.length}</span>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            {!short && (
              <SegmentedControl<SortMode> ariaLabel={t('정렬 기준', 'Sort lanes')} value={sortMode} onChange={chooseSort}
                options={[{ id: 'heat', label: t('소진 우선', 'Burn priority') }, { id: 'deadline', label: t('마감일 순', 'Soonest') }]} />
            )}
            <SegmentedControl<Horizon> ariaLabel={t('표시 기간', 'Timeline horizon')} value={horizon} onChange={choose} className="font-mono-num"
              options={horizons.map(id => ({ id, label: id <= 1 ? `${id * 24}H` : `${id}D` }))} />
            <span className={PILL + ' text-(--ink-secondary)'}><Clock className="size-3" />{getLocalTimeZoneShort()}</span>
          </div>
        </div>
        {!short && <Legend lang={lang} hasFinalCycle={hasFinalCycle} />}
        <AutoRedeemStatusPill status={redeemStatus} lang={lang} privacy={privacy} />
      </header>

      {short ? (
        <Sequencer key={horizon} accounts={accounts} now={now} lang={lang} horizon={horizon}
          offset={offset} onPreview={preview} />
      ) : items.length === 0 ? (
        <div className="flex flex-wrap items-center justify-center gap-2 px-4 py-6 text-xs text-(--ink-muted)">
          {events.length === 0 ? txt.timelineEmpty : t(`향후 ${horizon}일 내 일정이 없습니다.`, `No events in the next ${horizon} days.`)}
          {events.length > 0 && horizons.filter(d => d > horizon).map(d => (
            <button key={d} type="button" onClick={() => choose(d)} className={PILL + ' cursor-pointer hover:border-(--border-strong) hover:text-(--ink)'}>
              {t(`${d}일로 넓혀서 보기`, `Show ${d} days`)}
            </button>
          ))}
        </div>
      ) : (
        <SelectedEvent.Provider value={inspected?.id}>
          <div role="region" aria-label={t('계정별 타임라인', 'Account timeline')} tabIndex={0} className="overflow-x-auto overscroll-x-contain">
            <div className="min-w-[720px]">
              <Axis now={now} horizon={horizon} guides={guides} position={position} inspect={inspect} lang={lang} />
              <div className="relative isolate min-h-5">
                <div aria-hidden="true" className={'pointer-events-none absolute inset-y-0 right-4 ' + TRACK_OFFSET}
                  style={{ backgroundImage: 'linear-gradient(to right, var(--border) 1px, transparent 1px)', backgroundSize: 100 / horizon + '% 100%' }}>
                  <i className="absolute inset-y-0 left-0 z-10 w-[2px] bg-(--signal)" />
                  <i className="absolute inset-y-0 right-0 border-r border-(--border-strong)" />
                </div>
                <div className={'pointer-events-none absolute inset-y-0 right-4 z-[1] ' + TRACK_OFFSET}>
                  {guides.map(item => (
                    <EventButton key={item.id} item={item} lang={lang} inspect={inspect} tabIndex={-1}
                      className="pointer-events-auto inset-y-0 w-2 -translate-x-1/2" style={{ left: position(item.time) + '%', color: colorFor(item) }}>
                      <i className="absolute inset-y-0 left-1/2 border-l border-dashed opacity-80" />
                    </EventButton>
                  ))}
                </div>
                {lanes.map(lane => (
                  <LaneTrack key={lane.id} lane={lane} position={position} lang={lang} horizon={horizon}
                    inspect={inspect} onSelectAccount={onSelectAccount} onToggleAutoRenew={onToggleAutoRenew}
                    activatingId={activatingId} onActivateAccount={onActivateAccount} />
                ))}
              </div>
            </div>
          </div>
          <Inspector item={inspected} lane={inspectedLane} lang={lang} activatingId={activatingId} onActivateAccount={onActivateAccount} />
        </SelectedEvent.Provider>
      )}
      {items.length > 0 && <Agenda items={items} lang={lang} onSelectAccount={onSelectAccount} />}
    </section>
  );
});

const STEPS = 24;

function availabilityTape(accounts: PublicAccount[], now: number, step: number) {
  return CHANNELS.map(provider => {
    const quotas = accounts.filter(a => a.enabled && a.provider === provider).map(a => accountQuota(a));
    const sample = (mins: number) => {
      const at = now + mins * 60_000;
      let available: number | null = null;
      const resets = new Set<string>();
      for (const quota of quotas) {
        const projection = projectQuota(quota, now, at);
        if (projection.available != null) available = Math.max(available ?? 0, projection.available);
        for (const [meter, label] of [[quota.five, '5H'], [quota.week, '7D']] as const) {
          const reset = meter.reset;
          if (reset && reset > now && reset < quota.cutoff && reset > at - step * 60_000 && reset <= at) resets.add(label);
        }
      }
      return { available, resets: (['5H', '7D'] as const).filter(label => resets.has(label)) };
    };
    return {
      provider, short: providerMeta(provider).short, current: sample(0),
      steps: Array.from({ length: STEPS }, (_, i) => sample((i + 1) * step)),
    };
  });
}

function Sequencer({ accounts, lang, horizon, now, offset, onPreview }: {
  accounts: PublicAccount[]; lang: Lang; horizon: Horizon; now: number; offset: number;
  onPreview: (mins: number | null) => void;
}) {
  const t = tr(lang);
  const [playing, setPlaying] = useState(false);
  const step = horizon === 0.25 ? 15 : 60;
  const duration = STEPS * step;
  const lanes = useMemo(() => availabilityTape(accounts, now, step), [accounts, now, step]);
  const cursor = Math.min(STEPS, Math.round(offset / step));
  const clock = useMemo(() => new Intl.DateTimeFormat(lang === 'ko' ? 'ko-KR' : 'en-GB',
    { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }), [lang]);
  const time = clock.format(now + offset * 60_000);
  const header = offset ? offsetLabel(offset) : 'NOW';
  const inspector = lanes.map(lane => {
    const { available, resets } = cursor === 0 ? lane.current : lane.steps[cursor - 1];
    return [lane.short, percent(available), resets.length && `↻ ${resets.join(' + ')}`].filter(Boolean).join(' ');
  });

  // A single timeout per detent also stops playback when the mixer returns to NOW.
  useEffect(() => {
    if (!playing) return;
    if (cursor === 0 || cursor === STEPS) { setPlaying(false); return; }
    const timer = window.setTimeout(() => onPreview((cursor + 1) * step), 900);
    return () => window.clearTimeout(timer);
  }, [playing, cursor, step, onPreview]);

  const seek = (index: number) => {
    setPlaying(false);
    const mins = Math.max(0, Math.min(STEPS, index)) * step;
    if (mins !== offset) onPreview(mins || null);
  };
  const scrub = (event: PointerEvent<HTMLDivElement>) => {
    const rect = event.currentTarget.getBoundingClientRect();
    if (rect.width > 0) seek(Math.round((event.clientX - rect.left) / rect.width * STEPS));
  };

  return (
    <div className="p-3 sm:p-4">
      <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2">
          <button type="button" className="te-key-primary inline-flex size-7 cursor-pointer items-center justify-center rounded-[5px]"
            aria-label={playing ? t('일시 정지', 'Pause preview') : t('미리보기 재생', 'Play preview')}
            onClick={() => {
              if (!playing && (cursor === 0 || cursor === STEPS)) onPreview(step);
              setPlaying(!playing);
            }}>
            {playing ? <Pause className="size-3.5 fill-current" /> : <Play className="size-3.5 fill-current" />}
          </button>
          <button type="button" className="te-key h-7 cursor-pointer rounded-[5px] px-2 font-mono-num text-[11px] font-semibold"
            onClick={() => seek(0)}>NOW</button>
          <span className="te-label">24 × {step === 15 ? '15m' : '1h'}</span>
        </div>
        <div className="flex flex-wrap gap-x-3 gap-y-1 text-[11px] font-medium text-(--ink-secondary)">
          <span className="inline-flex items-center gap-1"><i className="size-2.5 rounded-[2px] bg-current" />{t('관측', 'Observed')}</span>
          <span className="inline-flex items-center gap-1"><i className="size-2.5 rounded-[2px] border-[1.5px]" />{t('리셋 예정', 'Scheduled reset')}</span>
          <span className="inline-flex items-center gap-1"><i className="te-hatch-key" />{t('예상', 'Estimated')}</span>
        </div>
      </div>
      <div className="te-well flex gap-3 px-3 py-3 font-mono-num text-[11px]">
        <div className="grid shrink-0 grid-rows-[20px_repeat(3,32px)] gap-1.5">
          <span className="te-label text-right">NOW</span>
          {lanes.map(({ provider, short, current }) => (
            <div key={provider} data-state="observed" data-graph="observed" data-graph-provider={provider} className="flex items-center gap-1.5">
              <strong className="text-(--p-mark)">{short}</strong>
              <span className="w-8 text-right font-semibold text-(--ink-on-well)">{percent(current.available)}</span>
              <div className="flex h-full w-2 items-end rounded-[2px] bg-(--surface)">
                <span className="te-tape-block w-full" style={{ height: current.available ? `max(1px, ${current.available}%)` : 0 }} />
              </div>
            </div>
          ))}
        </div>
        <div role="slider" tabIndex={0} aria-label={t('용량 미리보기 재생 헤드', 'Capacity preview playhead')}
          aria-valuemin={0} aria-valuemax={duration} aria-valuenow={cursor * step}
          aria-valuetext={`${header} · ${time} · ${inspector.join(' · ')}`}
          className="te-sequencer relative grid min-w-0 flex-1 cursor-ew-resize touch-none grid-rows-[20px_repeat(3,32px)] gap-1.5 select-none"
          onPointerDown={event => {
            if (!event.isPrimary || event.button !== 0) return;
            event.currentTarget.focus({ preventScroll: true });
            event.currentTarget.setPointerCapture(event.pointerId);
            scrub(event);
          }}
          onPointerMove={event => { if (event.currentTarget.hasPointerCapture(event.pointerId)) scrub(event); }}
          onKeyDown={event => {
            const target = { ArrowLeft: cursor - 1, ArrowRight: cursor + 1, Home: 0, End: STEPS, Escape: 0 }[event.key];
            if (target == null) return;
            event.preventDefault();
            seek(target);
          }}>
          <div aria-hidden className="flex justify-between font-semibold text-(--ink-on-well)">
            {[0, 6, 12, 18, 24].map(tick => <span key={tick}>{tick ? `+${tick * step / 60}h` : '0'}</span>)}
          </div>
          {lanes.map(({ provider, steps }) => (
            <div key={provider} aria-hidden data-graph="availability" data-graph-provider={provider}
              className="grid grid-cols-[repeat(24,minmax(0,1fr))] gap-px sm:gap-[3px]">
              {steps.map(({ resets, available }, index) => (
                <div key={index} className="te-timeline-item te-step" data-selected={cursor === index + 1}
                  data-state={resets.length ? 'scheduled' : 'estimated'}>
                  {available != null && available > 0 && (
                    <span className="te-tape-block" style={{ height: `max(1px, ${available}%)` }} />
                  )}
                </div>
              ))}
            </div>
          ))}
          <div aria-hidden className="te-playhead" style={{ left: `${cursor / STEPS * 100}%` }} />
        </div>
      </div>
      <div className="mt-3 flex flex-wrap items-center gap-x-4 gap-y-1.5 text-[11px] text-(--ink-secondary)">
        <div role="status" className="flex flex-wrap items-center gap-2 font-mono-num font-semibold">
          <ToneChip tone={offset ? 'signal' : 'muted'}>{header} · {time}</ToneChip>
          {inspector.map(label => <strong key={label} className="text-(--ink)">{label}</strong>)}
        </div>
        <span>{t('서비스별 최대 잔여량 · 보호분 포함', 'Best remaining per provider, including protected capacity')}</span>
        <span className="ml-auto font-mono-num">{t('드래그 또는 ← →', 'Drag or ← →')}</span>
      </div>
    </div>
  );
}
