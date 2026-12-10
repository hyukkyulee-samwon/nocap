import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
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

interface Props {
  open: boolean;
  onClose: () => void;
  onToast?: (msg: string) => void;
  lang: Lang;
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

export default function RecapModal({ open, onClose, onToast, lang }: Props) {
  const ko = lang === 'ko';
  const [range, setRange] = useState<RecapRange>('year');
  const [data, setData] = useState<RecapResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [includeQuote, setIncludeQuote] = useState(true);
  const [includeMoney, setIncludeMoney] = useState(true);
  const [showJson, setShowJson] = useState(false);
  const [copied, setCopied] = useState(false);
  const [savingText, setSavingText] = useState<string | null>(null);
  const [iframeReady, setIframeReady] = useState(false);
  const iframeRef = useRef<HTMLIFrameElement | null>(null);

  const loadRecap = useCallback(async (targetRange: RecapRange) => {
    setLoading(true);
    setError(null);
    try {
      const res = await api.getRecap(targetRange);
      setData(res);
    } catch (e) {
      setError(e instanceof Error ? e.message : ko ? '결산 집계 실패' : 'Failed to build recap');
    } finally {
      setLoading(false);
    }
  }, [ko]);

  useEffect(() => {
    if (!open) return;
    loadRecap(range);
  }, [open, range, loadRecap]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, onClose]);

  const effectivePayload: RecapPayload | null = useMemo(() => {
    if (!data) return null;
    const next: RecapPayload = { ...data.payload };
    if (!includeQuote) {
      delete next.quote;
    }
    if (!includeMoney) {
      delete next.sub_usd;
      delete next.api_usd;
    }
    return next;
  }, [data, includeQuote, includeMoney]);

  const encoded = useMemo(
    () => (effectivePayload ? encodeBase64Url(effectivePayload) : ''),
    [effectivePayload],
  );

  const shareBase = data?.meta.default_share_base_url || 'https://hyukkyulee-samwon.github.io/nocap/recap/';
  const shareUrl = encoded ? `${shareBase}#d=${encoded}` : '';
  const localUrl = encoded ? `/recap#d=${encoded}` : '/recap';

  const pushToIframe = useCallback(() => {
    if (!effectivePayload || !iframeRef.current?.contentWindow) return;
    iframeRef.current.contentWindow.postMessage(
      { type: 'nocap-recap-update', payload: effectivePayload },
      window.location.origin,
    );
  }, [effectivePayload]);

  useEffect(() => {
    if (open && iframeReady && effectivePayload) {
      pushToIframe();
    }
  }, [open, iframeReady, effectivePayload, pushToIframe]);

  const handleCopyShareLink = useCallback(async () => {
    if (!shareUrl) return;
    try {
      await navigator.clipboard.writeText(shareUrl);
      setCopied(true);
      setTimeout(() => setCopied(false), 2000);
      onToast?.(
        ko
          ? 'GitHub Pages 공유 링크를 복사했어요 (숫자 통계만 포함 · 서버 전송 없음)'
          : 'Copied GitHub Pages share link (aggregate stats only)',
      );
    } catch {
      onToast?.(ko ? '클립보드 복사에 실패했습니다' : 'Failed to copy link');
    }
  }, [shareUrl, onToast, ko]);

  const handleRequestCapture = useCallback(() => {
    if (!iframeRef.current?.contentWindow || savingText) return;
    setSavingText(ko ? '1080×1920 카드 렌더링 중…' : 'Rendering 1080×1920 cards…');
    iframeRef.current.contentWindow.postMessage(
      { type: 'nocap-recap-capture' },
      window.location.origin,
    );
  }, [ko, savingText]);

