import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { CircleCheck, Copy, QrCode, RefreshCw, Smartphone, X } from 'lucide-react';
import qrcode from 'qrcode-generator';
import { api } from '../../api';
import type { RemoteDeviceInfo, RemotePairingInvite, RemoteStatus } from '../../types';
import type { Lang } from '../../i18n';

qrcode.stringToBytes = value => Array.from(new TextEncoder().encode(value));

const button = 'inline-flex items-center justify-center gap-1.5 rounded-lg border border-[var(--border)] px-2.5 py-1.5 text-xs font-medium hover:bg-[var(--surface-hover)] disabled:opacity-45';
const install = 'brew install cloudflared';

// What a newly paired phone may do. Chat is the default: a phone that can
// only watch has to be re-paired before it is of any use.
const levels = [
  { id: 'view', ko: '보기 전용', en: 'View only', allow_write: false, allow_approvals: false },
  { id: 'chat', ko: '채팅', en: 'Chat', allow_write: true, allow_approvals: false },
  { id: 'approve', ko: '채팅 + 승인', en: 'Chat + approvals', allow_write: true, allow_approvals: true },
] as const;

// The gateway can drop a device from its index before it saves the revocation.
const failedRevocations = new Map<string, RemoteDeviceInfo>();

function validEndpoint(value: string) {
  try {
    const url = new URL(value);
    if (url.username || url.password || url.search || url.hash) return false;
    if (url.protocol === 'https:') return true;
    if (url.protocol !== 'http:') return false;
    if (['localhost', '[::1]', '10.0.2.2'].includes(url.hostname)) return true;
    const octets = url.hostname.split('.').map(Number);
    return octets.length === 4 && octets.every(n => Number.isInteger(n) && n >= 0 && n <= 255) &&
      (octets[0] === 127 || (octets[0] === 100 && octets[1] >= 64 && octets[1] <= 127));
  } catch { return false; }
}

function PairingQR({ uri, ko }: { uri: string; ko: boolean }) {
  const matrix = useMemo(() => {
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
  }, [uri]);
  return <svg viewBox={`0 0 ${matrix.size} ${matrix.size}`} role="img" aria-label={ko ? '페어링 QR 코드' : 'Pairing QR code'}
    shapeRendering="crispEdges" className="mx-auto h-60 w-60 max-w-full rounded-lg">
    <rect width="100%" height="100%" fill="white"/><path d={matrix.path} fill="black"/>
  </svg>;
}

