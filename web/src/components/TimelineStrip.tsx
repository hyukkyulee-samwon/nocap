import { memo, useEffect, useId, useMemo, useState, type ButtonHTMLAttributes } from 'react';
import { ArrowLeftRight, CalendarDays, ChartGantt, ChevronDown, Clock, CreditCard, Gift, List, LoaderCircle } from 'lucide-react';
import type { ProviderKind, PublicAccount, TimelineEvent } from '../types';
import { TEXT, type Lang } from '../i18n';
import {
  computeHeatLevel, formatBurnDeadlineReason, formatCalendarDate, formatMoney, formatShortDate,
  formatTokens, getLocalTimeZoneShort, maskIdentity, providerMeta, TIMELINE_HEAT_STEPS,
} from '../utils';

interface Props {
  events: TimelineEvent[];
  accounts: PublicAccount[];
  lang: Lang;
  privacy: boolean;
  onSelectAccount: (id: string) => void;
  onToggleAutoRenew?: (acc: PublicAccount) => void;
  /** Account id currently being switched (spinner + disables all switch buttons). */
  activatingId?: string | null;
  /** Opens the provider-specific switch confirmation flow from App. */
  onActivateAccount?: (acc: PublicAccount) => void;
}

const horizons = [7, 14, 30] as const;
type Horizon = typeof horizons[number];
type SortMode = 'heat' | 'deadline';
const storageKey = 'nocap-timeline-horizon';
const sortStorageKey = 'nocap-timeline-sort';
const dayMs = 86_400_000;
const labelColumn = 'w-[228px] sm:w-[272px] shrink-0';
const trackOffset = 'left-[228px] sm:left-[272px]';
const pill = 'inline-flex items-center gap-1.5 rounded-full border border-(--border) bg-(--surface) px-2 py-0.5 text-[10px] font-medium leading-4';
const danger = 'var(--danger-ink)';
const warning = 'var(--warn-ink)';
const muted = 'var(--ink-muted)';
const blue = 'light-dark(#1d4ed8, #93c5fd)';

const heatSteps = TIMELINE_HEAT_STEPS;

type Item = TimelineEvent & { time: number; day: string; value: string; quota: string };
interface BurnSummary {
  mustBurnUsd: number;
  mustBurnTokens: number;
  firmUsd: number;
  conditionalUsd: number;
  bankedIncluded: number;
  pressureUsdPerDay: number;
  deadlineDay: string | null;
  deadlineKind: string | null;
  burnScore: number;
  /** Discrete 0..4 step index into `heatSteps`, driven by advisor `burn_score` with urgent-marker floor */
  heatLevel: 0 | 1 | 2 | 3 | 4;
  /** Bar thickness in px (14..34), driven by single-source required daily burn pressure `P` ($/day) */
  barHeight: number;
}
interface Lane {
  id: string;
  name: string;
  provider: ProviderKind | null;
  account?: PublicAccount;
  tier: string;
  items: Item[];
  deadline: number;
  burn: BurnSummary;
}

function initialHorizon(): Horizon {
  try {
    const saved = Number(localStorage.getItem(storageKey));
    return horizons.find(days => days === saved) ?? 14;
  } catch {
    return 14;
  }
}

function initialSortMode(): SortMode {
  try {
    return localStorage.getItem(sortStorageKey) === 'deadline' ? 'deadline' : 'heat';
  } catch {
    return 'heat';
  }
}

// A billing date has day precision. Keep it on the device's calendar, including today.
const dateOnly = /^\d{4}-\d{2}-\d{2}$/;
function timestamp(iso: string, now: number) {
  if (!dateOnly.test(iso)) return Date.parse(iso);
  const midnight = new Date(iso + 'T00:00:00');
  return midnight.toDateString() === new Date(now).toDateString() ? now : midnight.getTime();
}

function calendarDay(time: number) {
  const d = new Date(time);
  return Date.UTC(d.getFullYear(), d.getMonth(), d.getDate()) / dayMs;
}

function localDate(time: number) {
  const d = new Date(time);
  return [d.getFullYear(), String(d.getMonth() + 1).padStart(2, '0'), String(d.getDate()).padStart(2, '0')].join('-');
}

function when(iso: string, lang: Lang) {
  return dateOnly.test(iso) ? formatCalendarDate(iso, lang) : formatShortDate(iso, lang, true);
}

function isGuide(event: TimelineEvent) {
  return event.kind === 'global_reset' || event.kind === 'promo_expiry';
}

function policyLabel(tag: TimelineEvent['policy_tag'], lang: Lang) {
  const ko = lang === 'ko';
  switch (tag) {
    case 'forfeit_on_cancel': return ko ? '종료 시 소멸' : 'Forfeited at end';
    case 'survives_on_resubscribe': return ko ? '재구독 시 유지' : 'Survives resubscribe';
    case 'credits_locked': return ko ? '동결 주의' : 'Credits locked';
    case 'prepaid_at_risk': return ko ? '선불 잔액 주의' : 'Prepaid at risk';
    case 'auto_renew': return ko ? '자동 갱신' : 'Auto-renews';
    default: return '';
  }
}

function policyNote(event: TimelineEvent, lang: Lang) {
  if (event.policy_note) return event.policy_note;
  const ko = lang === 'ko';
  switch (event.policy_tag) {
    case 'forfeit_on_cancel':
      return ko ? '구독이 끝나면 남은 한도가 소멸하므로 종료 전에 사용하세요.' : 'Use the remaining quota before the subscription ends. Unused quota is forfeited at that point.';
    case 'survives_on_resubscribe':
      return ko ? '구독이 끝나도 리셋권은 원래 만료일까지 유지됩니다. 만료 전에 재구독하면 다시 사용할 수 있습니다.' : 'The reset keeps its original expiry. Resubscribe before that date to use it again.';
    case 'credits_locked':
      return ko ? '구독이 끝나면 남은 크레딧 사용이 동결될 수 있습니다.' : 'Remaining credits may be locked when the subscription ends.';
    case 'prepaid_at_risk':
      return ko ? '표시된 기한이 지나면 선불 잔액을 사용하지 못할 수 있습니다.' : 'Unused prepaid credit may become unavailable after this deadline.';
    default: return '';
  }
}

function colorFor(item: Item) {
  if (item.kind === 'promo_expiry') return blue;
  if (item.kind === 'perk_credit_expiry') return item.urgent ? danger : warning;
  if (item.policy_tag === 'survives_on_resubscribe') return 'var(--ok-ink)';
  if (item.policy_tag === 'credits_locked') return warning;
  if (item.kind === 'global_reset' || item.kind === 'subscription_end' || item.policy_tag === 'forfeit_on_cancel') return danger;
  if (item.kind === 'banked_expiry' || item.kind === 'credit_expiry') return item.urgent ? danger : warning;
  return muted;
}

