import { useEffect, useMemo, useState, type FormEvent } from 'react';
import { CheckCircle2, Copy, ExternalLink, Loader2 } from 'lucide-react';
import { api, HttpError } from '../api';
import { isWeeklyOnlyManualPlan, useNow } from '../utils';
import type { Lang } from '../i18n';
import type { BankedResetCredit, InstalledBrowser, OAuthSessionView, ProviderKind } from '../types';
import {
  CloseButton, CurrencySelect, Field, INPUT_CLS, Input, LabeledInput, ModalShell, Notice,
  inputStyle, primaryStyle, safeIso, safeNum, tr, useEscape, useLatest,
} from './modalShared';

interface Props {
  open: boolean;
  browsers: InstalledBrowser[];
  lang: Lang;
  onClose: () => void;
  onSuccess: () => void;
}

type TabId = 'oauth' | 'local' | 'manual';

export function oauthCompletion(status: OAuthSessionView['status'] | null, tab: TabId) {
  if (status !== 'completed') return null;
  return tab === 'oauth' ? 'close' : 'notice';
}

async function pollWaitingOAuth(session: OAuthSessionView, lang: Lang) {
  try {
    return await api.pollOAuth(session.id);
  } catch (err) {
    // Pending sign-ins live in server memory. Only a missing session is terminal.
    if (!(err instanceof HttpError && err.status === 404)) return null;
    return { ...session, status: 'failed' as const, error: tr(lang === 'ko')(
      '로그인 세션이 만료되었습니다. 다시 시도해 주세요.', 'This sign-in session has expired. Try again.') };
  }
}

export function codexManualCode(session: Pick<OAuthSessionView, 'provider' | 'workflow'> | null, lang: Lang) {
  if (session?.provider !== 'codex' || session.workflow !== 'manual_code') return null;
  const t = tr(lang === 'ko');
  return {
    title: t('로그인 후 주소를 붙여넣어 주세요', 'Paste the URL after signing in'),
    hint: t('브라우저에서 로그인한 뒤 오류 화면이 떠도 주소창의 전체 주소(http://localhost:1455/auth/callback?…)를 복사해 아래에 붙여넣어 주세요.',
      'Sign in, then copy the entire URL (http://localhost:1455/auth/callback?…) from the browser address bar and paste it below, even if the page shows an error.'),
    placeholder: t('주소창의 전체 주소 붙여넣기', 'Paste the entire callback URL'),
  };
}

const FALLBACK_BROWSERS: InstalledBrowser[] = [
  { id: 'firefox', name: 'Firefox', installed: true },
  { id: 'chrome', name: 'Google Chrome', installed: true },
];

const PROVIDERS: readonly { id: ProviderKind; name: string; subKo: string; subEn: string; dot: string }[] = [
  { id: 'codex', name: 'OpenAI Codex', subKo: '쿼터 + 리셋권', subEn: 'Quotas + Resets', dot: 'var(--provider-codex)' },
  { id: 'antigravity', name: 'Antigravity', subKo: 'Google OAuth', subEn: 'Google OAuth', dot: 'var(--provider-antigravity)' },
  { id: 'claude', name: 'Claude', subKo: 'OAuth 자동 연결', subEn: 'Auto OAuth', dot: 'var(--provider-claude)' },
];

const INIT_MANUAL = {
  provider: 'antigravity' as ProviderKind, label: '', email: '', plan: '', nativeNote: '',
  sessionRem: '100', weeklyRem: '100', weeklyReset: '', renewalDay: '', cost: '',
  currency: 'USD', bankedCount: '0', bankedExp: '',
};

const SEC_BTN = { borderColor: 'var(--border)', color: 'var(--ink-secondary)' };
const OAUTH_TIMEOUT_MS = 10 * 60_000;

export async function writeSignInUrl(url: string | Promise<string>, lang: Lang = 'en') {
  // WebKit needs write() during the click, before the sign-in URL is available.
  const text = typeof url !== 'string' && typeof ClipboardItem === 'function' && typeof navigator.clipboard?.write === 'function'
    ? url.then(value => new Blob([value], { type: 'text/plain' })) : null;
  try {
    if (text) {
      await Promise.all([text, navigator.clipboard.write([new ClipboardItem({ 'text/plain': text })])]);
    } else {
      const value = typeof url === 'string' ? url : await url;
      await navigator.clipboard.writeText(value);
    }
  } catch {
    // Finish session creation and preserve its error even if the clipboard refused first.
    await (text ?? url);
    throw new Error(tr(lang === 'ko')('로그인 링크를 복사하지 못했습니다. 다시 열기를 눌러 주세요.', 'Could not copy the sign-in link. Use Reopen to continue.'));
  }
}

