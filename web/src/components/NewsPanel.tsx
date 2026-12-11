import { memo, useMemo, useState, type FormEvent } from 'react';
import { AlertTriangle, ExternalLink, Plus, RefreshCw, Trash2 } from 'lucide-react';
import type { NewsSnapshot, PromoEvent, ProviderKind } from '../types';
import { TEXT, tr, type Lang } from '../i18n';
import { Countdown, formatShortDate, formatUserFriendlyError, providerMeta, RelativeTime } from '../utils';
import { HardwareLed, LedMeter } from './InstrumentPrimitives';

interface Props {
  news: NewsSnapshot;
  promos: PromoEvent[];
  lang: Lang;
  refreshing: boolean;
  onRefreshNews: () => void;
  onAddPromo: (payload: {
    provider: ProviderKind | null; title: string; description: string; event_type: string; expires_at: string | null;
  }) => Promise<void>;
  onDeletePromo: (id: string) => Promise<void>;
}

const WATCHLIST: { provider: ProviderKind; label: string; url: string }[] = [
  { provider: 'codex', label: '@thsottiaux (Tibo · Codex 리셋 담당)', url: 'https://x.com/thsottiaux' },
  { provider: 'codex', label: '@embirico (Codex)', url: 'https://x.com/embirico' },
  { provider: 'claude', label: '@ClaudeDevs (공식 리셋 공지)', url: 'https://x.com/ClaudeDevs' },
  { provider: 'claude', label: '@bcherny (Claude Code 리드)', url: 'https://x.com/bcherny' },
  { provider: 'claude', label: '@alexalbert__ (Anthropic)', url: 'https://x.com/alexalbert__' },
  { provider: 'claude', label: '@trq212 (Claude Code)', url: 'https://x.com/trq212' },
  { provider: 'claude', label: 'claude-resets.com (리셋 트래커)', url: 'https://claude-resets.com' },
  { provider: 'antigravity', label: '@_mohansolo (Varun · AGY 리셋 담당)', url: 'https://x.com/_mohansolo' },
  { provider: 'antigravity', label: '@OfficialLoganK (Gemini)', url: 'https://x.com/OfficialLoganK' },
  { provider: 'antigravity', label: 'geminireset.app (리셋 트래커)', url: 'https://geminireset.app' },
];

const inputCls = 'rounded-[6px] border border-[var(--border-strong)] bg-[var(--surface)] px-2.5 py-1.5 text-xs text-[var(--ink)]';