// Mask identities embedded in free-form event titles, tier text and policy notes as well as labels.
function textMasker(events: TimelineEvent[], accounts: PublicAccount[], privacy: boolean) {
  if (!privacy) return (s: string) => s;
  const labels = new Set([...accounts.flatMap(a => [a.label, a.email]), ...events.map(e => e.account_label)]);
  const names = [...labels].filter((s): s is string => !!s?.trim())
    .sort((a, b) => b.length - a.length)
    .map(s => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'));
  const pattern = new RegExp([String.raw`[\w.+%-]+@[\w.-]+\.[\w-]+`, ...names].join('|'), 'gi');
  return (s: string) => s.replace(pattern, match => maskIdentity(match, true));
}

function buildTimeline(
  events: TimelineEvent[],
  accounts: PublicAccount[] | undefined,
  now: number,
  horizon: Horizon,
  sortMode: SortMode,
  lang: Lang,
  privacy: boolean,
) {
  const ko = lang === 'ko';
  const roster = new Map(accounts?.map(account => [account.id, account]));
  const safeText = textMasker(events, accounts ?? [], privacy);
  const candidates = events.filter(e => !e.account_id || !accounts || roster.get(e.account_id)?.enabled);
  const ends = new Map<string, TimelineEvent>();
  const renewals = new Map<string, TimelineEvent>();
  for (const event of candidates) {
    if (!event.account_id || !Number.isFinite(timestamp(event.at, now))) continue;
    if (event.kind === 'subscription_end') ends.set(event.account_id, event);
    if (event.kind === 'renewal') renewals.set(event.account_id, event);
  }

  for (const acc of roster.values()) {
    if (!acc.enabled || acc.billing.auto_renew || ends.has(acc.id)) continue;
    const renewal = renewals.get(acc.id);
    const days = acc.renewal_days_left;
    const at = acc.next_renewal_iso ?? acc.billing.next_renewal_date ?? renewal?.at
      ?? (days != null && days >= 0 ? localDate(now + days * dayMs) : null);
    if (!at) continue;
    const end: TimelineEvent = {
      id: 'subscription-end-' + acc.id, kind: 'subscription_end', at, days_from_now: days ?? 0,
      provider: acc.provider, account_id: acc.id, account_label: acc.label,
      title: ko ? '구독 종료' : 'Subscription ends', detail: '', urgent: true,
    };
    ends.set(acc.id, end);
    candidates.push(end);
  }

  const items: Item[] = [];
  for (const event of candidates) {
    const acc = event.account_id ? roster.get(event.account_id) : undefined;
    if (event.kind === 'renewal' && acc && !acc.billing.auto_renew) continue;
    let { at, nominal_at } = event;
    const end = event.account_id ? ends.get(event.account_id) : undefined;
    if (end && !acc?.billing.auto_renew && event.policy_tag === 'forfeit_on_cancel'
      && timestamp(end.at, now) < timestamp(at, now)) {
      nominal_at ??= at;
      at = end.at;
    }
    const time = timestamp(at, now);
    if (!Number.isFinite(time) || time < now || time > now + horizon * dayMs) continue;
    const weekly = event.kind === 'weekly_reset';
    const estimate = acc?.token_estimate;
    const tokens = event.tokens ?? (weekly ? estimate?.remaining_weekly_tokens : null);
    const usd = event.value_usd ?? (weekly ? estimate?.remaining_weekly_value_usd : null);
    const percent = event.remaining_percent;
    const quota = [percent != null && Math.round(percent) + '%', tokens != null && '~' + formatTokens(tokens)].filter(Boolean).join(' · ');
    const value = [quota && quota + (tokens != null ? ' tok' : ''), usd != null && '≈ ' + formatMoney(usd, 'USD')].filter(Boolean).join(' · ');
    items.push({
      ...event, at, nominal_at, time, day: 'D-' + (calendarDay(time) - calendarDay(now)),
      urgent: event.urgent || (event.kind === 'banked_expiry' && time - now <= 5 * dayMs),
      title: safeText(event.title), detail: safeText(event.detail), policy_note: safeText(policyNote(event, lang)),
      provider: acc?.provider ?? event.provider, account_label: maskIdentity(acc?.label ?? event.account_label, privacy),
      quota: quota || (weekly ? safeText(event.detail) : ''), value,
    });
  }
  items.sort((a, b) => a.time - b.time || a.id.localeCompare(b.id));
  const lanes = new Map<string, Lane>();
  for (const item of items) {
    if (!item.account_id || isGuide(item)) continue;
    const acc = roster.get(item.account_id);
    const lane: Lane = lanes.get(item.account_id) ?? {
      id: item.account_id, name: item.account_label, provider: item.provider, account: acc,
      tier: safeText(acc?.token_estimate.tier_label.split('·')[0].trim() ?? ''), items: [], deadline: Infinity,
      burn: {
        mustBurnUsd: 0, mustBurnTokens: 0, firmUsd: 0, conditionalUsd: 0,
        bankedIncluded: 0, pressureUsdPerDay: 0, deadlineDay: null, deadlineKind: null, burnScore: 0,
        heatLevel: 0, barHeight: 14,
      },
    };
    lane.items.push(item);
    if (item.urgent || item.kind === 'subscription_end' || item.policy_tag === 'forfeit_on_cancel') {
      lane.deadline = Math.min(lane.deadline, item.time);
    }
    lanes.set(lane.id, lane);
  }

  // Single source of truth: read backend `burn_plan` + `burn_score` so Timeline, AccountCard,
  // and AdvisorHero always display identical $ totals, $/day pressure, and priority ordering
  // regardless of the active 7d / 14d / 30d horizon.
  const laneList = [...lanes.values()];
  for (const lane of laneList) {
    const acc = lane.account;
    const est = acc?.token_estimate;
    const bp = est?.burn_plan;
    const weeklyItem = lane.items.find(e => e.kind === 'weekly_reset');
    const burnScore = acc?.burn_score ?? 0;

    let mustBurnUsd: number;
    let mustBurnTokens: number;
    let firmUsd: number;
    let conditionalUsd: number;
    let bankedIncluded: number;
    let pressureUsdPerDay: number;
    let deadlineDay: string | null = null;
    let deadlineKind: string | null = null;
    const subEndItem = !acc?.billing.auto_renew ? lane.items.find(e => e.kind === 'subscription_end') : undefined;

    if (bp) {
      mustBurnUsd = bp.must_burn_usd;
      mustBurnTokens = bp.must_burn_tokens;
      firmUsd = bp.firm_usd;
      conditionalUsd = bp.conditional_usd;
      bankedIncluded = bp.banked_included;
      pressureUsdPerDay = bp.pressure_usd_per_day;
      deadlineKind = bp.deadline_kind ?? null;
      if (bp.deadline_at) {
        const dlMs = timestamp(bp.deadline_at, now);
        if (Number.isFinite(dlMs)) {
          deadlineDay = 'D-' + Math.max(0, calendarDay(dlMs) - calendarDay(now));
          if (!deadlineKind) {
            if (subEndItem && Math.abs(subEndItem.time - dlMs) < 60_000) deadlineKind = 'subscription_end';
            else if (bp.banked_included > 0) deadlineKind = 'banked_expiry';
            else if (lane.items.some(e => e.kind === 'credit_expiry' && Math.abs(e.time - dlMs) < 60_000)) deadlineKind = 'credit_expiry';
            else deadlineKind = 'weekly_reset';
          }
        }
      }
    } else {
      const weeklyUsd = weeklyItem?.value_usd ?? est?.remaining_weekly_value_usd ?? 0;
      const weeklyTok = weeklyItem?.tokens ?? est?.remaining_weekly_tokens ?? 0;
      const days = weeklyItem ? Math.max(0.5, (weeklyItem.time - now) / dayMs) : horizon;
      mustBurnUsd = Math.round(weeklyUsd * 10) / 10;
      mustBurnTokens = weeklyTok;
      firmUsd = mustBurnUsd;
      conditionalUsd = 0;
      bankedIncluded = 0;
      pressureUsdPerDay = Math.round((weeklyUsd / days) * 10) / 10;
      deadlineDay = weeklyItem?.day ?? null;
      deadlineKind = weeklyItem
        ? (subEndItem && weeklyItem.time >= subEndItem.time ? 'subscription_end' : 'weekly_reset')
        : null;
    }

    // Color depth encodes advisor priority (`burn_score`), with a 3/5 floor whenever the lane
    // carries an urgent red warning marker.
    const hasUrgentRedMarker = lane.items.some(
      i =>
        (i.kind === 'banked_expiry' && (i.urgent || i.policy_tag === 'forfeit_on_cancel'))
        || (i.kind === 'credit_expiry' && i.policy_tag === 'prepaid_at_risk' && i.urgent)
        || (i.kind === 'perk_credit_expiry' && i.urgent),
    );
    const heatLevel = computeHeatLevel(burnScore, hasUrgentRedMarker);

    lane.burn = {
      mustBurnUsd,
      mustBurnTokens,
      firmUsd,
      conditionalUsd,
      bankedIncluded,
      pressureUsdPerDay,
      deadlineDay,
      deadlineKind,
      burnScore,
      heatLevel,
      barHeight: 14,
    };
  }

  // Bar thickness encodes required daily burn pressure `P` ($/day):
  // Length = days left, Thickness = $/day -> Area (Length x Thickness) = total $ to burn!
  const maxPressure = Math.max(...laneList.map(l => l.burn.pressureUsdPerDay), 20);
  for (const lane of laneList) {
    const ratio = Math.min(1, Math.max(0, lane.burn.pressureUsdPerDay / maxPressure));
    lane.burn.barHeight = Math.round(14 + 20 * ratio);
  }

  laneList.sort((a, b) =>
    sortMode === 'heat'
      ? (b.burn.burnScore - a.burn.burnScore)
        || (b.burn.pressureUsdPerDay - a.burn.pressureUsdPerDay)
        || (a.deadline - b.deadline)
        || a.id.localeCompare(b.id)
      : (a.deadline - b.deadline)
        || (b.burn.burnScore - a.burn.burnScore)
        || (a.items[0].time - b.items[0].time)
        || a.id.localeCompare(b.id),
  );

  return {
    items,
    guides: items.filter(isGuide),
    lanes: laneList,
    hasFinalCycle: laneList.some(l => l.items.some(i => i.kind === 'final_cycle')),
  };
}

function ProviderBadge({ provider }: { provider: ProviderKind | null }) {
  if (!provider) return null;
  const meta = providerMeta(provider);
  return (
    <span className="inline-flex shrink-0 items-center gap-1 rounded border border-(--border) bg-(--surface) px-1 text-[9px] font-bold tracking-wide text-(--ink-secondary)" title={meta.name}>
      <span className="size-1.5 rounded-full" style={{ background: meta.dotColor }} />{meta.short}
    </span>
  );
}

const switchTarget: Record<ProviderKind, string> = { codex: 'Codex CLI', claude: 'Claude CLI', antigravity: 'Antigravity' };

type SwitchProps = Pick<Props, 'activatingId' | 'onActivateAccount'>;

function canSwitch(acc: PublicAccount | undefined, onActivateAccount: Props['onActivateAccount']): acc is PublicAccount {
  return !!acc && acc.provider in switchTarget && acc.enabled && !acc.is_active_local && acc.has_credentials && !!onActivateAccount;
}

function ActivePill({ acc, lang }: { acc: PublicAccount; lang: Lang }) {
  const ko = lang === 'ko';
  const target = switchTarget[acc.provider];
  const title = ko ? `현재 활성 ${target} 계정` : `Currently active in ${target}`;
  return (
    <span title={title}
      className="inline-flex shrink-0 items-center gap-1 whitespace-nowrap rounded-full px-1.5 py-px text-[10px] leading-4 font-semibold"
      style={{ backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }}>
      <span aria-hidden="true" className="size-1.5 rounded-full" style={{ backgroundColor: 'var(--ok-ink)' }} />
      {ko ? '활성' : 'Active'}
      <span className="sr-only"> · {target}</span>
    </span>
  );
}

function switchTitle(provider: ProviderKind, name: string, ko: boolean) {
  switch (provider) {
    case 'codex':
      return ko
        ? `${name} 계정으로 전환 · ~/.codex/auth.json 교체 후 로컬 Codex 백그라운드 서버 재시작`
        : `Switch Codex CLI to ${name} · rewrites ~/.codex/auth.json and restarts the local daemon`;
    case 'claude':
      return ko ? `${name} 계정으로 Claude CLI 전환 (CLI 전용)` : `Switch Claude CLI to ${name} (CLI only)`;
    case 'antigravity':
      return ko
        ? `${name} 계정으로 Antigravity 전환 (앱/CLI 재시작 시 반영)`
        : `Switch Antigravity to ${name} (restart app/CLI to apply)`;
  }
}

/** `name` must already be privacy-masked; it is only used in tooltip / aria text. */
function SwitchButton({ acc, name, lang, activatingId, onActivateAccount, verbose }: {
  acc: PublicAccount; name: string; lang: Lang; verbose?: boolean;
} & SwitchProps) {
  const ko = lang === 'ko';
  const target = switchTarget[acc.provider];
  const busy = activatingId === acc.id;
  const lockedByOther = Boolean(activatingId) && !busy;
  const title = switchTitle(acc.provider, name, ko) + (lockedByOther ? (ko ? ' (다른 계정 전환 중)' : ' (another switch in progress)') : '');
  const ariaLabel = busy
    ? (ko ? `${name} 계정으로 ${target} 전환 중` : `Switching ${target} to ${name}`)
    : title;
  return (
    <button type="button" disabled={Boolean(activatingId)} onClick={() => onActivateAccount?.(acc)}
      title={title} aria-label={ariaLabel} aria-busy={busy || undefined}
      className="inline-flex min-h-6 shrink-0 cursor-pointer items-center gap-1 whitespace-nowrap rounded-md border border-(--border-strong) bg-(--surface) px-1.5 py-px text-[10px] font-semibold text-(--ink) transition hover:opacity-80 disabled:cursor-not-allowed disabled:opacity-45">
      {busy ? <LoaderCircle aria-hidden="true" className="size-3 animate-spin" /> : <ArrowLeftRight aria-hidden="true" className="size-3" />}
      {verbose
        ? (busy ? (ko ? '전환 중' : 'Switching') : (ko ? `${target} 전환` : `Switch ${target}`))
        : <span className="hidden sm:inline">{ko ? '전환' : 'Switch'}</span>}
    </button>
  );
}

function Legend({ lang, hasFinalCycle }: { lang: Lang; hasFinalCycle: boolean }) {
  const ko = lang === 'ko';
  return (
    <div className="flex flex-wrap items-center gap-1.5 text-(--ink-secondary)">
      <span className={pill} title={ko ? '색 진하기: 어드바이저 소진 우선순위 점수' : 'Color depth: advisor burn priority rank'}>
        <span>{ko ? '여유' : 'Calm'}</span>
        <span className="flex items-center gap-0.5" aria-hidden="true">
          {heatSteps.map((mix, idx) => (
            <i
              key={mix}
              className="h-2 w-2.5 rounded-[2px] border"
              style={{
                background: `color-mix(in srgb, #10b981 ${mix}%, var(--surface))`,
                borderColor: `color-mix(in srgb, #10b981 ${Math.min(100, mix + 18)}%, var(--surface))`,
                opacity: 0.85 + idx * 0.03,
              }}
            />
          ))}
        </span>
        <strong className="font-semibold text-(--ink)">{ko ? '진할수록 우선순위 높음' : 'Deeper = Higher priority'}</strong>
      </span>
      <span className={pill} title={ko ? '바 두께 = 하루 소진 필요량($/일) · 길이 = 남은 기간 · 면적 = 총 소진 대상($)' : 'Bar thickness = required daily burn ($/day) · length = days left · area = total $ to burn'}>
        <span className="flex items-end gap-0.5" aria-hidden="true">
          <i className="h-[3px] w-2.5 rounded-full bg-(--ink-muted) opacity-55" />
          <i className="h-[7px] w-2.5 rounded-full bg-(--ink-muted) opacity-75" />
          <i className="h-[12px] w-2.5 rounded-full bg-(--ink-secondary)" />
        </span>
        <span>{ko ? '두께 = 하루 소진량($/일) · 면적 = 총액' : 'Thickness = $/day · Area = Total $'}</span>
      </span>
      <span className={pill}><i className="size-2 rotate-45 bg-(--warn-ink)" />{ko ? '리셋권 만료' : 'Banked reset'}</span>
      <span className={pill}><i className="h-3 w-0.5 bg-(--danger-ink)" />{ko ? '구독 종료' : 'Ends'}</span>
      <span className={pill}><i className="size-2 rotate-45 border-2 border-[#0d9488]" />{ko ? '재구독 시 유지' : 'Survives resubscribe'}</span>
      {hasFinalCycle && (
        <span className={pill} title={ko ? '주간 리셋 직후 새로 충전되었다가 구독 종료로 소멸하는 마지막 구간' : 'Fresh weekly refill unlocking at reset before subscription cutoff'}>
          <i
            className="h-2.5 w-3.5 rounded-[2px] border border-dashed border-(--ink-secondary)"
            style={{ backgroundImage: 'repeating-linear-gradient(-45deg, color-mix(in srgb, var(--ink-secondary) 28%, var(--surface)) 0px 2px, transparent 2px 4px)' }}
          />
          {ko ? '마지막 충전분' : 'Final refill'}
        </span>
      )}
      <span className={pill}><Gift className="size-3 text-(--warn-ink)" />{ko ? 'API 크레딧 소멸' : 'API credits reset'}</span>
    </div>
  );
}

type Inspect = (id: string) => void;

function EventButton({ item, inspect, lang, className, ...props }: ButtonHTMLAttributes<HTMLButtonElement> & {
  item: Item; inspect: Inspect; lang: Lang;
}) {
  const original = item.nominal_at && (lang === 'ko' ? '원래 만료 ' : 'Original expiry ') + when(item.nominal_at, lang);
  const description = [item.provider && providerMeta(item.provider).name, item.account_label, item.title,
    when(item.at, lang), item.day, item.value || item.detail, original, item.policy_note].filter(Boolean).join(' · ');
  const select = () => inspect(item.id);
  return <button {...props} type="button" title={description} aria-label={description}
    onPointerEnter={select} onFocus={select} onClick={select}
    className={'absolute cursor-pointer hover:brightness-95 focus-visible:z-30 ' + (className ?? '')} />;
}

// Pack occupied intervals into the first available row, including connector endpoints and flags.
// The scrollable chart guarantees at least 450px of track, so 1% always covers at least 4.5px.
function stack<T>(values: T[], bounds: (value: T) => [number, number]) {
  const levels: [number, number][][] = [];
  const placed = values.map(value => {
    const interval = bounds(value);
    let row = levels.findIndex(level => level.every(([left, right]) => interval[1] < left || right < interval[0]));
    if (row < 0) { row = levels.length; levels.push([]); }
    levels[row].push(interval);
    return { value, row };
  });
  return { placed, rows: levels.length };
}

type Position = (time: number) => number;

function Axis({ now, horizon, guides, position, inspect, lang }: {
  now: number; horizon: Horizon; guides: Item[]; position: Position; inspect: Inspect; lang: Lang;
}) {
  const ko = lang === 'ko';
  const step = horizon === 7 ? 2 : horizon === 14 ? 3 : 5;
  const ticks = Array.from({ length: Math.floor((horizon - 1) / step) }, (_, i) => (i + 1) * step);
  const flags = stack(guides, item => {
    const x = position(item.time);
    return x > 50 ? [x - 31, x] : [x, x + 31];
  });
  return (
    <div className="relative z-10 flex border-b border-(--border-strong) bg-(--surface-subtle)">
      <div className={labelColumn + ' sticky left-0 z-20 flex items-end bg-(--surface-subtle) px-4 py-2 text-[11px] font-semibold text-(--ink-secondary)'}>{ko ? '계정' : 'Account'}</div>
      <div className="relative mr-4 min-w-0 flex-1 text-[10px] tabular-nums text-(--ink-muted)" style={{ height: 34 + flags.rows * 23 }}>
        <span className="absolute top-2 left-0 font-bold text-(--ink)">{ko ? '오늘' : 'Now'} · D-0</span>
        {ticks.map(day => {
          const d = new Date(now + day * dayMs);
          return <span key={day} className="absolute top-2 -translate-x-1/2" style={{ left: day / horizon * 100 + '%' }}>{d.getMonth() + 1}/{d.getDate()}</span>;
        })}
        <span className="absolute top-2 right-0 font-semibold">D+{horizon}</span>
        {flags.placed.map(({ value: item, row }) => {
          const x = position(item.time);
          const reset = item.kind === 'global_reset';
          return (
            <div key={item.id} className="pointer-events-none absolute bottom-0 border-l border-dashed"
              style={{ left: x + '%', top: 30 + row * 23, color: colorFor(item) }}>
              <EventButton item={item} inspect={inspect} lang={lang}
                className={'pointer-events-auto top-0 rounded-full border bg-(--surface) px-2 py-px text-[10px] font-semibold whitespace-nowrap ' + (x > 50 ? '-translate-x-full' : '')}>
                {reset ? (ko ? '🚨 글로벌 리셋' : '🚨 Global reset') : (ko ? '프로모션 종료' : 'Promo ends')} {item.day}
              </EventButton>
            </div>
          );
        })}
      </div>
    </div>
  );
}

function LaneTrack({ lane, position, lang, inspect, onSelectAccount, onToggleAutoRenew, horizon, activatingId, onActivateAccount }: {
  lane: Lane; position: Position; lang: Lang; inspect: Inspect; horizon: Horizon;
} & Pick<Props, 'onSelectAccount' | 'onToggleAutoRenew'> & SwitchProps) {
  const ko = lang === 'ko';
  const acc = lane.account;
  const end = !acc?.billing.auto_renew ? lane.items.find(e => e.kind === 'subscription_end') : undefined;
  const wall = end ? position(end.time) : null;
  const bars = lane.items.filter(e => e.kind === 'weekly_reset');
  const finalCycles = lane.items.filter(e => e.kind === 'final_cycle');
  const dots = lane.items.filter(e => e.kind !== 'weekly_reset' && e.kind !== 'final_cycle' && e !== end);
  const accent = lane.provider ? providerMeta(lane.provider).dotColor : muted;
  const days = acc?.renewal_days_left;
  const ending = acc ? !acc.billing.auto_renew : !!end;
  const statusDay = days != null && (ending || days <= horizon) ? 'D-' + Math.max(0, days) : end?.day;
  const barHeight = lane.burn.barHeight;
  const barSlot = barHeight + 6;
  const barRows = Math.max(bars.length, finalCycles.length > 0 ? 1 : 0);
  const placed = stack(dots, item => {
    const x = position(item.time);
    const ghost = item.policy_tag === 'forfeit_on_cancel' && item.nominal_at ? position(Date.parse(item.nominal_at)) : x;
    const kept = item.policy_tag === 'survives_on_resubscribe';
    return [x - (kept && x > 50 ? 11 : 3), Math.max(x + (kept && x <= 50 ? 11 : 3), ghost + 3)];
  });
  // Center single bars cleanly inside 58px rows when there is no top cutoff flag or lower marker row.
  const top = wall != null
    ? 22
    : placed.rows === 0 && barRows === 1
      ? Math.max(8, Math.round((58 - barHeight) / 2))
      : 6;
  const markerTop = top + barRows * barSlot;
  const fillMix = heatSteps[lane.burn.heatLevel];
  const borderMix = Math.min(100, fillMix + 22);
  const deepBar = fillMix >= 58;
  const rowGlow = lane.burn.heatLevel >= 3
    ? `color-mix(in srgb, ${accent} ${lane.burn.heatLevel === 4 ? 7 : 4}%, transparent)`
    : undefined;

  const usdRounded = Math.round(lane.burn.mustBurnUsd);
  const perDayRounded = Math.round(lane.burn.pressureUsdPerDay);
  const deadlineReason = formatBurnDeadlineReason(lane.burn.deadlineKind, lang);
  const deadlinePrefix = lane.burn.deadlineDay
    ? (ko ? `${lane.burn.deadlineDay}까지 ` : `By ${lane.burn.deadlineDay} · `)
    : '';
  const reasonSuffix = deadlineReason ? ` (${deadlineReason})` : '';
  const poolAmount = lane.burn.mustBurnUsd >= 1
    ? `$${usdRounded} · ${perDayRounded >= 1 ? `$${perDayRounded}/${ko ? '일' : 'd'}` : `<$1/${ko ? '일' : 'd'}`}`
    : lane.burn.mustBurnTokens > 0
      ? `~${formatTokens(lane.burn.mustBurnTokens)}`
      : '';
  const poolBadge = poolAmount ? `${deadlinePrefix}${poolAmount}${reasonSuffix}` : '';
  const splitDetail = lane.burn.conditionalUsd >= 1
    ? ko
      ? `확정 $${Math.round(lane.burn.firmUsd)} + 재구독 조건부 리셋권 $${Math.round(lane.burn.conditionalUsd)}`
      : `firm $${Math.round(lane.burn.firmUsd)} + resubscribe-conditional $${Math.round(lane.burn.conditionalUsd)}`
    : lane.burn.bankedIncluded > 0
      ? ko
        ? `리셋권 ${lane.burn.bankedIncluded}장 포함`
        : `incl. ${lane.burn.bankedIncluded} banked resets`
      : '';
  const titleDeadline = lane.burn.deadlineDay
    ? (ko
      ? `${lane.burn.deadlineDay}${reasonSuffix}까지 `
      : `By ${lane.burn.deadlineDay}${reasonSuffix}: `)
    : '';
  const poolTitle = ko
    ? `${titleDeadline}소진 대상 ≈ $${usdRounded} (~${formatTokens(lane.burn.mustBurnTokens)} tok${splitDetail ? ` · ${splitDetail}` : ''}) · 하루 필요량 $${lane.burn.pressureUsdPerDay.toFixed(1)}/일 · 어드바이저 점수 ${Math.round(lane.burn.burnScore)}`
    : `${titleDeadline}Burn target ≈ $${usdRounded} (~${formatTokens(lane.burn.mustBurnTokens)} tok${splitDetail ? ` · ${splitDetail}` : ''}) · $${lane.burn.pressureUsdPerDay.toFixed(1)}/day · Score ${Math.round(lane.burn.burnScore)}`;
  const hasFinalCycle = finalCycles.length > 0;
  return (
    <div className="relative flex border-b border-(--border) last:border-b-0" style={{ background: rowGlow }}>
      <div
        className={labelColumn + ' sticky left-0 z-20 flex flex-col items-start justify-center gap-1 bg-(--surface) py-2 pr-3 pl-4 text-left hover:bg-(--surface-subtle)'}
        style={{
          boxShadow: acc?.is_active_local
            ? `inset 3.5px 0 0 color-mix(in srgb, ${accent} ${fillMix}%, var(--surface)), inset -2px 0 0 var(--ok-ink)`
            : `inset 3.5px 0 0 color-mix(in srgb, ${accent} ${fillMix}%, var(--surface))`,
        }}
      >
        <div className="flex w-full min-w-0 items-center gap-1.5">
          <button type="button" onClick={() => onSelectAccount(lane.id)}
            title={ko ? lane.name + ' 계정 설정' : 'Account settings · ' + lane.name}
            className="group flex min-h-6 min-w-0 flex-1 cursor-pointer items-center gap-1.5 text-left">
            <ProviderBadge provider={lane.provider} /><span className={'min-w-0 truncate text-xs group-hover:underline ' + (acc?.is_active_local ? 'font-bold' : 'font-semibold')}>{lane.name}</span>
          </button>
          {acc?.is_active_local ? <ActivePill acc={acc} lang={lang} />
            : canSwitch(acc, onActivateAccount) && (
              <SwitchButton acc={acc} name={lane.name} lang={lang} activatingId={activatingId} onActivateAccount={onActivateAccount} />
            )}
        </div>
        <span className="flex w-full flex-wrap items-center gap-1 text-[10px]">
          {statusDay && (acc && onToggleAutoRenew ? (
            <button type="button" onClick={() => onToggleAutoRenew(acc)}
              title={ending
                ? (ko ? '클릭해서 자동 갱신으로 전환' : 'Click to switch back to auto-renew')
                : (ko ? '클릭해서 해지 예정(미갱신)으로 전환' : 'Click to mark as non-renewing')}
              className={'shrink-0 cursor-pointer rounded-full px-1.5 py-px font-medium transition hover:opacity-80 ' + (ending ? 'bg-(--danger-bg) text-(--danger-ink)' : 'bg-(--surface-subtle) text-(--ink-secondary)')}>
              {ending ? (ko ? '해지 예정' : 'Ends') : (ko ? '재결제' : 'Renews')} {statusDay}
            </button>
          ) : (
            <span className={'shrink-0 rounded-full px-1.5 py-px font-medium ' + (ending ? 'bg-(--danger-bg) text-(--danger-ink)' : 'bg-(--surface-subtle) text-(--ink-secondary)')}>
              {ending ? (ko ? '해지 예정' : 'Ends') : (ko ? '재결제' : 'Renews')} {statusDay}
            </span>
          ))}
          {poolBadge ? (
            <span
              title={poolTitle}
              className="max-w-full truncate rounded-full px-1.5 py-px font-mono-num text-[9.5px] font-semibold"
              style={{
                background: `color-mix(in srgb, ${accent} ${Math.max(12, Math.round(fillMix * 0.28))}%, var(--surface))`,
                color: lane.burn.heatLevel >= 3 ? accent : 'var(--ink-secondary)',
              }}
            >
              {poolBadge}
            </span>
          ) : (
            lane.tier && <span className="truncate text-(--ink-muted)">{lane.tier}</span>
          )}
        </span>
      </div>
      <div className="relative mr-4 min-h-[58px] min-w-0 flex-1" style={{ minHeight: Math.max(58, markerTop + placed.rows * 22 + 8) }}>
        {end && wall != null && <>
          <div aria-hidden="true" className="pointer-events-none absolute inset-y-0 right-0"
            style={{ left: wall + '%', backgroundImage: 'repeating-linear-gradient(-45deg, var(--danger-bg) 0px 3px, transparent 3px 8px)' }} />
          <EventButton item={end} lang={lang} inspect={inspect}
            className="z-[2] inset-y-0 w-2 -translate-x-1/2" style={{ left: wall + '%' }}>
            <i className="absolute inset-y-0 left-1/2 w-0.5 -translate-x-1/2 bg-(--danger-ink)" />
            <span className={'absolute top-0.5 left-1/2 rounded-sm bg-(--danger-ink) px-1.5 text-[10px] font-semibold whitespace-nowrap text-(--surface) ' + (wall > 50 ? '-translate-x-full' : '')}>
              {ko ? '종료' : 'End'} {end.day}
            </span>
          </EventButton>
        </>}
        {bars.map((item, i) => {
          const x = position(item.time);
          const nominal = item.nominal_at ? position(Date.parse(item.nominal_at)) : x;
          const y = top + i * barSlot;
          const labelOutside = !hasFinalCycle && x < 24;
          const dotSize = barHeight >= 26 ? 12 : 10;
          const pctStr = item.remaining_percent != null ? `${Math.round(item.remaining_percent)}%` : '';
          const barLabel = lane.burn.mustBurnUsd >= 1
            ? [
                pctStr,
                `$${usdRounded}${(!hasFinalCycle || x >= 24) && perDayRounded >= 1 ? ` ($${perDayRounded}/${ko ? '일' : 'd'})` : ''}`,
              ].filter(Boolean).join(' · ')
            : item.quota;
          return (
            <div key={item.id}>
              {nominal > x && nominal <= 100 && <span aria-hidden="true" className="absolute border-t border-dashed opacity-70" style={{ left: x + '%', width: nominal - x + '%', top: y + barHeight / 2, borderColor: accent }} />}
              <EventButton item={item} lang={lang} inspect={inspect}
                className={'z-10 left-0 border transition-all ' + (hasFinalCycle ? 'rounded-l-full rounded-r-sm' : 'rounded-full')}
                style={{
                  width: x + '%',
                  height: barHeight,
                  top: y,
                  background: `color-mix(in srgb, ${accent} ${fillMix}%, var(--surface))`,
                  borderColor: `color-mix(in srgb, ${accent} ${borderMix}%, var(--surface))`,
                  boxShadow: lane.burn.heatLevel >= 3 ? `0 1px 5px color-mix(in srgb, ${accent} 34%, transparent)` : undefined,
                }}>
                <span
                  className={
                    'absolute top-1/2 -translate-y-1/2 rounded-sm px-2 font-semibold whitespace-nowrap tabular-nums ' +
                    (barHeight >= 26 ? 'text-[11px] leading-4 ' : barHeight >= 18 ? 'text-[10px] leading-3.5 ' : 'text-[9.5px] leading-none ') +
                    (labelOutside
                      ? 'left-full ml-2 bg-(--surface) text-(--ink)'
                      : deepBar
                        ? 'left-1 text-white drop-shadow-[0_1px_1px_rgba(0,0,0,0.38)]'
                        : 'left-1 text-(--ink)')
                  }
                >
                  {hasFinalCycle && x < 16 ? (pctStr || `$${usdRounded}`) : barLabel}
                </span>
                <i
                  className="absolute top-1/2 right-0 translate-x-1/2 -translate-y-1/2 rounded-full border-2 border-(--surface)"
                  style={{ width: dotSize, height: dotSize, background: accent }}
                />
              </EventButton>
            </div>
          );
        })}
        {finalCycles.map((fc) => {
          const startTime = fc.nominal_at ? Date.parse(fc.nominal_at) : fc.time;
          const startX = Math.max(0, Math.min(100, position(startTime)));
          const endX = Math.max(startX + 1.2, Math.min(100, position(fc.time)));
          const segWidth = endX - startX;
          const spanHrs = Math.max(1, (fc.time - startTime) / 3_600_000);
          const spanLabel = spanHrs >= 48
            ? (ko ? `${(spanHrs / 24).toFixed(1)}일` : `${(spanHrs / 24).toFixed(1)}d`)
            : `${Math.round(spanHrs)}h`;
          const fcUsd = fc.value_usd != null && fc.value_usd >= 1 ? `≈ $${Math.round(fc.value_usd)}` : '';
          const fcText = ko
            ? `마지막 충전 ${fcUsd} · ${spanLabel}`
            : `Final refill ${fcUsd} · ${spanLabel}`;
          const fitsInside = segWidth >= 22;
          const placeRight = !fitsInside && endX <= 74;
          return (
            <EventButton
              key={fc.id}
              item={fc}
              lang={lang}
              inspect={inspect}
              className="z-[9] rounded-r-full border border-dashed transition-all"
              style={{
                left: startX + '%',
                width: segWidth + '%',
                height: barHeight,
                top,
                backgroundImage: `repeating-linear-gradient(-45deg, color-mix(in srgb, ${accent} 34%, var(--surface)) 0px 4px, color-mix(in srgb, ${accent} 10%, var(--surface)) 4px 8px)`,
                borderColor: `color-mix(in srgb, ${accent} 82%, var(--surface))`,
              }}
            >
              <span
                className={
                  'absolute top-1/2 -translate-y-1/2 rounded-md px-1.5 py-0.5 text-[10px] font-semibold whitespace-nowrap tabular-nums ' +
                  (fitsInside
                    ? 'left-2 bg-(--surface)/90 text-(--ink)'
                    : placeRight
                      ? 'left-full ml-1.5 border border-(--border-strong) bg-(--surface) text-(--ink) shadow-xs'
                      : 'right-full mr-2 border border-(--border-strong) bg-(--surface) text-(--ink) shadow-xs')
                }
              >
                {fcText}
              </span>
            </EventButton>
          );
        })}
        {placed.placed.map(({ value: item, row }) => {
          const x = position(item.time);
          const y = markerTop + row * 22 + 10;
          const kept = item.policy_tag === 'survives_on_resubscribe';
          const forced = item.policy_tag === 'forfeit_on_cancel';
          const credit = item.kind === 'credit_expiry';
          const perkCredit = item.kind === 'perk_credit_expiry';
          const renewal = item.kind === 'renewal';
          const nominal = forced && item.nominal_at ? position(Date.parse(item.nominal_at)) : x;
          const ghost = nominal > 100 ? Math.max(x, 98) : nominal;
          return (
            <div key={item.id} style={{ color: colorFor(item) }}>
              {nominal > x && <>
                <span aria-hidden="true" className="pointer-events-none absolute border-t border-dashed border-(--danger-ink) opacity-65"
                  style={{ top: y, left: x + '%', width: ghost - x + '%' }} />
                <EventButton item={item} lang={lang} inspect={inspect} className="z-10 grid size-4 -translate-x-1/2 -translate-y-1/2 place-items-center"
                  style={{ top: y, left: ghost + '%' }}>
                  <i className="size-2 rotate-45 border border-(--danger-ink) bg-(--danger-bg) opacity-65" />
                  {nominal > 100 && <span className="absolute left-3 text-[10px]">→</span>}
                </EventButton>
              </>}
              <EventButton item={item} lang={lang} inspect={inspect} className="z-10 grid size-5 -translate-x-1/2 -translate-y-1/2 place-items-center rounded"
                style={{ top: y, left: x + '%' }}>
                {credit ? <CreditCard className={'size-4 rounded border bg-(--surface) p-px ' + (item.policy_tag === 'prepaid_at_risk' ? 'bg-(--danger-bg)' : '')} />
                  : perkCredit ? <Gift className="size-4 bg-(--surface)" />
                  : renewal ? <><i className="absolute inset-y-0 border-l border-(--border-strong)" /><CalendarDays className="relative size-3.5 bg-(--surface)" /></>
                  : <i className={'size-2.5 rotate-45 border-2 ' + (kept ? 'border-[#0d9488] bg-(--surface)' : 'border-current bg-current') + (forced && item.urgent ? ' ring-2 ring-(--danger-border) ring-offset-1 ring-offset-(--surface)' : '')} />}
                {kept && <span className={'absolute whitespace-nowrap rounded-full bg-(--ok-bg) px-1.5 py-px text-[9px] font-bold text-(--ok-ink) ' + (x > 50 ? 'right-full mr-1' : 'left-full ml-1')}>{ko ? '유지' : 'Kept'}</span>}
              </EventButton>
            </div>
          );
        })}
      </div>
    </div>
  );
}

function Inspector({ item, lane, lang, activatingId, onActivateAccount }: { item: Item; lane?: Lane; lang: Lang } & SwitchProps) {
  const ko = lang === 'ko';
  const acc = lane?.account;
  const policy = policyLabel(item.policy_tag, lang);
  const burn = lane?.burn;
  const burnReason = formatBurnDeadlineReason(burn?.deadlineKind, lang);
  const burnReasonSuffix = burnReason ? ` (${burnReason})` : '';
  const isFinalCycle = item.kind === 'final_cycle';
  return (
    <div aria-live="polite" aria-atomic="true" className="border-t border-(--border-strong) bg-(--surface-subtle) px-4 py-3">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs">
        <span className="inline-flex shrink-0 items-center gap-1.5">
          <ProviderBadge provider={item.provider} />
          <span className="font-medium wrap-anywhere text-(--ink-secondary)">{lane?.name ?? item.account_label}</span>
          {acc?.is_active_local ? <ActivePill acc={acc} lang={lang} />
            : canSwitch(acc, onActivateAccount) && (
              <SwitchButton acc={acc} name={lane?.name ?? item.account_label} lang={lang} verbose
                activatingId={activatingId} onActivateAccount={onActivateAccount} />
            )}
        </span>
        <span className="font-semibold wrap-anywhere">{item.title}</span>
        {policy && <span className={pill} style={{ color: colorFor(item) }}>{policy}</span>}
        {burn && burn.mustBurnUsd >= 1 && (
          <span className={pill + ' ml-auto font-mono-num text-(--ink-secondary)'}>
            {ko
              ? `${burn.deadlineDay ? `${burn.deadlineDay}까지 ` : ''}소진 대상 ≈ $${Math.round(burn.mustBurnUsd)} (~${formatTokens(burn.mustBurnTokens)} tok${burn.conditionalUsd >= 1 ? ` · 확정 $${Math.round(burn.firmUsd)} + 조건부 $${Math.round(burn.conditionalUsd)}` : burn.bankedIncluded > 0 ? ` · 리셋권 ${burn.bankedIncluded}장 포함` : ''}) · $${Math.round(burn.pressureUsdPerDay)}/일${burnReasonSuffix}`
              : `${burn.deadlineDay ? `By ${burn.deadlineDay}: ` : ''}Burn target ≈ $${Math.round(burn.mustBurnUsd)} (~${formatTokens(burn.mustBurnTokens)} tok${burn.conditionalUsd >= 1 ? ` · firm $${Math.round(burn.firmUsd)} + cond. $${Math.round(burn.conditionalUsd)}` : burn.bankedIncluded > 0 ? ` · incl. ${burn.bankedIncluded} resets` : ''}) · $${Math.round(burn.pressureUsdPerDay)}/d${burnReasonSuffix}`}
          </span>
        )}
      </div>
      <div className="mt-1 flex flex-wrap gap-x-3 gap-y-1 text-[11px] tabular-nums text-(--ink-secondary)">
        <span>{item.day} · <time dateTime={item.at}>{when(item.at, lang)}</time></span>
        {(item.value || item.detail) && <strong className="font-semibold wrap-anywhere">{item.value || item.detail}</strong>}
      </div>
      {item.nominal_at && (isFinalCycle ? (
        <p className="mt-1 text-[11px] text-(--ink-secondary)">
          {ko ? '주간 충전 시작' : 'Refill starts'} · {when(item.nominal_at, lang)} → {ko ? '구독 종료' : 'Subscription ends'} · {when(item.at, lang)}
        </p>
      ) : (
        <p className="mt-1 text-[11px] text-(--danger-ink)">
          {ko ? '원래 만료' : 'Original expiry'} · {when(item.nominal_at, lang)} → {ko ? '구독 종료로 단축' : 'Shortened by subscription end'}
        </p>
      ))}
      {item.policy_note && <p className="mt-1 text-xs leading-relaxed wrap-anywhere text-(--ink-secondary)">{item.policy_note}</p>}
    </div>
  );
}

function Agenda({ items, lang, onSelectAccount }: { items: Item[]; lang: Lang } & Pick<Props, 'onSelectAccount'>) {
  const [expanded, setExpanded] = useState(false);
  const id = useId();
  const ko = lang === 'ko';
  return (
    <div className="border-t border-(--border)">
      <button type="button" aria-expanded={expanded} aria-controls={id} onClick={() => setExpanded(open => !open)}
        className="flex w-full cursor-pointer items-center gap-2 rounded-b-2xl px-4 py-3 text-left text-xs font-semibold hover:bg-(--surface-subtle)">
        <List className="size-4 text-(--ink-muted)" />
        {ko ? '상세 일정 목록 (' + items.length + '건) ' + (expanded ? '접기' : '보기')
          : (expanded ? 'Hide' : 'Show') + ' detailed agenda (' + items.length + ')'}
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
                  {item.account_id ? <button type="button" onClick={() => item.account_id && onSelectAccount(item.account_id)}
                    className="cursor-pointer font-medium wrap-anywhere text-(--ink-secondary) hover:underline">{item.account_label}</button>
                    : <span className="wrap-anywhere text-(--ink-secondary)">{item.account_label}</span>}
                  <span className="font-semibold wrap-anywhere">{item.title}</span>
                  {policy && <span className={pill} style={{ color: colorFor(item) }}>{policy}</span>}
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
}

export const TimelineStrip = memo(function TimelineStrip({ events, accounts, lang, privacy, onSelectAccount, onToggleAutoRenew, activatingId, onActivateAccount }: Props) {
  const t = TEXT[lang];
  const ko = lang === 'ko';
  const [horizon, setHorizon] = useState<Horizon>(initialHorizon);
  const [sortMode, setSortMode] = useState<SortMode>(initialSortMode);
  const [now, setNow] = useState(Date.now);
  const [inspectedId, inspect] = useState<string | null>(null);
  const heading = useId();
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 60_000);
    return () => window.clearInterval(timer);
  }, []);
  const { items, lanes, guides, hasFinalCycle } = useMemo(
    () => buildTimeline(events, accounts, now, horizon, sortMode, lang, privacy),
    [events, accounts, now, horizon, sortMode, lang, privacy],
  );
  const inspected = items.find(item => item.id === inspectedId) ?? lanes[0]?.items[0] ?? items[0];
  const inspectedLane = inspected && !isGuide(inspected) && inspected.account_id
    ? lanes.find(l => l.id === inspected.account_id)
    : undefined;
  const position: Position = time => (time - now) / (dayMs * horizon) * 100;
  const choose = (days: Horizon) => {
    setHorizon(days);
    try { localStorage.setItem(storageKey, String(days)); } catch { /* Storage may be unavailable. */ }
  };
  const chooseSort = (mode: SortMode) => {
    setSortMode(mode);
    try { localStorage.setItem(sortStorageKey, mode); } catch { /* Storage may be unavailable. */ }
  };

  return (
    <section data-swimlane-timeline="" aria-labelledby={heading} className="bento-card col-span-full w-full min-w-0 text-(--ink)">
      <header className="space-y-3 border-b border-(--border) px-4 py-3">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-2">
            <ChartGantt aria-hidden="true" className="size-4 text-(--ink-secondary)" />
            <h2 id={heading} className="text-sm font-semibold">{t.timelineTitle}</h2>
            <span className="rounded-full bg-(--surface-subtle) px-2 py-0.5 text-[11px] font-semibold tabular-nums text-(--ink-secondary)">{items.length}</span>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <div role="group" aria-label={ko ? '정렬 기준' : 'Sort lanes'} className="flex rounded-lg border border-(--border) bg-(--surface-subtle) p-0.5">
              {([
                { id: 'heat' as const, label: ko ? '소진 우선' : 'Burn priority' },
                { id: 'deadline' as const, label: ko ? '마감일 순' : 'Soonest' },
              ]).map(opt => (
                <button key={opt.id} type="button" aria-pressed={sortMode === opt.id} onClick={() => chooseSort(opt.id)}
                  className={'cursor-pointer rounded-md px-2 py-1 text-[11px] font-semibold ' + (sortMode === opt.id ? 'bg-(--surface) text-(--ink) shadow-sm' : 'text-(--ink-muted) hover:text-(--ink)')}>
                  {opt.label}
                </button>
              ))}
            </div>
            <div role="group" aria-label={ko ? '표시 기간' : 'Timeline horizon'} className="flex rounded-lg border border-(--border) bg-(--surface-subtle) p-0.5">
              {horizons.map(days => <button key={days} type="button" aria-pressed={horizon === days} onClick={() => choose(days)}
                className={'cursor-pointer rounded-md px-2.5 py-1 text-[11px] font-semibold tabular-nums ' + (horizon === days ? 'bg-(--surface) text-(--ink) shadow-sm' : 'text-(--ink-muted) hover:text-(--ink)')}>
                {days}{ko ? '일' : 'd'}
              </button>)}
            </div>
            <span className={pill + ' text-(--ink-secondary)'}><Clock className="size-3" />{getLocalTimeZoneShort()}</span>
          </div>
        </div>
        <Legend lang={lang} hasFinalCycle={hasFinalCycle} />
      </header>

      {items.length === 0 ? (
        <div className="flex flex-wrap items-center justify-center gap-2 px-4 py-6 text-xs text-(--ink-muted)">
          {events.length === 0 ? t.timelineEmpty : ko ? '향후 ' + horizon + '일 내 일정이 없습니다.' : 'No events in the next ' + horizon + ' days.'}
          {events.length > 0 && horizons.filter(days => days > horizon).map(days =>
            <button key={days} type="button" onClick={() => choose(days)} className={pill + ' cursor-pointer hover:border-(--border-strong) hover:text-(--ink)'}>
              {ko ? days + '일로 넓혀서 보기' : 'Show ' + days + ' days'}
            </button>)}
        </div>
      ) : (
        <>
          <div role="region" aria-label={ko ? '계정별 타임라인' : 'Account timeline'} tabIndex={0} className="overflow-x-auto overscroll-x-contain">
            <div className="min-w-[720px]">
              <Axis now={now} horizon={horizon} guides={guides} position={position} inspect={inspect} lang={lang} />
              <div className="relative isolate min-h-5">
                <div aria-hidden="true" className={'pointer-events-none absolute inset-y-0 right-4 ' + trackOffset}
                  style={{ backgroundImage: 'linear-gradient(to right, var(--border) 1px, transparent 1px)', backgroundSize: 100 / horizon + '% 100%' }}>
                  <i className="absolute inset-y-0 left-0 w-0.5 bg-(--ink-secondary)" />
                  <i className="absolute inset-y-0 right-0 border-r border-(--border-strong)" />
                </div>
                <div className={'pointer-events-none absolute inset-y-0 right-4 z-[1] ' + trackOffset}>
                  {guides.map(item => <EventButton key={item.id} item={item} lang={lang} inspect={inspect} tabIndex={-1}
                    className="pointer-events-auto inset-y-0 w-2 -translate-x-1/2" style={{ left: position(item.time) + '%', color: colorFor(item) }}>
                    <i className="absolute inset-y-0 left-1/2 border-l border-dashed opacity-80" />
                  </EventButton>)}
                </div>
                {lanes.map(lane => <LaneTrack key={lane.id} lane={lane} position={position} lang={lang} horizon={horizon}
                  inspect={inspect} onSelectAccount={onSelectAccount} onToggleAutoRenew={onToggleAutoRenew}
                  activatingId={activatingId} onActivateAccount={onActivateAccount} />)}
              </div>
            </div>
          </div>
          <Inspector item={inspected} lane={inspectedLane} lang={lang}
            activatingId={activatingId} onActivateAccount={onActivateAccount} />
          <Agenda items={items} lang={lang} onSelectAccount={onSelectAccount} />
        </>
      )}
    </section>
  );
});
