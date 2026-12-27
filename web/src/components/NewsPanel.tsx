import { memo, useMemo, useState, useSyncExternalStore, type FormEvent } from 'react';
import { AlertTriangle, ExternalLink, Plus, RefreshCw, Trash2, X } from 'lucide-react';
import type { NewsSnapshot, PromoEvent, ProviderKind, UpcomingGlobalReset } from '../types';
import { TEXT, tr, type Lang } from '../i18n';
import { Countdown, formatShortDate, formatUserFriendlyError, providerMeta, RelativeTime, ticker } from '../utils';
import { notificationMasker } from './modalShared';
import { HardwareLed, LedMeter, SegmentedControl, ToneChip } from './InstrumentPrimitives';

interface Props {
  news: NewsSnapshot;
  promos: PromoEvent[];
  accountLabels?: string[];
  lang: Lang;
  privacy: boolean;
  refreshing: boolean;
  onRefreshNews: () => void;
  onAddPromo?: (payload: {
    provider: ProviderKind | null; title: string; description: string; event_type: string; expires_at: string | null;
  }) => Promise<boolean>;
  onDeletePromo: (id: string) => Promise<void>;
}

/** `privateOnly`: nothing in it was typed with privacy mode off, so it may be shown again in privacy mode. */
const emptyPromo = { title: '', description: '', provider: 'all', eventType: 'free_reset', expiresAt: '', saving: false, privateOnly: true };
type PromoDraft = typeof emptyPromo;
type PromoAction = Partial<Omit<PromoDraft, 'saving' | 'privateOnly'>> | 'start' | 'cancel' | 'saving' | 'saved' | 'failed';

export function nextPromoDraft(draft: PromoDraft | null, action: PromoAction, privacy = false) {
  if (action === 'start') return draft ?? emptyPromo;
  if (action === 'cancel' || action === 'saved') return null;
  if (action === 'saving' || action === 'failed') return draft && { ...draft, saving: action === 'saving' };
  const prev = draft ?? emptyPromo;
  return { ...prev, ...action, privateOnly: privacy && prev.privateOnly };
}

export function promoDraftLocked(draft: PromoDraft | null, privacy: boolean) {
  return privacy && !!draft && !draft.privateOnly;
}

export function promoFormState(stored: PromoDraft | null, open: boolean, privacy: boolean) {
  const addLocked = promoDraftLocked(stored, privacy);
  return { draft: open && !addLocked ? stored : null, addLocked };
}

// Keep saves and edits alive across Quotas remounts without re-rendering App on each keystroke.
export function createPromoEditor() {
  let draft: PromoDraft | null = null;
  let submitted: PromoDraft | null = null;
  const listeners = new Set<() => void>();
  return {
    snapshot: () => draft,
    subscribe(fn: () => void) { listeners.add(fn); return () => { listeners.delete(fn); }; },
    update(action: PromoAction, privacy = false) {
      draft = action === 'saved' && draft && draft !== submitted
        ? { ...draft, saving: false }
        : nextPromoDraft(draft, action, privacy);
      if (action === 'saving') submitted = draft;
      if (!draft?.saving) submitted = null;
      listeners.forEach(fn => fn());
    },
  };
}
const editor = createPromoEditor();

export function resetBanners(resets: UpcomingGlobalReset[], now: number) {
  return resets.flatMap(reset => {
    const until = reset.end_at ?? reset.target_at;
    if (until && !(Date.parse(until) > now)) return [];
    return [{ reset, rolling: !!reset.target_at && Date.parse(reset.target_at) <= now }];
  });
}

export function promoPayload(provider: string, title: string, description: string, eventType: string, expiresAt: string) {
  if (!title.trim()) return null;
  return {
    provider: provider === 'all' ? null : (provider as ProviderKind),
    title: title.trim(),
    description: description.trim() || title.trim(),
    event_type: eventType,
    expires_at: expiresAt ? new Date(expiresAt).toISOString() : null,
  };
}

