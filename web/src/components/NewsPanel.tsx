import { useState } from 'react';
import { ExternalLink, Plus, RefreshCw, Trash2 } from 'lucide-react';
import type { NewsSnapshot, PromoEvent, ProviderKind } from '../types';
import { TEXT, type Lang } from '../i18n';
import {
  formatCountdown,
  formatRelativeTime,
  formatShortDate,
  formatUserFriendlyError,
  providerMeta,
} from '../utils';

interface Props {
  news: NewsSnapshot;
  promos: PromoEvent[];
  lang: Lang;
  refreshing: boolean;
  onRefreshNews: () => void;
  onAddPromo: (payload: {
    provider: ProviderKind | null;
    title: string;
    description: string;
    event_type: string;
    expires_at: string | null;
  }) => Promise<void>;
  onDeletePromo: (id: string) => Promise<void>;
}

const WATCHLIST = [
  { provider: 'codex' as const, label: '@thsottiaux (Tibo · Codex 리셋 담당)', url: 'https://x.com/thsottiaux' },
  { provider: 'codex' as const, label: '@embirico (Codex)', url: 'https://x.com/embirico' },
  { provider: 'claude' as const, label: '@ClaudeDevs (공식 리셋 공지)', url: 'https://x.com/ClaudeDevs' },
  { provider: 'claude' as const, label: '@bcherny (Claude Code 리드)', url: 'https://x.com/bcherny' },
  { provider: 'claude' as const, label: '@alexalbert__ (Anthropic)', url: 'https://x.com/alexalbert__' },
  { provider: 'claude' as const, label: '@trq212 (Claude Code)', url: 'https://x.com/trq212' },
  { provider: 'claude' as const, label: 'claude-resets.com (리셋 트래커)', url: 'https://claude-resets.com' },
  { provider: 'antigravity' as const, label: '@_mohansolo (Varun · AGY 리셋 담당)', url: 'https://x.com/_mohansolo' },
  { provider: 'antigravity' as const, label: '@OfficialLoganK (Gemini)', url: 'https://x.com/OfficialLoganK' },
  { provider: 'antigravity' as const, label: 'geminireset.app (리셋 트래커)', url: 'https://geminireset.app' },
];

