import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { CircleCheck, Copy, LoaderCircle, QrCode, RefreshCw, ShieldCheck, Smartphone, X } from 'lucide-react';
import qrcode from 'qrcode-generator';
import { api } from '../../api';
import type { LocalIsolationReport, RemoteDeviceInfo, RemotePairingInvite, RemoteStatus } from '../../types';
import type { Lang } from '../../i18n';

qrcode.stringToBytes = value => Array.from(new TextEncoder().encode(value));

const button = 'inline-flex items-center justify-center gap-1.5 rounded-lg border border-[var(--border)] px-2.5 py-1.5 text-xs font-medium hover:bg-[var(--surface-hover)] disabled:opacity-45';
const install = 'brew install cloudflared';
const tag = {
  base: 'inline-flex items-center rounded-full border px-1.5 py-px text-[10px] font-medium leading-4',
  ok: 'border-[var(--ok-ink)]/30 bg-[var(--ok-bg)] text-[var(--ok-ink)]',
  warn: 'border-[var(--warn-border)] bg-[var(--warn-bg)] text-[var(--warn-ink)]',
  plain: 'border-[var(--border)] text-[var(--ink-muted)]',
};

// What a newly paired phone may do. Chat with tool approvals is the default: without
// approvals, a turn sent from the phone stops at the first tool call until someone is at the Mac.
const levels = {
  view: { ko: '보기 전용', en: 'View only' },
  chat: { ko: '채팅만', en: 'Chat only' },
  approve: { ko: '채팅 + 도구 승인', en: 'Chat + tool approvals' },
};

function isDeviceOnline(device: RemoteDeviceInfo, now: number) {
  if (typeof device.connected === 'boolean') return device.connected;
  return !!device.last_seen_at && now - Date.parse(device.last_seen_at) < 60_000;
}

function lastSeen(value: string | undefined, now: number, ko: boolean) {
  const at = value ? Date.parse(value) : NaN;
  if (Number.isNaN(at)) return ko ? '활동 기록 없음' : 'No activity yet';
  const age = Math.max(0, now - at);
  if (age < 60_000) return ko ? '마지막 활동 · 방금' : 'Last active just now';
  const minutes = Math.floor(age / 60_000);
  const [count, unit] = minutes < 60 ? [minutes, ko ? '분' : 'm']
    : minutes < 1440 ? [Math.floor(minutes / 60), ko ? '시간' : 'h'] : [Math.floor(minutes / 1440), ko ? '일' : 'd'];
  return ko ? `마지막 활동 · ${count}${unit} 전` : `Last active ${count}${unit} ago`;
}

// Gateway errors arrive as short English strings. Each known one becomes a sentence with a next step.
const problems: [RegExp, string, string][] = [
  [/rate.?limit|\b429\b/i,
    'Cloudflare가 빠른 터널 생성을 잠시 제한했습니다. 1–2분 뒤 다시 시도하거나 Tailscale HTTPS를 사용하세요.',
    'Cloudflare is rate-limiting new quick tunnels. Try again in a minute or two, or use Tailscale HTTPS.'],
  [/MagicDNS/i,
    'Tailscale MagicDNS를 사용할 수 없습니다. Mac에서 Tailscale에 로그인하고 관리 콘솔(DNS)에서 MagicDNS와 HTTPS 인증서를 켠 뒤 다시 시도하세요.',
    'Tailscale MagicDNS is unavailable. Sign in to Tailscale on this Mac, turn on MagicDNS and HTTPS certificates in the admin console (DNS), then try again.'],
  [/\b443\b/,
    '이 Mac의 Tailscale Serve가 이미 443 포트를 다른 용도로 쓰고 있습니다. 터미널에서 `tailscale serve status`로 확인해 그 항목을 끄고 다시 시도하거나, Cloudflare 빠른 터널을 사용하세요.',
    'Tailscale Serve on this Mac already uses port 443 for something else. Check `tailscale serve status` in a terminal and turn that entry off, or use the Cloudflare quick tunnel.'],
  [/tailnet-only route|Tailscale Serve/i,
    'Tailscale Serve 주소를 열지 못했습니다. Tailscale이 연결되어 있고 관리 콘솔에서 HTTPS 인증서가 켜져 있는지 확인한 뒤 다시 시도하세요.',
    'Tailscale Serve could not publish the address. Check that Tailscale is connected and HTTPS certificates are on in the admin console, then try again.'],
  [/could not start cloudflared/i,
    'cloudflared를 실행하지 못했습니다. 터미널에서 `brew install cloudflared`로 설치한 뒤 다시 시도하세요.',
    'cloudflared could not be started. Install it with `brew install cloudflared` in a terminal, then try again.'],
  [/cloudflared stopped/i,
    'Cloudflare 터널이 예기치 않게 끊겼습니다. 인터넷 연결을 확인하고 원격 접속을 다시 켜세요. 주소가 바뀌므로 휴대전화도 다시 페어링해야 합니다.',
    'The Cloudflare tunnel stopped unexpectedly. Check your internet connection and enable remote access again. The address changes, so re-pair your phone.'],
  [/cloudflared|cloudflare/i,
    'Cloudflare 터널을 제시간에 열지 못했습니다. 인터넷 연결을 확인하고 다시 시도하거나 Tailscale HTTPS를 사용하세요.',
    'The Cloudflare tunnel did not open in time. Check your internet connection and try again, or use Tailscale HTTPS.'],
  [/listener is disabled/i,
    '원격 접속이 꺼져 있습니다. 다시 켠 뒤 QR을 생성하세요.',
    'Remote access is off. Enable it again, then generate a QR.'],
  [/listener already running/i,
    '원격 접속이 이미 켜져 있습니다. 창을 닫았다가 다시 열어 주세요.',
    'Remote access is already on. Close and reopen this window.'],
  [/invalid pairing endpoint|allow_loopback/i,
    '휴대전화가 접속할 수 없는 주소입니다. HTTPS 주소 또는 Tailscale IP 주소를 입력하세요.',
    'Your phone cannot reach that endpoint. Enter an HTTPS URL or a Tailscale IP address.'],
  [/failed to fetch|networkerror|load failed/i,
    'nocap 서버에 연결하지 못했습니다. nocap 앱이 실행 중인지 확인한 뒤 다시 시도하세요.',
    'Could not reach the nocap server. Check that the nocap app is running, then try again.'],
];

