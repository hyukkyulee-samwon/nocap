import { memo, useState } from 'react';
import { Clock } from 'lucide-react';
import type { TimelineEvent } from '../types';
import { TEXT, type Lang } from '../i18n';
import {
  formatCalendarDate,
  formatShortDate,
  getLocalTimeZoneShort,
  maskIdentity,
  providerMeta,
} from '../utils';

interface Props {
  events: TimelineEvent[];
  lang: Lang;
  privacy: boolean;
  onSelectAccount: (id: string) => void;
}

export const TimelineStrip = memo(function TimelineStrip({ events, lang, privacy, onSelectAccount }: Props) {
  const t = TEXT[lang];
  const [expanded, setExpanded] = useState(false);
  const localTz = getLocalTimeZoneShort();

  const visible = expanded ? events.slice(0, 12) : events.slice(0, 5);

  const kindMeta = (kind: string) => {
    switch (kind) {
      case 'global_reset':
        return { label: lang === 'ko' ? '공식 글로벌 리셋' : 'Global Reset', color: 'var(--danger-ink)' };
      case 'banked_expiry':
        return { label: lang === 'ko' ? '리셋권 만료' : 'Reset Expiry', color: 'var(--danger-ink)' };
      case 'renewal':
        return { label: lang === 'ko' ? '재결제' : 'Renewal', color: 'var(--warn-ink)' };
      case 'promo_expiry':
        return { label: lang === 'ko' ? '프로모션' : 'Promo', color: '#2563eb' };
      default:
        return { label: lang === 'ko' ? '주간 리셋' : 'Weekly Reset', color: 'var(--ok-ink)' };
    }
  };

  return (
    <section className="bento-card overflow-hidden">
      <div
        className="flex items-center justify-between gap-2 px-4 py-3"
        style={{ borderBottom: '1px solid var(--border)' }}
      >
        <div className="flex items-center gap-2">
          <span className="text-xs font-semibold">{t.timelineTitle}</span>
          <span className="font-mono-num text-[11px]" style={{ color: 'var(--ink-muted)' }}>
            {events.length}
          </span>
        </div>
        <span
          className="inline-flex items-center gap-1 rounded-full px-2 py-0.5 font-mono-num text-[10px] font-medium"
          style={{ backgroundColor: 'var(--surface-subtle)', color: 'var(--ink-secondary)' }}
          title={
            lang === 'ko'
              ? `모든 만료·리셋 시간은 현재 기기의 로컬 시간대(${localTz})로 표시됩니다.`
              : `All expiry & reset times are shown in your local timezone (${localTz}).`
          }
        >
          <Clock className="h-2.5 w-2.5" />
          {localTz}
        </span>
      </div>

      {events.length === 0 ? (
        <div className="px-4 py-6 text-center text-xs" style={{ color: 'var(--ink-muted)' }}>
          {t.timelineEmpty}
        </div>
      ) : (
        <div className="divide-y" style={{ borderColor: 'var(--border)' }}>
          {visible.map((ev) => {
            const km = kindMeta(ev.kind);
            const pMeta = ev.provider ? providerMeta(ev.provider) : null;
            const dLabel = ev.days_from_now < 1 ? 'D-0' : `D-${Math.ceil(ev.days_from_now)}`;
            const timeText =
              ev.kind === 'renewal'
                ? formatCalendarDate(ev.at, lang)
                : formatShortDate(ev.at, lang, true);

            const rightText = ev.detail.split('·').pop()?.trim() || ev.detail;

            return (
              <button
                key={ev.id}
                type="button"
                onClick={() => ev.account_id && onSelectAccount(ev.account_id)}
                className={`flex w-full items-center gap-3 overflow-hidden px-4 py-2.5 text-left transition ${
                  ev.account_id ? 'hover:opacity-85 cursor-pointer' : 'cursor-default'
                }`}
                style={{
                  borderColor: 'var(--border)',
                  backgroundColor: ev.urgent ? 'var(--danger-bg)' : 'transparent',
                }}
              >
                <span
                  className="w-10 shrink-0 rounded-md py-1 text-center font-mono-num text-[11px] font-bold"
                  style={
                    ev.urgent
                      ? { backgroundColor: 'var(--surface)', color: 'var(--danger-ink)', border: '1px solid var(--danger-border)' }
                      : { backgroundColor: 'var(--surface-subtle)', color: 'var(--ink)' }
                  }
                >
                  {dLabel}
                </span>

                <div className="min-w-0 flex-1">
                  <div className="flex min-w-0 items-center gap-1.5 text-xs font-semibold">
                    {pMeta && (
                      <span
                        className="inline-flex shrink-0 items-center gap-1 rounded-full px-1.5 py-0.5 text-[9.5px] font-semibold leading-none"
                        style={{
                          backgroundColor: `${pMeta.dotColor}18`,
                          color: pMeta.dotColor,
                        }}
                      >
                        <span
                          className="h-1.5 w-1.5 rounded-full"
                          style={{ backgroundColor: pMeta.dotColor }}
                        />
                        <span>{pMeta.name}</span>
                      </span>
                    )}
                    <span className="truncate">{maskIdentity(ev.account_label, privacy)}</span>
                  </div>
                  <div className="mt-0.5 flex min-w-0 items-center gap-1.5 text-[11px]">
                    <span className="truncate font-medium" style={{ color: km.color }} title={ev.title}>
                      {ev.title}
                    </span>
                    <span className="shrink-0" style={{ color: 'var(--border-strong)' }}>·</span>
                    <span
                      className="shrink-0 whitespace-nowrap font-mono-num"
                      style={{ color: 'var(--ink-muted)' }}
                    >
                      {timeText}
                    </span>
                  </div>
                </div>

                <div
                  className="max-w-[110px] shrink-0 truncate text-right font-mono-num text-[11px] font-medium sm:max-w-[140px]"
                  style={{ color: 'var(--ink-secondary)' }}
                  title={ev.detail}
                >
                  {rightText}
                </div>
              </button>
            );
          })}

          {events.length > 5 && (
            <button
              type="button"
              onClick={() => setExpanded((v) => !v)}
              className="w-full py-2 text-center text-[11px] font-medium transition hover:opacity-80 cursor-pointer"
              style={{ color: 'var(--ink-muted)', backgroundColor: 'var(--surface-subtle)' }}
            >
              {expanded
                ? lang === 'ko'
                  ? '접기'
                  : 'Show less'
                : lang === 'ko'
                  ? `나머지 ${events.length - 5}개 더 보기`
                  : `Show ${events.length - 5} more`}
            </button>
          )}
        </div>
      )}
    </section>
  );
});
