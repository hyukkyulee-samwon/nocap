import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Copy, QrCode, Smartphone, X } from 'lucide-react';
import qrcode from 'qrcode-generator';
import { api } from '../../api';
import type { RemoteDeviceInfo, RemotePairingInvite, RemoteStatus } from '../../types';
import type { Lang } from '../../i18n';

qrcode.stringToBytes = value => Array.from(new TextEncoder().encode(value));

const button = 'inline-flex items-center justify-center gap-1.5 rounded-lg border border-[var(--border)] px-2.5 py-1.5 text-xs font-medium hover:bg-[var(--surface-hover)] disabled:opacity-45';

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
    shapeRendering="crispEdges" className="mx-auto w-52 max-w-full">
    <rect width="100%" height="100%" fill="white"/><path d={matrix.path} fill="black"/>
  </svg>;
}

export default function RemotePairingModal({ lang, privacy, onClose }: { lang: Lang; privacy: boolean; onClose: () => void }) {
  const ko = lang === 'ko';
  const dialog = useRef<HTMLDialogElement>(null);
  const [status, setStatus] = useState<RemoteStatus | null>(null);
  const [invite, setInvite] = useState<RemotePairingInvite | null>(null);
  const [now, setNow] = useState(Date.now);
  const [bind, setBind] = useState('');
  const [endpoint, setEndpoint] = useState('');
  const [write, setWrite] = useState(false);
  const [approvals, setApprovals] = useState(false);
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
  const loopback = status?.listening && status.bind_address === '127.0.0.1';
  const directEndpoint = status?.tailscale_ip ? `http://${status.tailscale_ip}:${status.port}` : '';
  const serveEndpoint = status?.suggested_endpoint?.startsWith('https://') ? status.suggested_endpoint
    : status?.tailscale_dns ? `https://${status.tailscale_dns}` : '';
  const suggested = loopback ? serveEndpoint : directEndpoint || serveEndpoint;
  const phoneEndpoint = endpoint.trim() || suggested;
  const usableEndpoint = validEndpoint(phoneEndpoint);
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
        <button type="button" role="switch" aria-checked={status.enabled} aria-label={ko ? '원격 게이트웨이' : 'Remote gateway'}
          className="w-10 rounded-full bg-zinc-400 p-0.5 aria-checked:bg-emerald-600"
          onClick={() => act(async () => {
            const remote = status.enabled ? await api.disableRemote() : await api.enableRemote({
              bind_addr: bindAddress, port: status.port || 4748,
            });
            setStatus(remote); setEndpoint(''); setInvite(null);
          })}><span className={'block h-4 w-4 rounded-full bg-white transition-transform ' + (status.enabled ? 'translate-x-5' : '')}/></button>
      </div>
      {!status.enabled && <label className="flex items-center justify-between">{ko ? '수신 주소' : 'Listen address'}
        <select value={bindAddress} className={button + ' bg-[var(--surface)]'} onChange={e => setBind(e.target.value)}>
          <option>127.0.0.1</option>{status.tailscale_ip && <option>{status.tailscale_ip}</option>}
        </select></label>}
      <div className="space-y-1 rounded-lg bg-[var(--surface-subtle)] p-3">
        <p>Tailscale IPv4 · {status.tailscale_ip || (ko ? '감지되지 않음' : 'Undetected')}</p>
        <p>MagicDNS · {status.tailscale_dns || '—'}</p>
        {loopback && <>
          <p role="status">{ko ? '현재 Mac 내부에서만 수신합니다. 휴대전화에서 연결하려면 Tailscale Serve를 설정하고 HTTPS 주소를 확인하세요.'
            : 'This gateway listens only on the Mac. Configure Tailscale Serve and verify its HTTPS URL from your phone.'}</p>
          <code className="block break-all pt-1 text-[11px]">tailscale serve --bg http://127.0.0.1:{status.port || 4748}</code>
        </>}
      </div>
      {status.last_error && <p role="alert" className="text-[var(--danger-ink)]">{status.last_error}</p>}
      {status.enabled && <div className="space-y-2.5">
        <label className="block">{ko ? '휴대전화에서 접속할 주소' : 'Endpoint reachable from your phone'}
          <input value={endpoint} onChange={e => setEndpoint(e.target.value)} placeholder={suggested}
            className="mt-1 block w-full rounded-lg border border-[var(--border)] px-2.5 py-2"/></label>
        {endpoint.trim() && !usableEndpoint && <p role="status">{ko ? 'HTTPS 주소 또는 Tailscale IPv4의 HTTP 주소를 입력하세요.'
          : 'Enter an HTTPS URL or an HTTP URL for your Tailscale IPv4 address.'}</p>}
        <div className="flex gap-4">
          <label><input type="checkbox" checked={write} onChange={e => setWrite(e.target.checked)}/> {ko ? '원격 채팅 및 설정 허용' : 'Allow remote chat & settings'}</label>
          <label><input type="checkbox" checked={approvals} onChange={e => setApprovals(e.target.checked)}/> {ko ? '원격 도구 승인 허용' : 'Allow remote tool approvals'}</label>
        </div>
        <button type="button" className={button} disabled={!status.listening || !usableEndpoint} onClick={() => act(async () => {
          const value = await api.createRemotePairing({ endpoint: phoneEndpoint,
            allow_write: write, allow_approvals: approvals });
          setNow(Date.now()); setInvite(value);
        })}><QrCode size={15}/>{ko ? '페어링 QR 생성' : 'Generate pairing QR'}</button>
      </div>}
      {invite && status.enabled && (seconds > 0 ? <div className="space-y-2 rounded-xl border border-[var(--border)] p-3">
        <PairingQR uri={invite.pair_uri} ko={ko}/>
        <p className="text-center text-[var(--ink-muted)]">{ko ? '만료까지' : 'Expires in'} {Math.floor(seconds / 60)}:{String(seconds % 60).padStart(2, '0')}</p>
        {copyValue(ko ? '주소' : 'Endpoint', invite.endpoint)}{copyValue(ko ? '페어링 코드' : 'Pairing code', invite.code)}
        <button type="button" className={button} onClick={() => copy(invite.pair_uri)}>
          <Copy size={13}/>{ko ? '페어링 링크 복사' : 'Copy Pairing Link'}</button>
      </div> : <p>{ko ? '초대가 만료되었습니다. 새 QR을 생성하세요.' : 'Invite expired. Generate a new QR.'}</p>)}
      <section className="space-y-2 border-t border-[var(--border)] pt-3">
        <h3 className="font-semibold">{ko ? '페어링된 기기' : 'Paired devices'}</h3>
        {devices.size === 0 ? <p className="text-[var(--ink-muted)]">{ko ? '등록된 기기가 없습니다.' : 'No paired devices.'}</p>
          : <table className="w-full"><tbody>{Array.from(devices.values(), d => <tr key={d.device_id}>
            <th scope="row" className="py-1.5 text-left font-medium">{d.name}
              <span className="block text-[10px] font-normal">{[d.allow_write && (ko ? '전송' : 'Write'), d.allow_approvals && (ko ? '승인' : 'Approvals')].filter(Boolean).join(' · ') || (ko ? '읽기 전용' : 'Read only')}</span></th>
            <td className="text-right"><button type="button" className={button} onClick={() => act(async () => {
              failedRevocations.set(d.device_id, d);
              const result = await api.revokeRemoteDevice(d.device_id);
              setStatus(result.status);
              if (!result.ok) throw Error(ko ? '해제 저장을 확인하지 못했습니다. 다시 시도하세요.' : 'Revocation could not be confirmed. Retry to save it.');
              // A successful save persists the complete current grant list.
              for (const id of failedRevocations.keys()) {
                if (!result.status.devices.some(device => device.device_id === id)) failedRevocations.delete(id);
              }
            })}>{failedRevocations.has(d.device_id) ? (ko ? '해제 재시도' : 'Retry revoke') : (ko ? '해제' : 'Revoke')}</button></td>
          </tr>)}</tbody></table>}
      </section>
    </fieldset> : <p hidden={!!loadError}>{ko ? '게이트웨이 상태 확인 중…' : 'Checking gateway status…'}</p>}
    {loadError && visible && <div role="alert" className="mt-2 flex items-center justify-between gap-2 text-[var(--danger-ink)]">
      <span>{loadError}</span><button className={button} type="button" onClick={load}>{ko ? '다시 시도' : 'Retry'}</button>
    </div>}
    {error && visible && <p role="alert" className="mt-2 text-[var(--danger-ink)]">{error}</p>}
    {feedback && <p role="status">{feedback}</p>}
  </dialog>;
}