  useEffect(() => {
    if (!open) return;
    const onMsg = async (e: MessageEvent) => {
      if (e.origin !== window.location.origin || !e.data || typeof e.data !== 'object') return;
      if (e.data.type === 'nocap-recap-request-copy') {
        handleCopyShareLink();
      } else if (e.data.type === 'nocap-recap-request-save') {
        handleRequestCapture();
      } else if (e.data.type === 'nocap-recap-captured') {
        if (e.data.error || !Array.isArray(e.data.images) || e.data.images.length === 0) {
          setSavingText(null);
          onToast?.(ko ? 'PNG 이미지 생성에 실패했습니다' : 'Failed to render PNG cards');
          return;
        }
        const images: { name: string; data_url: string }[] = e.data.images;
        const today = new Date().toISOString().slice(0, 10);
        const folder = `nocap-recap-${today}`;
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
  }, [open, handleCopyShareLink, handleRequestCapture, onToast, ko]);

  const stepCard = (delta: number) => {
    iframeRef.current?.contentWindow?.postMessage(
      { type: 'nocap-recap-nav', delta },
      window.location.origin,
    );
  };

  if (!open) return null;

  const scan = data?.meta.files_scanned;
  const payload = effectivePayload;

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center p-3 sm:p-5"
      style={{ backgroundColor: 'rgba(10, 9, 9, 0.82)', backdropFilter: 'blur(10px)' }}
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        className="relative flex max-h-[95vh] w-full max-w-[1040px] flex-col overflow-hidden rounded-2xl border shadow-2xl lg:flex-row"
        style={{
          backgroundColor: 'var(--surface)',
          borderColor: 'var(--border)',
          color: 'var(--ink)',
        }}
      >
        {/* Left: Interactive 9:16 Stage */}
        <div
          className="relative flex flex-1 items-center justify-center px-4 py-4 sm:py-5"
          style={{
            background:
              'radial-gradient(circle at 50% 35%, rgba(255,122,46,0.14), rgba(14,12,11,0.96) 72%)',
            minHeight: '520px',
          }}
        >
          <button
            type="button"
            onClick={() => stepCard(-1)}
            aria-label={ko ? '이전 카드' : 'Previous card'}
            className="hidden sm:flex h-10 w-10 shrink-0 items-center justify-center rounded-full border border-white/15 bg-black/45 text-white/85 transition hover:bg-white/15 cursor-pointer mr-3"
          >
            <ChevronLeft className="h-5 w-5" />
          </button>

          <div className="relative flex h-[min(78vh,740px)] aspect-[9/16] max-w-full items-center justify-center">
            {loading && !data && (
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
              onLoad={() => {
                setIframeReady(true);
                pushToIframe();
              }}
              className="h-full w-full border-0 bg-transparent"
              style={{ opacity: data ? 1 : 0, transition: 'opacity 200ms ease' }}
            />
          </div>

          <button
            type="button"
            onClick={() => stepCard(1)}
            aria-label={ko ? '다음 카드' : 'Next card'}
            className="hidden sm:flex h-10 w-10 shrink-0 items-center justify-center rounded-full border border-white/15 bg-black/45 text-white/85 transition hover:bg-white/15 cursor-pointer ml-3"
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
              className="rounded-lg border p-1.5 text-[var(--ink-muted)] transition hover:opacity-80 cursor-pointer"
              style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
            >
              <X className="h-4 w-4" />
            </button>
          </div>

          {/* Period Selector */}
          <div>
            <div className="mb-1.5 text-[11px] font-semibold text-[var(--ink-secondary)]">
              {ko ? '집계 기간' : 'Period'}
            </div>
            <div
              className="grid grid-cols-4 gap-1 rounded-xl border p-1"
              style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
            >
              {RANGES.map((r) => {
                const active = range === r.id;
                return (
                  <button
                    key={r.id}
                    type="button"
                    onClick={() => setRange(r.id)}
                    className="rounded-lg px-2 py-1.5 text-[11px] font-semibold transition cursor-pointer"
                    style={
                      active
                        ? {
                            backgroundColor: 'var(--surface)',
                            color: 'var(--ink)',
                            boxShadow: '0 1px 2px rgba(0,0,0,0.08)',
                          }
                        : { color: 'var(--ink-muted)' }
                    }
                  >
                    {ko ? r.ko : r.en}
                  </button>
                );
              })}
            </div>
          </div>

          {/* Local Scan Breakdown */}
          {scan && payload && (
            <div
              className="rounded-xl border p-3 text-[11px]"
              style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
            >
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
                  {scan.codex_archived > 0 ? ` (+아카이브 ${scan.codex_archived})` : ''}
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
            className="rounded-xl border p-3 text-xs"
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
              {ko
                ? '이메일·계정명·파일 경로·API 키·대화 원문은 절대 포함되지 않습니다. 공유 링크의 #d= 뒤 숫자 통계는 서버에 저장되지 않고 브라우저에서만 열립니다.'
                : 'No emails, paths, API keys, or transcripts are ever included. #d= hash data stays client-side with zero backend storage.'}
            </p>

            <div className="mt-2.5 flex flex-col gap-1.5 text-[11.5px]">
              <label className="flex items-center justify-between gap-2 cursor-pointer">
                <span>{ko ? '대표 인용구 포함' : 'Include quote'}</span>
                <input
                  type="checkbox"
                  checked={includeQuote}
                  onChange={(e) => setIncludeQuote(e.target.checked)}
                  className="accent-[#ff7a2e] cursor-pointer"
                />
              </label>
              <label className="flex items-center justify-between gap-2 cursor-pointer">
                <span>{ko ? '구독료·API 환산($) 포함' : 'Include USD estimate'}</span>
                <input
                  type="checkbox"
                  checked={includeMoney}
                  onChange={(e) => setIncludeMoney(e.target.checked)}
                  className="accent-[#ff7a2e] cursor-pointer"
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
                    {ko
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
                    {JSON.stringify(effectivePayload, null, 2)}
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
              className="inline-flex w-full items-center justify-center gap-2 rounded-xl px-4 py-2.5 text-xs font-bold text-white transition hover:opacity-90 disabled:opacity-50 cursor-pointer"
              style={{ background: 'linear-gradient(135deg, #ff7a2e, #e05a2b)' }}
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
              disabled={!data || !!savingText}
              onClick={handleRequestCapture}
              className="inline-flex w-full items-center justify-center gap-2 rounded-xl border px-4 py-2.5 text-xs font-semibold transition hover:opacity-85 disabled:opacity-50 cursor-pointer"
              style={{
                backgroundColor: 'var(--surface-subtle)',
                borderColor: 'var(--border)',
                color: 'var(--ink)',
              }}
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
              href={localUrl}
              target="_blank"
              rel="noreferrer"
              className="inline-flex w-full items-center justify-center gap-1.5 rounded-xl border px-3 py-2 text-[11.5px] font-medium text-[var(--ink-secondary)] transition hover:opacity-85"
              style={{ borderColor: 'var(--border)' }}
            >
              <ExternalLink className="h-3.5 w-3.5" />
              <span>{ko ? '브라우저 새 탭에서 크게 보기' : 'Open Fullscreen in Browser'}</span>
            </a>
          </div>
        </aside>
      </div>
    </div>
  );
}