export function watchlist(lang: Lang): { provider: ProviderKind; label: string; url: string }[] {
  const t = tr(lang);
  return [
    { provider: 'codex', label: t('@thsottiaux (Tibo · Codex 리셋 담당)', '@thsottiaux (Tibo · Codex resets)'), url: 'https://x.com/thsottiaux' },
    { provider: 'codex', label: '@embirico (Codex)', url: 'https://x.com/embirico' },
    { provider: 'claude', label: t('@ClaudeDevs (공식 리셋 공지)', '@ClaudeDevs (Official reset announcements)'), url: 'https://x.com/ClaudeDevs' },
    { provider: 'claude', label: t('@bcherny (Claude Code 리드)', '@bcherny (Claude Code lead)'), url: 'https://x.com/bcherny' },
    { provider: 'claude', label: '@alexalbert__ (Anthropic)', url: 'https://x.com/alexalbert__' },
    { provider: 'claude', label: '@trq212 (Claude Code)', url: 'https://x.com/trq212' },
    { provider: 'claude', label: t('claude-resets.com (리셋 트래커)', 'claude-resets.com (Reset tracker)'), url: 'https://claude-resets.com' },
    { provider: 'antigravity', label: t('@_mohansolo (Varun · AGY 리셋 담당)', '@_mohansolo (Varun · Antigravity resets)'), url: 'https://x.com/_mohansolo' },
    { provider: 'antigravity', label: '@OfficialLoganK (Gemini)', url: 'https://x.com/OfficialLoganK' },
    { provider: 'antigravity', label: t('geminireset.app (리셋 트래커)', 'geminireset.app (Reset tracker)'), url: 'https://geminireset.app' },
  ];
}

const inputCls = 'min-w-0 rounded-[6px] border border-[var(--border-strong)] bg-[var(--surface)] px-2.5 py-1.5 text-xs text-[var(--ink)]';