export function NewsPanel({
  news,
  promos,
  lang,
  refreshing,
  onRefreshNews,
  onAddPromo,
  onDeletePromo,
}: Props) {
  const t = TEXT[lang];
  const [tab, setTab] = useState<'feed' | 'watchlist' | 'promos'>('feed');
  const [addingPromo, setAddingPromo] = useState(false);
  const [title, setTitle] = useState('');
  const [description, setDescription] = useState('');
  const [provider, setProvider] = useState<string>('all');
  const [eventType, setEventType] = useState('free_reset');
  const [expiresAt, setExpiresAt] = useState('');

  const fc = news.codex_forecast;
  const activeUpcomingResets = (news.upcoming_resets ?? []).filter((ur) => {
    const until = ur.end_at ?? ur.target_at;
    return !until || new Date(until).getTime() > Date.now();
  });

  const handleSubmitPromo = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!title.trim()) return;
    await onAddPromo({
      provider: provider === 'all' ? null : (provider as ProviderKind),
      title: title.trim(),
      description: description.trim() || title.trim(),
      event_type: eventType,
      expires_at: expiresAt ? new Date(expiresAt).toISOString() : null,
    });
    setTitle('');
    setDescription('');
    setExpiresAt('');
    setAddingPromo(false);
  };

  return (
    <section className="bento-card overflow-hidden">
      {/* Header + Codex Reset Odds Compact Strip */}
      <div className="p-4" style={{ borderBottom: '1px solid var(--border)' }}>
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <span className="text-xs font-semibold">{t.forecastTitle}</span>
            <a
              href="https://codex-reset.com"
              target="_blank"
              rel="noreferrer"
              className="inline-flex items-center gap-0.5 text-[11px] hover:underline"
              style={{ color: 'var(--ink-muted)' }}
            >
              codex-reset.com
              <ExternalLink className="h-2.5 w-2.5" />
            </a>
          </div>
          <div className="flex items-center gap-1.5">
            <span className="font-mono-num text-[10px]" style={{ color: 'var(--ink-muted)' }}>
              {formatRelativeTime(news.fetched_at, lang)}
            </span>
            <button
              onClick={onRefreshNews}
              disabled={refreshing}
              className="rounded p-1 transition hover:opacity-75 cursor-pointer"
              style={{ color: 'var(--ink-muted)' }}
              title={t.refresh}
            >
              <RefreshCw className={`h-3 w-3 ${refreshing ? 'animate-spin' : ''}`} />
            </button>
          </div>
        </div>

        {/* Official Pre-Announced Global Reset Banner (shown in user's local timezone!) */}
        {activeUpcomingResets.length > 0 && (
          <div className="mt-3 space-y-2">
            {activeUpcomingResets.map((ur) => {
              const pMeta = providerMeta(ur.provider);
              const localWhen = ur.target_at ? formatShortDate(ur.target_at, lang, true) : null;
              const targetMs = ur.target_at ? new Date(ur.target_at).getTime() : NaN;
              const inRolloutWindow = Number.isFinite(targetMs) && targetMs <= Date.now();
              const countdown = ur.target_at
                ? inRolloutWindow
                  ? lang === 'ko'
                    ? '진행 중'
                    : 'Rolling out'
                  : formatCountdown(ur.target_at, lang)
                : null;
              const inner = (
                <>
                  <div className="flex flex-wrap items-center justify-between gap-1.5">
                    <span
                      className="inline-flex items-center gap-1.5 text-[11px] font-bold"
                      style={{ color: 'var(--danger-ink)' }}
                    >
                      <span
                        className="h-2 w-2 rounded-full"
                        style={{ backgroundColor: pMeta.dotColor }}
                      />
                      {inRolloutWindow
                        ? lang === 'ko'
                          ? `🔄 ${pMeta.name} 글로벌 리셋 롤아웃 중`
                          : `🔄 ${pMeta.name} Global Reset Rolling Out`
                        : lang === 'ko'
                          ? `🚨 ${pMeta.name} 공식 글로벌 리셋 예고`
                          : `🚨 ${pMeta.name} Official Global Reset`}
                    </span>
                    {localWhen && (
                      <span
                        className="rounded-full px-2 py-0.5 font-mono-num text-[10.5px] font-bold"
                        style={{
                          backgroundColor: 'var(--surface)',
                          color: 'var(--danger-ink)',
                        }}
                      >
                        {countdown ? `${countdown} · ` : ''}
                        {localWhen}
                      </span>
                    )}
                  </div>
                  <p className="mt-1 break-words text-[11px] font-medium" style={{ color: 'var(--ink)' }}>
                    {ur.author}: “{ur.summary}”
                  </p>
                  <p className="mt-0.5 text-[10px]" style={{ color: 'var(--ink-secondary)' }}>
                    {inRolloutWindow
                      ? lang === 'ko'
                        ? '예정 시각이 지났습니다 — 순차 반영 중일 수 있으니 잠시 후 새로고침으로 복구 여부를 확인하세요.'
                        : 'Scheduled time has passed — global resets roll out gradually; refresh shortly to check recovery.'
                      : lang === 'ko'
                        ? '우선순위가 자동 상향되었습니다 — 리셋 시각 전에 남은 토큰을 지금 풀소진하세요!'
                        : 'Burn Priority boosted automatically — exhaust remaining quota before this free reset!'}
                  </p>
                </>
              );
              const boxStyle = {
                backgroundColor: 'var(--danger-bg)',
                borderColor: 'var(--danger-border)',
              };
              return ur.url ? (
                <a
                  key={ur.id}
                  href={ur.url}
                  target="_blank"
                  rel="noreferrer"
                  className="block rounded-xl border px-3 py-2.5 transition hover:opacity-90"
                  style={boxStyle}
                >
                  {inner}
                </a>
              ) : (
                <div key={ur.id} className="block rounded-xl border px-3 py-2.5" style={boxStyle}>
                  {inner}
                </div>
              );
            })}
          </div>
        )}

        {fc ? (
          <div className="mt-3 space-y-2">
            <div className="grid grid-cols-2 gap-2.5">
              <div
                className="rounded-xl px-3 py-2"
                style={{ backgroundColor: 'var(--surface-subtle)' }}
              >
                <div className="flex items-baseline justify-between">
                  <span className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                    {lang === 'ko' ? '24h 리셋' : 'Codex 24h'}
                  </span>
                  <span className="font-mono-num text-base font-bold">
                    {fc.prob_24h !== null ? `${fc.prob_24h}%` : '—'}
                  </span>
                </div>
                <div
                  className="mt-1.5 h-1.5 w-full overflow-hidden rounded-full"
                  style={{ backgroundColor: 'var(--border)' }}
                >
                  <div
                    className="h-full rounded-full"
                    style={{
                      width: `${Math.min(100, fc.prob_24h ?? 0)}%`,
                      backgroundColor: (fc.prob_24h ?? 0) >= 40 ? '#16a34a' : 'var(--ink)',
                    }}
                  />
                </div>
              </div>

              <div
                className="rounded-xl px-3 py-2"
                style={{ backgroundColor: 'var(--surface-subtle)' }}
              >
                <div className="flex items-baseline justify-between">
                  <span className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                    {lang === 'ko' ? '48h 리셋' : 'Codex 48h'}
                  </span>
                  <span className="font-mono-num text-base font-bold">
                    {fc.prob_48h !== null ? `${fc.prob_48h}%` : '—'}
                  </span>
                </div>
                <div
                  className="mt-1.5 h-1.5 w-full overflow-hidden rounded-full"
                  style={{ backgroundColor: 'var(--border)' }}
                >
                  <div
                    className="h-full rounded-full"
                    style={{
                      width: `${Math.min(100, fc.prob_48h ?? 0)}%`,
                      backgroundColor: 'var(--ink-secondary)',
                    }}
                  />
                </div>
              </div>
            </div>

            <div
              className="flex flex-wrap items-center gap-x-2 text-[10px] font-mono-num"
              style={{ color: 'var(--ink-muted)' }}
            >
              {fc.age_days !== null && (
                <span>
                  {lang === 'ko' ? '경과' : 'Age'} {fc.age_days.toFixed(1)}d
                </span>
              )}
              {fc.state && <span>· {fc.state}</span>}
              {fc.time_window_label && <span>· {fc.time_window_label}</span>}
            </div>
          </div>
        ) : (
          <p className="mt-2 text-xs" style={{ color: 'var(--ink-muted)' }}>
            {news.fetch_error
              ? (() => {
                  const fe = formatUserFriendlyError(news.fetch_error, lang);
                  return fe.hint ? `${fe.title} — ${fe.hint}` : fe.title;
                })()
              : t.loading}
          </p>
        )}
      </div>

      {/* Unified Segmented Tabs: Feed | Watchlist | Promos */}
      <div
        className="flex items-center justify-between gap-2 px-3 py-2"
        style={{ borderBottom: '1px solid var(--border)', backgroundColor: 'var(--surface-subtle)' }}
      >
        <div className="flex items-center gap-1">
          {(
            [
              { id: 'feed', label: t.feedTitle },
              { id: 'watchlist', label: t.watchlistTitle },
              { id: 'promos', label: promos.length > 0 ? `${t.promoTitle} (${promos.length})` : t.promoTitle },
            ] as const
          ).map((item) => {
            const active = tab === item.id;
            return (
              <button
                key={item.id}
                type="button"
                onClick={() => setTab(item.id)}
                className="rounded-md px-2.5 py-1 text-[11px] font-medium transition cursor-pointer"
                style={
                  active
                    ? {
                        backgroundColor: 'var(--surface)',
                        color: 'var(--ink)',
                        boxShadow: '0 1px 2px rgba(0,0,0,0.06)',
                      }
                    : { color: 'var(--ink-muted)' }
                }
              >
                {item.label}
              </button>
            );
          })}
        </div>

        {tab === 'promos' && (
          <button
            type="button"
            onClick={() => setAddingPromo((v) => !v)}
            className="inline-flex items-center gap-0.5 rounded-md px-2 py-1 text-[11px] font-semibold hover:opacity-80 cursor-pointer"
            style={{ color: 'var(--ink)' }}
          >
            <Plus className="h-3 w-3" /> {t.add}
          </button>
        )}
      </div>

      {/* Tab Body */}
      {tab === 'feed' && (
        <div
          className="max-h-[300px] divide-y overflow-y-auto"
          style={{ borderColor: 'var(--border)' }}
        >
          {news.feed_items.length === 0 ? (
            <div className="p-4 text-xs" style={{ color: 'var(--ink-muted)' }}>
              {lang === 'ko' ? '피드가 없습니다.' : 'No feed items.'}
            </div>
          ) : (
            news.feed_items.slice(0, 8).map((item) => {
              const pm = item.provider ? providerMeta(item.provider) : null;
              const Tag = item.url ? 'a' : 'div';
              const linkProps = item.url
                ? { href: item.url, target: '_blank', rel: 'noreferrer' }
                : {};
              return (
                <Tag
                  key={item.id}
                  {...linkProps}
                  className={`block px-4 py-2.5 ${item.url ? 'transition hover:opacity-80' : ''}`}
                  style={{ borderColor: 'var(--border)' }}
                >
                  <div className="flex items-center justify-between gap-2 text-[11px]">
                    <span className="inline-flex items-center gap-1.5 font-medium truncate">
                      {pm && (
                        <span
                          className="h-1.5 w-1.5 shrink-0 rounded-full"
                          style={{ backgroundColor: pm.dotColor }}
                        />
                      )}
                      <span className="truncate">{item.author}</span>
                    </span>
                    <span className="font-mono-num shrink-0 text-[10px]" style={{ color: 'var(--ink-muted)' }}>
                      {formatShortDate(item.published_at, lang)}
                    </span>
                  </div>
                  <p
                    className="mt-1 line-clamp-2 text-xs leading-relaxed"
                    style={{ color: 'var(--ink-secondary)' }}
                  >
                    {item.text}
                  </p>
                </Tag>
              );
            })
          )}
        </div>
      )}

      {tab === 'watchlist' && (
        <div className="flex flex-wrap gap-1.5 p-3.5">
          {WATCHLIST.map((w) => {
            const pm = providerMeta(w.provider);
            return (
              <a
                key={w.url}
                href={w.url}
                target="_blank"
                rel="noreferrer"
                className="inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-[11px] font-medium transition hover:opacity-75"
                style={{
                  borderColor: 'var(--border)',
                  backgroundColor: 'var(--surface-subtle)',
                  color: 'var(--ink-secondary)',
                }}
              >
                <span className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: pm.dotColor }} />
                {w.label}
              </a>
            );
          })}
        </div>
      )}

      {tab === 'promos' && (
        <div className="p-3.5">
          {addingPromo && (
            <form
              onSubmit={handleSubmitPromo}
              className="mb-3 space-y-2 rounded-xl border p-3"
              style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
            >
              <div className="grid grid-cols-2 gap-2">
                <select
                  value={provider}
                  onChange={(e) => setProvider(e.target.value)}
                  className="rounded-lg border px-2 py-1.5 text-xs"
                  style={{
                    backgroundColor: 'var(--surface)',
                    borderColor: 'var(--border-strong)',
                    color: 'var(--ink)',
                  }}
                >
                  <option value="all">{t.all}</option>
                  <option value="codex">OpenAI Codex</option>
                  <option value="antigravity">Antigravity</option>
                  <option value="claude">Claude</option>
                </select>
                <select
                  value={eventType}
                  onChange={(e) => setEventType(e.target.value)}
                  className="rounded-lg border px-2 py-1.5 text-xs"
                  style={{
                    backgroundColor: 'var(--surface)',
                    borderColor: 'var(--border-strong)',
                    color: 'var(--ink)',
                  }}
                >
                  <option value="free_reset">Free Reset</option>
                  <option value="double_quota">2x Promo</option>
                  <option value="off_peak">Off-Peak</option>
                  <option value="policy_change">Policy</option>
                </select>
              </div>
              <input
                type="text"
                required
                placeholder="Claude 2x Weekend Promo"
                value={title}
                onChange={(e) => setTitle(e.target.value)}
                className="w-full rounded-lg border px-2.5 py-1.5 text-xs"
                style={{
                  backgroundColor: 'var(--surface)',
                  borderColor: 'var(--border-strong)',
                  color: 'var(--ink)',
                }}
              />
              <input
                type="text"
                placeholder="Note (optional)"
                value={description}
                onChange={(e) => setDescription(e.target.value)}
                className="w-full rounded-lg border px-2.5 py-1.5 text-xs"
                style={{
                  backgroundColor: 'var(--surface)',
                  borderColor: 'var(--border-strong)',
                  color: 'var(--ink)',
                }}
              />
              <div className="flex items-center gap-2">
                <input
                  type="datetime-local"
                  value={expiresAt}
                  onChange={(e) => setExpiresAt(e.target.value)}
                  className="flex-1 rounded-lg border px-2 py-1.5 text-[11px]"
                  style={{
                    backgroundColor: 'var(--surface)',
                    borderColor: 'var(--border-strong)',
                    color: 'var(--ink)',
                  }}
                />
                <button
                  type="submit"
                  className="rounded-lg px-3 py-1.5 text-xs font-semibold cursor-pointer"
                  style={{
                    backgroundColor: 'var(--btn-primary-bg)',
                    color: 'var(--btn-primary-ink)',
                  }}
                >
                  Save
                </button>
              </div>
            </form>
          )}

          {promos.length === 0 ? (
            <p className="text-xs leading-relaxed" style={{ color: 'var(--ink-muted)' }}>
              {lang === 'ko'
                ? '2x 보너스나 무료 리셋 일정을 등록하면 해당 서비스의 소진 우선순위가 자동으로 올라갑니다.'
                : 'Add 2x bonuses or free reset promos to automatically boost burn priority.'}
            </p>
          ) : (
            <div className="divide-y" style={{ borderColor: 'var(--border)' }}>
              {promos.map((p) => (
                <div
                  key={p.id}
                  className="flex items-start justify-between gap-2 py-2 first:pt-0 last:pb-0"
                  style={{ borderColor: 'var(--border)' }}
                >
                  <div className="min-w-0">
                    <div className="text-xs font-medium">{p.title}</div>
                    <div className="mt-0.5 text-[11px]" style={{ color: 'var(--ink-secondary)' }}>
                      {p.description}
                    </div>
                    {p.expires_at && (
                      <div className="mt-0.5 font-mono-num text-[10px]" style={{ color: 'var(--ink-muted)' }}>
                        {formatShortDate(p.expires_at, lang, true)}
                      </div>
                    )}
                  </div>
                  <button
                    onClick={() => onDeletePromo(p.id)}
                    className="rounded p-1 transition hover:text-red-500 cursor-pointer"
                    style={{ color: 'var(--ink-muted)' }}
                  >
                    <Trash2 className="h-3.5 w-3.5" />
                  </button>
                </div>
              ))}
            </div>
          )}
        </div>
      )}
    </section>
  );
}
