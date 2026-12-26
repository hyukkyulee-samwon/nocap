import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  Check,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  ChevronUp,
  Copy,
  Download,
  ExternalLink,
  Loader2,
  ShieldCheck,
  Sparkles,
  X,
} from 'lucide-react';
import { api } from '../api';
import type { Lang } from '../i18n';
import type { RecapPayload, RecapRange, RecapResponse } from '../types';
import { formatTokens } from '../utils';
import { focusDialog, tr, trapTab, useEscape } from './modalShared';

interface Props {
  open: boolean;
  onClose: () => void;
  onToast?: (msg: string) => void;
  lang: Lang;
  privacy: boolean;
}

const RANGES: { id: RecapRange; ko: string; en: string }[] = [
  { id: 'year', ko: '올해', en: 'This Year' },
  { id: '30d', ko: '30일', en: '30d' },
  { id: '90d', ko: '90일', en: '90d' },
  { id: 'all', ko: '전체', en: 'All Time' },
];

function encodeBase64Url(obj: unknown): string {
  const bytes = new TextEncoder().encode(JSON.stringify(obj));
  let bin = '';
  for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
  return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

export function currentRecap(response: RecapResponse | null, range: RecapRange, loading: boolean) {
  return !loading && response?.payload.range === range ? response : null;
}

export function recapSaveFolder(range: RecapRange, now: Date) {
  const pad = (n: number) => String(n).padStart(2, '0');
  const date = [String(now.getFullYear()).padStart(4, '0'), pad(now.getMonth() + 1), pad(now.getDate())].join('-');
  const time = [now.getHours(), now.getMinutes(), now.getSeconds()].map(pad).join('');
  return `nocap-recap-${range}-${date}-${time}`;
}

export function sharedRecapPayload(payload: RecapPayload, includeQuote: boolean, includeMoney: boolean) {
  const next = { ...payload };
  if (!includeQuote) {
    delete next.quote;
    delete next.shortest;
  }
  if (!includeMoney) {
    delete next.sub_usd;
    delete next.api_usd;
  }
  return next;
}

export function recapPreview(payload: RecapPayload, privacy: boolean) {
  if (!privacy) return payload;
  const masked = sharedRecapPayload(payload, false, true);
  masked.words = [];
  masked.anger_words = [];
  delete masked.say;
  return masked;
}

// Focus starts in the dialog. Once a card is clicked the frame handles its own keys.
export function recapKeyDown(e: React.KeyboardEvent<HTMLElement>, step?: (delta: number) => void) {
  trapTab(e);
  if (!step || e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || e.shiftKey) return;
  if (e.key !== 'ArrowRight' && e.key !== 'ArrowLeft') return;
  e.preventDefault();
  step(e.key === 'ArrowRight' ? 1 : -1);
}

export default function RecapModal({ open, onClose, onToast, lang, privacy }: Props) {
  const ko = lang === 'ko';
  const [range, setRange] = useState<RecapRange>('year');
  const [response, setResponse] = useState<RecapResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const data = currentRecap(response, range, loading);
  const [error, setError] = useState<string | null>(null);
  const [includeQuote, setIncludeQuote] = useState(true);
  const [includeMoney, setIncludeMoney] = useState(true);
  const [showJson, setShowJson] = useState(false);
  const [copied, setCopied] = useState(false);
  const [savingText, setSavingText] = useState<string | null>(null);
  const [iframeReady, setIframeReady] = useState(false);
  const dialogRef = useRef<HTMLDivElement>(null);
  const iframeRef = useRef<HTMLIFrameElement | null>(null);
  const shareLinkRef = useRef<HTMLAnchorElement>(null);
  const bgPressed = useRef(false);
  const latestLoad = useRef(0);

  const loadRecap = useCallback(async (targetRange: RecapRange) => {
    const t = tr(ko);
    const seq = ++latestLoad.current; // a slow "all time" scan must not replace the range picked after it
    setLoading(true);
    setResponse(null);
    setCopied(false);
    setError(null);
    try {
      const res = await api.getRecap(targetRange);
      if (seq !== latestLoad.current) return;
      if (res.payload.range === targetRange) setResponse(res);
      else setError(t('선택한 기간의 결산을 불러오지 못했습니다.', 'Could not load the selected period.'));
    } catch (e) {
      if (seq === latestLoad.current) setError(e instanceof Error ? e.message : t('결산 집계 실패', 'Failed to build recap'));
    } finally {
      if (seq === latestLoad.current) setLoading(false);
    }
  }, [ko]);

  useEffect(() => {
    if (!open) return;
    void loadRecap(range);
    return () => { ++latestLoad.current; };
  }, [open, range, loadRecap]);

  useLayoutEffect(() => {
    if (open && dialogRef.current) return focusDialog(dialogRef.current);
  }, [open]);

  useEscape(open, onClose);
  // A click on a card moves the focus into the same-origin preview frame, whose key presses never reach this window.
  useEffect(() => {
    const frame = open && iframeReady ? iframeRef.current?.contentWindow : null;
    if (!frame) return;
    const onKey = (e: KeyboardEvent) => { if (e.key === 'Escape' && !e.defaultPrevented) onClose(); };
    frame.addEventListener('keydown', onKey);
    return () => frame.removeEventListener('keydown', onKey);
  }, [open, iframeReady, onClose]);

  const effectivePayload = useMemo(
    () => data ? sharedRecapPayload(data.payload, includeQuote, includeMoney) : null,
    [data, includeQuote, includeMoney],
  );

  const preview = useMemo(
    () => effectivePayload ? recapPreview(effectivePayload, privacy) : null,
    [effectivePayload, privacy],
  );

  const encoded = useMemo(
    () => (effectivePayload ? encodeBase64Url(effectivePayload) : ''),
    [effectivePayload],
  );

  const shareBase = data?.meta.default_share_base_url || 'https://hyukkyulee-samwon.github.io/nocap/recap/';
  const shareUrl = encoded ? `${shareBase}#d=${encoded}` : '';

  const pushToIframe = useCallback(() => {
    if (!preview || !iframeRef.current?.contentWindow) return;
    iframeRef.current.contentWindow.postMessage(
      { type: 'nocap-recap-update', payload: preview, shareIncludesMessages: !!(effectivePayload?.quote || effectivePayload?.shortest) },
      window.location.origin,
    );
  }, [preview, effectivePayload]);

  useLayoutEffect(() => {
    if (open && iframeReady && preview) {
      pushToIframe();
    }
  }, [open, iframeReady, preview, pushToIframe]);

  const handleCopyShareLink = useCallback(async () => {
    if (!shareUrl) return;
    const seq = latestLoad.current;
    try {
      await navigator.clipboard.writeText(shareUrl);
      if (seq !== latestLoad.current) return;
      setCopied(true);
      setTimeout(() => { if (seq === latestLoad.current) setCopied(false); }, 2000);
      const t = tr(ko);
      onToast?.(includeQuote
        ? t('공유 링크를 복사했어요 (통계 · 자주 쓴 단어 · 인용구 포함)', 'Copied share link (statistics, frequent words, quotes)')
        : t('공유 링크를 복사했어요 (통계 · 자주 쓴 단어 포함)', 'Copied share link (statistics, frequent words)'));
    } catch {
      onToast?.(ko ? '클립보드 복사에 실패했습니다' : 'Failed to copy link');
    }
  }, [shareUrl, includeQuote, onToast, ko]);

  const cardsReady = !!data && iframeReady && !savingText;
  const handleRequestCapture = useCallback(() => {
    if (!cardsReady || !iframeRef.current?.contentWindow) return;
    setSavingText(ko ? '1080×1920 카드 렌더링 중…' : 'Rendering 1080×1920 cards…');
    iframeRef.current.contentWindow.postMessage(
      { type: 'nocap-recap-capture' },
      window.location.origin,
    );
  }, [ko, cardsReady]);

  useLayoutEffect(() => {
    if (!open) return;
    const onMsg = async (e: MessageEvent) => {
      if (e.source !== iframeRef.current?.contentWindow || e.origin !== window.location.origin || !e.data || typeof e.data !== 'object') return;
      if (e.data.type === 'nocap-recap-request-copy') {
        handleCopyShareLink();
      } else if (e.data.type === 'nocap-recap-request-open') {
        shareLinkRef.current?.click();
      } else if (e.data.type === 'nocap-recap-request-save') {
        handleRequestCapture();
      } else if (e.data.type === 'nocap-recap-captured') {
        if (e.data.error || !Array.isArray(e.data.images) || e.data.images.length === 0) {
          setSavingText(null);
          onToast?.(ko ? 'PNG 이미지 생성에 실패했습니다' : 'Failed to render PNG cards');
          return;
        }
        const images: { name: string; data_url: string }[] = e.data.images;
        const folder = recapSaveFolder(range, new Date());
        try {
          for (let i = 0; i < images.length; i++) {
            setSavingText(
              ko
                ? `Downloads 저장 중… (${i + 1}/${images.length})`
                : `Saving to Downloads… (${i + 1}/${images.length})`,
            );
            await api.saveRecapImages({
              folder,
              reveal: i === images.length - 1,
              images: [images[i]],
            });
          }
          onToast?.(
            ko
              ? `Downloads/${folder}에 9:16 카드 ${images.length}장 저장 완료`
              : `Saved ${images.length} cards to Downloads/${folder}`,
          );
        } catch (err) {
          onToast?.(
            err instanceof Error
              ? err.message
              : ko
                ? '이미지 저장에 실패했습니다'
                : 'Failed to save images',
          );
        } finally {
          setSavingText(null);
        }
      }
    };
    window.addEventListener('message', onMsg);
    return () => window.removeEventListener('message', onMsg);
  }, [open, range, handleCopyShareLink, handleRequestCapture, onToast, ko]);

  const stepCard = (delta: number) => {
    iframeRef.current?.contentWindow?.postMessage(
      { type: 'nocap-recap-nav', delta },
      window.location.origin,
    );
  };

  if (!open) return null;

  const t = tr(ko);
  const scan = data?.meta.files_scanned;
  const payload = effectivePayload;

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center p-3 sm:p-5"
      style={{ backgroundColor: 'rgba(10, 9, 9, 0.82)', backdropFilter: 'blur(10px)' }}
      onMouseDown={(e) => { bgPressed.current = e.target === e.currentTarget; }}
      onClick={(e) => {
        if (bgPressed.current && e.target === e.currentTarget) onClose();
        bgPressed.current = false;
      }}
    >
      <div
        ref={dialogRef}
        tabIndex={-1}
        onKeyDown={e => recapKeyDown(e, cardsReady ? stepCard : undefined)}
        role="dialog"
        aria-modal="true"
        aria-label={ko ? '나의 AI 통합 결산' : 'Unified Local AI Recap'}
        className="relative flex max-h-[92vh] w-full max-w-[1040px] flex-col overflow-y-auto rounded-[10px] border shadow-2xl outline-none lg:flex-row lg:overflow-hidden"
        style={{
          backgroundColor: 'var(--surface)',
          borderColor: 'var(--border-strong)',
          color: 'var(--ink)',
        }}
      >
        {/* Left: Interactive 9:16 Stage */}
        <div
          className="relative flex flex-1 items-center justify-center px-4 py-4 sm:py-5 min-h-[380px] lg:min-h-[520px]"
          style={{
            background:
              'radial-gradient(circle at 50% 35%, rgba(255,122,46,0.14), rgba(14,12,11,0.96) 72%)',
          }}
        >
          <button
            type="button"
            disabled={!!savingText}
            onClick={() => stepCard(-1)}
            aria-label={ko ? '이전 카드' : 'Previous card'}
            className="hidden sm:flex h-10 w-10 shrink-0 items-center justify-center rounded-full border border-white/15 bg-black/45 text-white/85 transition enabled:hover:bg-white/15 cursor-pointer disabled:cursor-not-allowed disabled:opacity-50 mr-3"
          >
            <ChevronLeft className="h-5 w-5" />
          </button>

          <div className="relative flex h-[min(78vh,740px)] aspect-[9/16] max-w-full items-center justify-center">
            {loading && (
              <div className="flex flex-col items-center gap-3 text-center text-white/85 px-6">
                <Loader2 className="h-7 w-7 animate-spin text-[#ff7a2e]" />
                <p className="text-sm font-semibold">
                  {ko
                    ? '이 컴퓨터의 Claude · Codex · Antigravity 로그 집계 중…'
                    : 'Scanning all local AI logs on this machine…'}
                </p>
                <p className="text-xs text-white/55">
                  {ko ? '압축된 과거 아카이브(.jsonl.zst) 포함' : 'Including compressed archives (.jsonl.zst)'}
                </p>
              </div>
            )}

            {error && !loading && (
              <div className="rounded-xl border border-red-500/30 bg-red-950/50 p-4 text-center text-xs text-red-200">
                {error}
              </div>
            )}

            <iframe
              ref={iframeRef}
              title="nocap AI Recap"
              src="/recap?embed=1"
              onLoad={() => { setIframeReady(true); pushToIframe(); }}
              className="absolute inset-0 h-full w-full border-0 bg-transparent"
              style={{ visibility: data && iframeReady ? 'visible' : 'hidden' }}
            />
          </div>

          <button
            type="button"
            disabled={!!savingText}
            onClick={() => stepCard(1)}
            aria-label={ko ? '다음 카드' : 'Next card'}
            className="hidden sm:flex h-10 w-10 shrink-0 items-center justify-center rounded-full border border-white/15 bg-black/45 text-white/85 transition enabled:hover:bg-white/15 cursor-pointer disabled:cursor-not-allowed disabled:opacity-50 ml-3"
          >
            <ChevronRight className="h-5 w-5" />
          </button>
        </div>

        {/* Right: Controls, Local Scan Summary & Privacy Inspector */}
        <aside
          className="flex w-full flex-col gap-4 overflow-y-auto border-t p-4 sm:p-5 lg:w-[360px] lg:border-t-0 lg:border-l"
          style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface)' }}
        >
          <div className="flex items-start justify-between gap-2">
            <div>
              <div className="inline-flex items-center gap-1.5 text-sm font-bold tracking-tight">
                <Sparkles className="h-4 w-4 text-[#ff7a2e]" />
                <span>{ko ? '나의 AI 통합 결산' : 'Unified Local AI Recap'}</span>
              </div>
              <p className="mt-0.5 text-[11px] text-[var(--ink-muted)]">
                {ko
                  ? '이 컴퓨터의 로컬 기록만 전 계정 통합 합산'
                  : 'All local logs on this computer combined'}
              </p>
            </div>
            <button
              type="button"
              onClick={onClose}
              aria-label={ko ? '닫기' : 'Close'}
              className="te-key rounded-[6px] p-1.5 cursor-pointer"
            >
              <X className="h-4 w-4" />
            </button>
          </div>

          {/* Period Selector */}
          <div>
            <div className="te-label mb-1.5">
              {ko ? '집계 기간' : 'Period'}
            </div>
            <div className="te-well grid grid-cols-4 gap-1 rounded-[7px] p-1">
              {RANGES.map((r) => {
                const active = range === r.id;
                return (
                  <button
                    key={r.id}
                    type="button"
                    disabled={!!savingText}
                    onClick={() => { if (!active) { setLoading(true); setRange(r.id); } }}
                    className={active ? 'te-key-primary rounded-[5px] px-2 py-1.5 text-[11px] font-semibold cursor-pointer' : 'rounded-[5px] px-2 py-1.5 text-[11px] font-medium text-[var(--ink-muted)] transition-colors hover:text-[var(--ink)] cursor-pointer'}
                  >
                    {ko ? r.ko : r.en}
                  </button>
                );
              })}
            </div>
          </div>

          {/* Local Scan Breakdown */}
          {scan && payload && (
            <div className="te-well rounded-[8px] p-3 text-[11px]">
              <div className="flex items-center justify-between font-semibold">
                <span>
                  {ko
                    ? `로컬 파일 ${scan.total.toLocaleString()}개 통합 스캔`
                    : `${scan.total.toLocaleString()} local files scanned`}
                </span>
                <span className="font-mono-num text-[10px] text-[var(--ink-muted)]">
                  {data.meta.scan_ms}ms
                </span>
              </div>
              <div className="mt-1.5 flex flex-wrap gap-1.5 text-[10.5px] text-[var(--ink-secondary)]">
                <span>Claude {scan.claude}</span>
                <span>·</span>
                <span>
                  Codex {scan.codex}
                  {scan.codex_archived > 0 ? (ko ? ` (+아카이브 ${scan.codex_archived})` : ` (+${scan.codex_archived} archived)`) : ''}
                </span>
                <span>·</span>
                <span>Antigravity {scan.antigravity + scan.antigravity_cli}</span>
              </div>
              <div className="mt-2 grid grid-cols-3 gap-1.5 border-t pt-2 font-mono-num" style={{ borderColor: 'var(--border)' }}>
                <div>
                  <div className="text-[10px] text-[var(--ink-muted)]">{ko ? '통합 토큰' : 'Tokens'}</div>
                  <div className="font-bold">{formatTokens(payload.tokens)}</div>
                </div>
                <div>
                  <div className="text-[10px] text-[var(--ink-muted)]">{ko ? '메시지' : 'Messages'}</div>
                  <div className="font-bold">{payload.messages.toLocaleString()}</div>
                </div>
                <div>
                  <div className="text-[10px] text-[var(--ink-muted)]">{ko ? '대화' : 'Sessions'}</div>
                  <div className="font-bold">{payload.sessions.toLocaleString()}</div>
                </div>
              </div>
              {payload.from && (
                <p className="mt-2 border-t pt-2 text-[10px] leading-relaxed text-[var(--ink-muted)]" style={{ borderColor: 'var(--border)' }}>
                  {ko
                    ? `※ 참고: 각 AI 앱(Claude·Codex·Antigravity)은 오래된 로컬 기록을 주기적으로 자동 삭제하므로, 이 컴퓨터에 남아 있는 ${payload.from} 이후 로그와 nocap 아카이브 기준으로 집계됩니다.`
                    : `Note: AI apps periodically rotate older local transcripts, so totals reflect logs still present since ${payload.from} plus nocap's local archive.`}
                </p>
              )}
            </div>
          )}

          {/* Privacy & Security Controls */}
          <div
            className="rounded-[8px] border p-3 text-xs"
            style={{
              borderColor: 'var(--ok-border, var(--border))',
              backgroundColor: 'var(--ok-bg)',
            }}
          >
            <div className="flex items-center gap-1.5 font-bold" style={{ color: 'var(--ok-ink)' }}>
              <ShieldCheck className="h-4 w-4 shrink-0" />
              <span>{ko ? '공유 안전 & 프라이버시' : 'Zero-Server Privacy'}</span>
            </div>
            <p className="mt-1 text-[11px] leading-relaxed text-[var(--ink-secondary)]">
              {privacy ? t('미리보기와 저장한 카드에서 단어와 메시지를 숨깁니다. 공유 링크에는 자주 쓴 단어와 아래에서 선택한 내용이 담깁니다.', 'Previews and saved cards hide words and messages. Links still include frequent words and follow your sharing choices below.')
                : t('이메일·계정명·파일 경로·API 키는 포함되지 않습니다. 링크에는 통계와 자주 쓴 단어가 들어가고, 아래를 켜면 짧은 메시지 두 개가 함께 들어갑니다. #d= 뒤의 내용은 서버로 전송되지 않고 브라우저에서만 열립니다.',
                'No emails, account names, paths or API keys are included. The link holds statistics and frequent words, plus two short messages when the switch below is on. The part after #d= is never sent to a server.')}
            </p>

            <div className="mt-2.5 flex flex-col gap-1.5 text-[11.5px]">
              <label className="flex items-center justify-between gap-2 cursor-pointer has-disabled:cursor-not-allowed has-disabled:opacity-50">
                <span>{t('대표 인용구와 가장 짧은 메시지 포함', 'Include quote and shortest message')}</span>
                <input
                  type="checkbox"
                  disabled={!!savingText}
                  checked={includeQuote}
                  onChange={(e) => setIncludeQuote(e.target.checked)}
                  className="accent-[var(--signal)] cursor-pointer disabled:cursor-not-allowed"
                />
              </label>
              <label className="flex items-center justify-between gap-2 cursor-pointer has-disabled:cursor-not-allowed has-disabled:opacity-50">
                <span>{ko ? '구독료·API 환산($) 포함' : 'Include USD estimate'}</span>
                <input
                  type="checkbox"
                  disabled={!!savingText}
                  checked={includeMoney}
                  onChange={(e) => setIncludeMoney(e.target.checked)}
                  className="accent-[var(--signal)] cursor-pointer disabled:cursor-not-allowed"
                />
              </label>
            </div>

            {effectivePayload && (
              <div className="mt-2.5 border-t pt-2" style={{ borderColor: 'var(--border)' }}>
                <button
                  type="button"
                  onClick={() => setShowJson((v) => !v)}
                  className="flex w-full items-center justify-between text-[11px] font-semibold text-[var(--ink-secondary)] cursor-pointer"
                >
                  <span>
                    {privacy ? t('가려진 미리보기 확인', 'Inspect masked preview') : ko
                      ? `공유 링크 데이터 직접 확인 (${encoded.length}자)`
                      : `Inspect exact share payload (${encoded.length} chars)`}
                  </span>
                  {showJson ? <ChevronUp className="h-3.5 w-3.5" /> : <ChevronDown className="h-3.5 w-3.5" />}
                </button>
                {showJson && (
                  <pre
                    className="mt-2 max-h-40 overflow-auto rounded-lg p-2 font-mono text-[10px] leading-relaxed"
                    style={{
                      backgroundColor: 'var(--surface)',
                      color: 'var(--ink-secondary)',
                      border: '1px solid var(--border)',
                    }}
                  >
                    {JSON.stringify(preview, null, 2)}
                  </pre>
                )}
              </div>
            )}
          </div>

          {/* Action Buttons */}
          <div className="mt-auto flex flex-col gap-2">
            <button
              type="button"
              disabled={!shareUrl}
              onClick={handleCopyShareLink}
              className="te-key-signal inline-flex w-full items-center justify-center gap-2 rounded-[7px] px-4 py-2.5 text-xs font-bold disabled:opacity-50 cursor-pointer"
            >
              {copied ? <Check className="h-4 w-4" /> : <Copy className="h-4 w-4" />}
              <span>
                {copied
                  ? ko
                    ? '공유 링크 복사 완료!'
                    : 'Share link copied!'
                  : ko
                    ? 'GitHub Pages 공유 링크 복사'
                    : 'Copy GitHub Pages Share Link'}
              </span>
            </button>

            <button
              type="button"
              disabled={!cardsReady}
              onClick={handleRequestCapture}
              className="te-key inline-flex w-full items-center justify-center gap-2 rounded-[7px] px-4 py-2.5 text-xs font-semibold disabled:opacity-50 cursor-pointer"
            >
              {savingText ? (
                <Loader2 className="h-4 w-4 animate-spin" />
              ) : (
                <Download className="h-4 w-4" />
              )}
              <span>
                {savingText || (ko ? '9:16 PNG 카드 전부 저장 (Downloads)' : 'Save All 9:16 PNG Cards')}
              </span>
            </button>

            <a
              ref={shareLinkRef}
              href={shareUrl || shareBase}
              target="_blank"
              rel="noreferrer"
              className="te-key inline-flex w-full items-center justify-center gap-1.5 rounded-[7px] px-3 py-2 text-[11.5px] font-medium"
            >
              <ExternalLink className="h-3.5 w-3.5" />
              <span>{ko ? 'GitHub Pages 새 탭에서 열기 (바로 공유)' : 'Open Public Share Page in New Tab'}</span>
            </a>
          </div>
        </aside>
      </div>
    </div>
  );
}
