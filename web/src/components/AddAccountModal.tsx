import { useEffect, useRef, useState } from 'react';
import { CheckCircle2, Copy, ExternalLink, Loader2, X } from 'lucide-react';
import { api } from '../api';
import { isWeeklyOnlyManualPlan } from '../utils';
import type { Lang } from '../i18n';
import type { BankedResetCredit, InstalledBrowser, OAuthSessionView, ProviderKind } from '../types';

interface Props {
  open: boolean;
  browsers: InstalledBrowser[];
  lang: Lang;
  onClose: () => void;
  onSuccess: () => void;
}

const inputStyle = {
  backgroundColor: 'var(--surface)',
  borderColor: 'var(--border-strong)',
  color: 'var(--ink)',
};

export default function AddAccountModal({ open, browsers, lang, onClose, onSuccess }: Props) {
  const ko = lang === 'ko';
  const [tab, setTab] = useState<'oauth' | 'local' | 'manual'>('oauth');
  const [provider, setProvider] = useState<ProviderKind>('codex');
  const [label, setLabel] = useState('');
  const [session, setSession] = useState<OAuthSessionView | null>(null);
  const [manualCode, setManualCode] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [info, setInfo] = useState<string | null>(null);

  const [mProvider, setMProvider] = useState<ProviderKind>('antigravity');
  const [mLabel, setMLabel] = useState('');
  const [mEmail, setMEmail] = useState('');
  const [mPlan, setMPlan] = useState('');
  const [mNativeNote, setMNativeNote] = useState('');
  const [mSessionRem, setMSessionRem] = useState('100');
  const [mWeeklyRem, setMWeeklyRem] = useState('100');
  const [mWeeklyReset, setMWeeklyReset] = useState('');
  const [mRenewalDay, setMRenewalDay] = useState('');
  const [mCost, setMCost] = useState('');
  const [mCurrency, setMCurrency] = useState('USD');
  const [mBankedCount, setMBankedCount] = useState('0');
  const [mBankedExp, setMBankedExp] = useState('');

  const isWeeklyOnly = isWeeklyOnlyManualPlan(mProvider, mPlan);
  useEffect(() => {
    if (isWeeklyOnly) setMSessionRem('');
  }, [isWeeklyOnly]);

  const onSuccessRef = useRef(onSuccess);
  const onCloseRef = useRef(onClose);
  onSuccessRef.current = onSuccess;
  onCloseRef.current = onClose;

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onCloseRef.current();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open]);

  const sessionId = session?.id ?? null;
  const sessionStatus = session?.status ?? null;
  const sessionWorkflow = session?.workflow ?? null;

  useEffect(() => {
    if (!open || !sessionId || sessionStatus !== 'waiting' || sessionWorkflow !== 'browser_callback') {
      return;
    }
    let cancelled = false;
    let inFlight = false;
    let closeTimer: number | null = null;
    const timer = window.setInterval(async () => {
      if (cancelled || inFlight) return;
      inFlight = true;
      try {
        const latest = await api.pollOAuth(sessionId);
        if (cancelled) return;
        setSession(latest);
        if (latest.status === 'completed') {
          window.clearInterval(timer);
          onSuccessRef.current();
          closeTimer = window.setTimeout(() => {
            if (cancelled) return;
            setSession(null);
            onCloseRef.current();
          }, 800);
        } else if (latest.status === 'failed') {
          window.clearInterval(timer);
          setError(latest.error || (ko ? 'OAuth 로그인 실패' : 'OAuth sign-in failed'));
        }
      } catch {
        // ignore transient poll error
      } finally {
        inFlight = false;
      }
    }, 1500);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
      if (closeTimer !== null) window.clearTimeout(closeTimer);
    };
  }, [open, sessionId, sessionStatus, sessionWorkflow, ko]);

  if (!open) return null;

  const handleStartOAuth = async (target: string) => {
    setBusy(true);
    setError(null);
    setInfo(null);
    try {
      const s = await api.startOAuth(provider, label);
      setSession(s);
      if (target === 'copy') {
        await navigator.clipboard.writeText(s.auth_url);
        setInfo(
          ko
            ? '로그인 링크를 복사했습니다. 원하는 브라우저에 붙여넣어 로그인하세요.'
            : 'Sign-in URL copied. Paste it into any browser or profile to authenticate.',
        );
      } else {
        await api.openOAuthInBrowser(s.id, target);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : ko ? 'OAuth 시작 실패' : 'Failed to start OAuth');
    } finally {
      setBusy(false);
    }
  };

  const handleSubmitCode = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!session || !manualCode.trim()) return;
    setBusy(true);
    setError(null);
    try {
      await api.submitOAuthCode(session.id, manualCode.trim());
      setManualCode('');
      setSession(null);
      onSuccess();
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : ko ? '인증 코드 교환 실패' : 'Code exchange failed');
    } finally {
      setBusy(false);
    }
  };

  const handleDiscover = async (includeKeychain: boolean) => {
    setBusy(true);
    setError(null);
    setInfo(null);
    try {
      const res = await api.discoverLocal(includeKeychain, lang);
      setInfo(
        ko
          ? `로컬 스캔 완료: 신규 ${res.added}건 추가, 기존 ${res.updated}건 업데이트됨`
          : `Local scan complete: +${res.added} added, ${res.updated} updated`,
      );
      onSuccess();
    } catch (err) {
      setError(err instanceof Error ? err.message : ko ? '로컬 스캔 실패' : 'Local scan failed');
    } finally {
      setBusy(false);
    }
  };

  const handleCreateManual = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!mLabel.trim()) return;
    setBusy(true);
    setError(null);
    try {
      const safeIso = (raw: string): string | null => {
        if (!raw.trim()) return null;
        const d = new Date(raw);
        return Number.isNaN(d.getTime()) ? null : d.toISOString();
      };
      const safeFloat = (raw: string, min = 0): number | null => {
        if (!raw.trim()) return null;
        const n = parseFloat(raw);
        return Number.isFinite(n) ? Math.max(min, n) : null;
      };
      const parsedRenewalDay = mRenewalDay.trim() ? parseInt(mRenewalDay, 10) : NaN;
      const count = Math.max(0, Math.min(20, parseInt(mBankedCount || '0', 10) || 0));
      const banked: BankedResetCredit[] = Array.from({ length: count }).map((_, i) => ({
        id: `manual-br-${Date.now()}-${i}`,
        label: `Banked Reset #${i + 1}`,
        expires_at: safeIso(mBankedExp),
        source: 'manual',
      }));

      await api.createManualAccount({
        provider: mProvider,
        label: mLabel.trim(),
        email: mEmail.trim() || undefined,
        plan: mPlan.trim() || undefined,
        native_app_note: mNativeNote.trim() || undefined,
        billing: {
          renewal_day: Number.isFinite(parsedRenewalDay)
            ? Math.max(1, Math.min(31, parsedRenewalDay))
            : null,
          next_renewal_date: null,
          monthly_cost: safeFloat(mCost, 0),
          currency: mCurrency,
          plan_name: mPlan.trim() || null,
          auto_renew: true,
        },
        session_remaining: isWeeklyOnly ? null : safeFloat(mSessionRem, 0),
        weekly_remaining: safeFloat(mWeeklyRem, 0),
        weekly_resets_at: safeIso(mWeeklyReset),
        manual_banked_resets: banked,
      });
      onSuccess();
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : ko ? '계정 생성 실패' : 'Failed to add account');
    } finally {
      setBusy(false);
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/45 p-4 backdrop-blur-[2px]"
      onClick={onClose}
    >
      <div
        role="dialog"
        aria-modal="true"
        className="max-h-[90vh] w-full max-w-lg overflow-y-auto rounded-2xl border p-5 shadow-xl"
        style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center justify-between">
          <h2 className="text-base font-semibold">{ko ? '계정 추가' : 'Add Account'}</h2>
          <button
            onClick={onClose}
            className="rounded-md p-1 transition hover:opacity-70 cursor-pointer"
            style={{ color: 'var(--ink-muted)' }}
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Segmented tabs */}
        <div
          className="mt-4 grid grid-cols-3 gap-1 rounded-lg p-1"
          style={{ backgroundColor: 'var(--surface-subtle)' }}
        >
          {[
            { id: 'oauth', label: ko ? 'OAuth 멀티로그인' : 'Multi-Account OAuth' },
            { id: 'local', label: ko ? '로컬 감지' : 'Local Discovery' },
            { id: 'manual', label: ko ? '수동 등록' : 'Manual' },
          ].map((t) => (
            <button
              key={t.id}
              onClick={() => {
                setTab(t.id as 'oauth' | 'local' | 'manual');
                setError(null);
                setInfo(null);
              }}
              className="rounded-md py-1.5 text-xs font-medium transition cursor-pointer"
              style={
                tab === t.id
                  ? {
                      backgroundColor: 'var(--surface)',
                      color: 'var(--ink)',
                      boxShadow: '0 1px 2px rgba(0,0,0,0.06)',
                    }
                  : { color: 'var(--ink-secondary)' }
              }
            >
              {t.label}
            </button>
          ))}
        </div>

        {error && (
          <div
            className="mt-3 rounded-lg border px-3 py-2 text-xs"
            style={{
              borderColor: 'var(--danger-border)',
              backgroundColor: 'var(--danger-bg)',
              color: 'var(--danger-ink)',
            }}
          >
            {error}
          </div>
        )}
        {info && (
          <div
            className="mt-3 rounded-lg border px-3 py-2 text-xs"
            style={{
              borderColor: 'var(--border)',
              backgroundColor: 'var(--ok-bg)',
              color: 'var(--ok-ink)',
            }}
          >
            {info}
          </div>
        )}

        {tab === 'oauth' && (
          <div className="mt-4 space-y-4">
            <p className="text-xs leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
              {ko
                ? '기존 네이티브 앱 로그인을 덮어쓰지 않고 같은 서비스의 계정을 여러 개 연결합니다.'
                : 'Connect multiple accounts from the same provider without touching your native CLI or desktop sessions.'}
            </p>

            <div className="grid grid-cols-3 gap-2">
              {(
                [
                  { id: 'codex', name: 'OpenAI Codex', sub: ko ? '쿼터 + 리셋권' : 'Quotas + Resets', dot: '#10b981' },
                  { id: 'antigravity', name: 'Antigravity', sub: 'Google OAuth', dot: '#2563eb' },
                  { id: 'claude', name: 'Claude', sub: ko ? 'OAuth 자동 연결' : 'Auto OAuth', dot: '#d97706' },
                ] as const
              ).map((p) => (
                <button
                  key={p.id}
                  onClick={() => {
                    setProvider(p.id);
                    setSession(null);
                    setError(null);
                  }}
                  className="rounded-lg border p-3 text-left transition cursor-pointer"
                  style={{
                    borderColor: provider === p.id ? 'var(--ink)' : 'var(--border)',
                    backgroundColor: provider === p.id ? 'var(--surface-subtle)' : 'var(--surface)',
                  }}
                >
                  <div className="flex items-center gap-1.5 text-xs font-semibold">
                    <span className="h-2 w-2 rounded-full" style={{ backgroundColor: p.dot }} />
                    {p.name}
                  </div>
                  <div className="mt-0.5 text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                    {p.sub}
                  </div>
                </button>
              ))}
            </div>

            <div>
              <label className="text-xs font-medium" style={{ color: 'var(--ink-secondary)' }}>
                {ko ? '계정 별칭 (선택)' : 'Account Label (optional)'}
              </label>
              <input
                type="text"
                placeholder={ko ? '비워두면 이메일로 표시됩니다' : 'e.g. Codex Pro #2 (defaults to email)'}
                value={label}
                onChange={(e) => setLabel(e.target.value)}
                className="mt-1 w-full rounded-lg border px-3 py-2 text-xs"
                style={inputStyle}
              />
            </div>

            {!session ? (
              <div className="space-y-2">
                {(() => {
                  const installed = browsers.filter((b) => b.installed);
                  const quickBrowsers =
                    installed.length > 0
                      ? installed.slice(0, 4)
                      : [
                          { id: 'firefox', name: 'Firefox', installed: true },
                          { id: 'chrome', name: 'Google Chrome', installed: true },
                        ];
                  return (
                    <div className="grid grid-cols-2 gap-2">
                      {quickBrowsers.map((b, idx) => (
                        <button
                          key={b.id}
                          onClick={() => handleStartOAuth(b.id)}
                          disabled={busy}
                          className={`inline-flex items-center justify-center gap-1.5 rounded-lg py-2.5 text-xs font-semibold transition cursor-pointer disabled:opacity-50 ${idx === 0 ? '' : 'border'}`}
                          style={
                            idx === 0
                              ? {
                                  backgroundColor: 'var(--btn-primary-bg)',
                                  color: 'var(--btn-primary-ink)',
                                }
                              : {
                                  backgroundColor: 'var(--surface)',
                                  borderColor: 'var(--border-strong)',
                                  color: 'var(--ink)',
                                }
                          }
                        >
                          {busy ? (
                            <Loader2 className="h-3.5 w-3.5 animate-spin" />
                          ) : (
                            <ExternalLink className="h-3.5 w-3.5" />
                          )}
                          {ko ? `${b.name}에서 열기` : `Open in ${b.name}`}
                        </button>
                      ))}
                    </div>
                  );
                })()}
                <div className="grid grid-cols-2 gap-2">
                  <button
                    onClick={() => handleStartOAuth('default')}
                    disabled={busy}
                    className="inline-flex items-center justify-center gap-1.5 rounded-lg border py-2 text-xs font-medium transition cursor-pointer disabled:opacity-50"
                    style={{
                      borderColor: 'var(--border)',
                      color: 'var(--ink-secondary)',
                    }}
                  >
                    {ko ? '기본 브라우저로 열기' : 'Open Default Browser'}
                  </button>
                  <button
                    onClick={() => handleStartOAuth('copy')}
                    disabled={busy}
                    className="inline-flex items-center justify-center gap-1.5 rounded-lg border py-2 text-xs font-medium transition cursor-pointer disabled:opacity-50"
                    style={{
                      borderColor: 'var(--border)',
                      color: 'var(--ink-secondary)',
                    }}
                  >
                    <Copy className="h-3.5 w-3.5" />
                    {ko ? '로그인 링크만 복사' : 'Copy Sign-in URL'}
                  </button>
                </div>
              </div>
            ) : (
              <div
                className="space-y-3 rounded-xl border p-3.5"
                style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
              >
                {session.status === 'completed' ? (
                  <div className="flex items-center gap-2 text-xs font-semibold" style={{ color: 'var(--ok-ink)' }}>
                    <CheckCircle2 className="h-4 w-4" />
                    {ko ? '계정이 연결되었습니다.' : 'Account connected.'}
                  </div>
                ) : session.status === 'failed' ? (
                  <div className="flex items-center justify-between gap-2 text-xs">
                    <span className="font-medium" style={{ color: 'var(--danger-ink)' }}>
                      {session.error || (ko ? 'OAuth 로그인에 실패했습니다.' : 'OAuth sign-in failed.')}
                    </span>
                    <button
                      type="button"
                      onClick={() => {
                        setSession(null);
                        setError(null);
                      }}
                      className="shrink-0 rounded-md border px-2.5 py-1 text-[11px] font-medium transition hover:opacity-80 cursor-pointer"
                      style={{
                        borderColor: 'var(--border-strong)',
                        backgroundColor: 'var(--surface)',
                        color: 'var(--ink)',
                      }}
                    >
                      {ko ? '다시 시도' : 'Try again'}
                    </button>
                  </div>
                ) : (
                  <>
                    <div className="flex items-center justify-between gap-2 text-xs">
                      <span className="inline-flex items-center gap-2 font-medium">
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                        {session.workflow === 'manual_code'
                          ? ko
                            ? '인증 코드를 아래에 붙여넣어 주세요'
                            : 'Paste the auth code below'
                          : ko
                            ? '로그인 완료 대기 중...'
                            : 'Waiting for browser sign-in...'}
                      </span>
                      <div className="flex shrink-0 items-center gap-2.5">
                        <a
                          href={session.auth_url}
                          target="_blank"
                          rel="noreferrer"
                          className="underline"
                          style={{ color: 'var(--ink-secondary)' }}
                        >
                          {ko ? '다시 열기' : 'Reopen'}
                        </a>
                        <button
                          type="button"
                          onClick={() => {
                            setSession(null);
                            setManualCode('');
                            setError(null);
                            setInfo(null);
                          }}
                          className="underline cursor-pointer"
                          style={{ color: 'var(--ink-muted)' }}
                        >
                          {ko ? '새로 시작' : 'Restart'}
                        </button>
                      </div>
                    </div>

                    {(session.workflow === 'manual_code' ||
                      session.provider === 'codex' ||
                      session.provider === 'claude') && (
                      <form onSubmit={handleSubmitCode} className="space-y-2">
                        <input
                          type="text"
                          value={manualCode}
                          onChange={(e) => setManualCode(e.target.value)}
                          placeholder={
                            session.provider === 'claude'
                              ? session.workflow === 'manual_code'
                                ? ko
                                  ? 'Anthropic 화면의 code#state 또는 콜백 URL 붙여넣기'
                                  : 'Paste code#state or callback URL from Anthropic'
                                : ko
                                  ? '(자동 완료 안 될 때) 콜백 URL 또는 code#state 붙여넣기'
                                  : '(Optional) Paste callback URL or code#state if needed'
                              : ko
                                ? '(자동 완료 안 될 때) 콜백 URL 붙여넣기'
                                : '(Optional) Paste callback URL if needed'
                          }
                          className="w-full rounded-lg border px-3 py-2 text-xs"
                          style={inputStyle}
                        />
                        {manualCode.trim() && (
                          <button
                            type="submit"
                            disabled={busy}
                            className="w-full rounded-lg py-2 text-xs font-semibold cursor-pointer"
                            style={{
                              backgroundColor: 'var(--btn-primary-bg)',
                              color: 'var(--btn-primary-ink)',
                            }}
                          >
                            {ko ? '연결 완료' : 'Complete Connection'}
                          </button>
                        )}
                      </form>
                    )}
                  </>
                )}
              </div>
            )}
          </div>
        )}

        {tab === 'local' && (
          <div className="mt-4 space-y-4">
            <p className="text-xs leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
              {ko
                ? '현재 Mac에 로그인된 CLI/앱 정보를 읽기 전용으로 불러옵니다.'
                : 'Read-only scan of existing local CLI & desktop sessions on this Mac.'}
            </p>
            <div
              className="space-y-1.5 rounded-lg border p-3 text-xs"
              style={{
                borderColor: 'var(--border)',
                backgroundColor: 'var(--surface-subtle)',
                color: 'var(--ink-secondary)',
              }}
            >
              <div>· OpenAI Codex: ~/.codex/auth.json</div>
              <div>· Claude: ~/.claude/.credentials.json {ko ? '또는 macOS 키체인' : 'or macOS Keychain'}</div>
              <div>· Antigravity: {ko ? '로컬 실행 앱 또는 macOS 키체인' : 'Running app or macOS Keychain'}</div>
            </div>
            <div className="grid grid-cols-2 gap-2">
              <button
                onClick={() => handleDiscover(false)}
                disabled={busy}
                className="rounded-lg border py-2 text-xs font-medium cursor-pointer disabled:opacity-50"
                style={{ borderColor: 'var(--border-strong)', color: 'var(--ink)' }}
              >
                {ko ? '파일만 스캔' : 'Scan Files Only'}
              </button>
              <button
                onClick={() => handleDiscover(true)}
                disabled={busy}
                className="rounded-lg py-2 text-xs font-semibold cursor-pointer disabled:opacity-50"
                style={{
                  backgroundColor: 'var(--btn-primary-bg)',
                  color: 'var(--btn-primary-ink)',
                }}
              >
                {busy
                  ? ko
                    ? '스캔 중...'
                    : 'Scanning...'
                  : ko
                    ? '키체인 포함 전체 스캔'
                    : 'Full Scan (incl. Keychain)'}
              </button>
            </div>
          </div>
        )}

        {tab === 'manual' && (
          <form onSubmit={handleCreateManual} className="mt-4 space-y-3">
            <div className="grid grid-cols-2 gap-2.5">
              <div>
                <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? '서비스' : 'Provider'}
                </label>
                <select
                  value={mProvider}
                  onChange={(e) => setMProvider(e.target.value as ProviderKind)}
                  className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                  style={inputStyle}
                >
                  <option value="antigravity">Antigravity</option>
                  <option value="codex">OpenAI Codex</option>
                  <option value="claude">Claude</option>
                </select>
              </div>
              <div>
                <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? '계정 별칭 *' : 'Account Label *'}
                </label>
                <input
                  required
                  value={mLabel}
                  onChange={(e) => setMLabel(e.target.value)}
                  placeholder={ko ? '예: Antigravity 서브 #2' : 'e.g. Antigravity Alt #2'}
                  className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                  style={inputStyle}
                />
              </div>
            </div>

            <div className="grid grid-cols-2 gap-2.5">
              <div>
                <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? '이메일' : 'Email'}
                </label>
                <input
                  value={mEmail}
                  onChange={(e) => setMEmail(e.target.value)}
                  className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                  style={inputStyle}
                />
              </div>
              <div>
                <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? '플랜명' : 'Plan'}
                </label>
                <input
                  value={mPlan}
                  onChange={(e) => setMPlan(e.target.value)}
                  placeholder="Pro / Max 5x / Plus"
                  className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                  style={inputStyle}
                />
                {mProvider === 'claude' && (
                  <button
                    type="button"
                    className="mt-1 rounded border border-[var(--border)] px-1.5 py-0.5 text-[10px] text-[var(--ink-secondary)] hover:bg-[var(--surface-subtle)]"
                    onClick={() => {
                      setMPlan('Ultra');
                      setMCost('200');
                      setMCurrency('USD');
                    }}
                  >
                    Ultra · $200
                  </button>
                )}
              </div>
            </div>

            <div>
              <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                {ko ? '선호 네이티브 앱 / 메모' : 'Preferred Native App / Note'}
              </label>
              <input
                value={mNativeNote}
                onChange={(e) => setMNativeNote(e.target.value)}
                placeholder={ko ? '예: Antigravity에서 Neon 코딩용' : 'e.g. Antigravity IDE (Gemini / Neon)'}
                className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                style={inputStyle}
              />
            </div>

            <div className="grid grid-cols-3 gap-2">
              {isWeeklyOnly ? (
                <p className="self-center text-[11px] text-[var(--ink-muted)]">
                  {ko ? '5시간 세션 한도 없음 (주간 전용)' : 'No 5-hour session limit (weekly-only)'}
                </p>
              ) : (
                <div>
                  <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                    {ko ? '5h 잔여 %' : '5h Left %'}
                  </label>
                  <input
                    type="number"
                    min={0}
                    max={100}
                    value={mSessionRem}
                    onChange={(e) => setMSessionRem(e.target.value)}
                    className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                    style={inputStyle}
                  />
                </div>
              )}
              <div>
                <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? '주간 잔여 %' : 'Weekly Left %'}
                </label>
                <input
                  type="number"
                  min={0}
                  max={100}
                  value={mWeeklyRem}
                  onChange={(e) => setMWeeklyRem(e.target.value)}
                  className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                  style={inputStyle}
                />
              </div>
              <div>
                <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? '주간 리셋' : 'Weekly Reset'}
                </label>
                <input
                  type="datetime-local"
                  value={mWeeklyReset}
                  onChange={(e) => setMWeeklyReset(e.target.value)}
                  className="mt-1 w-full rounded-lg border px-2 py-2 text-[11px]"
                  style={inputStyle}
                />
              </div>
            </div>

            <div className="grid grid-cols-2 gap-2">
              <div>
                <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? 'Banked Reset 개수' : 'Banked Resets'}
                </label>
                <input
                  type="number"
                  min={0}
                  max={20}
                  value={mBankedCount}
                  onChange={(e) => setMBankedCount(e.target.value)}
                  className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                  style={inputStyle}
                />
              </div>
              <div>
                <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? '리셋권 만료일시' : 'Reset Expiry'}
                </label>
                <input
                  type="datetime-local"
                  value={mBankedExp}
                  onChange={(e) => setMBankedExp(e.target.value)}
                  className="mt-1 w-full rounded-lg border px-2 py-2 text-[11px]"
                  style={inputStyle}
                />
              </div>
            </div>

            <div className="grid grid-cols-3 gap-2">
              <div>
                <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? '매월 결제일' : 'Renewal Day'}
                </label>
                <input
                  type="number"
                  min={1}
                  max={31}
                  placeholder="15"
                  value={mRenewalDay}
                  onChange={(e) => setMRenewalDay(e.target.value)}
                  className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                  style={inputStyle}
                />
              </div>
              <div>
                <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? '월 구독료' : 'Monthly Cost'}
                </label>
                <input
                  type="number"
                  step="any"
                  placeholder="20"
                  value={mCost}
                  onChange={(e) => setMCost(e.target.value)}
                  className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                  style={inputStyle}
                />
              </div>
              <div>
                <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? '통화' : 'Currency'}
                </label>
                <select
                  value={mCurrency}
                  onChange={(e) => setMCurrency(e.target.value)}
                  className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                  style={inputStyle}
                >
                  <option value="USD">USD ($)</option>
                  <option value="KRW">KRW (₩)</option>
                </select>
              </div>
            </div>

            <button
              type="submit"
              disabled={busy}
              className="mt-1 w-full rounded-lg py-2.5 text-xs font-semibold cursor-pointer disabled:opacity-50"
              style={{
                backgroundColor: 'var(--btn-primary-bg)',
                color: 'var(--btn-primary-ink)',
              }}
            >
              {ko ? '저장' : 'Save Account'}
            </button>
          </form>
        )}
      </div>
    </div>
  );
}
