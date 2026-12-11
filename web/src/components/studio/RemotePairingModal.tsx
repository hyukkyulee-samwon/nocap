import { memo, useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { CircleCheck, Copy, LoaderCircle, QrCode, RefreshCw, ShieldCheck, Smartphone, X } from 'lucide-react';
import qrcode from 'qrcode-generator';
import { api } from '../../api';
import type { LocalIsolationReport, RemoteDeviceInfo, RemotePairingInvite, RemoteStatus } from '../../types';
import type { Lang } from '../../i18n';

qrcode.stringToBytes = v => Array.from(new TextEncoder().encode(v));
const BTN = 'te-key inline-flex cursor-pointer items-center justify-center gap-1.5 rounded-[6px] px-2.5 py-1.5 text-xs font-medium disabled:opacity-45';
const CARD_ROW = 'flex flex-wrap items-center gap-x-2 gap-y-1.5 rounded-[7px] border border-[var(--border)] bg-[var(--surface-subtle)] px-2.5 py-2';
const INSTALL = 'brew install cloudflared';
const TAG = { base: 'inline-flex items-center rounded-[4px] border px-1.5 py-px font-mono text-[10px] font-medium leading-4', ok: 'border-[var(--ok-border)] bg-[var(--ok-bg)] text-[var(--ok-ink)]', warn: 'border-[var(--warn-border)] bg-[var(--warn-bg)] text-[var(--warn-ink)]', plain: 'border-[var(--border)] text-[var(--ink-muted)]' };
const LEVELS = { view: ['보기 전용', 'View only'], chat: ['채팅만', 'Chat only'], approve: ['채팅 + 도구 승인', 'Chat + tool approvals'] } as const;
const isDeviceOnline = (d: RemoteDeviceInfo, now: number) => (typeof d.connected === 'boolean' ? d.connected : !!d.last_seen_at && now - Date.parse(d.last_seen_at) < 60_000);
function lastSeen(value: string | undefined, now: number, ko: boolean) {
  const at = value ? Date.parse(value) : NaN; if (Number.isNaN(at)) return ko ? '활동 기록 없음' : 'No activity yet';
  const age = Math.max(0, now - at); if (age < 60_000) return ko ? '마지막 활동 · 방금' : 'Last active just now';
  const m = Math.floor(age / 60_000), [n, u] = m < 60 ? [m, ko ? '분' : 'm'] : m < 1440 ? [Math.floor(m / 60), ko ? '시간' : 'h'] : [Math.floor(m / 1440), ko ? '일' : 'd'];
  return ko ? `마지막 활동 · ${n}${u} 전` : `Last active ${n}${u} ago`;
}
const PROBLEMS: [RegExp, string, string][] = [
  [/rate.?limit|\b429\b/i, 'Cloudflare 빠른 터널 생성 제한 중입니다. 1–2분 뒤 다시 시도하거나 Tailscale HTTPS를 사용하세요.', 'Cloudflare is rate-limiting quick tunnels. Retry shortly or use Tailscale HTTPS.'],
  [/MagicDNS/i, 'Tailscale MagicDNS를 사용할 수 없습니다. 관리 콘솔(DNS)에서 MagicDNS와 HTTPS 인증서를 켜 주세요.', 'Tailscale MagicDNS unavailable. Enable MagicDNS and HTTPS certs in Tailscale DNS settings.'],
  [/\b443\b/, 'Tailscale Serve가 443 포트를 이미 사용 중입니다. `tailscale serve status`로 확인하거나 Cloudflare 터널을 사용하세요.', 'Tailscale Serve already uses port 443. Check `tailscale serve status` or use Cloudflare quick tunnel.'],
  [/tailnet-only route|Tailscale Serve/i, 'Tailscale Serve 주소를 열지 못했습니다. 연결 및 HTTPS 인증서 설정을 확인하세요.', 'Tailscale Serve could not publish the address. Check Tailscale connection and HTTPS certs.'],
  [/could not start cloudflared/i, 'cloudflared를 실행하지 못했습니다. `brew install cloudflared`로 설치하세요.', 'Could not start cloudflared. Install via `brew install cloudflared`.'],
  [/cloudflared stopped/i, 'Cloudflare 터널이 끊겼습니다. 원격 접속을 다시 켜고 휴대전화를 재페어링하세요.', 'Cloudflare tunnel stopped. Re-enable remote access and re-pair your phone.'],
  [/cloudflared|cloudflare/i, 'Cloudflare 터널을 열지 못했습니다. 인터넷을 확인하거나 Tailscale HTTPS를 사용하세요.', 'Cloudflare tunnel timed out. Check your network or use Tailscale HTTPS.'],
  [/listener is disabled/i, '원격 접속이 꺼져 있습니다. 다시 켠 뒤 QR을 생성하세요.', 'Remote access is off. Enable it first.'],
  [/listener already running/i, '원격 접속이 이미 켜져 있습니다. 창을 다시 열어 주세요.', 'Remote access is already on. Reopen this window.'],
  [/invalid pairing endpoint|allow_loopback/i, '휴대전화가 접속할 수 없는 주소입니다. HTTPS 또는 Tailscale IP를 입력하세요.', 'Unreachable endpoint. Enter an HTTPS URL or Tailscale IP.'],
  [/failed to fetch|networkerror|load failed/i, 'nocap 서버에 연결할 수 없습니다. 앱 실행 여부를 확인하세요.', 'Could not reach nocap server. Check that nocap is running.'],
];
const bare = (raw: string) => raw.replace(/^\w*Error:\s*/, ''), failedRevocations = new Map<string, RemoteDeviceInfo>();
const Tag = ({ tone, cls = '', children }: { tone: string; cls?: string; children: ReactNode }) => <span className={`${TAG.base} ${tone} ${cls}`}>{children}</span>;
function Problem({ raw, ko, children }: { raw: string; ko: boolean; children?: ReactNode }) {
  const detail = bare(raw), hit = PROBLEMS.find(([re]) => re.test(detail));
  return <div role="alert" className="mt-2 flex items-start justify-between gap-2 text-[var(--danger-ink)]"><p className="min-w-0">{hit ? hit[ko ? 1 : 2] : detail}{hit && <small className="block break-words text-[10px] opacity-70">{detail}</small>}</p>{children}</div>;
}
function validEndpoint(value: string) {
  try {
    const u = new URL(value); if (u.username || u.password || u.search || u.hash) return false;
    const h = u.hostname.replace(/\.+$/, '');
    if (h === 'localhost' || h === '[::1]' || h.startsWith('127.') || /^\[::ffff:7f[0-9a-f]{2}:[0-9a-f]+\]$/.test(h)) return false;
    if (u.protocol === 'https:') return true;
    if (u.protocol !== 'http:') return false;
    if (h === '10.0.2.2') return true;
    const o = u.hostname.split('.').map(Number); return o.length === 4 && o.every(n => Number.isInteger(n) && n >= 0 && n <= 255) && o[0] === 100 && o[1] >= 64 && o[1] <= 127;
  } catch { return false; }
}
const PairingQR = memo(function PairingQR({ uri, ko }: { uri: string; ko: boolean }) {
  const matrix = useMemo(() => {
    try {
      const qr = qrcode(0, 'M'); qr.addData(uri); qr.make();
      const size = qr.getModuleCount(), mods: string[] = [];
      for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) if (qr.isDark(y, x)) mods.push(`M${x + 4} ${y + 4}h1v1h-1z`);
      return { size: size + 8, path: mods.join('') };
    } catch { return null; }
  }, [uri]);
  if (!matrix) return <p role="status">{ko ? 'URL이 너무 길어 QR을 만들 수 없습니다. 아래 링크를 복사하세요.' : 'URL too long for QR. Copy the link below.'}</p>;
  return <svg viewBox={`0 0 ${matrix.size} ${matrix.size}`} role="img" aria-label={ko ? '페어링 QR 코드' : 'Pairing QR code'} shapeRendering="crispEdges" className="mx-auto h-60 w-60 max-w-full rounded-lg"><rect width="100%" height="100%" fill="white"/><path d={matrix.path} fill="black"/></svg>;
});