export const NewsPanel = memo(function NewsPanel({
  news, promos, lang, refreshing, onRefreshNews, onAddPromo, onDeletePromo,
}: Props) {
  const txt = TEXT[lang];
  const t = tr(lang);
  const [tab, setTab] = useState<'feed' | 'watchlist' | 'promos'>('feed');
  const [addingPromo, setAddingPromo] = useState(false);
  const [title, setTitle] = useState('');
  const [description, setDescription] = useState('');
  const [provider, setProvider] = useState('all');
  const [eventType, setEventType] = useState('free_reset');
  const [expiresAt, setExpiresAt] = useState('');

  const fc = news.codex_forecast;
  const activeUpcomingResets = useMemo(() => {
    const now = Date.now();
    return (news.upcoming_resets ?? []).filter(ur => {
      const until = ur.end_at ?? ur.target_at;
      return !until || Date.parse(until) > now;
    });
  }, [news.upcoming_resets]);

  const handleSubmitPromo = async (e: FormEvent) => {
    e.preventDefault();
    if (!title.trim()) return;
    await onAddPromo({
      provider: provider === 'all' ? null : (provider as ProviderKind),
      title: title.trim(),
      description: description.trim() || title.trim(),
      event_type: eventType,
      expires_at: expiresAt ? new Date(expiresAt).toISOString() : null,
    });
    setTitle(''); setDescription(''); setExpiresAt(''); setAddingPromo(false);
  };

  const odds = fc ? [
    { label: t('24h 리셋', 'Codex 24h'), pct: fc.prob_24h, muted: false },
    { label: t('48h 리셋', 'Codex 48h'), pct: fc.prob_48h, muted: true },
  ] : [];

  return (
    <section className="bento-card overflow-hidden">
      <div className="border-b border-dashed border-[var(--border)] p-4">
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <HardwareLed tone={activeUpcomingResets.length > 0 ? 'danger' : 'signal'} size="xs" />
            <span className="text-xs font-bold tracking-tight">{txt.forecastTitle}</span>
            <a
              href="https://codex-reset.com"
              target="_blank"
              rel="noreferrer"
              className="inline-flex items-center gap-0.5 font-mono-num text-[10.5px] text-[var(--ink-muted)] hover:text-[var(--ink)] hover:underline"
            >
              codex-reset.com<ExternalLink className="h-2.5 w-2.5" />
            </a>
          </div>
          <div className="flex items-center gap-1.5">
            <span className="font-mono-num text-[10px] text-[var(--ink-muted)]"><RelativeTime iso={news.fetched_at} lang={lang} /></span>
            <button
              type="button"
              onClick={onRefreshNews}
              disabled={refreshing}
              title={txt.refresh}
              className="cursor-pointer rounded-[5px] p-1 text-[var(--ink-muted)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]"
            >
              <RefreshCw className={`h-3 w-3 ${refreshing ? 'animate-spin' : ''}`} />
            </button>
          </div>
        </div>

        {activeUpcomingResets.length > 0 && (
          <div className="mt-3 space-y-2">
            {activeUpcomingResets.map(ur => {
              const pMeta = providerMeta(ur.provider);
              const localWhen = ur.target_at ? formatShortDate(ur.target_at, lang, true) : null;
              const targetMs = ur.target_at ? Date.parse(ur.target_at) : NaN;
              const rolling = Number.isFinite(targetMs) && targetMs <= Date.now();
              const inner = (
                <>
                  <div className="flex flex-wrap items-center justify-between gap-1.5">
                    <span className="inline-flex items-center gap-1.5 text-[11px] font-bold text-[var(--danger-ink)]">
                      {rolling ? <RefreshCw className="h-3 w-3 shrink-0" aria-hidden /> : <AlertTriangle className="h-3 w-3 shrink-0" aria-hidden />}
                      <HardwareLed tone="custom" color={pMeta.dotColor} size="xs" />
                      {rolling
                        ? t(`${pMeta.name} 글로벌 리셋 롤아웃 중`, `${pMeta.name} Global Reset Rolling Out`)
                        : t(`${pMeta.name} 공식 글로벌 리셋 예고`, `${pMeta.name} Official Global Reset`)}
                    </span>
                    {localWhen && (
                      <span className="rounded-[4px] border border-[var(--danger-border)] bg-[var(--surface)] px-2 py-0.5 font-mono-num text-[10px] font-bold text-[var(--danger-ink)]">
                        {ur.target_at && <>{rolling ? t('진행 중', 'Rolling out') : <Countdown iso={ur.target_at} lang={lang} />} · </>}
                        {localWhen}
                      </span>
                    )}
                  </div>
                  <p className="mt-1 break-words text-[11px] font-medium text-[var(--ink)]">{ur.author}: “{ur.summary}”</p>
                  <p className="mt-0.5 text-[10px] text-[var(--ink-secondary)]">
                    {rolling
                      ? t('예정 시각이 지났습니다 — 순차 반영 중일 수 있으니 잠시 후 새로고침으로 복구 여부를 확인하세요.', 'Scheduled time has passed — global resets roll out gradually; refresh shortly to check recovery.')
                      : t('우선순위가 자동 상향되었습니다 — 리셋 시각 전에 남은 토큰을 지금 풀소진하세요!', 'Burn Priority boosted automatically — exhaust remaining quota before this free reset!')}
                  </p>
                </>
              );
              const cls = 'block rounded-[7px] border border-[var(--danger-border)] bg-[var(--danger-bg)] px-3 py-2.5';
              return ur.url
                ? <a key={ur.id} href={ur.url} target="_blank" rel="noreferrer" className={cls + ' transition-colors hover:border-[var(--danger-ink)]'}>{inner}</a>
                : <div key={ur.id} className={cls}>{inner}</div>;
            })}
          </div>
        )}

        {fc ? (
          <div className="mt-3 space-y-2">
            <div className="grid grid-cols-2 gap-2.5">
              {odds.map(o => (
                <div key={o.label} className="te-well px-3 py-2">
                  <div className="flex items-baseline justify-between">
                    <span className="font-mono-num text-[10.5px] font-semibold text-[var(--ink-muted)]">{o.label}</span>
                    <span className="font-mono-num text-base font-bold text-[var(--ink)]">{o.pct !== null ? `${o.pct}%` : '—'}</span>
                  </div>
                  <LedMeter
                    pct={o.pct}
                    provider="codex"
                    color={(o.pct ?? 0) >= 50 ? 'var(--signal)' : o.muted ? 'var(--graph-bar)' : undefined}
                    segments={12}
                    height="sm"
                    className="mt-1"
                  />
                </div>
              ))}
            </div>
            <div className="flex flex-wrap items-center gap-x-2 font-mono-num text-[10px] text-[var(--ink-muted)]">
              {fc.age_days !== null && <span>{t('경과', 'Age')} {fc.age_days.toFixed(1)}d</span>}
              {fc.state && <span>· {fc.state}</span>}
              {fc.time_window_label && <span>· {fc.time_window_label}</span>}
            </div>
          </div>
        ) : (
          <p className="mt-2 text-xs text-[var(--ink-muted)]">
            {news.fetch_error
              ? (() => { const fe = formatUserFriendlyError(news.fetch_error, lang); return fe.hint ? `${fe.title} — ${fe.hint}` : fe.title; })()
              : txt.loading}
          </p>
        )}
      </div>

      <div className="flex items-center justify-between gap-2 border-b border-[var(--border)] bg-[var(--surface-subtle)] px-3 py-2">
        <div className="flex items-center gap-1">
          {([
            ['feed', txt.feedTitle],
            ['watchlist', txt.watchlistTitle],
            ['promos', promos.length > 0 ? `${txt.promoTitle} (${promos.length})` : txt.promoTitle],
          ] as const).map(([id, label]) => (
            <button
              key={id}
              type="button"
              onClick={() => setTab(id)}
              className={`cursor-pointer rounded-[5px] px-2.5 py-1 text-[11px] font-semibold ${tab === id ? 'te-key-primary' : 'text-[var(--ink-muted)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]'}`}
            >
              {label}
            </button>
          ))}
        </div>
        {tab === 'promos' && (
          <button
            type="button"
            onClick={() => setAddingPromo(v => !v)}
            className="te-key inline-flex cursor-pointer items-center gap-0.5 rounded-[5px] px-2 py-1 text-[11px] font-semibold"
          >
            <Plus className="h-3 w-3" /> {txt.add}
          </button>
        )}
      </div>

      {tab === 'feed' && (
        <div className="max-h-[300px] divide-y divide-[var(--border)] overflow-y-auto">
          {news.feed_items.length === 0 ? (
            <div className="p-4 text-xs text-[var(--ink-muted)]">{t('피드가 없습니다.', 'No feed items.')}</div>
          ) : news.feed_items.slice(0, 8).map(item => {
            const pm = item.provider ? providerMeta(item.provider) : null;
            const Tag = item.url ? 'a' : 'div';
            return (
              <Tag
                key={item.id}
                {...(item.url ? { href: item.url, target: '_blank', rel: 'noreferrer' } : {})}
                className={`block px-4 py-2.5 ${item.url ? 'transition-colors hover:bg-[var(--surface-hover)]' : ''}`}
              >
                <div className="flex items-center justify-between gap-2 text-[11px]">
                  <span className="inline-flex items-center gap-1.5 truncate font-semibold text-[var(--ink)]">
                    {pm && <HardwareLed tone="custom" color={pm.dotColor} size="xs" />}
                    <span className="truncate">{item.author}</span>
                  </span>
                  <span className="shrink-0 font-mono-num text-[10px] text-[var(--ink-muted)]">{formatShortDate(item.published_at, lang)}</span>
                </div>
                <p className="mt-1 line-clamp-2 text-xs leading-relaxed text-[var(--ink-secondary)]">{item.text}</p>
              </Tag>
            );
          })}
        </div>
      )}

      {tab === 'watchlist' && (
        <div className="flex flex-wrap gap-1.5 p-3.5">
          {WATCHLIST.map(w => (
            <a
              key={w.url}
              href={w.url}
              target="_blank"
              rel="noreferrer"
              className="inline-flex items-center gap-1.5 rounded-[6px] border border-[var(--border)] bg-[var(--surface-subtle)] px-2.5 py-1.5 text-[11px] font-medium text-[var(--ink-secondary)] transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]"
            >
              <HardwareLed tone="custom" color={providerMeta(w.provider).dotColor} size="xs" />{w.label}
            </a>
          ))}
        </div>
      )}

      {tab === 'promos' && (
        <div className="p-3.5">
          {addingPromo && (
            <form onSubmit={handleSubmitPromo} className="te-well mb-3 space-y-2 p-3">
              <div className="grid grid-cols-2 gap-2">
                <select value={provider} onChange={e => setProvider(e.target.value)} className={inputCls}>
                  <option value="all">{txt.all}</option>
                  <option value="codex">OpenAI Codex</option>
                  <option value="antigravity">Antigravity</option>
                  <option value="claude">Claude</option>
                </select>
                <select value={eventType} onChange={e => setEventType(e.target.value)} className={inputCls}>
                  <option value="free_reset">Free Reset</option>
                  <option value="double_quota">2x Promo</option>
                  <option value="off_peak">Off-Peak</option>
                  <option value="policy_change">Policy</option>
                </select>
              </div>
              <input
                type="text" required placeholder={t('예: Claude 주말 2x 프로모션', 'Claude 2x Weekend Promo')}
                value={title} onChange={e => setTitle(e.target.value)} className={`w-full ${inputCls}`}
              />
              <input
                type="text" placeholder={t('메모 (선택)', 'Note (optional)')}
                value={description} onChange={e => setDescription(e.target.value)} className={`w-full ${inputCls}`}
              />
              <div className="flex items-center gap-2">
                <input type="datetime-local" value={expiresAt} onChange={e => setExpiresAt(e.target.value)} className={`flex-1 text-[11px] ${inputCls}`} />
                <button type="submit" className="te-key-primary cursor-pointer rounded-[6px] px-3 py-1.5 text-xs font-semibold">
                  {t('저장', 'Save')}
                </button>
              </div>
            </form>
          )}
          {promos.length === 0 ? (
            <p className="text-xs leading-relaxed text-[var(--ink-muted)]">
              {t('2x 보너스나 무료 리셋 일정을 등록하면 해당 서비스의 소진 우선순위가 자동으로 올라갑니다.',
                'Add 2x bonuses or free reset promos to automatically boost burn priority.')}
            </p>
          ) : (
            <div className="divide-y divide-[var(--border)]">
              {promos.map(p => (
                <div key={p.id} className="flex items-start justify-between gap-2 py-2 first:pt-0 last:pb-0">
                  <div className="min-w-0">
                    <div className="text-xs font-semibold">{p.title}</div>
                    <div className="mt-0.5 text-[11px] text-[var(--ink-secondary)]">{p.description}</div>
                    {p.expires_at && <div className="mt-0.5 font-mono-num text-[10px] text-[var(--ink-muted)]">{formatShortDate(p.expires_at, lang, true)}</div>}
                  </div>
                  <button
                    type="button"
                    onClick={() => onDeletePromo(p.id)}
                    aria-label={t('프로모션 삭제', 'Delete promo')}
                    className="cursor-pointer rounded-[5px] p-1 text-[var(--ink-muted)] transition-colors hover:bg-[var(--danger-bg)] hover:text-[var(--danger-ink)]"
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
});