/** m:ss left until the browser-callback wait gives up. */
function Remaining({ until }: { until: number }) {
  const left = Math.max(0, until - useNow(1000));
  return `${Math.floor(left / 60_000)}:${String(Math.floor(left / 1000) % 60).padStart(2, '0')}`;
}

export default function AddAccountModal(props: Props) {
  return props.open ? <AddAccountInner {...props} /> : null;
}

function AddAccountInner({ browsers, lang, onClose, onSuccess }: Props) {
  const ko = lang === 'ko';
  const t = tr(ko);
  const [tab, setTab] = useState<TabId>('oauth');
  const [provider, setProvider] = useState<ProviderKind>('codex');
  const [label, setLabel] = useState('');
  const [session, setSession] = useState<OAuthSessionView | null>(null);
  const [manualCode, setManualCode] = useState('');
  const [busyTab, setBusyTab] = useState<TabId | null>(null);
  const busy = busyTab !== null;
  const [error, setError] = useState<string | null>(null);
  const [info, setInfo] = useState<string | null>(null);
  const [m, setM] = useState(INIT_MANUAL);
  const [deadline, setDeadline] = useState(0);

  const patchM = <K extends keyof typeof INIT_MANUAL>(k: K, v: (typeof INIT_MANUAL)[K]) =>
    setM((prev) => ({ ...prev, [k]: v }));

  const isWeeklyOnly = isWeeklyOnlyManualPlan(m.provider, m.plan);
  const onSuccessRef = useLatest(onSuccess);
  const onCloseRef = useLatest(onClose);
  const savingManual = busyTab === 'manual';
  useEscape(true, onClose, () => savingManual);

  const quickBrowsers = useMemo(() => {
    const installed = browsers.filter((b) => b.installed);
    return installed.length > 0 ? installed.slice(0, 4) : FALLBACK_BROWSERS;
  }, [browsers]);

  const sessionId = session?.id ?? null;
  const sessionStatus = session?.status ?? null;
  const tabRef = useLatest(tab);
  const completion = oauthCompletion(sessionStatus, tab);
  const connected = t('계정이 연결되었습니다.', 'Account connected.');
  const timeoutMessage = t('10분 안에 로그인이 완료되지 않아 대기를 멈췄습니다. 브라우저 탭을 닫았다면 [다시 시도]를 눌러 주세요.', 'Stopped waiting after 10 minutes without sign-in. If you closed the browser tab, press Try again.');

  useEffect(() => {
    // A pasted-code session can also disappear or be superseded in another window.
    // Pause while submitting so the POST and poll cannot both report success.
    if (!session || session.status !== 'waiting' || busy) return;
    let cancelled = false;
    let inFlight = false;
    const timer = window.setInterval(async () => {
      if (cancelled || inFlight) return;
      if (session.workflow === 'browser_callback' && Date.now() >= deadline) {
        window.clearInterval(timer);
        setSession((s) => s && s.status === 'waiting' ? { ...s, status: 'failed', error: timeoutMessage } : s);
        return;
      }
      inFlight = true;
      try {
        const latest = await pollWaitingOAuth(session, lang);
        if (cancelled || !latest || latest.status === 'waiting') return;
        window.clearInterval(timer);
        setManualCode('');
        if (tabRef.current === 'oauth') {
          setInfo(null);
          setError(null);
        }
        setSession(latest);
        if (latest.status === 'completed') onSuccessRef.current();
      } finally {
        inFlight = false;
      }
    }, 1500);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [session, busy, deadline, lang, timeoutMessage, onSuccessRef, tabRef]);

  useEffect(() => {
    if (completion !== 'close') return;
    const timer = window.setTimeout(() => onCloseRef.current(), 800);
    return () => window.clearTimeout(timer);
  }, [sessionId, completion, onCloseRef]);

  const run = async (fn: () => Promise<void>, fallbackErr: string, clearInfo = false) => {
    if (busy) return;
    setBusyTab(tab);
    setError(null);
    if (clearInfo) setInfo(null);
    try {
      await fn();
    } catch (err) {
      setError(err instanceof Error ? err.message : fallbackErr);
    } finally {
      setBusyTab(null);
    }
  };

  const resetOAuth = () => {
    setSession(null);
    setManualCode('');
    setError(null);
    setInfo(null);
  };

  const copyAuthUrl = async (url: string | Promise<string>) => {
    await writeSignInUrl(url, lang);
    setInfo(t('로그인 링크를 복사했습니다. 원하는 브라우저에 붙여넣어 로그인하세요.', 'Sign-in URL copied. Paste it into any browser or profile to authenticate.'));
  };

  const handleStartOAuth = (target: string) =>
    run(async () => {
      const started = api.startOAuth(provider, label, lang).then(s => {
        setDeadline(Date.now() + OAUTH_TIMEOUT_MS);
        setSession(s);
        return s;
      });
      if (target === 'copy') await copyAuthUrl(started.then(s => s.auth_url));
      else await api.openOAuthInBrowser((await started).id, target);
    }, t('OAuth 시작 실패', 'Failed to start OAuth'), true);

  const handleSubmitCode = (e: FormEvent) => {
    e.preventDefault();
    if (!session || !manualCode.trim()) return;
    void run(async () => {
      const { account_id } = await api.submitOAuthCode(session.id, manualCode.trim());
      setManualCode('');
      setSession(s => s?.id === session.id ? { ...s, status: 'completed', account_id } : s);
      onSuccess();
    }, t('인증 코드 교환 실패', 'Code exchange failed'));
  };

  const handleDiscover = (includeKeychain: boolean) =>
    run(async () => {
      const res = await api.discoverLocal(includeKeychain, lang);
      setInfo(t(`로컬 스캔 완료: 신규 ${res.added}건 추가, 기존 ${res.updated}건 업데이트됨`, `Local scan complete: +${res.added} added, ${res.updated} updated`));
      onSuccess();
    }, t('로컬 스캔 실패', 'Local scan failed'), true);

  const handleCreateManual = (e: FormEvent) => {
    e.preventDefault();
    if (!m.label.trim()) return;
    void run(async () => {
      const parsedRenewalDay = m.renewalDay.trim() ? parseInt(m.renewalDay, 10) : NaN;
      const count = Math.max(0, Math.min(20, parseInt(m.bankedCount || '0', 10) || 0));
      const bankedExp = safeIso(m.bankedExp);
      const banked: BankedResetCredit[] = Array.from({ length: count }, (_, i) => ({
        id: `manual-br-${Date.now()}-${i}`, label: `Banked Reset #${i + 1}`, expires_at: bankedExp, source: 'manual',
      }));
      await api.createManualAccount({
        provider: m.provider,
        label: m.label.trim(),
        email: m.email.trim() || undefined,
        plan: m.plan.trim() || undefined,
        native_app_note: m.nativeNote.trim() || undefined,
        billing: {
          renewal_day: Number.isFinite(parsedRenewalDay) ? Math.max(1, Math.min(31, parsedRenewalDay)) : null,
          next_renewal_date: null,
          monthly_cost: safeNum(m.cost, 0),
          currency: m.currency,
          plan_name: m.plan.trim() || null,
          auto_renew: true,
        },
        session_remaining: isWeeklyOnly ? null : safeNum(m.sessionRem, 0),
        weekly_remaining: safeNum(m.weeklyRem, 0),
        weekly_resets_at: safeIso(m.weeklyReset),
        manual_banked_resets: banked,
      });
      onSuccess();
      onClose();
    }, t('계정 생성 실패', 'Failed to add account'));
  };

  const manualCodex = codexManualCode(session, lang);
  const codePlaceholder = session?.provider === 'claude'
    ? session.workflow === 'manual_code'
      ? t('Anthropic 화면의 code#state 또는 콜백 URL 붙여넣기', 'Paste code#state or callback URL from Anthropic')
      : t('(자동 완료 안 될 때) 콜백 URL 또는 code#state 붙여넣기', '(Optional) Paste callback URL or code#state if needed')
    : manualCodex?.placeholder ?? t('(자동 완료 안 될 때) 콜백 URL 붙여넣기', '(Optional) Paste callback URL if needed');

  const tabs: readonly [TabId, string][] = [
    ['oauth', t('OAuth 멀티로그인', 'Multi-Account OAuth')],
    ['local', t('로컬 감지', 'Local Discovery')],
    ['manual', t('수동 등록', 'Manual')],
  ];

  return (
    <ModalShell onClose={onClose} canClose={() => !savingManual}>
      <div className="flex items-center justify-between">
        <h2 className="text-base font-semibold">{t('계정 추가', 'Add Account')}</h2>
        <CloseButton onClick={onClose} disabled={savingManual} label={t('닫기', 'Close')} />
      </div>

      <div className="te-well mt-4 grid grid-cols-3 gap-1 rounded-[7px] p-1">
        {tabs.map(([id, text]) => (
          <button
            key={id}
            disabled={savingManual}
            onClick={() => { setTab(id); setError(null); setInfo(null); }}
            className={tab === id
              ? 'te-key-primary rounded-[5px] py-1.5 text-xs font-semibold cursor-pointer'
              : 'rounded-[5px] py-1.5 text-xs font-medium text-[var(--ink-secondary)] transition-colors hover:text-[var(--ink)] cursor-pointer'}
          >
            {text}
          </button>
        ))}
      </div>

      {error && (tab !== 'oauth' || error !== session?.error) && <Notice tone="danger">{error}</Notice>}
      {info && <Notice tone="ok">{info}</Notice>}
      {completion === 'notice' && <Notice tone="ok"><span role="status">{connected}</span></Notice>}

      {tab === 'oauth' && (
        <div className="mt-4 space-y-4">
          <p className="text-xs leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
            {t('같은 서비스의 계정을 여러 개 연결할 수 있습니다. 현재 Codex 계정에 다시 로그인하면 CLI 로그인도 갱신됩니다.', 'Connect multiple accounts from the same provider. Signing in again to the current Codex account also updates the CLI login.')}
          </p>

          <div className="grid grid-cols-3 gap-2">
            {PROVIDERS.map((p) => (
              <button
                key={p.id}
                disabled={busy}
                onClick={() => { setProvider(p.id); resetOAuth(); }}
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
                <div className="mt-0.5 text-[11px]" style={{ color: 'var(--ink-muted)' }}>{ko ? p.subKo : p.subEn}</div>
              </button>
            ))}
          </div>

          <Field label={<span className="text-xs font-medium" style={{ color: 'var(--ink-secondary)' }}>{t('계정 별칭 (선택)', 'Account Label (optional)')}</span>}>
            <Input
              type="text"
              placeholder={t('비워두면 이메일로 표시됩니다', 'e.g. Codex Pro #2 (defaults to email)')}
              value={label}
              readOnly={busy || !!session}
              onChange={setLabel}
              className="mt-1 w-full rounded-lg border px-3 py-2 text-xs"
            />
          </Field>

          {!session ? (
            <div className="space-y-2">
              <div className="grid grid-cols-2 gap-2">
                {quickBrowsers.map((b, idx) => (
                  <button
                    key={b.id}
                    onClick={() => handleStartOAuth(b.id)}
                    disabled={busy}
                    className={`inline-flex items-center justify-center gap-1.5 rounded-lg py-2.5 text-xs font-semibold transition cursor-pointer disabled:opacity-50 ${idx === 0 ? '' : 'border'}`}
                    style={idx === 0 ? primaryStyle : inputStyle}
                  >
                    {busy ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <ExternalLink className="h-3.5 w-3.5" />}
                    {t(`${b.name}에서 열기`, `Open in ${b.name}`)}
                  </button>
                ))}
              </div>
              <div className="grid grid-cols-2 gap-2">
                <button onClick={() => handleStartOAuth('default')} disabled={busy} className="inline-flex items-center justify-center gap-1.5 rounded-lg border py-2 text-xs font-medium transition cursor-pointer disabled:opacity-50" style={SEC_BTN}>
                  {t('기본 브라우저로 열기', 'Open Default Browser')}
                </button>
                <button onClick={() => handleStartOAuth('copy')} disabled={busy} className="inline-flex items-center justify-center gap-1.5 rounded-lg border py-2 text-xs font-medium transition cursor-pointer disabled:opacity-50" style={SEC_BTN}>
                  <Copy className="h-3.5 w-3.5" />
                  {t('로그인 링크만 복사', 'Copy Sign-in URL')}
                </button>
              </div>
            </div>
          ) : (
            <div className="space-y-3 rounded-xl border p-3.5" style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}>
              {session.status === 'completed' ? (
                <div className="flex items-center gap-2 text-xs font-semibold" style={{ color: 'var(--ok-ink)' }}>
                  <CheckCircle2 className="h-4 w-4" />
                  {connected}
                </div>
              ) : session.status === 'failed' ? (
                <div className="flex items-center justify-between gap-2 text-xs">
                  <span className="font-medium" style={{ color: 'var(--danger-ink)' }}>
                    {session.error || t('OAuth 로그인에 실패했습니다.', 'OAuth sign-in failed.')}
                  </span>
                  <button type="button" disabled={busy} onClick={resetOAuth} className="shrink-0 rounded-md border px-2.5 py-1 text-[11px] font-medium transition hover:opacity-80 cursor-pointer" style={inputStyle}>
                    {t('다시 시도', 'Try again')}
                  </button>
                </div>
              ) : (
                <>
                  <div className="flex items-center justify-between gap-2 text-xs">
                    <span className="inline-flex items-center gap-2 font-medium">
                      <Loader2 className="h-3.5 w-3.5 animate-spin" />
                      {session.workflow === 'manual_code'
                        ? manualCodex?.title ?? t('인증 코드를 아래에 붙여넣어 주세요', 'Paste the auth code below')
                        : <>{t('로그인 완료 대기 중...', 'Waiting for browser sign-in...')} <span className="font-mono-num" style={{ color: 'var(--ink-muted)' }}><Remaining until={deadline} /></span></>}
                    </span>
                    <div className="flex shrink-0 items-center gap-2.5">
                      <a href={session.auth_url} target="_blank" rel="noreferrer" className="underline" style={{ color: 'var(--ink-secondary)' }}>
                        {t('다시 열기', 'Reopen')}
                      </a>
                      <button type="button" disabled={busy} onClick={() => void run(() => copyAuthUrl(session.auth_url), t('복사 실패', 'Copy failed'), true)} className="underline cursor-pointer" style={{ color: 'var(--ink-secondary)' }}>
                        {t('복사', 'Copy')}
                      </button>
                      <button type="button" disabled={busy} onClick={resetOAuth} className="underline cursor-pointer" style={{ color: 'var(--ink-muted)' }}>
                        {t('새로 시작', 'Restart')}
                      </button>
                    </div>
                  </div>
                  {(session.workflow === 'manual_code' || session.provider === 'codex' || session.provider === 'claude') && (
                    <form onSubmit={handleSubmitCode} className="space-y-2">
                      {manualCodex && <p className="text-xs leading-relaxed [overflow-wrap:anywhere]" style={{ color: 'var(--ink-secondary)' }}>{manualCodex.hint}</p>}
                      <Input type="text" readOnly={busy} value={manualCode} onChange={setManualCode} placeholder={codePlaceholder} className="w-full rounded-lg border px-3 py-2 text-xs" />
                      {manualCode.trim() && (
                        <button type="submit" disabled={busy} className="w-full rounded-lg py-2 text-xs font-semibold cursor-pointer" style={primaryStyle}>
                          {t('연결 완료', 'Complete Connection')}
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
            {t('현재 Mac에 로그인된 CLI/앱 정보를 읽기 전용으로 불러옵니다.', 'Read-only scan of existing local CLI & desktop sessions on this Mac.')}
          </p>
          <div className="space-y-1.5 rounded-lg border p-3 text-xs" style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)', color: 'var(--ink-secondary)' }}>
            <div>· OpenAI Codex: ~/.codex/auth.json</div>
            <div>· Claude: ~/.claude/.credentials.json {t('또는 macOS 키체인', 'or macOS Keychain')}</div>
            <div>· Antigravity: {t('로컬 실행 앱 또는 macOS 키체인', 'Running app or macOS Keychain')}</div>
          </div>
          <div className="grid grid-cols-2 gap-2">
            <button onClick={() => handleDiscover(false)} disabled={busy} className="rounded-lg border py-2 text-xs font-medium cursor-pointer disabled:opacity-50" style={{ borderColor: 'var(--border-strong)', color: 'var(--ink)' }}>
              {t('파일만 스캔', 'Scan Files Only')}
            </button>
            <button onClick={() => handleDiscover(true)} disabled={busy} className="rounded-lg py-2 text-xs font-semibold cursor-pointer disabled:opacity-50" style={primaryStyle}>
              {busy ? t('스캔 중...', 'Scanning...') : t('키체인 포함 전체 스캔', 'Full Scan (incl. Keychain)')}
            </button>
          </div>
        </div>
      )}

      {tab === 'manual' && (
        <form onSubmit={handleCreateManual}>
          <fieldset disabled={busy} className="mt-4 min-w-0 space-y-3">
          <div className="grid grid-cols-2 gap-2.5">
            <Field label={t('서비스', 'Provider')}>
              <select value={m.provider} onChange={(e) => patchM('provider', e.target.value as ProviderKind)} className={INPUT_CLS} style={inputStyle}>
                <option value="antigravity">Antigravity</option>
                <option value="codex">OpenAI Codex</option>
                <option value="claude">Claude</option>
              </select>
            </Field>
            <LabeledInput label={t('계정 별칭 *', 'Account Label *')} required value={m.label} onChange={(v) => patchM('label', v)} placeholder={t('예: Antigravity 서브 #2', 'e.g. Antigravity Alt #2')} />
          </div>

          <div className="grid grid-cols-2 gap-2.5">
            <LabeledInput label={t('이메일', 'Email')} value={m.email} onChange={(v) => patchM('email', v)} />
            <div>
              <LabeledInput label={t('플랜명', 'Plan')} value={m.plan} onChange={(v) => patchM('plan', v)} placeholder="Pro / Max 5x / Plus" />
              {m.provider === 'claude' && (
                <button type="button" className="mt-1 rounded border border-[var(--border)] px-1.5 py-0.5 text-[10px] text-[var(--ink-secondary)] hover:bg-[var(--surface-subtle)]" onClick={() => setM((p) => ({ ...p, plan: 'Ultra', cost: '200', currency: 'USD' }))}>
                  Ultra · $200
                </button>
              )}
            </div>
          </div>

          <LabeledInput label={t('선호 네이티브 앱 / 메모', 'Preferred Native App / Note')} value={m.nativeNote} onChange={(v) => patchM('nativeNote', v)} placeholder={t('예: Antigravity에서 Neon 코딩용', 'e.g. Antigravity IDE (Gemini / Neon)')} />

          <div className="grid grid-cols-3 gap-2">
            {isWeeklyOnly ? (
              <p className="self-center text-[11px] text-[var(--ink-muted)]">{t('5시간 세션 한도 없음 (주간 전용)', 'No 5-hour session limit (weekly-only)')}</p>
            ) : (
              <LabeledInput label={t('5h 잔여 %', '5h Left %')} type="number" min={0} max={100} value={m.sessionRem} onChange={(v) => patchM('sessionRem', v)} />
            )}
            <LabeledInput label={t('주간 잔여 %', 'Weekly Left %')} type="number" min={0} max={100} value={m.weeklyRem} onChange={(v) => patchM('weeklyRem', v)} />
            <LabeledInput label={t('주간 리셋', 'Weekly Reset')} type="datetime-local" value={m.weeklyReset} onChange={(v) => patchM('weeklyReset', v)} className="mt-1 w-full rounded-lg border px-2 py-2 text-[11px]" />
          </div>

          <div className="grid grid-cols-2 gap-2">
            <LabeledInput label={t('Banked Reset 개수', 'Banked Resets')} type="number" min={0} max={20} value={m.bankedCount} onChange={(v) => patchM('bankedCount', v)} />
            <LabeledInput label={t('리셋권 만료일시', 'Reset Expiry')} type="datetime-local" value={m.bankedExp} onChange={(v) => patchM('bankedExp', v)} className="mt-1 w-full rounded-lg border px-2 py-2 text-[11px]" />
          </div>

          <div className="grid grid-cols-3 gap-2">
            <LabeledInput label={t('매월 결제일', 'Renewal Day')} type="number" min={1} max={31} placeholder="15" value={m.renewalDay} onChange={(v) => patchM('renewalDay', v)} />
            <LabeledInput label={t('월 구독료', 'Monthly Cost')} type="number" step="any" placeholder="20" value={m.cost} onChange={(v) => patchM('cost', v)} />
            <Field label={t('통화', 'Currency')}>
              <CurrencySelect value={m.currency} onChange={(v) => patchM('currency', v)} />
            </Field>
          </div>

          <button type="submit" disabled={busy} className="mt-1 w-full rounded-lg py-2.5 text-xs font-semibold cursor-pointer disabled:opacity-50" style={primaryStyle}>
            {t('저장', 'Save Account')}
          </button>
          </fieldset>
        </form>
      )}
    </ModalShell>
  );
}