/** `String(error)` without its "Error: " prefix, which is how the gateway reports the same failure. */
const bare = (raw: string) => raw.replace(/^\w*Error:\s*/, '');

function explain(raw: string, ko: boolean) {
  const detail = bare(raw);
  const known = problems.find(([pattern]) => pattern.test(detail));
  return known ? { message: known[ko ? 1 : 2], detail } : { message: detail, detail: '' };
}

function Problem({ raw, ko, children }: { raw: string; ko: boolean; children?: ReactNode }) {
  const { message, detail } = explain(raw, ko);
  return <div role="alert" className="mt-2 flex items-start justify-between gap-2 text-[var(--danger-ink)]">
    <p className="min-w-0">{message}{detail && <small className="block break-words text-[10px] opacity-70">{detail}</small>}</p>
    {children}
  </div>;
}

// The gateway can drop a device from its index before it saves the revocation.
const failedRevocations = new Map<string, RemoteDeviceInfo>();

function validEndpoint(value: string) {
  try {
    const url = new URL(value);
    if (url.username || url.password || url.search || url.hash) return false;
    const host = url.hostname.replace(/\.+$/, '');
    if (host === 'localhost' || host === '[::1]' || host.startsWith('127.') ||
      /^\[::ffff:7f[0-9a-f]{2}:[0-9a-f]+\]$/.test(host)) return false;
    if (url.protocol === 'https:') return true;
    if (url.protocol !== 'http:') return false;
    if (host === '10.0.2.2') return true;
    const octets = url.hostname.split('.').map(Number);
    return octets.length === 4 && octets.every(n => Number.isInteger(n) && n >= 0 && n <= 255) &&
      octets[0] === 100 && octets[1] >= 64 && octets[1] <= 127;
  } catch { return false; }
}

function PairingQR({ uri, ko }: { uri: string; ko: boolean }) {
  const matrix = useMemo(() => {
    try {
      const qr = qrcode(0, 'M');
      qr.addData(uri);
      qr.make();
      const size = qr.getModuleCount();
      const modules: string[] = [];
      for (let y = 0; y < size; y++) {
        for (let x = 0; x < size; x++) {
          if (qr.isDark(y, x)) modules.push(`M${x + 4} ${y + 4}h1v1h-1z`);
        }
      }
      return { size: size + 8, path: modules.join('') };
    } catch { return null; }
  }, [uri]);
  if (!matrix) return <p role="status">{ko ? 'URL이 너무 길어 QR을 만들 수 없습니다. 아래 링크를 복사하세요.'
    : 'URL too long for a QR code. Copy the link below.'}</p>;
  return <svg viewBox={`0 0 ${matrix.size} ${matrix.size}`} role="img" aria-label={ko ? '페어링 QR 코드' : 'Pairing QR code'}
    shapeRendering="crispEdges" className="mx-auto h-60 w-60 max-w-full rounded-lg">
    <rect width="100%" height="100%" fill="white"/><path d={matrix.path} fill="black"/>
  </svg>;
}