export default function RemotePairingModal({ lang, privacy, onClose }: { lang: Lang; privacy: boolean; onClose: () => void }) {
  const ko = lang === 'ko', t = (k: string, e: string) => (ko ? k : e);
  const dialog = useRef<HTMLDialogElement>(null), bgPressed = useRef(false), gen = useRef(0), locked = useRef(false), polling = useRef<number | null>(null);
  const [status, setStatus] = useState<RemoteStatus | null>(null), [isolation, setIsolation] = useState<LocalIsolationReport | null>(null);
  const [pairing, setPairing] = useState<{ invite: RemotePairingInvite; known: string[]; joinedId: string | null } | null>(null);
  const [cfg, setCfg] = useState<{ choice?: RemoteStatus['tunnel_mode']; bind: string; endpoint: string; write: boolean; approvals: boolean }>({ bind: '', endpoint: '', write: true, approvals: true });
  const [now, setNow] = useState(Date.now), [reveal, setReveal] = useState(false), [loadError, setLoadError] = useState('');
  const [op, setOp] = useState({ busy: false, stage: '', error: '', feedback: '' }), visible = !privacy || reveal;
  const load = useCallback(async () => {
    if (locked.current || polling.current !== null) return;
    const ticket = ++gen.current; polling.current = ticket;
    try { const remote = await api.getRemoteStatus(); if (ticket !== gen.current) return; setStatus(remote); setLoadError(''); if (!remote.enabled) setPairing(null); }
    catch (e) { if (ticket === gen.current) setLoadError(String(e)); }
    finally { if (polling.current === ticket) polling.current = null; }
  }, []);
  useEffect(() => {
    if (dialog.current && !dialog.current.open) dialog.current.showModal();
    let alive = true; void load();
    api.getLocalIsolation().then(iso => { if (alive) setIsolation(iso); }, () => {});
    return () => { alive = false; ++gen.current; polling.current = null; };
  }, [load]);
  const invite = pairing?.invite ?? null, seconds = invite ? Math.max(0, Math.ceil((Date.parse(invite.expires_at) - now) / 1000)) : 0;
  const joined = pairing && status?.enabled ? status.devices.find(d => (pairing.joinedId !== null ? d.device_id === pairing.joinedId : !pairing.known.includes(d.device_id))) : undefined;
  const detectedId = joined?.device_id, awaiting = !!invite && (joined ? joined.connected === false : seconds > 0);
  useEffect(() => { const id = window.setInterval(load, awaiting ? 1500 : 5000); return () => clearInterval(id); }, [awaiting, load]);
  useEffect(() => { const id = window.setInterval(() => setNow(Date.now()), invite ? 1000 : 10_000); return () => clearInterval(id); }, [invite]);
  useEffect(() => { if (!pairing) return; if (detectedId && pairing.joinedId === null) setPairing(p => p && { ...p, joinedId: detectedId }); else if (pairing.joinedId !== null && !detectedId) setPairing(null); }, [pairing, detectedId]);
  const setStage = (stage: string) => setOp(s => ({ ...s, stage })), setFeedback = (feedback: string) => setOp(s => ({ ...s, feedback }));
  async function act(fn: () => Promise<void>) {
    if (locked.current) return;
    locked.current = true; ++gen.current; setOp({ busy: true, stage: '', error: '', feedback: '' });
    try { await fn(); } catch (e) { setOp(s => ({ ...s, error: String(e) })); }
    finally { locked.current = false; setOp(s => ({ ...s, busy: false, stage: '' })); setNow(Date.now()); }
  }
  const bindAddr = cfg.bind === '127.0.0.1' ? cfg.bind : status?.tailscale_ip || '127.0.0.1', tsReady = !!status?.tailscale_dns?.trim(), cfReady = !!status?.cloudflared_installed;
  const mode = status?.enabled ? status.tunnel_mode || 'none' : (cfg.choice === 'tailscale_serve' && !tsReady ? undefined : cfg.choice) ?? (tsReady ? 'tailscale_serve' : 'cloudflare');
  const direct = mode === 'none', needsInstall = mode === 'cloudflare' && !status?.enabled && !cfReady, port = status?.port || 4748;
  const listenAddr = status?.enabled ? status.bind_address : bindAddr, suggested = listenAddr && listenAddr === status?.tailscale_ip ? `http://${listenAddr}:${port}` : '';
  const phoneEndpoint = cfg.endpoint.trim() || suggested, grant = { allow_write: cfg.write, allow_approvals: cfg.write && cfg.approvals };
  const level = !cfg.write ? 'view' : cfg.approvals ? 'approve' : 'chat', actionError = bare(op.error);
  const deviceList = useMemo(() => { const m = new Map(status?.devices.map(d => [d.device_id, d])); for (const [id, d] of failedRevocations) if (!m.has(id)) m.set(id, { ...d, connected: false }); return Array.from(m.values()); }, [status?.devices]);
  const copy = async (v: string) => { try { await navigator.clipboard.writeText(v); setFeedback(t('복사됨', 'Copied')); } catch { setOp(s => ({ ...s, error: t('복사 실패', 'Copy failed') })); } };
  const copyRow = (lbl: string, val: string) => <div className="flex items-center gap-2"><div className="min-w-0 flex-1"><p className="text-[10px] text-[var(--ink-muted)]">{lbl}</p><code className="break-all">{val}</code></div><button type="button" className={BTN} aria-label={t('복사 ', 'Copy ') + lbl} onClick={() => copy(val)}><Copy size={13}/></button></div>;
  const isoRows = isolation && [
    { key: 'claude' as const, title: 'Claude', ok: isolation.claude.cli_locked && isolation.claude.desktop_configs_locked && !isolation.claude.active_remote_pids.length && !isolation.claude.needs_desktop_restart,
      badge: !isolation.claude.cli_locked || !isolation.claude.desktop_configs_locked ? t('잠금 필요', 'Unlocked') : isolation.claude.active_remote_pids.length > 0 ? t(`CLI 원격 ${isolation.claude.active_remote_pids.length}개`, `${isolation.claude.active_remote_pids.length} CLI remote`) : isolation.claude.needs_desktop_restart ? t('Claude.app 재시작 필요', 'Restart Claude.app') : t('로컬 전용 잠금됨', 'Locked local-only'),
      detail: isolation.claude.needs_desktop_restart ? t('Claude.app을 재시작해야 클라우드 연결이 완전히 끊깁니다.', 'Restart Claude.app to drop the active bridge.') : t('CLI · Claude.app · 격리 프로필 자동 차단 유지', 'CLI, Claude.app, and isolated profiles auto-locked'),
      canAct: !isolation.claude.cli_locked || !isolation.claude.desktop_configs_locked || isolation.claude.active_remote_pids.length > 0, actLabel: t('잠금 적용', 'Lock down'), doneMsg: t('Claude 로컬 전용 잠금을 적용했습니다.', 'Applied Claude local-only lockdown.') },
    { key: 'codex' as const, title: 'OpenAI Codex', ok: !isolation.codex.active_remote_pids.length,
      badge: isolation.codex.active_remote_pids.length > 0 ? t(`원격 실행 중 (${isolation.codex.active_remote_pids.length})`, `Remote active (${isolation.codex.active_remote_pids.length})`) : t('꺼짐', 'Off'),
      detail: isolation.codex.active_remote_pids.length > 0 ? t('Codex 원격 제어 데몬이 실행 중입니다.', 'Codex remote-control daemon running.') : isolation.codex.app_local_executor_pids.length > 0 ? t('원격 제어 꺼짐 · ChatGPT.app 내장 실행기만 동작 중', 'Remote off · ChatGPT.app local executor active') : isolation.codex.remote_projects_count > 0 ? t(`외부 원격 프로젝트 기록 ${isolation.codex.remote_projects_count}건 (데몬 꺼짐)`, `${isolation.codex.remote_projects_count} remote project(s) (inactive)`) : t('순수 로컬 stdio 모드만 사용 중', 'Local stdio only'),
      canAct: isolation.codex.active_remote_pids.length > 0, actLabel: t('원격 중지', 'Stop remote'), doneMsg: t('Codex 원격 프로세스를 중지했습니다.', 'Stopped Codex remote process.') },
    { key: 'antigravity' as const, title: 'Google Antigravity', ok: !isolation.antigravity.active_remote_pids.length,
      badge: isolation.antigravity.active_remote_pids.length > 0 ? t(`원격 데몬 (${isolation.antigravity.active_remote_pids.length})`, `Remote active (${isolation.antigravity.active_remote_pids.length})`) : t('꺼짐', 'Off'),
      detail: t('agy 원격 제어 데몬 및 /remote-control 차단됨', 'agy remote daemon off; /remote-control blocked'),
      canAct: isolation.antigravity.active_remote_pids.length > 0, actLabel: t('원격 중지', 'Stop remote'), doneMsg: t('Antigravity 원격 데몬을 중지했습니다.', 'Stopped Antigravity remote daemon.') },
  ];
  const modes = [
    ['tailscale_serve', 'Tailscale HTTPS', t('영구', 'Permanent'), TAG.ok, t('영구 HTTPS 주소 · Mac 재시작 후 자동 재연결 (폰에 Tailscale 필요)', 'Permanent HTTPS · reconnects after restart (needs Tailscale)')],
    ['cloudflare', t('Cloudflare 빠른 터널', 'Cloudflare quick tunnel'), t('임시', 'Temporary'), TAG.warn, t('임시 주소 · 앱 설치 없이 5G/Wi-Fi 접속 (Mac 재부팅 시에만 재페어링)', 'Temporary URL · 5G/Wi-Fi with no extra app (re-pair after Mac reboot)')],
    ['none', t('로컬/직접 지정', 'Local / custom endpoint'), '', '', t('직접 준비한 HTTPS 주소나 Tailscale IP 입력', 'Enter your own HTTPS URL or Tailscale IP')],
  ] as const;
  return <dialog ref={dialog} aria-labelledby="pair-title" onClose={onClose}
    onPointerDown={e => { bgPressed.current = e.target === dialog.current; }}
    onClick={e => { if (bgPressed.current && e.target === dialog.current) onClose(); bgPressed.current = false; }}
    className="fixed inset-0 m-auto max-h-[88dvh] w-[min(32rem,94vw)] overflow-hidden rounded-[10px] border border-[var(--border-strong)] bg-[var(--surface)] p-0 text-xs text-[var(--ink)] shadow-2xl backdrop:bg-black/50 backdrop:backdrop-blur-[2px]">
    <div className="flex max-h-[88dvh] flex-col overflow-hidden">
    <header className="flex shrink-0 items-center gap-2 border-b border-dashed border-[var(--border)] px-5 py-3.5"><Smartphone size={17}/><h2 id="pair-title" className="flex-1 text-base font-semibold">{t('모바일 페어링', 'Mobile pairing')}</h2><button type="button" aria-label={t('닫기', 'Close')} onClick={onClose} className="cursor-pointer rounded-[6px] p-1 text-[var(--ink-muted)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]"><X size={16}/></button></header>
    <div className="flex-1 overflow-y-auto p-5">
    {!visible ? <button className={BTN} onClick={() => setReveal(true)}>{t('이 창에서 페어링 정보 표시', 'Show pairing details in this window')}</button>
    : status ? <fieldset disabled={op.busy} className="space-y-4">
      <div className="flex items-center justify-between gap-3">
        <div className="min-w-0">
          <strong>{t('원격 게이트웨이', 'Remote gateway')}</strong>
          <p className="text-[var(--ink-muted)]">{status.listening ? (status.bind_address.startsWith('unix:') ? t('비공개 소켓 · remote.sock', 'Private socket · remote.sock') : `${status.bind_address}:${status.port}`) : status.enabled ? t('연결 대기 중', 'Waiting for listener') : t('꺼짐', 'Off')}</p>
          {status.enabled && status.tunnel_url && <p className="truncate font-mono text-[11px] text-[var(--ok-ink)]">{status.tunnel_url}</p>}
          {status.enabled && mode === 'cloudflare' && !status.tunnel_url && <p className="text-[11px] text-[var(--warn-ink)]">{t('Cloudflare 터널 연결 확인 중…', 'Verifying Cloudflare tunnel…')}</p>}
        </div>
        {status.enabled && <button type="button" className={BTN} onClick={() => act(async () => { setStatus(await api.disableRemote()); setCfg(c => ({ ...c, endpoint: '' })); setPairing(null); })}>{t('원격 접속 끄기', 'Disable')}</button>}
      </div>
      <fieldset disabled={status.enabled} className="space-y-2.5">
        <legend className="mb-1 font-semibold">{t('접속 방식', 'Connection mode')}</legend>
        {modes.map(([val, lbl, badge, tone, desc]) => {
          const missing = val === 'tailscale_serve' && !tsReady && !status.enabled;
          return <div key={val} className="space-y-1.5">
            <label className={`flex items-start gap-2 ${missing ? 'text-[var(--ink-muted)]' : ''}`}>
              <input type="radio" name="remote-mode" className="mt-0.5" checked={mode === val} disabled={missing} onChange={() => { setCfg(c => ({ ...c, choice: val })); setPairing(null); }}/>
              <span className="min-w-0"><span className="font-medium">{lbl}</span>{badge && <Tag tone={tone} cls="ml-1.5">{badge}</Tag>}<small className="block text-[var(--ink-muted)]">{desc}</small>
                {missing && <small className="block text-[var(--warn-ink)]">{t('Tailscale MagicDNS를 찾지 못했습니다. 관리 콘솔에서 MagicDNS와 HTTPS 인증서를 켜 주세요.', 'No Tailscale MagicDNS on this Mac. Enable MagicDNS and HTTPS certs in Tailscale admin.')}</small>}</span>
            </label>
            {val === 'cloudflare' && !cfReady && !status.enabled && <div className="ml-5 space-y-1.5 rounded-lg border border-dashed border-[var(--border-strong)] p-2.5">
              <p className="text-[var(--ink-secondary)]">{t('cloudflared 설치 후 다시 확인하세요.', 'Install cloudflared, then check again.')}</p>
              <div className="flex items-center gap-1.5"><code className="min-w-0 flex-1 truncate rounded-md bg-zinc-900 px-2.5 py-1.5 font-mono text-[11px] text-zinc-100">{INSTALL}</code>
                <button type="button" className={BTN} aria-label={t('복사 ', 'Copy ') + INSTALL} onClick={() => copy(INSTALL)}><Copy size={13}/></button>
                <button type="button" className={BTN} onClick={() => act(async () => { const r = await api.getRemoteStatus(); setStatus(r); setFeedback(r.cloudflared_installed ? t('cloudflared를 찾았습니다.', 'cloudflared found.') : t('아직 미설치 상태입니다.', 'cloudflared not found yet.')); })}><RefreshCw size={13}/>{t('다시 확인', 'Check again')}</button>
              </div>
            </div>}
          </div>;
        })}
      </fieldset>
      <div className="space-y-1.5 text-[11px] text-[var(--ink-muted)]">
        <p>{t('한 번 켜 두면 재시작 후에도 자동으로 다시 켜집니다.', 'Once enabled, remote access restarts automatically.')}{mode === 'cloudflare' && t(' Cloudflare 주소는 비공개 소켓(remote.sock)으로 유지되며 Mac 재부팅 시에만 재페어링합니다.', ' Cloudflare URL persists across app restarts via remote.sock; re-pair only after a Mac reboot.')}</p>
        {status.tunnel_mode === 'cloudflare' && tsReady && <button type="button" className={BTN} onClick={() => act(async () => { setStage(t('Tailscale HTTPS로 전환 중…', 'Switching to Tailscale HTTPS…')); if (status.enabled) setStatus(await api.disableRemote()); setPairing(null); setCfg(c => ({ ...c, endpoint: '', choice: 'tailscale_serve' })); setStatus(await api.enableRemote({ bind_addr: '127.0.0.1', port, tunnel: 'tailscale_serve' })); })}>{t('Tailscale HTTPS로 전환', 'Switch to Tailscale HTTPS')}</button>}
      </div>
      {direct && !status.enabled && <label className="flex items-center justify-between">{t('수신 주소', 'Listen address')}<select value={bindAddr} className={`${BTN} bg-[var(--surface)]`} onChange={e => setCfg(c => ({ ...c, bind: e.target.value }))}><option>127.0.0.1</option>{status.tailscale_ip && <option>{status.tailscale_ip}</option>}</select></label>}
      {status.last_error && status.last_error !== actionError && <Problem raw={status.last_error} ko={ko}>
        {status.enabled && mode === 'cloudflare' && !status.tunnel_url && <button type="button" className={`${BTN} shrink-0`} onClick={() => act(async () => { setStage(t('Cloudflare 터널 다시 확인 중…', 'Re-checking Cloudflare tunnel…')); const r = await api.ensureRemote(); setStatus(r); if (r.tunnel_url) setFeedback(t('Cloudflare 터널이 연결되었습니다.', 'Cloudflare tunnel ready.')); })}><RefreshCw size={13}/>{t('다시 확인', 'Check again')}</button>}
      </Problem>}
      <div className="space-y-2.5">
        {direct && <label className="block">{t('휴대전화에서 접속할 주소', 'Endpoint reachable from phone')}<input value={cfg.endpoint} onChange={e => setCfg(c => ({ ...c, endpoint: e.target.value }))} placeholder={suggested || 'https://…'} className="mt-1 block w-full rounded-lg border border-[var(--border)] px-2.5 py-2"/></label>}
        {direct && !validEndpoint(phoneEndpoint) && <p role="status" className={cfg.endpoint.trim() ? '' : 'text-[var(--ink-muted)]'}>{cfg.endpoint.trim() ? t('HTTPS 또는 Tailscale IPv4 HTTP 주소를 입력하세요.', 'Enter an HTTPS URL or Tailscale IPv4 HTTP URL.') : t('접속할 주소를 입력하면 QR을 만들 수 있습니다.', 'Enter an endpoint to generate a QR.')}</p>}
        <fieldset className="space-y-1.5">
          <legend className="mb-1 font-medium">{t('새 페어링 권한', 'New pairing permissions')}<Tag tone={level === 'approve' ? TAG.ok : level === 'chat' ? TAG.warn : TAG.plain} cls="ml-1.5">{LEVELS[level][ko ? 0 : 1]}</Tag></legend>
          <div className="grid grid-cols-2 gap-0.5 rounded-lg border border-[var(--border)] bg-[var(--surface-subtle)] p-0.5">
            {([[false, LEVELS.view], [true, ['채팅', 'Chat']]] as const).map(([v, lbl]) => <label key={String(v)} className="cursor-pointer rounded-md py-1.5 text-center font-medium text-[var(--ink-muted)] has-[:checked]:bg-[var(--surface)] has-[:checked]:text-[var(--ink)] has-[:checked]:shadow-sm has-[:focus-visible]:ring-2 has-[:focus-visible]:ring-[var(--ink)]"><input type="radio" name="pair-level" className="sr-only" checked={cfg.write === v} onChange={() => { setCfg(c => ({ ...c, write: v })); setPairing(null); }}/>{lbl[ko ? 0 : 1]}</label>)}
          </div>
          <button type="button" role="switch" aria-checked={grant.allow_approvals} disabled={!cfg.write} onClick={() => { setCfg(c => ({ ...c, approvals: !c.approvals })); setPairing(null); }} className="flex w-full items-center justify-between gap-3 rounded-lg border border-[var(--border)] px-2.5 py-2 text-left hover:bg-[var(--surface-hover)] disabled:opacity-45">
            <span className="font-medium">{t('휴대전화에서 도구 승인 허용', 'Allow tool approvals from phone')}</span>
            <span aria-hidden="true" className={`relative h-5 w-9 shrink-0 rounded-full transition-colors ${grant.allow_approvals ? 'bg-[var(--ok-ink)]' : 'bg-[var(--border-strong)]'}`}><span className={`absolute top-0.5 size-4 rounded-full bg-white shadow-sm transition-[left] ${grant.allow_approvals ? 'left-[18px]' : 'left-0.5'}`}/></span>
          </button>
          <p className={level === 'chat' ? 'text-[var(--warn-ink)]' : 'text-[var(--ink-muted)]'}>{level === 'view' ? t('대화를 볼 수만 있습니다.', 'Watch conversations only.') : level === 'chat' ? t('메시지 전송은 가능하지만 도구 승인은 Mac에서만 합니다.', 'Can send messages; tool approvals stay on Mac.') : t('메시지 전송과 도구 승인을 모두 휴대전화에서 할 수 있습니다.', 'Can send messages and approve tools from phone.')}</p>
        </fieldset>
        <button type="button" className={BTN} disabled={(direct && !validEndpoint(phoneEndpoint)) || (status.enabled && !status.listening) || needsInstall} onClick={() => act(async () => {
          setPairing(null); let remote = status;
          if (!status.enabled) { setStage(direct ? t('게이트웨이 시작 중…', 'Starting gateway…') : t('터널 및 DNS 준비 중… 최대 25초', 'Preparing tunnel… up to 25s')); remote = await api.enableRemote({ bind_addr: direct ? bindAddr : '127.0.0.1', port, tunnel: mode }); setStatus(remote); }
          else setStage(mode === 'cloudflare' && !status.tunnel_url ? t('Cloudflare 터널 확인 중…', 'Verifying tunnel…') : t('페어링 QR 생성 중…', 'Generating QR…'));
          const value = await api.createRemotePairing({ endpoint: direct ? phoneEndpoint : undefined, ...grant });
          if (mode === 'cloudflare' && !remote.tunnel_url) setStatus(await api.getRemoteStatus().catch(() => remote));
          setNow(Date.now()); setPairing({ invite: value, known: remote.devices.map(d => d.device_id), joinedId: null });
        })}><QrCode size={15}/>{status.enabled ? t('페어링 QR 생성', 'Generate pairing QR') : t('원격 접속 켜기 & QR 생성', 'Enable remote access & generate QR')}</button>
        {needsInstall && <p role="status" className="text-[var(--warn-ink)]">{t('cloudflared를 설치하고 ‘다시 확인’을 누르세요.', 'Install cloudflared and press “Check again”.')}</p>}
        {op.busy && <p role="status" className="flex items-center gap-1.5"><LoaderCircle size={13} aria-hidden="true" className="shrink-0 animate-spin"/>{op.stage || t('처리 중…', 'Working…')}</p>}
      </div>
      {invite && status.enabled && (joined ? <div role="status" className={`flex items-center gap-3 rounded-xl border p-4 ${joined.connected === true ? TAG.ok : TAG.warn}`}>
        {joined.connected === true ? <CircleCheck size={28} aria-hidden="true" className="shrink-0"/> : <Smartphone size={28} aria-hidden="true" className="shrink-0"/>}
        <div className="min-w-0 flex-1">
          <p className="text-sm font-semibold">{joined.connected === true ? t('✓ 연결됨', '✓ Connected') : joined.connected === false ? t('페어링 완료 · 앱 연결 대기 중…', 'Paired · waiting for socket…') : t('페어링 완료', 'Paired')}</p>
          <p className="text-[var(--ink-secondary)]">{[joined.name, joined.allow_write ? t('채팅', 'Chat') : t('보기 전용', 'View only'), joined.allow_approvals && t('도구 승인', 'Tool approvals')].filter(Boolean).join(' · ')}{t(' — 아래에서 권한 변경 가능', ' — change permissions below')}</p>
        </div>
        <button type="button" className={BTN} onClick={() => setPairing(null)}>{t('완료', 'Done')}</button>
      </div> : seconds > 0 ? <div className="space-y-2 rounded-xl border border-[var(--border)] p-3">
        <PairingQR uri={invite.pair_uri} ko={ko}/><p className="text-center text-[var(--ink-muted)]">{t('만료까지', 'Expires in')} {Math.floor(seconds / 60)}:{String(seconds % 60).padStart(2, '0')}</p>
        {copyRow(t('주소', 'Endpoint'), invite.endpoint)}{copyRow(t('페어링 코드', 'Pairing code'), invite.code)}
        <button type="button" className={BTN} onClick={() => copy(invite.pair_uri)}><Copy size={13}/>{t('페어링 링크 복사', 'Copy Pairing Link')}</button>
      </div> : <p>{t('초대가 만료되었습니다. 새 QR을 생성하세요.', 'Invite expired. Generate a new QR.')}</p>)}
      <section className="space-y-2 border-t border-dashed border-[var(--border)] pt-3">
        <h3 className="font-semibold">{t('페어링된 기기', 'Paired devices')}</h3>
        {!deviceList.length ? <p className="text-[var(--ink-muted)]">{t('등록된 기기가 없습니다.', 'No paired devices.')}</p> : <ul className="space-y-1.5">{deviceList.map(d => {
          const revoking = failedRevocations.has(d.device_id), online = isDeviceOnline(d, now);
          return <li key={d.device_id} className={CARD_ROW}>
            <div className="min-w-0 flex-1">
              <p className="flex items-center gap-1.5 font-medium"><span aria-hidden="true" className="relative flex size-2 shrink-0">{online && <span className="absolute inline-flex size-full animate-ping rounded-full bg-[var(--ok-ink)] opacity-60"/>}<span className={`relative inline-flex size-2 rounded-full ${online ? 'bg-[var(--ok-ink)]' : 'bg-[var(--border-strong)]'}`}/></span><span className="truncate">{d.name}</span></p>
              <p className="mt-0.5 flex flex-wrap items-center gap-x-1.5 gap-y-1 text-[10.5px] text-[var(--ink-muted)]"><span className={online ? 'font-medium text-[var(--ok-ink)]' : ''}>{online ? t('온라인', 'Online') : t('오프라인', 'Offline')}</span><span>· {lastSeen(d.last_seen_at, now, ko)}</span>{!d.allow_write && !d.allow_approvals && <span>· {t('보기 전용', 'View only')}</span>}{!d.allow_approvals && <Tag tone={TAG.warn}>{t('승인은 Mac에서만', 'Approvals on Mac only')}</Tag>}</p>
            </div>
            {([['allow_write', t('채팅', 'Chat'), d.allow_write], ['allow_approvals', t('도구 승인', 'Approvals'), d.allow_approvals]] as const).map(([field, lbl, on]) => (
              <button key={field} type="button" role="switch" aria-checked={on} disabled={revoking} className="inline-flex cursor-pointer items-center gap-1.5 rounded-[5px] border border-[var(--border)] py-1 pl-1.5 pr-2.5 text-[11px] font-medium text-[var(--ink-muted)] transition-colors hover:bg-[var(--surface-hover)] disabled:opacity-45 aria-checked:border-[var(--ok-border)] aria-checked:bg-[var(--ok-bg)] aria-checked:text-[var(--ok-ink)]"
                onClick={() => act(async () => { const saved = await api.updateRemoteDevicePermissions(d.device_id, field === 'allow_write' ? { allow_write: !on } : { allow_approvals: !on }); setStatus(c => c && { ...c, devices: c.devices.map(dev => (dev.device_id === saved.device_id ? saved : dev)) }); })}><span aria-hidden="true" className={`size-2 rounded-full ${on ? 'bg-[var(--ok-ink)]' : 'bg-[var(--border-strong)]'}`}/>{lbl}</button>
            ))}
            <button type="button" className={BTN} onClick={() => act(async () => {
              failedRevocations.set(d.device_id, d); const res = await api.revokeRemoteDevice(d.device_id); setStatus(res.status);
              if (joined?.device_id === d.device_id) setPairing(null);
              if (!res.ok) throw Error(t('해제 저장을 확인하지 못했습니다. 다시 시도하세요.', 'Revocation could not be confirmed. Retry.'));
              for (const id of failedRevocations.keys()) if (!res.status.devices.some(dev => dev.device_id === id)) failedRevocations.delete(id);
            })}>{revoking ? t('해제 재시도', 'Retry revoke') : t('해제', 'Revoke')}</button>
          </li>;
        })}</ul>}
      </section>
      {isoRows && <section className="space-y-2 border-t border-dashed border-[var(--border)] pt-3">
        <div className="flex items-center justify-between gap-2"><h3 className="flex items-center gap-1.5 font-semibold"><ShieldCheck size={14} aria-hidden="true"/>{t('계정 공유 안전 보호 (로컬 전용)', 'Shared-account privacy guard (local only)')}</h3><Tag tone={isolation.any_cloud_bridge_active ? TAG.warn : TAG.ok}>{isolation.any_cloud_bridge_active ? t('외부 원격 감지', 'Cloud bridge active') : t('안전', 'Protected')}</Tag></div>
        <p className="text-[11px] text-[var(--ink-muted)]">{t('nocap 모바일은 이 Mac 전용 게이트웨이로만 직접 연결됩니다. 각 사 자체 클라우드 원격 상태:', 'nocap Mobile connects directly to this Mac only. Vendor remote-control status:')}</p>
        <ul className="space-y-1.5">{isoRows.map(r => <li key={r.key} className={`${CARD_ROW} justify-between`}>
          <div className="min-w-0 flex-1"><p className="flex items-center gap-1.5 font-medium"><span>{r.title}</span><Tag tone={r.ok ? TAG.ok : TAG.warn}>{r.badge}</Tag></p><p className="mt-0.5 text-[10.5px] text-[var(--ink-muted)]">{r.detail}</p></div>
          {r.canAct && <button type="button" className={BTN} onClick={() => act(async () => { setIsolation(await api.runLocalIsolationAction(r.key)); setFeedback(r.doneMsg); })}>{r.actLabel}</button>}
        </li>)}</ul>
      </section>}
    </fieldset> : <p hidden={!!loadError}>{t('게이트웨이 상태 확인 중…', 'Checking gateway status…')}</p>}
    {loadError && visible && <Problem raw={loadError} ko={ko}><button className={`${BTN} shrink-0`} type="button" onClick={load}>{t('다시 시도', 'Retry')}</button></Problem>}
    {op.error && visible && <Problem raw={op.error} ko={ko}/>}
    {op.feedback && <p role="status">{op.feedback}</p>}
    </div></div>
  </dialog>;
}
