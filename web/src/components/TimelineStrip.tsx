import type { TimelineEvent } from '../types';
import { TEXT, type Lang } from '../i18n';
import { formatShortDate, maskIdentity, providerMeta } from '../utils';

interface Props {
  events: TimelineEvent[];
  lang: Lang;
  privacy: boolean;
  onSelectAccount: (id: string) => void;
}

export function TimelineStrip({ events, lang, privacy, onSelectAccount }: Props) {
  const t = TEXT[lang];
  if (events.length === 0) return null;

  const kindMeta = (kind: string) => {
    switch (kind) {
      case 'banked_expiry':
        return { label: lang === 'ko' ? '리셋권 만료' : 'Reset Expiry', color: '#dc2626' };
      case 'renewal':
        return { label: lang === 'ko' ? '재결제' : 'Renewal', color: '#d97706' };
      case 'promo_expiry':
        return { label: lang === 'ko' ? '프로모션' : 'Promo', color: '#2563eb' };
      default:
        return { label: lang === 'ko' ? '주간 리셋' : 'Weekly Reset', color: '#16a34a' };
    }
  };

  return (
    <section
      className="overflow-hidden rounded-xl border"
      style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}
    >
      <div
        className="flex items-center justify-between border-b px-4 py-2"
        style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
      >
        <span className="text-xs font-semibold">{t.timelineTitle}</span>
        <span className="font-mono-num text-[11px]" style={{ color: 'var(--ink-muted)' }}>
          {events.length}
        </span>
      </div>

      <div className="flex gap-2.5 overflow-x-auto px-4 py-3">
        {events.slice(0, 12).map((ev) => {
          const km = kindMeta(ev.kind);
          const pMeta = ev.provider ? providerMeta(ev.provider) : null;
          const dLabel =
            ev.days_from_now < 1
              ? `D-0`
              : `D-${Math.ceil(ev.days_from_now)}`;
          return (
            <button
              key={ev.id}
              type="button"
              onClick={() => ev.account_id && onSelectAccount(ev.account_id)}
              className="min-w-[205px] shrink-0 rounded-lg border px-3 py-2.5 text-left transition hover:opacity-85 cursor-pointer"
              style={{
                borderColor: ev.urgent ? '#fecaca' : 'var(--border)',
                backgroundColor: ev.urgent ? 'rgba(220,38,38,0.04)' : 'var(--surface)',
              }}
            >
              <div className="flex items-center justify-between gap-2 text-[11px]">
                <span className="inline-flex items-center gap-1.5 font-medium" style={{ color: km.color }}>
                  <span className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: km.color }} />
                  {km.label}
                </span>
                <span
                  className="font-mono-num font-semibold"
                  style={{ color: ev.urgent ? '#dc2626' : 'var(--ink)' }}
                >
                  {dLabel}
                </span>
              </div>

              <div className="mt-1.5 flex items-center gap-1.5 text-xs font-semibold truncate">
                {pMeta && (
                  <span
                    className="h-1.5 w-1.5 shrink-0 rounded-full"
                    style={{ backgroundColor: pMeta.dotColor }}
                  />
                )}
                <span className="truncate">{maskIdentity(ev.account_label, privacy)}</span>
              </div>

              <div className="mt-0.5 truncate text-[11px]" style={{ color: 'var(--ink-secondary)' }}>
                {ev.title} · {ev.detail}
              </div>

              <div className="mt-1 font-mono-num text-[10px]" style={{ color: 'var(--ink-muted)' }}>
                {formatShortDate(ev.at, lang)}
              </div>
            </button>
          );
        })}
      </div>
    </section>
  );
}