export default function RemotePairingModal({ lang, privacy, onClose }: { lang: Lang; privacy: boolean; onClose: () => void }) {
  const ko = lang === 'ko';
  const dialog = useRef<HTMLDialogElement>(null);
  const [status, setStatus] = useState<RemoteStatus | null>(null);
  const [isolation, setIsolation] = useState<LocalIsolationReport | null>(null);
  const [invite, setInvite] = useState<RemotePairingInvite | null>(null);
  const [now, setNow] = useState(Date.now);
  const [choice, setChoice] = useState<RemoteStatus['tunnel_mode']>();
  const [bind, setBind] = useState('');
  const [endpoint, setEndpoint] = useState('');
  const [write, setWrite] = useState(true);
  const [approvals, setApprovals] = useState(true);
  // Devices that existed when the visible QR was made; anything else joined through it.
  const [known, setKnown] = useState<string[]>([]);
  const [joinedId, setJoinedId] = useState<string | null>(null);
  const [reveal, setReveal] = useState(false);
  const [error, setError] = useState('');
  const [loadError, setLoadError] = useState('');
  const [feedback, setFeedback] = useState('');
  const [busy, setBusy] = useState(false);
  // What the current action is waiting on, when it is worth naming.
  const [stage, setStage] = useState('');
  const generation = useRef(0);
  const locked = useRef(false);
  const pollingRef = useRef<number | null>(null);
  const visible = !privacy || reveal;
  const load = useCallback(async () => {
    if (locked.current || pollingRef.current !== null) return;
    const ticket = ++generation.current;
    pollingRef.current = ticket;
    try {
      const [remote, iso] = await Promise.all([
        api.getRemoteStatus(),
        api.getLocalIsolation().catch(() => null),
      ]);
      if (ticket !== generation.current) return;
      setStatus(remote);
      if (iso) setIsolation(iso);
      setLoadError('');
      if (!remote.enabled) setInvite(null);
    } catch (e) { if (ticket === generation.current) setLoadError(String(e)); }
    finally { if (pollingRef.current === ticket) pollingRef.current = null; }
  }, []);
  useEffect(() => {
    dialog.current?.showModal();
    void load();
    const timer = window.setInterval(load, 5000);
    return () => { window.clearInterval(timer); ++generation.current; pollingRef.current = null; };
  }, [load]);
  useEffect(() => {
    // The countdown needs half seconds; the "last seen" labels only need the poll cadence.
    const timer = window.setInterval(() => setNow(Date.now()), invite ? 500 : 5000);
    return () => window.clearInterval(timer);
  }, [invite]);
  async function act(action: () => Promise<void>) {
    if (locked.current) return;
    locked.current = true;
    ++generation.current;
    setBusy(true);
    setFeedback('');
    setError('');
    try { await action(); }
    catch (e) { setError(String(e)); }
    finally { locked.current = false; setBusy(false); setStage(''); setNow(Date.now()); }
  }
  const seconds = invite ? Math.max(0, Math.ceil((Date.parse(invite.expires_at) - now) / 1000)) : 0;
  const bindAddress = bind === '127.0.0.1' ? bind : status?.tailscale_ip || '127.0.0.1';
  const tailscaleReady = !!status?.tailscale_dns?.trim();
  const cloudflareReady = !!status?.cloudflared_installed;
  // Tailscale Serve keeps one HTTPS name across restarts, so it wins whenever MagicDNS is there.
  const picked = choice === 'tailscale_serve' && !tailscaleReady ? undefined : choice;
  const mode = status?.enabled ? status.tunnel_mode || 'none'
    : picked ?? (tailscaleReady ? 'tailscale_serve' : 'cloudflare');
  const direct = mode === 'none';
  const needsInstall = mode === 'cloudflare' && !status?.enabled && !cloudflareReady;
  const port = status?.port || 4748;
  const listenAddress = status?.enabled ? status.bind_address : bindAddress;
  const suggested = listenAddress && listenAddress === status?.tailscale_ip ? `http://${listenAddress}:${port}` : '';
  const phoneEndpoint = endpoint.trim() || suggested;
  const grant = { allow_write: write, allow_approvals: write && approvals };
  const level = !write ? 'view' : approvals ? 'approve' : 'chat';
  const joined = invite && status?.enabled ? status.devices.find(d =>
    joinedId !== null ? d.device_id === joinedId : !known.includes(d.device_id)) : undefined;
  const detectedId = joined?.device_id;
  useEffect(() => {
    if (detectedId && joinedId === null) setJoinedId(detectedId);
    // If the paired device is revoked elsewhere, its consumed QR cannot be used again.
    if (invite && joinedId !== null && !detectedId) setInvite(null);
  }, [invite, joinedId, detectedId]);
  const awaiting = !!invite && (joined ? joined.connected === false : seconds > 0);
  useEffect(() => {
    // Poll faster than the idle cadence so the scan is acknowledged promptly.
    if (!awaiting) return;
    const timer = window.setInterval(load, 1500);
    return () => window.clearInterval(timer);
  }, [awaiting, load]);
  // A failed enable is reported by the request and again by the next status poll.
  const actionError = bare(error);
  const devices = new Map(status?.devices.map(d => [d.device_id, d]));
  for (const [id, device] of failedRevocations) {
    if (!devices.has(id)) devices.set(id, { ...device, connected: false });
  }
  async function copy(value: string) {
    try { await navigator.clipboard.writeText(value); setFeedback(ko ? '복사됨' : 'Copied'); }
    catch { setError(ko ? '복사 실패' : 'Copy failed'); }
  }
  const copyValue = (label: string, value: string) => <div className="flex items-center gap-2">
    <div className="min-w-0 flex-1"><p className="text-[10px] text-[var(--ink-muted)]">{label}</p>
      <code className="break-all">{value}</code></div>
    <button type="button" className={button} aria-label={(ko ? '복사 ' : 'Copy ') + label}
      onClick={() => copy(value)}><Copy size={13}/></button>
  </div>;
  return <dialog ref={dialog} aria-labelledby="pair-title" onClose={onClose}
    className="fixed inset-0 m-auto max-h-[90dvh] w-[min(30rem,94vw)] overflow-auto rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-5 text-xs text-[var(--ink)] shadow-xl backdrop:bg-black/40">
    <header className="mb-4 flex items-center gap-2">
      <Smartphone size={17}/><h2 id="pair-title" className="flex-1 text-base font-semibold">{ko ? '모바일 페어링' : 'Mobile pairing'}</h2>
      <button type="button" aria-label={ko ? '닫기' : 'Close'} onClick={onClose}><X size={17}/></button>
    </header>
    {!visible ? <button className={button} onClick={() => setReveal(true)}>{ko ? '이 창에서 페어링 정보 표시' : 'Show pairing details in this window'}</button>
    : status ? <fieldset disabled={busy} className="space-y-4">
      <div className="flex items-center justify-between gap-3">
        <div className="min-w-0"><strong>{ko ? '원격 게이트웨이' : 'Remote gateway'}</strong>
          <p className="text-[var(--ink-muted)]">{status.listening
            ? (status.bind_address.startsWith('unix:')
              ? (ko ? '비공개 소켓 · remote.sock (TCP 포트 미사용)' : 'Private socket · remote.sock (no TCP port)')
              : `${status.bind_address}:${status.port}`)
            : status.enabled ? (ko ? '연결 대기 중' : 'Waiting for listener') : (ko ? '꺼짐' : 'Off')}</p>
          {status.enabled && status.tunnel_url && (
            <p className="truncate font-mono text-[11px] text-[var(--ok-ink)]">{status.tunnel_url}</p>
          )}
          {status.enabled && mode === 'cloudflare' && !status.tunnel_url && (
            <p className="text-[11px] text-[var(--warn-ink)]">
              {ko ? 'Cloudflare 터널 연결 확인 중…' : 'Verifying Cloudflare tunnel…'}
            </p>
          )}
        </div>
        {status.enabled && <button type="button" className={button} onClick={() => act(async () => {
          setStatus(await api.disableRemote()); setEndpoint(''); setInvite(null);
        })}>{ko ? '원격 접속 끄기' : 'Disable remote access'}</button>}
      </div>
      <fieldset disabled={status.enabled} className="space-y-2.5">
        <legend className="mb-1 font-semibold">{ko ? '접속 방식' : 'Connection mode'}</legend>
        {([
          ['tailscale_serve', 'Tailscale HTTPS', ko ? '영구' : 'Permanent', tag.ok,
            ko ? '영구 HTTPS 주소 · Mac 재시작 후 자동 재연결 (폰에 Tailscale 필요)'
              : 'Permanent HTTPS address · reconnects by itself after a Mac restart (phone needs Tailscale)'],
          ['cloudflare', ko ? 'Cloudflare 빠른 터널' : 'Cloudflare quick tunnel', ko ? '임시' : 'Temporary', tag.warn,
            ko ? '임시 주소 · 앱 설치 없이 5G/Wi-Fi 접속 (앱 업데이트·잠자기에도 유지, Mac 재부팅 시에만 재페어링)'
              : 'Temporary address · 5G/Wi-Fi with no extra app (survives app restarts & sleep; re-pair only after a Mac reboot)'],
          ['none', ko ? '로컬/직접 지정' : 'Local / custom endpoint', '', '',
            ko ? '직접 준비한 HTTPS 주소나 Tailscale IP를 입력' : 'Enter your own HTTPS URL or Tailscale IP'],
        ] as const).map(([value, label, badge, tone, description]) => {
          // A running gateway keeps showing its own mode, whatever this Mac could offer now.
          const missing = value === 'tailscale_serve' && !tailscaleReady && !status.enabled;
          return <div key={value} className="space-y-1.5">
            <label className={'flex items-start gap-2 ' + (missing ? 'text-[var(--ink-muted)]' : '')}>
              <input type="radio" name="remote-mode" className="mt-0.5" checked={mode === value} disabled={missing}
                onChange={() => { setChoice(value); setInvite(null); }}/>
              <span className="min-w-0">
                <span className="font-medium">{label}</span>
                {badge && <span className={tag.base + ' ml-1.5 ' + tone}>{badge}</span>}
                <small className="block text-[var(--ink-muted)]">{description}</small>
                {missing && <small className="block text-[var(--warn-ink)]">
                  {ko ? '이 Mac에서 Tailscale MagicDNS를 찾지 못해 선택할 수 없습니다. Tailscale에 로그인하고 관리 콘솔에서 MagicDNS와 HTTPS 인증서를 켜면 사용할 수 있습니다.'
                    : 'Unavailable: no Tailscale MagicDNS name on this Mac. Sign in to Tailscale and turn on MagicDNS and HTTPS certificates in the admin console to use it.'}</small>}
              </span>
            </label>
            {value === 'cloudflare' && !cloudflareReady && !status.enabled
              && <div className="ml-5 space-y-1.5 rounded-lg border border-dashed border-[var(--border-strong)] p-2.5">
              <p className="text-[var(--ink-secondary)]">{ko ? '이 방식은 cloudflared가 필요합니다. 터미널에서 설치한 뒤 다시 확인하세요.'
                : 'This mode needs cloudflared. Install it in a terminal, then check again.'}</p>
              <div className="flex items-center gap-1.5">
                <code className="min-w-0 flex-1 truncate rounded-md bg-zinc-900 px-2.5 py-1.5 font-mono text-[11px] text-zinc-100">{install}</code>
                <button type="button" className={button} aria-label={(ko ? '복사 ' : 'Copy ') + install} onClick={() => copy(install)}><Copy size={13}/></button>
                <button type="button" className={button} onClick={() => act(async () => {
                  const remote = await api.getRemoteStatus();
                  setStatus(remote);
                  setFeedback(remote.cloudflared_installed ? (ko ? 'cloudflared를 찾았습니다.' : 'cloudflared found.')
                    : (ko ? '아직 cloudflared를 찾지 못했습니다.' : 'cloudflared is still not installed.'));
                })}><RefreshCw size={13}/>{ko ? '다시 확인' : 'Check again'}</button>
              </div>
            </div>}
          </div>;
        })}
      </fieldset>
      <div className="space-y-1.5 text-[11px] text-[var(--ink-muted)]">
        <p>
        {ko ? '한 번 켜 두면 Mac이나 nocap을 재시작해도 원격 접속이 자동으로 다시 켜집니다.'
          : 'Once enabled, remote access turns itself back on whenever the Mac or nocap restarts.'}
        {mode === 'cloudflare' && (ko ? ' Cloudflare 주소는 nocap을 껐다 켜거나 업데이트해도 비공개 소켓(remote.sock)을 통해 그대로 유지되며, Mac을 재부팅할 때만 다시 페어링하면 됩니다.'
          : ' The Cloudflare address stays the same across nocap restarts and updates over a private socket (remote.sock); you only re-pair after a Mac reboot.')}
        </p>
        {status.tunnel_mode === 'cloudflare' && tailscaleReady && <>
          <p>{ko ? '휴대전화에서 Tailscale에 연결한 뒤 새 QR을 한 번 스캔하면 영구 HTTPS 주소를 사용할 수 있습니다.'
            : 'Connect your phone to Tailscale and scan a new QR once to use a permanent HTTPS address.'}</p>
          <button type="button" className={button} onClick={() => act(async () => {
            setStage(ko ? 'Tailscale HTTPS로 전환 중…' : 'Switching to Tailscale HTTPS…');
            if (status.enabled) setStatus(await api.disableRemote());
            setInvite(null);
            setJoinedId(null);
            setEndpoint('');
            setChoice('tailscale_serve');
            setStatus(await api.enableRemote({ bind_addr: '127.0.0.1', port, tunnel: 'tailscale_serve' }));
          })}>{ko ? 'Tailscale HTTPS로 전환' : 'Switch to Tailscale HTTPS'}</button>
        </>}
      </div>
      {direct && !status.enabled && <label className="flex items-center justify-between">{ko ? '수신 주소' : 'Listen address'}
        <select value={bindAddress} className={button + ' bg-[var(--surface)]'} onChange={e => setBind(e.target.value)}>
          <option>127.0.0.1</option>{status.tailscale_ip && <option>{status.tailscale_ip}</option>}
        </select></label>}
      {status.last_error && status.last_error !== actionError && (
        <Problem raw={status.last_error} ko={ko}>
          {status.enabled && mode === 'cloudflare' && !status.tunnel_url && (
            <button type="button" className={button + ' shrink-0'} onClick={() => act(async () => {
              setStage(ko ? 'Cloudflare 터널 연결 다시 확인 중…' : 'Re-checking Cloudflare tunnel…');
              const refreshed = await api.ensureRemote();
              setStatus(refreshed);
              if (refreshed.tunnel_url) {
                setFeedback(ko ? 'Cloudflare 터널이 연결되었습니다.' : 'Cloudflare tunnel is ready.');
              }
            })}><RefreshCw size={13}/>{ko ? '다시 확인' : 'Check again'}</button>
          )}
        </Problem>
      )}
      <div className="space-y-2.5">
        {direct && <label className="block">{ko ? '휴대전화에서 접속할 주소' : 'Endpoint reachable from your phone'}
          <input value={endpoint} onChange={e => setEndpoint(e.target.value)} placeholder={suggested || 'https://…'}
            className="mt-1 block w-full rounded-lg border border-[var(--border)] px-2.5 py-2"/></label>}
        {direct && endpoint.trim() && !validEndpoint(phoneEndpoint) && <p role="status">{ko ? 'HTTPS 주소 또는 Tailscale IPv4의 HTTP 주소를 입력하세요.'
          : 'Enter an HTTPS URL or an HTTP URL for your Tailscale IPv4 address.'}</p>}
        {direct && !endpoint.trim() && !validEndpoint(phoneEndpoint) && <p role="status" className="text-[var(--ink-muted)]">
          {ko ? '휴대전화에서 접속할 주소를 입력하면 QR을 만들 수 있습니다.' : 'Enter an endpoint your phone can reach to generate a QR.'}</p>}
        <fieldset className="space-y-1.5">
          <legend className="mb-1 font-medium">
            {ko ? '새 페어링 권한' : 'New pairing permissions'}
            <span className={tag.base + ' ml-1.5 ' + (level === 'approve' ? tag.ok : level === 'chat' ? tag.warn : tag.plain)}>{levels[level][ko ? 'ko' : 'en']}</span>
          </legend>
          <div className="grid grid-cols-2 gap-0.5 rounded-lg border border-[var(--border)] bg-[var(--surface-subtle)] p-0.5">
            {([[false, levels.view], [true, { ko: '채팅', en: 'Chat' }]] as const).map(([value, text]) => <label key={String(value)}
              className="cursor-pointer rounded-md py-1.5 text-center font-medium text-[var(--ink-muted)] has-[:checked]:bg-[var(--surface)] has-[:checked]:text-[var(--ink)] has-[:checked]:shadow-sm has-[:focus-visible]:ring-2 has-[:focus-visible]:ring-[var(--ink)]">
              <input type="radio" name="pair-level" className="sr-only" checked={write === value}
                onChange={() => { setWrite(value); setInvite(null); }}/>{ko ? text.ko : text.en}
            </label>)}
          </div>
          <button type="button" role="switch" aria-checked={grant.allow_approvals} disabled={!write}
            className="flex w-full items-center justify-between gap-3 rounded-lg border border-[var(--border)] px-2.5 py-2 text-left hover:bg-[var(--surface-hover)] disabled:opacity-45"
            onClick={() => { setApprovals(value => !value); setInvite(null); }}>
            <span className="font-medium">{ko ? '휴대전화에서 도구 승인 허용' : 'Allow tool approvals from the phone'}</span>
            <span aria-hidden="true" className={'relative h-5 w-9 shrink-0 rounded-full transition-colors ' + (grant.allow_approvals ? 'bg-[var(--ok-ink)]' : 'bg-[var(--border-strong)]')}>
              <span className={'absolute top-0.5 size-4 rounded-full bg-white shadow-sm transition-[left] ' + (grant.allow_approvals ? 'left-[18px]' : 'left-0.5')}/>
            </span>
          </button>
          <p className={level === 'chat' ? 'text-[var(--warn-ink)]' : 'text-[var(--ink-muted)]'}>
            {level === 'view' ? (ko ? '대화를 볼 수만 있습니다.' : 'The phone can only watch conversations.')
              : level === 'chat' ? (ko ? '메시지는 보낼 수 있지만 도구 승인은 Mac에서만 합니다. Mac 앞에 없으면 휴대전화에서 보낸 작업이 승인 대기에서 멈춥니다.'
                : 'The phone can send messages, but tool approvals stay on the Mac. Away from the Mac, a turn sent from the phone stops at the first approval.')
              : (ko ? '메시지 전송과 도구 승인을 모두 휴대전화에서 할 수 있어 작업이 Mac을 기다리지 않습니다.'
                : 'The phone can send messages and approve tool use, so a turn never waits on the Mac.')}</p>
        </fieldset>
        <button type="button" className={button} disabled={(direct && !validEndpoint(phoneEndpoint)) || (status.enabled && !status.listening) || needsInstall} onClick={() => act(async () => {
          setInvite(null);
          setJoinedId(null);
          let remote = status;
          if (!status.enabled) {
            setStage(direct ? (ko ? '게이트웨이 시작 중…' : 'Starting the gateway…')
              : (ko ? '터널 및 DNS 준비 중… 최대 25초' : 'Preparing the tunnel and DNS… up to 25 seconds'));
            remote = await api.enableRemote({ bind_addr: direct ? bindAddress : '127.0.0.1', port, tunnel: mode });
            setStatus(remote);
          } else if (mode === 'cloudflare' && !status.tunnel_url) {
            setStage(ko ? 'Cloudflare 터널 연결 확인 중…' : 'Verifying Cloudflare tunnel…');
          } else {
            setStage(ko ? '페어링 QR 생성 중…' : 'Generating the pairing QR…');
          }
          setKnown(remote.devices.map(d => d.device_id));
          const value = await api.createRemotePairing({ endpoint: direct ? phoneEndpoint : undefined,
            allow_write: grant.allow_write, allow_approvals: grant.allow_approvals });
          if (mode === 'cloudflare' && !remote.tunnel_url) {
            const refreshed = await api.getRemoteStatus().catch(() => remote);
            remote = refreshed;
            setStatus(refreshed);
          }
          setNow(Date.now()); setInvite(value);
        })}><QrCode size={15}/>{status.enabled ? (ko ? '페어링 QR 생성' : 'Generate pairing QR')
          : (ko ? '원격 접속 켜기 & QR 생성' : 'Enable remote access & generate QR')}</button>
        {needsInstall && <p role="status" className="text-[var(--warn-ink)]">
          {ko ? 'cloudflared를 설치하고 ‘다시 확인’을 누르면 켤 수 있습니다.' : 'Install cloudflared and press “Check again” to enable this.'}</p>}
        {busy && <p role="status" className="flex items-center gap-1.5">
          <LoaderCircle size={13} aria-hidden="true" className="shrink-0 animate-spin"/>{stage || (ko ? '처리 중…' : 'Working…')}</p>}
      </div>
      {invite && status.enabled && (joined ? <div role="status" className={'flex items-center gap-3 rounded-xl border p-4 ' + (joined.connected === true ? tag.ok : tag.warn)}>
        {joined.connected === true ? <CircleCheck size={28} aria-hidden="true" className="shrink-0"/>
          : <Smartphone size={28} aria-hidden="true" className="shrink-0"/>}
        <div className="min-w-0 flex-1">
          <p className="text-sm font-semibold">{joined.connected === true ? (ko ? '✓ 연결됨' : '✓ Connected')
            : joined.connected === false ? (ko ? '페어링 완료 · 앱 연결 대기 중…' : 'Paired · waiting for live socket…')
            : (ko ? '페어링 완료' : 'Paired')}</p>
          <p className="text-[var(--ink-secondary)]">{[joined.name, joined.allow_write ? (ko ? '채팅' : 'Chat') : (ko ? '보기 전용' : 'View only'),
            joined.allow_approvals && (ko ? '도구 승인' : 'Tool approvals')].filter(Boolean).join(' · ')}
            {ko ? ' — 권한은 아래에서 바로 바꿀 수 있습니다.' : ' — change permissions below at any time.'}</p>
        </div>
        <button type="button" className={button} onClick={() => setInvite(null)}>{ko ? '완료' : 'Done'}</button>
      </div> : seconds > 0 ? <div className="space-y-2 rounded-xl border border-[var(--border)] p-3">
        <PairingQR uri={invite.pair_uri} ko={ko}/>
        <p className="text-center text-[var(--ink-muted)]">{ko ? '만료까지' : 'Expires in'} {Math.floor(seconds / 60)}:{String(seconds % 60).padStart(2, '0')}</p>
        {copyValue(ko ? '주소' : 'Endpoint', invite.endpoint)}{copyValue(ko ? '페어링 코드' : 'Pairing code', invite.code)}
        <button type="button" className={button} onClick={() => copy(invite.pair_uri)}>
          <Copy size={13}/>{ko ? '페어링 링크 복사' : 'Copy Pairing Link'}</button>
      </div> : <p>{ko ? '초대가 만료되었습니다. 새 QR을 생성하세요.' : 'Invite expired. Generate a new QR.'}</p>)}
      <section className="space-y-2 border-t border-[var(--border)] pt-3">
        <h3 className="font-semibold">{ko ? '페어링된 기기' : 'Paired devices'}</h3>
        {devices.size === 0 ? <p className="text-[var(--ink-muted)]">{ko ? '등록된 기기가 없습니다.' : 'No paired devices.'}</p>
          : <ul className="space-y-1.5">{Array.from(devices.values(), d => {
            const revoking = failedRevocations.has(d.device_id);
            const toggles = [
              ['allow_write', ko ? '채팅' : 'Chat', d.allow_write],
              ['allow_approvals', ko ? '도구 승인' : 'Approvals', d.allow_approvals],
            ] as const;
            const online = isDeviceOnline(d, now);
            return <li key={d.device_id} className="flex flex-wrap items-center gap-x-2 gap-y-1.5 rounded-lg border border-[var(--border)] px-2.5 py-2">
              <div className="min-w-0 flex-1">
                <p className="flex items-center gap-1.5 font-medium">
                  <span aria-hidden="true" className="relative flex size-2 shrink-0">
                    {online && <span className="absolute inline-flex size-full animate-ping rounded-full bg-[var(--ok-ink)] opacity-60"/>}
                    <span className={'relative inline-flex size-2 rounded-full ' + (online ? 'bg-[var(--ok-ink)]' : 'bg-[var(--border-strong)]')}/>
                  </span>
                  <span className="truncate">{d.name}</span>
                </p>
                <p className="mt-0.5 flex flex-wrap items-center gap-x-1.5 gap-y-1 text-[10.5px] text-[var(--ink-muted)]">
                  <span className={online ? 'font-medium text-[var(--ok-ink)]' : ''}>{online ? (ko ? '온라인' : 'Online') : (ko ? '오프라인' : 'Offline')}</span>
                  <span>· {lastSeen(d.last_seen_at, now, ko)}</span>
                  {!d.allow_write && !d.allow_approvals && <span>· {ko ? '보기 전용' : 'View only'}</span>}
                  {!d.allow_approvals && <span className={tag.base + ' ' + tag.warn}>{ko ? '승인은 Mac에서만' : 'Approvals on Mac only'}</span>}
                </p>
              </div>
              {/* Edited in place, so changing a permission never needs a re-pair. */}
              {toggles.map(([field, label, on]) => <button key={field} type="button" role="switch" aria-checked={on} disabled={revoking}
                className="inline-flex items-center gap-1.5 rounded-full border border-[var(--border)] py-1 pl-1.5 pr-2.5 text-[11px] font-medium text-[var(--ink-muted)] hover:bg-[var(--surface-hover)] disabled:opacity-45 aria-checked:border-[var(--ok-ink)]/40 aria-checked:bg-[var(--ok-bg)] aria-checked:text-[var(--ok-ink)]"
                onClick={() => act(async () => {
                  // Only the toggled scope is sent, so a stale row cannot rewrite the other one.
                  const saved = await api.updateRemoteDevicePermissions(d.device_id,
                    field === 'allow_write' ? { allow_write: !on } : { allow_approvals: !on });
                  setStatus(current => current && { ...current,
                    devices: current.devices.map(device => device.device_id === saved.device_id ? saved : device) });
                })}>
                <span aria-hidden="true" className={'size-2 rounded-full ' + (on ? 'bg-[var(--ok-ink)]' : 'bg-[var(--border-strong)]')}/>{label}
              </button>)}
              <button type="button" className={button} onClick={() => act(async () => {
                failedRevocations.set(d.device_id, d);
                const result = await api.revokeRemoteDevice(d.device_id);
                setStatus(result.status);
                if (joined?.device_id === d.device_id) setInvite(null);
                if (!result.ok) throw Error(ko ? '해제 저장을 확인하지 못했습니다. 다시 시도하세요.' : 'Revocation could not be confirmed. Retry to save it.');
                // A successful save persists the complete current grant list.
                for (const id of failedRevocations.keys()) {
                  if (!result.status.devices.some(device => device.device_id === id)) failedRevocations.delete(id);
                }
              })}>{revoking ? (ko ? '해제 재시도' : 'Retry revoke') : (ko ? '해제' : 'Revoke')}</button>
            </li>;
          })}</ul>}
      </section>
      {isolation && <section className="space-y-2 border-t border-[var(--border)] pt-3">
        <div className="flex items-center justify-between gap-2">
          <h3 className="flex items-center gap-1.5 font-semibold">
            <ShieldCheck size={14} aria-hidden="true"/>
            {ko ? '계정 공유 안전 보호 (로컬 전용)' : 'Shared-account privacy guard (local only)'}
          </h3>
          <span className={tag.base + ' ' + (isolation.any_cloud_bridge_active ? tag.warn : tag.ok)}>
            {isolation.any_cloud_bridge_active ? (ko ? '외부 원격 감지' : 'Cloud bridge active') : (ko ? '안전' : 'Protected')}
          </span>
        </div>
        <p className="text-[11px] text-[var(--ink-muted)]">
          {ko ? 'nocap 모바일은 이 Mac 전용 게이트웨이로만 직접 연결되어 공유 계정의 다른 사용자에게 보이지 않습니다. 아래는 각 사 자체 클라우드 원격 제어 상태입니다.'
            : 'nocap Mobile connects directly to this Mac only and never shares sessions through a shared vendor cloud. Vendor remote-control status:'}
        </p>
        <ul className="space-y-1.5">
          <li className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border)] px-2.5 py-2">
            <div className="min-w-0 flex-1">
              <p className="flex items-center gap-1.5 font-medium">
                <span>Claude</span>
                <span className={tag.base + ' ' + (isolation.claude.cli_locked && isolation.claude.desktop_configs_locked && isolation.claude.active_remote_pids.length === 0 && !isolation.claude.needs_desktop_restart ? tag.ok : tag.warn)}>
                  {!isolation.claude.cli_locked || !isolation.claude.desktop_configs_locked
                    ? (ko ? '잠금 필요' : 'Unlocked')
                    : isolation.claude.active_remote_pids.length > 0
                      ? (ko ? `CLI 원격 ${isolation.claude.active_remote_pids.length}개` : `${isolation.claude.active_remote_pids.length} CLI remote`)
                      : isolation.claude.needs_desktop_restart
                        ? (ko ? 'Claude.app 재시작 필요' : 'Restart Claude.app')
                        : (ko ? '로컬 전용 잠금됨' : 'Locked local-only')}
                </span>
              </p>
              <p className="mt-0.5 text-[10.5px] text-[var(--ink-muted)]">
                {isolation.claude.needs_desktop_restart
                  ? (ko ? '설정은 차단되었으나 실행 중인 Claude.app을 재시작해야 클라우드 연결이 완전히 끊깁니다.' : 'Config locked; restart Claude.app to drop the active bridge.')
                  : (ko ? 'CLI · Claude.app · 격리 프로필 자동 차단 유지' : 'CLI, Claude.app, and isolated profiles auto-locked')}
              </p>
            </div>
            {(!isolation.claude.cli_locked || !isolation.claude.desktop_configs_locked || isolation.claude.active_remote_pids.length > 0) &&
              <button type="button" className={button} onClick={() => act(async () => {
                setIsolation(await api.runLocalIsolationAction('claude'));
                setFeedback(ko ? 'Claude 로컬 전용 잠금을 적용했습니다.' : 'Applied Claude local-only lockdown.');
              })}>{ko ? '잠금 적용' : 'Lock down'}</button>}
          </li>
          <li className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border)] px-2.5 py-2">
            <div className="min-w-0 flex-1">
              <p className="flex items-center gap-1.5 font-medium">
                <span>OpenAI Codex</span>
                <span className={tag.base + ' ' + (isolation.codex.active_remote_pids.length > 0 ? tag.warn : tag.ok)}>
                  {isolation.codex.active_remote_pids.length > 0
                    ? (ko ? `원격 제어 실행 중 (${isolation.codex.active_remote_pids.length})` : `Remote active (${isolation.codex.active_remote_pids.length})`)
                    : (ko ? '꺼짐' : 'Off')}
                </span>
              </p>
              <p className="mt-0.5 text-[10.5px] text-[var(--ink-muted)]">
                {isolation.codex.active_remote_pids.length > 0
                  ? (ko ? 'Codex 원격 제어 데몬이 실행 중입니다.' : 'A Codex remote-control daemon is running.')
                  : isolation.codex.app_local_executor_pids.length > 0
                    ? (ko ? '원격 제어 꺼짐 · ChatGPT.app 내장 실행기만 동작 중(종료하려면 ChatGPT.app 종료)' : 'Remote control off · ChatGPT.app local executor active (quit ChatGPT.app to stop)')
                    : isolation.codex.remote_projects_count > 0
                      ? (ko ? `외부 원격 프로젝트 기록 ${isolation.codex.remote_projects_count}건 (현재 데몬 꺼짐)` : `${isolation.codex.remote_projects_count} remote project record(s) (inactive)`)
                      : (ko ? '순수 로컬 stdio 모드만 사용 중' : 'Local stdio only')}
              </p>
            </div>
            {isolation.codex.active_remote_pids.length > 0 &&
              <button type="button" className={button} onClick={() => act(async () => {
                setIsolation(await api.runLocalIsolationAction('codex'));
                setFeedback(ko ? 'Codex 클라우드 원격 프로세스를 중지했습니다.' : 'Stopped Codex cloud remote process.');
              })}>{ko ? '원격 연결 중지' : 'Stop remote'}</button>}
          </li>
          <li className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border)] px-2.5 py-2">
            <div className="min-w-0 flex-1">
              <p className="flex items-center gap-1.5 font-medium">
                <span>Google Antigravity</span>
                <span className={tag.base + ' ' + (isolation.antigravity.active_remote_pids.length > 0 ? tag.warn : tag.ok)}>
                  {isolation.antigravity.active_remote_pids.length > 0
                    ? (ko ? `원격 데몬 실행 중 (${isolation.antigravity.active_remote_pids.length})` : `Remote daemon active (${isolation.antigravity.active_remote_pids.length})`)
                    : (ko ? '꺼짐' : 'Off')}
                </span>
              </p>
              <p className="mt-0.5 text-[10.5px] text-[var(--ink-muted)]">
                {ko ? 'agy 원격 제어 데몬 및 /remote-control 명령 차단됨' : 'agy remote-control daemon off; /remote-control blocked'}
              </p>
            </div>
            {isolation.antigravity.active_remote_pids.length > 0 &&
              <button type="button" className={button} onClick={() => act(async () => {
                setIsolation(await api.runLocalIsolationAction('antigravity'));
                setFeedback(ko ? 'Antigravity 원격 데몬을 중지했습니다.' : 'Stopped Antigravity remote daemon.');
              })}>{ko ? '원격 중지' : 'Stop remote'}</button>}
          </li>
        </ul>
      </section>}
    </fieldset> : <p hidden={!!loadError}>{ko ? '게이트웨이 상태 확인 중…' : 'Checking gateway status…'}</p>}
    {loadError && visible && <Problem raw={loadError} ko={ko}>
      <button className={button + ' shrink-0'} type="button" onClick={load}>{ko ? '다시 시도' : 'Retry'}</button>
    </Problem>}
    {error && visible && <Problem raw={error} ko={ko}/>}
    {feedback && <p role="status">{feedback}</p>}
  </dialog>;
}