export default function RemotePairingModal({ lang, privacy, onClose }: { lang: Lang; privacy: boolean; onClose: () => void }) {
  const ko = lang === 'ko';
  const dialog = useRef<HTMLDialogElement>(null);
  const [status, setStatus] = useState<RemoteStatus | null>(null);
  const [invite, setInvite] = useState<RemotePairingInvite | null>(null);
  const [now, setNow] = useState(Date.now);
  const [choice, setChoice] = useState<RemoteStatus['tunnel_mode']>();
  const [bind, setBind] = useState('');
  const [endpoint, setEndpoint] = useState('');
  const [level, setLevel] = useState<typeof levels[number]['id']>('chat');
  // Devices that existed when the visible QR was made; anything else joined through it.
  const [known, setKnown] = useState<string[]>([]);
  const [reveal, setReveal] = useState(false);
  const [error, setError] = useState('');
  const [loadError, setLoadError] = useState('');
  const [feedback, setFeedback] = useState('');
  const [busy, setBusy] = useState(false);
  const generation = useRef(0);
  const locked = useRef(false);
  const visible = !privacy || reveal;
  const load = useCallback(async () => {
    if (locked.current) return;
    const ticket = ++generation.current;
    try {
      const remote = await api.getRemoteStatus();
      if (ticket !== generation.current) return;
      setStatus(remote);
      setLoadError('');
      if (!remote.enabled) setInvite(null);
    } catch (e) { if (ticket === generation.current) setLoadError(String(e)); }
  }, []);
  useEffect(() => {
    dialog.current?.showModal();
    void load();
    const timer = window.setInterval(load, 5000);
    return () => { window.clearInterval(timer); ++generation.current; };
  }, [load]);
  useEffect(() => {
    if (!invite) return;
    const timer = window.setInterval(() => setNow(Date.now()), 500);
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
    finally { locked.current = false; setBusy(false); }
  }
  const seconds = invite ? Math.max(0, Math.ceil((Date.parse(invite.expires_at) - now) / 1000)) : 0;
  const bindAddress = bind === '127.0.0.1' ? bind : status?.tailscale_ip || '127.0.0.1';
  const mode = status?.enabled ? status.tunnel_mode || 'none'
    : choice ?? (status?.cloudflared_installed ? 'cloudflare' : 'none');
  const direct = mode === 'none';
  const port = status?.port || 4748;
  const listenAddress = status?.enabled ? status.bind_address : bindAddress;
  const suggested = listenAddress === status?.tailscale_ip ? `http://${listenAddress}:${port}`
    : status?.tailscale_dns ? `https://${status.tailscale_dns}` : '';
  const phoneEndpoint = endpoint.trim() || suggested;
  const grant = levels.find(l => l.id === level) ?? levels[1];
  const joined = invite && status?.enabled ? status.devices.find(d => !known.includes(d.device_id)) : undefined;
  const awaiting = !!invite && !joined && seconds > 0;
  useEffect(() => {
    // Poll faster than the idle cadence so the scan is acknowledged promptly.
    if (!awaiting) return;
    const timer = window.setInterval(load, 1500);
    return () => window.clearInterval(timer);
  }, [awaiting, load]);
  const devices = new Map(status?.devices.map(d => [d.device_id, d]));
  for (const [id, device] of failedRevocations) devices.set(id, device);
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
        <div><strong>{ko ? '원격 게이트웨이' : 'Remote gateway'}</strong>
          <p className="text-[var(--ink-muted)]">{status.listening ? `${status.bind_address}:${status.port}`
            : status.enabled ? (ko ? '연결 대기 중' : 'Waiting for listener') : (ko ? '꺼짐' : 'Off')}</p></div>
        {status.enabled && <button type="button" className={button} onClick={() => act(async () => {
          setStatus(await api.disableRemote()); setEndpoint(''); setInvite(null);
        })}>{ko ? '원격 접속 끄기' : 'Disable remote access'}</button>}
      </div>
      <fieldset disabled={status.enabled} className="space-y-2">
        <legend className="mb-1 font-semibold">{ko ? '접속 방식' : 'Connection mode'}</legend>
        {([
          ['cloudflare', ko ? '어디서나 접속' : 'Connect from anywhere',
            ko ? 'Cloudflare HTTPS 터널 · 폰에 VPN 없이 QR 스캔' : 'Cloudflare HTTPS tunnel · scan the QR without a phone VPN'],
          ['tailscale_serve', 'Tailscale HTTPS', ko ? 'tailscale serve · 내 테일넷 전용' : 'Tailscale Serve · your tailnet only'],
          ['none', ko ? '로컬/직접 지정' : 'Local / custom endpoint', ''],
        ] as const).map(([value, label, description]) => value === 'cloudflare' && !status.cloudflared_installed
          ? <div key={value} className="space-y-1.5 rounded-lg border border-dashed border-[var(--border-strong)] p-2.5">
            <p>{label}<small className="block text-[var(--ink-muted)]">{description}</small></p>
            {!status.enabled && <>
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
            </>}
          </div>
          : <label key={value} className="flex items-start gap-2">
            <input type="radio" name="remote-mode" checked={mode === value}
              onChange={() => { setChoice(value); setInvite(null); }}/>
            <span>{label}{description && <small className="block text-[var(--ink-muted)]">{description}</small>}</span>
          </label>)}
      </fieldset>
      {direct && !status.enabled && <label className="flex items-center justify-between">{ko ? '수신 주소' : 'Listen address'}
        <select value={bindAddress} className={button + ' bg-[var(--surface)]'} onChange={e => setBind(e.target.value)}>
          <option>127.0.0.1</option>{status.tailscale_ip && <option>{status.tailscale_ip}</option>}
        </select></label>}
      {status.last_error && <p role="alert" className="text-[var(--danger-ink)]">{status.last_error}</p>}
      <div className="space-y-2.5">
        {direct && <label className="block">{ko ? '휴대전화에서 접속할 주소' : 'Endpoint reachable from your phone'}
          <input value={endpoint} onChange={e => setEndpoint(e.target.value)} placeholder={suggested || 'https://…'}
            className="mt-1 block w-full rounded-lg border border-[var(--border)] px-2.5 py-2"/></label>}
        {direct && endpoint.trim() && !validEndpoint(phoneEndpoint) && <p role="status">{ko ? 'HTTPS 주소 또는 Tailscale IPv4의 HTTP 주소를 입력하세요.'
          : 'Enter an HTTPS URL or an HTTP URL for your Tailscale IPv4 address.'}</p>}
        {direct && !endpoint.trim() && !validEndpoint(phoneEndpoint) && <p role="status" className="text-[var(--ink-muted)]">
          {ko ? '휴대전화에서 접속할 주소를 입력하면 QR을 만들 수 있습니다.' : 'Enter an endpoint your phone can reach to generate a QR.'}</p>}
        <fieldset className="space-y-1.5">
          <legend className="mb-1 font-medium">{ko ? '새 페어링 권한' : 'New pairing permissions'}</legend>
          <div className="grid grid-cols-3 gap-0.5 rounded-lg border border-[var(--border)] bg-[var(--surface-subtle)] p-0.5">
            {levels.map(l => <label key={l.id} className="cursor-pointer rounded-md py-1.5 text-center font-medium text-[var(--ink-muted)] has-[:checked]:bg-[var(--surface)] has-[:checked]:text-[var(--ink)] has-[:checked]:shadow-sm has-[:focus-visible]:ring-2 has-[:focus-visible]:ring-[var(--ink)]">
              <input type="radio" name="pair-level" className="sr-only" checked={level === l.id}
                onChange={() => { setLevel(l.id); setInvite(null); }}/>{ko ? l.ko : l.en}
            </label>)}
          </div>
          <p className="text-[var(--ink-muted)]">{level === 'view' ? (ko ? '대화를 볼 수만 있습니다.' : 'The phone can only watch conversations.')
            : level === 'chat' ? (ko ? '메시지 전송과 설정 변경을 할 수 있습니다. 도구 승인은 Mac에서 합니다.' : 'The phone can send messages and change settings. Tool approvals stay on the Mac.')
            : (ko ? '메시지 전송과 도구 승인을 모두 휴대전화에서 할 수 있습니다.' : 'The phone can send messages and approve tool use.')}</p>
        </fieldset>
        <button type="button" className={button} disabled={(direct && !validEndpoint(phoneEndpoint)) || (status.enabled && !status.listening)} onClick={() => act(async () => {
          setInvite(null);
          let remote = status;
          if (!status.enabled) {
            remote = await api.enableRemote({ bind_addr: direct ? bindAddress : '127.0.0.1', port, tunnel: mode });
            setStatus(remote);
          }
          const value = await api.createRemotePairing({ endpoint: direct ? phoneEndpoint : undefined,
            allow_write: grant.allow_write, allow_approvals: grant.allow_approvals });
          setKnown(remote.devices.map(d => d.device_id));
          setNow(Date.now()); setInvite(value);
        })}><QrCode size={15}/>{status.enabled ? (ko ? '페어링 QR 생성' : 'Generate pairing QR')
          : (ko ? '원격 접속 켜기 & QR 생성' : 'Enable remote access & generate QR')}</button>
        {busy && <p role="status">{ko ? '처리 중…' : 'Working…'}</p>}
      </div>
      {invite && status.enabled && (joined ? <div role="status" className="flex items-center gap-3 rounded-xl border border-[var(--ok-ink)]/30 bg-[var(--ok-bg)] p-4">
        <CircleCheck size={28} aria-hidden="true" className="shrink-0 text-[var(--ok-ink)]"/>
        <div className="min-w-0 flex-1">
          <p className="truncate text-sm font-semibold">✓ {joined.name} {ko ? '연결됨' : 'connected'}</p>
          <p className="text-[var(--ink-secondary)]">{[joined.allow_write ? (ko ? '채팅' : 'Chat') : (ko ? '보기 전용' : 'View only'),
            joined.allow_approvals && (ko ? '승인' : 'Approvals')].filter(Boolean).join(' · ')}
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
              ['allow_approvals', ko ? '승인' : 'Approvals', d.allow_approvals],
            ] as const;
            return <li key={d.device_id} className="flex flex-wrap items-center gap-x-2 gap-y-1.5 rounded-lg border border-[var(--border)] px-2.5 py-2">
              <span className="min-w-0 flex-1 truncate font-medium">{d.name}
                {!d.allow_write && !d.allow_approvals && <span className="ml-1.5 text-[10px] font-normal text-[var(--ink-muted)]">{ko ? '보기 전용' : 'View only'}</span>}</span>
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
    </fieldset> : <p hidden={!!loadError}>{ko ? '게이트웨이 상태 확인 중…' : 'Checking gateway status…'}</p>}
    {loadError && visible && <div role="alert" className="mt-2 flex items-center justify-between gap-2 text-[var(--danger-ink)]">
      <span>{loadError}</span><button className={button} type="button" onClick={load}>{ko ? '다시 시도' : 'Retry'}</button>
    </div>}
    {error && visible && <p role="alert" className="mt-2 text-[var(--danger-ink)]">{error}</p>}
    {feedback && <p role="status">{feedback}</p>}
  </dialog>;
}