export const NewsPanel = memo(function NewsPanel({
  news, promos, accountLabels, lang, privacy, refreshing, onRefreshNews, onAddPromo, onDeletePromo,
}: Props) {
  const txt = TEXT[lang];
  const t = tr(lang);
  const promoText = useMemo(() => privacy ? notificationMasker(accountLabels ?? []) : (s: string) => s, [privacy, accountLabels]);
  const stored = useSyncExternalStore(editor.subscribe, editor.snapshot, editor.snapshot);
  const [open, setOpen] = useState(() => !!stored && !privacy);
  const [tab, setTab] = useState<'feed' | 'watchlist' | 'promos'>(() => open ? 'promos' : 'feed');
  const { draft, addLocked } = promoFormState(stored, open, privacy);
  const { title, description, provider, eventType, expiresAt, saving: savingPromo } = draft ?? emptyPromo;

  const fc = news.codex_forecast;
  const clock = ticker(30_000);
  const now = useSyncExternalStore(clock.subscribe, () => news.upcoming_resets?.length ? clock.getSnapshot() : 0);
  const activeUpcomingResets = useMemo(() => resetBanners(news.upcoming_resets ?? [], now), [news.upcoming_resets, now]);

  const togglePromo = () => {
    if (addLocked || savingPromo) return;
    editor.update(draft ? 'cancel' : 'start');
    setOpen(!draft);
  };

  const handleSubmitPromo = async (e: FormEvent) => {
    e.preventDefault();
    if (!onAddPromo || !draft || editor.snapshot()?.saving) return;
    const payload = promoPayload(provider, title, description, eventType, expiresAt);
    if (!payload) return;
    editor.update('saving');
    let saved = false;
    try {
      saved = await onAddPromo(payload);
    } finally {
      editor.update(saved ? 'saved' : 'failed');
      if (saved && !editor.snapshot()) setOpen(false);
    }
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
              className="inline-flex items-center gap-0.5 font-mono-num text-[11px] text-[var(--ink-muted)] hover:text-[var(--ink)] hover:underline"
            >
              codex-reset.com<ExternalLink className="h-2.5 w-2.5" />
            </a>
          </div>
          <div className="flex items-center gap-1.5">
            <span className="font-mono-num text-[11px] text-[var(--ink-muted)]"><RelativeTime iso={news.fetched_at} lang={lang} /></span>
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
            {activeUpcomingResets.map(({ reset: ur, rolling }) => {
              const pMeta = providerMeta(ur.provider);
              const localWhen = ur.target_at ? formatShortDate(ur.target_at, lang, true) : null;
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
                      <ToneChip tone="danger">
                        {ur.target_at && <>{rolling ? t('진행 중', 'Rolling out') : <Countdown iso={ur.target_at} lang={lang} />} · </>}
                        {localWhen}
                      </ToneChip>
                    )}
                  </div>
                  <p className="mt-1 break-words text-[11px] font-medium text-[var(--ink)]">{ur.author}: “{ur.summary}”</p>
                  <p className="mt-0.5 text-[11px] text-[var(--ink-secondary)]">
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
                    <span className="font-mono-num text-[11px] font-semibold text-[var(--ink-muted)]">{o.label}</span>
                    <span className="te-readout text-xl">{o.pct !== null ? `${o.pct}%` : '—'}</span>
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
            <div className="flex flex-wrap items-center gap-x-2 font-mono-num text-[11px] text-[var(--ink-muted)]">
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

      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--border)] bg-[var(--surface-subtle)] px-3 py-2">
        <SegmentedControl<typeof tab> ariaLabel={t('소식 보기', 'News view')} value={tab} onChange={setTab}
          options={[
            { id: 'feed', label: txt.feedTitle },
            { id: 'watchlist', label: txt.watchlistTitle },
            { id: 'promos', label: promos.length > 0 ? `${txt.promoTitle} (${promos.length})` : txt.promoTitle },
          ]} />
        {tab === 'promos' && onAddPromo && (
          <button
            type="button" disabled={savingPromo || addLocked}
            onClick={togglePromo}
            className="te-key inline-flex cursor-pointer items-center gap-0.5 rounded-[5px] px-2 py-1 text-[11px] font-semibold disabled:cursor-default disabled:opacity-50"
          >
            {draft ? <><X className="h-3 w-3" /> {t('취소', 'Cancel')}</> : <><Plus className="h-3 w-3" /> {txt.add}</>}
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
                  <span className="shrink-0 font-mono-num text-[11px] text-[var(--ink-muted)]">{formatShortDate(item.published_at, lang)}</span>
                </div>
                <p className="mt-1 line-clamp-2 text-xs leading-relaxed text-[var(--ink-secondary)]">{item.text}</p>
              </Tag>
            );
          })}
        </div>
      )}

      {tab === 'watchlist' && (
        <div className="flex flex-wrap gap-1.5 p-3.5">
          {watchlist(lang).map(w => (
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
          {onAddPromo && addLocked && (
            <p role="status" className="mb-3 text-xs text-[var(--ink-secondary)]">
              {t('작성 중인 프로모션을 이어서 편집하려면 프라이버시 모드를 꺼 주세요.', 'Turn off privacy mode to continue editing your promo.')}
            </p>
          )}
          {draft && onAddPromo && (
            <form onSubmit={handleSubmitPromo} className="te-well mb-3 space-y-2 p-3">
              <div className="grid grid-cols-2 gap-2">
                <select value={provider} onChange={e => editor.update({ provider: e.target.value }, privacy)} className={inputCls}>
                  <option value="all">{txt.all}</option>
                  <option value="codex">OpenAI Codex</option>
                  <option value="antigravity">Antigravity</option>
                  <option value="claude">Claude</option>
                </select>
                <select value={eventType} onChange={e => editor.update({ eventType: e.target.value }, privacy)} className={inputCls}>
                  <option value="free_reset">{t('무료 리셋', 'Free Reset')}</option>
                  <option value="double_quota">{t('2배 프로모션', '2x Promo')}</option>
                  <option value="off_peak">{t('비혼잡 시간대', 'Off-Peak')}</option>
                  <option value="policy_change">{t('정책 변경', 'Policy')}</option>
                </select>
              </div>
              <input
                type="text" required placeholder={t('예: Claude 주말 2x 프로모션', 'Claude 2x Weekend Promo')}
                value={title} onChange={e => editor.update({ title: e.target.value }, privacy)} className={`w-full ${inputCls}`}
              />
              <input
                type="text" placeholder={t('메모 (선택)', 'Note (optional)')}
                value={description} onChange={e => editor.update({ description: e.target.value }, privacy)} className={`w-full ${inputCls}`}
              />
              <div className="flex items-center gap-2">
                <input type="datetime-local" value={expiresAt} onChange={e => editor.update({ expiresAt: e.target.value }, privacy)} className={`flex-1 text-[11px] ${inputCls}`} />
                <button type="submit" disabled={savingPromo} className="te-key-primary cursor-pointer rounded-[6px] px-3 py-1.5 text-xs font-semibold disabled:opacity-50">
                  {savingPromo ? t('저장 중...', 'Saving...') : t('저장', 'Save')}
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
                  <div className="min-w-0 wrap-anywhere">
                    <div className="text-xs font-semibold">{promoText(p.title)}</div>
                    <div className="mt-0.5 text-[11px] text-[var(--ink-secondary)]">{promoText(p.description)}</div>
                    {p.expires_at && <div className="mt-0.5 font-mono-num text-[11px] text-[var(--ink-muted)]">{formatShortDate(p.expires_at, lang, true)}</div>}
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
