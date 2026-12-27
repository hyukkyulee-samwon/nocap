import { memo, useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { CircleCheck, Copy, LoaderCircle, QrCode, RefreshCw, ShieldCheck, Smartphone } from 'lucide-react';
import qrcode from 'qrcode-generator';
import { CloseButton, ModalShell, modalBody, modalHeader, useEscape } from '../modalShared';
import { api } from '../../api';
import type { LocalIsolationReport, RemoteDeviceInfo, RemotePairingInvite, RemoteStatus } from '../../types';
import { tr, type Lang } from '../../i18n';

qrcode.stringToBytes = v => Array.from(new TextEncoder().encode(v));
const BTN = 'te-key inline-flex cursor-pointer items-center justify-center gap-1.5 rounded-[6px] px-2.5 py-1.5 text-xs font-medium disabled:opacity-45';
const BTN_PRIMARY = 'te-key-primary inline-flex cursor-pointer items-center justify-center gap-1.5 rounded-[6px] px-3 py-2 text-xs font-semibold disabled:opacity-45';
const CARD_ROW = 'flex flex-wrap items-center gap-x-2 gap-y-1.5 rounded-[7px] border border-[var(--border)] bg-[var(--surface-subtle)] px-2.5 py-2';
const INSTALL = 'brew install cloudflared';
const TAILSCALE_DNS_CONSOLE = 'https://login.tailscale.com/admin/dns';
const TS_ERR = /Tailscale HTTPS is off|MagicDNS is off|\(DNS page\)/i;
const TAG = { base: 'inline-flex items-center rounded-[4px] border px-1.5 py-px font-mono text-[10px] font-medium leading-4', ok: 'border-[var(--ok-border)] bg-[var(--ok-bg)] text-[var(--ok-ink)]', warn: 'border-[var(--warn-border)] bg-[var(--warn-bg)] text-[var(--warn-ink)]', plain: 'border-[var(--border)] text-[var(--ink-muted)]' };
export const LEVELS = { view: ['보기 전용', 'View only'], chat: ['채팅 + 기본 조작', 'Chat + basic controls'], approve: ['채팅 + 도구 승인', 'Chat + tool approvals'] } as const;
const basicControls = (lang: Lang) => tr(lang)('메시지 전송, 계정 전환, 5시간 창 시동, 새로고침, 알림 켜기·끄기, 봇 일시정지와 읽기 전용 봇 실행이 가능합니다.',
  'Can send messages, switch accounts, start 5-hour windows, refresh, turn alerts on or off, pause bots and run read-only bots.');
export function pairingLevelDescription(level: keyof typeof LEVELS, lang: Lang) {
  const t = tr(lang);
  if (level === 'view') return t('대화를 볼 수만 있습니다.', 'Watch conversations only.');
  return basicControls(lang) + (level === 'chat' ? t(' 도구 승인은 Mac에서만 처리합니다.', ' Tool approvals stay on the Mac.')
    : t(' 휴대전화에서 도구 승인도 할 수 있습니다.', ' You can also approve tools from the phone.'));
}
const isDeviceOnline = (d: RemoteDeviceInfo, now: number) => (typeof d.connected === 'boolean' ? d.connected : !!d.last_seen_at && now - Date.parse(d.last_seen_at) < 60_000);
function lastSeen(value: string | undefined, now: number, ko: boolean) {
  const at = value ? Date.parse(value) : NaN; if (Number.isNaN(at)) return ko ? '활동 기록 없음' : 'No activity yet';
  const age = Math.max(0, now - at); if (age < 60_000) return ko ? '방금 활동' : 'Active just now';
  const m = Math.floor(age / 60_000), [n, u] = m < 60 ? [m, ko ? '분' : 'm'] : m < 1440 ? [Math.floor(m / 60), ko ? '시간' : 'h'] : [Math.floor(m / 1440), ko ? '일' : 'd'];
  return ko ? `${n}${u} 전` : `${n}${u} ago`;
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
  return (
    <div role="alert" className="flex items-start justify-between gap-2 rounded-[7px] border border-[var(--danger-border,var(--border))] bg-[var(--danger-bg,var(--surface-subtle))] px-3 py-2 text-[var(--danger-ink)]">
      <p className="min-w-0 leading-snug">{hit ? hit[ko ? 1 : 2] : detail}{hit && <small className="block break-words text-[10px] opacity-70">{detail}</small>}</p>
      {(children || TS_ERR.test(detail)) && (
        <div className="flex shrink-0 flex-col items-end gap-1.5">
          {TS_ERR.test(detail) && <a href={TAILSCALE_DNS_CONSOLE} target="_blank" rel="noreferrer" className={`${BTN} shrink-0 no-underline`}>{ko ? 'Tailscale DNS 콘솔 열기 ↗' : 'Open Tailscale DNS console ↗'}</a>}
          {children}
        </div>
      )}
    </div>
  );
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
  if (!matrix) return <p role="status" className="text-[11px] text-[var(--ink-muted)]">{ko ? 'URL이 너무 길어 QR을 만들 수 없습니다. 오른쪽 링크를 복사하세요.' : 'URL too long for QR. Copy the link.'}</p>;
  return <svg viewBox={`0 0 ${matrix.size} ${matrix.size}`} role="img" aria-label={ko ? '페어링 QR 코드' : 'Pairing QR code'} shapeRendering="crispEdges" className="h-[168px] w-[168px] shrink-0 rounded-[8px] border border-[var(--border)] bg-white shadow-sm"><rect width="100%" height="100%" fill="white"/><path d={matrix.path} fill="black"/></svg>;
});

type Pairing = { invite: RemotePairingInvite; known: string[]; joinedId: string | null } | 'expired' | null;
export function pairingAfterStatus(pairing: Pairing, remote: RemoteStatus): Pairing {
  if (!remote.enabled) return null;
  if (!pairing || pairing === 'expired') return pairing;
  if (pairing.joinedId !== null) return remote.devices.some(d => d.device_id === pairing.joinedId) ? pairing : null;
  // Another window can replace the QR or pair a different phone. Old servers only list devices.
  const deviceId = remote.pairings?.[pairing.invite.invite_id];
  if (remote.pairings && deviceId === undefined) return 'expired';
  const joined = remote.devices.find(d => remote.pairings ? d.device_id === deviceId : !pairing.known.includes(d.device_id));
  if (joined) return { ...pairing, joinedId: joined.device_id };
  // The listener clears invites on shutdown, even when desktop keeps enabled true for a restart.
  const managed = remote.tunnel_mode === 'cloudflare' || remote.tunnel_mode === 'tailscale_serve';
  return !remote.listening || (managed && remote.tunnel_url && remote.tunnel_url !== pairing.invite.endpoint) ? 'expired' : pairing;
}

export default function RemotePairingModal({ lang, privacy, onClose }: { lang: Lang; privacy: boolean; onClose: () => void }) {
  const ko = lang === 'ko', t = (k: string, e: string) => (ko ? k : e);
  const gen = useRef(0), locked = useRef(false), polling = useRef<number | null>(null), qrStageRef = useRef<HTMLDivElement>(null);
  const [status, storeStatus] = useState<RemoteStatus | null>(null), [isolation, setIsolation] = useState<LocalIsolationReport | null>(null);
  const [pairing, setPairing] = useState<Pairing>(null);
  const setStatus = useCallback((remote: RemoteStatus) => { storeStatus(remote); setPairing(p => pairingAfterStatus(p, remote)); }, []);
  const [cfg, setCfg] = useState<{ choice?: RemoteStatus['tunnel_mode']; bind: string; endpoint: string; write: boolean; approvals: boolean }>({ bind: '', endpoint: '', write: true, approvals: true });
  const [now, setNow] = useState(Date.now), [reveal, setReveal] = useState(false), [loadError, setLoadError] = useState('');
  const [op, setOp] = useState({ busy: false, stage: '', error: '', feedback: '' }), visible = !privacy || reveal;
  const load = useCallback(async () => {
    if (locked.current || polling.current !== null) return;
    const ticket = ++gen.current; polling.current = ticket;
    try { const remote = await api.getRemoteStatus(); if (ticket !== gen.current) return; setStatus(remote); setLoadError(''); }
    catch (e) { if (ticket === gen.current) setLoadError(String(e)); }
    finally { if (polling.current === ticket) polling.current = null; }
  }, [setStatus]);
  useEffect(() => {
    let alive = true; void load();
    api.getLocalIsolation().then(iso => { if (alive) setIsolation(iso); }, () => {});
    return () => { alive = false; ++gen.current; polling.current = null; };
  }, [load]);
  const current = pairing === 'expired' ? null : pairing;
  const invite = current?.invite ?? null, seconds = invite ? Math.max(0, Math.ceil((Date.parse(invite.expires_at) - now) / 1000)) : 0;
  const joined = current?.joinedId ? status?.devices.find(d => d.device_id === current.joinedId) : undefined;
  const awaiting = !!invite && (joined ? joined.connected === false : seconds > 0);
  useEffect(() => { const id = window.setInterval(load, awaiting ? 1500 : 5000); return () => clearInterval(id); }, [awaiting, load]);
  useEffect(() => { const id = window.setInterval(() => setNow(Date.now()), invite ? 1000 : 10_000); return () => clearInterval(id); }, [invite]);
  useEffect(() => {
    if (invite && window.innerWidth < 768) qrStageRef.current?.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
  }, [invite]);
  useEffect(() => {
    if (!op.feedback) return;
    const id = window.setTimeout(() => setOp(s => (s.feedback === op.feedback ? { ...s, feedback: '' } : s)), 2600);
    return () => clearTimeout(id);
  }, [op.feedback]);

  const setStage = (stage: string) => setOp(s => ({ ...s, stage })), setFeedback = (feedback: string) => setOp(s => ({ ...s, feedback }));
  async function act(fn: () => Promise<void>) {
    if (locked.current) return;
    locked.current = true; ++gen.current; setOp({ busy: true, stage: '', error: '', feedback: '' });
    try { await fn(); } catch (e) { setOp(s => ({ ...s, error: String(e) })); }
    finally { locked.current = false; setOp(s => ({ ...s, busy: false, stage: '' })); setNow(Date.now()); }
  }
  const bindAddr = cfg.bind === '127.0.0.1' ? cfg.bind : status?.tailscale_ip || '127.0.0.1', cfReady = !!status?.cloudflared_installed;
  const tsDnsReady = !!status?.tailscale_dns?.trim(), tsReady = tsDnsReady && (status?.tailscale_https_enabled ?? true), tsNeedsHttps = tsDnsReady && status?.tailscale_https_enabled === false;
  const mode = status?.enabled ? status.tunnel_mode || 'none' : (cfg.choice === 'tailscale_serve' && !tsReady ? undefined : cfg.choice) ?? (tsReady ? 'tailscale_serve' : cfReady ? 'cloudflare' : status?.tailscale_ip ? 'none' : 'cloudflare');
  const direct = mode === 'none', needsInstall = mode === 'cloudflare' && !status?.enabled && !cfReady, port = status?.port || 4748;
  const listenAddr = status?.enabled ? status.bind_address : bindAddr, suggested = listenAddr && listenAddr === status?.tailscale_ip ? `http://${listenAddr}:${port}` : '';
  const phoneEndpoint = cfg.endpoint.trim() || suggested, grant = { allow_write: cfg.write, allow_approvals: cfg.write && cfg.approvals };
  const level = !cfg.write ? 'view' : cfg.approvals ? 'approve' : 'chat', actionError = bare(op.error);
  const canGenerateQr = !((direct && !validEndpoint(phoneEndpoint)) || (status?.enabled && !status.listening) || needsInstall);
  const deviceList = useMemo(() => { const m = new Map(status?.devices.map(d => [d.device_id, d])); for (const [id, d] of failedRevocations) if (!m.has(id)) m.set(id, { ...d, connected: false }); return Array.from(m.values()); }, [status?.devices]);
  const copy = async (v: string) => { try { await navigator.clipboard.writeText(v); setFeedback(t('복사됨', 'Copied')); } catch { setOp(s => ({ ...s, error: t('복사 실패', 'Copy failed') })); } };
  const copyRow = (lbl: string, val: string, monoBold = false) => (
    <div className="flex items-center gap-1.5 rounded-[6px] border border-[var(--border)] bg-[var(--surface)] px-2 py-1.5">
      <div className="min-w-0 flex-1">
        <p className="text-[10px] leading-tight text-[var(--ink-muted)]">{lbl}</p>
        <code title={val} className={`block truncate font-mono ${monoBold ? 'text-[13px] font-bold tracking-wider text-[var(--ink)]' : 'text-[11px] text-[var(--ink-secondary)]'}`}>{val}</code>
      </div>
      <button type="button" className="te-key inline-flex size-7 shrink-0 cursor-pointer items-center justify-center rounded-[5px]" aria-label={t('복사 ', 'Copy ') + lbl} onClick={() => copy(val)}><Copy size={12}/></button>
    </div>
  );
  const handleGenerateQr = () => {
    if (!status) return;
    void act(async () => {
      setPairing(null); let remote = status;
      if (!status.enabled) { setStage(direct ? t('게이트웨이 시작 중…', 'Starting gateway…') : t('터널 및 DNS 준비 중… 최대 25초', 'Preparing tunnel… up to 25s')); remote = await api.enableRemote({ bind_addr: direct ? bindAddr : '127.0.0.1', port, tunnel: mode }); setStatus(remote); }
      else setStage(mode === 'cloudflare' && !status.tunnel_url ? t('Cloudflare 터널 확인 중…', 'Verifying tunnel…') : t('페어링 QR 생성 중…', 'Generating QR…'));
      const value = await api.createRemotePairing({ endpoint: direct ? phoneEndpoint : undefined, ...grant });
      setNow(Date.now()); setPairing({ invite: value, known: remote.devices.map(d => d.device_id), joinedId: null });
      if (mode === 'cloudflare' && !remote.tunnel_url) {
        try { setStatus(await api.getRemoteStatus()); } catch { /* The pre-creation snapshot cannot confirm this invite. Poll again. */ }
      }
    });
  };
  const isoRows = isolation?.claude && isolation?.codex && isolation?.antigravity && [
    { key: 'claude' as const, title: 'Claude', ok: isolation.claude.cli_locked && isolation.claude.desktop_configs_locked && !isolation.claude.active_remote_pids.length && !isolation.claude.needs_desktop_restart,
      badge: !isolation.claude.cli_locked || !isolation.claude.desktop_configs_locked ? t('잠금 필요', 'Unlocked') : isolation.claude.active_remote_pids.length > 0 ? t(`CLI 원격 ${isolation.claude.active_remote_pids.length}개`, `${isolation.claude.active_remote_pids.length} CLI remote`) : isolation.claude.needs_desktop_restart ? t('재시작 필요', 'Restart app') : t('로컬 잠금', 'Local-only'),
      detail: isolation.claude.needs_desktop_restart ? t('Claude.app 재시작 시 클라우드 브리지 해제', 'Restart Claude.app to drop bridge') : t('CLI · Claude.app · 격리 프로필 차단', 'CLI, app & isolated profiles locked'),
      canAct: !isolation.claude.cli_locked || !isolation.claude.desktop_configs_locked || isolation.claude.active_remote_pids.length > 0, actLabel: t('잠금 적용', 'Lock down'), doneMsg: t('Claude 로컬 전용 잠금을 적용했습니다.', 'Applied Claude local-only lockdown.') },
    { key: 'codex' as const, title: 'OpenAI Codex', ok: !isolation.codex.active_remote_pids.length,
      badge: isolation.codex.active_remote_pids.length > 0 ? t(`원격 실행 (${isolation.codex.active_remote_pids.length})`, `Remote (${isolation.codex.active_remote_pids.length})`) : t('꺼짐', 'Off'),
      detail: isolation.codex.active_remote_pids.length > 0 ? t('Codex 원격 제어 데몬 실행 중', 'Codex remote daemon running') : isolation.codex.app_local_executor_pids.length > 0 ? t('원격 꺼짐 · 로컬 실행기만 동작', 'Remote off · local executor only') : isolation.codex.remote_projects_count > 0 ? t(`원격 기록 ${isolation.codex.remote_projects_count}건 (비활성)`, `${isolation.codex.remote_projects_count} record(s) (inactive)`) : t('순수 로컬 stdio 모드', 'Local stdio only'),
      canAct: isolation.codex.active_remote_pids.length > 0, actLabel: t('원격 중지', 'Stop remote'), doneMsg: t('Codex 원격 프로세스를 중지했습니다.', 'Stopped Codex remote process.') },
    { key: 'antigravity' as const, title: 'Google Antigravity', ok: !isolation.antigravity.active_remote_pids.length,
      badge: isolation.antigravity.active_remote_pids.length > 0 ? t(`원격 데몬 (${isolation.antigravity.active_remote_pids.length})`, `Remote (${isolation.antigravity.active_remote_pids.length})`) : t('꺼짐', 'Off'),
      detail: t('agy 원격 데몬 · /remote-control 차단', 'agy remote daemon blocked'),
      canAct: isolation.antigravity.active_remote_pids.length > 0, actLabel: t('원격 중지', 'Stop remote'), doneMsg: t('Antigravity 원격 데몬을 중지했습니다.', 'Stopped Antigravity remote daemon.') },
  ];
  const modes = [
    ['tailscale_serve', 'Tailscale HTTPS', t('영구', 'Permanent'), TAG.ok, t('재시작 후 자동 재연결 (폰에 Tailscale 필요)', 'Reconnects after restart (needs Tailscale)')],
    ['cloudflare', t('Cloudflare 빠른 터널', 'Cloudflare quick tunnel'), t('임시', 'Temporary'), TAG.warn, t('앱 설치 없이 접속 · Mac 슬립·네트워크 변경·재부팅 시 주소가 바뀔 수 있음', 'No extra app needed. The URL may change after Mac sleep, a network change or a restart.')],
    ['none', t('로컬/직접 지정', 'Local / custom'), '', '', t('HTTPS 주소나 Tailscale IP 직접 입력', 'Enter your own HTTPS URL or Tailscale IP')],
  ] as const;

  const gatewayPill = status && (status.listening
    ? { tone: TAG.ok, text: status.bind_address.startsWith('unix:') ? t('실행 중 · remote.sock', 'Active · remote.sock') : `${status.bind_address}:${status.port}` }
    : status.enabled
      ? { tone: TAG.warn, text: t('연결 대기 중', 'Waiting for listener') }
      : { tone: TAG.plain, text: t('꺼짐', 'Off') });

  useEscape(true, onClose, () => locked.current);
  return (
    <ModalShell framed labelledBy="pair-title" className={visible ? 'max-w-[900px] text-xs' : 'max-w-md text-xs'} onClose={onClose} canClose={() => !locked.current}>
      <header className={`${modalHeader} py-3`}>
        <Smartphone size={16} className="shrink-0"/>
        <h2 id="pair-title" className="text-[15px] font-semibold tracking-tight">{t('모바일 페어링', 'Mobile pairing')}</h2>
        {visible && gatewayPill && <Tag tone={gatewayPill.tone} cls="hidden sm:inline-flex">{gatewayPill.text}</Tag>}
        <div className="flex-1"/>
        {visible && op.feedback && <Tag tone={TAG.ok} cls="animate-pulse">{op.feedback}</Tag>}
        {visible && status?.enabled && (
          <button type="button" disabled={op.busy} className="te-key inline-flex cursor-pointer items-center gap-1 rounded-[5px] px-2.5 py-1 text-[11px] font-medium disabled:opacity-45"
            onClick={() => act(async () => { setStatus(await api.disableRemote()); setCfg(c => ({ ...c, endpoint: '' })); setPairing(null); })}>
            {t('원격 접속 끄기', 'Disable')}
          </button>
        )}
        <CloseButton onClick={onClose} disabled={op.busy} label={t('닫기', 'Close')}/>
      </header>
      <div className={`${modalBody} space-y-3 py-3.5`}>
        {!visible ? (
          <div className="space-y-3 py-2 text-center">
            <p className="text-[var(--ink-muted)]">{t('프라이버시 모드가 켜져 있어 페어링 주소와 기기 목록이 숨겨져 있습니다.', 'Privacy mode is on — pairing URLs and devices are hidden.')}</p>
            <button type="button" className={BTN_PRIMARY} onClick={() => setReveal(true)}>{t('이 창에서 페어링 정보 표시', 'Show pairing details in this window')}</button>
          </div>
        ) : (
          <>
            {loadError && <Problem raw={loadError} ko={ko}><button className={`${BTN} shrink-0`} type="button" onClick={load}>{t('다시 시도', 'Retry')}</button></Problem>}
            {op.error && <Problem raw={op.error} ko={ko}/>}
            {status ? (
              <fieldset disabled={op.busy} className="min-w-0 space-y-3">
                {status.last_error && status.last_error !== actionError && (
                  <Problem raw={status.last_error} ko={ko}>
                    {status.enabled && mode === 'cloudflare' && !status.tunnel_url && (
                      <button type="button" className={`${BTN} shrink-0`} onClick={() => act(async () => { setStage(t('Cloudflare 터널 다시 확인 중…', 'Re-checking Cloudflare tunnel…')); const r = await api.ensureRemote(); setStatus(r); if (r.tunnel_url) setFeedback(t('Cloudflare 터널이 연결되었습니다.', 'Cloudflare tunnel ready.')); })}>
                        <RefreshCw size={12}/>{t('다시 확인', 'Check again')}
                      </button>
                    )}
                  </Problem>
                )}

                {status.tunnel_mode === 'cloudflare' && tsNeedsHttps && (
                  <aside className={`flex flex-col items-start gap-3 rounded-[8px] border p-3 md:flex-row md:items-center ${TAG.warn}`}>
                    <div className="min-w-0 flex-1">
                      <h3 className="font-semibold">{t('Tailscale HTTPS를 켜면 영구 주소를 쓸 수 있어요', 'Turn on Tailscale HTTPS for a permanent address')}</h3>
                      <p className="mt-1 leading-relaxed">
                        {t(`Tailscale MagicDNS(${status.tailscale_dns})는 연결되어 있습니다. Tailscale 관리 콘솔에서 HTTPS Certificates를 한 번 켜면 바뀌지 않는 HTTPS 주소를 쓸 수 있습니다.${status.alternate_endpoints?.length ? ' 그동안에는 Cloudflare + Tailscale IP 자동 폴백이 이미 동작 중입니다.' : ''}`,
                          `Tailscale MagicDNS (${status.tailscale_dns}) is connected. Turn on HTTPS Certificates once in the Tailscale admin console to unlock a permanent HTTPS address.${status.alternate_endpoints?.length ? ' Meanwhile, the Cloudflare + Tailscale IP auto-fallback is already active.' : ''}`)}
                      </p>
                    </div>
                    <div className="flex w-full flex-col gap-1.5 md:w-auto">
                      <a href={TAILSCALE_DNS_CONSOLE} target="_blank" rel="noreferrer" className={`${BTN_PRIMARY} no-underline`}>{t('Tailscale DNS에서 HTTPS 켜기 ↗', 'Enable HTTPS in Tailscale DNS ↗')}</a>
                      <button type="button" className={BTN} onClick={() => act(async () => {
                        const r = await api.getRemoteStatus(true); setStatus(r);
                        setFeedback(r.tailscale_https_enabled ? t('Tailscale HTTPS가 활성화되었습니다! 이제 영구 주소로 전환할 수 있습니다.', 'Tailscale HTTPS is ready! You can switch now.') : t('아직 HTTPS Certificates가 꺼져 있습니다. 콘솔에서 Enable HTTPS를 켜세요.', 'HTTPS Certificates is still off. Click Enable HTTPS in the console.'));
                      })}><RefreshCw size={12}/>{t('HTTPS 상태 다시 확인', 'Re-check HTTPS')}</button>
                    </div>
                  </aside>
                )}

                {status.tunnel_mode === 'cloudflare' && tsReady && (
                  <aside className={`flex flex-col items-start gap-3 rounded-[8px] border p-3 md:flex-row md:items-center ${TAG.warn}`}>
                    <div className="min-w-0 flex-1">
                      <h3 className="font-semibold">{t('Tailscale로 같은 주소를 계속 사용하세요', 'Keep the same address with Tailscale')}</h3>
                      <p className="mt-1 leading-relaxed">
                        {t('Mac이 잠들거나 Wi-Fi가 바뀌면 Quick Tunnel이 끊길 수 있습니다. 다시 연결할 때 새 임시 주소가 발급되면 휴대전화에 저장된 주소는 더 이상 작동하지 않습니다. Tailscale Serve를 쓰려면 휴대전화에서도 Tailscale을 켜세요.',
                          'Mac sleep or a Wi-Fi change can interrupt Quick Tunnel. If Cloudflare assigns a new temporary URL on reconnect, the address saved on your phone stops working. To use Tailscale Serve, turn on Tailscale on your phone too.')}
                      </p>
                    </div>
                    <button type="button" className={`${BTN_PRIMARY} w-full md:w-auto`} onClick={() => act(async () => {
                      setStage(t('Tailscale HTTPS로 전환 중…', 'Switching to Tailscale HTTPS…'));
                      try {
                        setStatus(await api.enableRemote({ bind_addr: '127.0.0.1', port, tunnel: 'tailscale_serve' }));
                        setPairing(null);
                        setCfg(c => ({ ...c, endpoint: '', choice: 'tailscale_serve' }));
                      } catch (err) {
                        try { setStatus(await api.getRemoteStatus()); } catch { /* surface primary Tailscale error */ }
                        throw err;
                      }
                    })}>
                      {t('Tailscale 영구 주소로 전환 (권장)', 'Switch to Tailscale (recommended)')}
                    </button>
                  </aside>
                )}

                <div className="grid grid-cols-1 gap-3.5 md:grid-cols-[minmax(0,1fr)_minmax(0,1.14fr)]">
                  {/* Left column: Connection mode, permissions, and QR generation */}
                  <div className="min-w-0 space-y-3">
                    {status.enabled && (status.tunnel_url || mode === 'cloudflare') && (
                      <div className="flex items-center gap-2 rounded-[7px] border border-[var(--border)] bg-[var(--surface-subtle)] px-2.5 py-2">
                        <div className="min-w-0 flex-1">
                          <p className="font-mono text-[10px] uppercase tracking-wider text-[var(--ink-muted)]">{t('원격 게이트웨이 주소', 'Gateway URL')}</p>
                          {status.tunnel_url
                            ? <p title={status.tunnel_url} className="truncate font-mono text-[11px] font-medium text-[var(--ok-ink)]">{status.tunnel_url}</p>
                            : <p className="text-[11px] text-[var(--warn-ink)]">{t('Cloudflare 터널 연결 확인 중…', 'Verifying Cloudflare tunnel…')}</p>}
                        </div>
                        {status.tunnel_url && <button type="button" className="te-key inline-flex size-7 shrink-0 cursor-pointer items-center justify-center rounded-[5px]" aria-label={t('게이트웨이 주소 복사', 'Copy gateway URL')} onClick={() => copy(status.tunnel_url!)}><Copy size={12}/></button>}
                      </div>
                    )}

                    {!!status.alternate_endpoints?.length && (
                      <div className={CARD_ROW}>
                        <Tag tone={TAG.ok} cls="gap-1">
                          <CircleCheck size={11} aria-hidden="true"/>{t('자동 폴백 주소', 'Auto-fallback')}
                        </Tag>
                        {status.alternate_endpoints.map(endpoint => (
                          <code key={endpoint} className="min-w-0 break-all font-mono text-[11px] text-[var(--ink-secondary)]">{endpoint}</code>
                        ))}
                      </div>
                    )}

                    <fieldset disabled={status.enabled} className="min-w-0 space-y-1.5">
                      <div className="flex items-center justify-between gap-2">
                        <legend className="font-semibold text-[var(--ink)]">{t('접속 방식', 'Connection mode')}</legend>
                        <span className="text-[10.5px] text-[var(--ink-muted)]">{status.enabled ? t('재시작 시 자동 복구', 'Auto-restores on restart') : t('끄고 변경 가능', 'Select before enabling')}</span>
                      </div>
                      <div className="space-y-1.5">
                        {modes.map(([val, lbl, badge, tone, desc]) => {
                          const missing = val === 'tailscale_serve' && !tsReady && !status.enabled;
                          const selected = mode === val;
                          const activeRunning = selected && status.enabled;
                          return (
                            <div key={val} data-active={selected ? 'true' : undefined}
                              className={`rounded-[7px] border px-2.5 py-1.5 transition-colors ${activeRunning ? 'border-[var(--ok-border)] bg-[var(--ok-bg)]' : selected ? 'border-[var(--border-strong)] bg-[var(--surface-subtle)]' : 'border-[var(--border)] bg-transparent'} ${missing ? 'opacity-65' : ''}`}>
                              <label className={`flex items-start gap-2 ${missing || status.enabled ? '' : 'cursor-pointer'}`}>
                                <input type="radio" name="remote-mode" className="mt-0.5 shrink-0 accent-[var(--ok-ink)]" checked={selected} disabled={missing} onChange={() => { setCfg(c => ({ ...c, choice: val })); setPairing(null); }}/>
                                <span className="min-w-0 flex-1">
                                  <span className="flex flex-wrap items-center gap-1.5 leading-tight">
                                    <span className="font-medium text-[var(--ink)]">{lbl}</span>
                                    {badge && <Tag tone={tone}>{badge}</Tag>}
                                    {activeRunning && <Tag tone={TAG.ok}>{t('사용 중', 'Active')}</Tag>}
                                  </span>
                                  <small className="mt-0.5 block leading-snug text-[var(--ink-muted)]">{desc}</small>
                                  {missing && !tsDnsReady && <small className="mt-0.5 block leading-snug text-[var(--warn-ink)]">{t('Tailscale MagicDNS 미감지 · 관리 콘솔에서 MagicDNS/HTTPS를 켜세요.', 'No MagicDNS detected · enable MagicDNS & HTTPS in Tailscale admin.')}</small>}
                                </span>
                              </label>
                              {missing && tsNeedsHttps && (
                                <div className="mt-1 ml-5 flex flex-wrap items-center gap-x-2 gap-y-1 text-[var(--warn-ink)]">
                                  <small className="leading-snug">{t('MagicDNS는 연결되었지만 HTTPS Certificates가 꺼져 있습니다. 콘솔에서 켠 뒤 확인을 눌러 주세요.', 'MagicDNS is connected but HTTPS Certificates is off. Enable it in the console, then press Check.')}</small>
                                  <a href={TAILSCALE_DNS_CONSOLE} target="_blank" rel="noreferrer" className="text-[11px] font-medium underline">{t('Tailscale DNS에서 HTTPS 켜기 ↗', 'Enable HTTPS in Tailscale DNS ↗')}</a>
                                  <button type="button" className={BTN} onClick={() => act(async () => { const r = await api.getRemoteStatus(true); setStatus(r); setFeedback(r.tailscale_https_enabled ? t('Tailscale HTTPS가 활성화되었습니다! 이제 영구 주소로 전환할 수 있습니다.', 'Tailscale HTTPS is ready! You can switch now.') : t('아직 HTTPS Certificates가 꺼져 있습니다. 콘솔에서 Enable HTTPS를 켜세요.', 'HTTPS Certificates is still off. Click Enable HTTPS in the console.')); })}><RefreshCw size={12}/>{t('확인', 'Check')}</button>
                                </div>
                              )}
                              {val === 'cloudflare' && !cfReady && !status.enabled && (
                                <div className="mt-1.5 ml-5 space-y-1 rounded-[6px] border border-dashed border-[var(--border-strong)] p-2">
                                  <div className="flex items-center gap-1.5">
                                    <code className="min-w-0 flex-1 truncate rounded-[5px] bg-[var(--chat-term-bg,var(--btn-primary-bg))] px-2 py-1 font-mono text-[10.5px] text-[var(--chat-term-ink,var(--btn-primary-ink))]">{INSTALL}</code>
                                    <button type="button" className={BTN} aria-label={t('복사 ', 'Copy ') + INSTALL} onClick={() => copy(INSTALL)}><Copy size={12}/></button>
                                    <button type="button" className={BTN} onClick={() => act(async () => { const r = await api.getRemoteStatus(); setStatus(r); setFeedback(r.cloudflared_installed ? t('cloudflared를 찾았습니다.', 'cloudflared found.') : t('아직 미설치 상태입니다.', 'cloudflared not found yet.')); })}><RefreshCw size={12}/>{t('확인', 'Check')}</button>
                                  </div>
                                </div>
                              )}
                            </div>
                          );
                        })}
                      </div>
                    </fieldset>

                    {direct && (
                      <div className="space-y-2 rounded-[7px] border border-[var(--border)] bg-[var(--surface-subtle)] p-2.5">
                        {!status.enabled && (
                          <label className="flex items-center justify-between gap-2">
                            <span className="text-[var(--ink-secondary)]">{t('수신 주소', 'Listen address')}</span>
                            <select value={bindAddr} className={`${BTN} bg-[var(--surface)] py-1`} onChange={e => setCfg(c => ({ ...c, bind: e.target.value }))}>
                              <option>127.0.0.1</option>
                              {status.tailscale_ip && <option>{status.tailscale_ip}</option>}
                            </select>
                          </label>
                        )}
                        <label className="block">
                          <span className="text-[11px] text-[var(--ink-secondary)]">{t('휴대전화에서 접속할 주소', 'Endpoint reachable from phone')}</span>
                          <input value={cfg.endpoint} onChange={e => setCfg(c => ({ ...c, endpoint: e.target.value }))} placeholder={suggested || 'https://…'} className="mt-1 block w-full rounded-[6px] border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1.5 text-xs"/>
                        </label>
                        {!validEndpoint(phoneEndpoint) && <p role="status" className="text-[11px] text-[var(--warn-ink)]">{cfg.endpoint.trim() ? t('HTTPS 또는 Tailscale IPv4 HTTP 주소를 입력하세요.', 'Enter an HTTPS URL or Tailscale IPv4 HTTP URL.') : t('접속할 주소를 입력하면 QR을 만들 수 있습니다.', 'Enter an endpoint to generate a QR.')}</p>}
                      </div>
                    )}

                    <fieldset className="min-w-0 space-y-2 rounded-[7px] border border-[var(--border)] bg-[var(--surface-subtle)] p-2.5">
                      <div className="flex items-center justify-between gap-2">
                        <legend className="font-semibold text-[var(--ink)]">{t('새 페어링 권한', 'New pairing permissions')}</legend>
                        <Tag tone={level === 'approve' ? TAG.ok : level === 'chat' ? TAG.warn : TAG.plain}>{LEVELS[level][ko ? 0 : 1]}</Tag>
                      </div>
                      <div className="grid grid-cols-2 gap-0.5 rounded-[6px] border border-[var(--border)] bg-[var(--surface)] p-0.5">
                        {([[false, LEVELS.view], [true, LEVELS.chat]] as const).map(([v, lbl]) => (
                          <label key={String(v)} className="cursor-pointer rounded-[5px] py-1 text-center font-medium text-[var(--ink-muted)] has-[:checked]:bg-[var(--btn-primary-bg)] has-[:checked]:text-[var(--btn-primary-ink)] has-[:focus-visible]:ring-2 has-[:focus-visible]:ring-[var(--ink)]">
                            <input type="radio" name="pair-level" className="sr-only" checked={cfg.write === v} onChange={() => { setCfg(c => ({ ...c, write: v })); setPairing(null); }}/>
                            {lbl[ko ? 0 : 1]}
                          </label>
                        ))}
                      </div>
                      <button type="button" role="switch" aria-checked={grant.allow_approvals} disabled={!cfg.write}
                        onClick={() => { setCfg(c => ({ ...c, approvals: !c.approvals })); setPairing(null); }}
                        className="flex w-full cursor-pointer items-center justify-between gap-3 rounded-[6px] border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1.5 text-left transition-colors hover:bg-[var(--surface-hover)] disabled:cursor-default disabled:opacity-45">
                        <span className="font-medium">{t('휴대전화에서 도구 승인 허용', 'Allow tool approvals from phone')}</span>
                        <span aria-hidden="true" className={`relative h-4 w-8 shrink-0 rounded-full transition-colors ${grant.allow_approvals ? 'bg-[var(--ok-ink)]' : 'bg-[var(--border-strong)]'}`}>
                          <span className={`absolute top-0.5 size-3 rounded-full bg-white shadow-sm transition-[left] ${grant.allow_approvals ? 'left-[18px]' : 'left-0.5'}`}/>
                        </span>
                      </button>
                      <p className={`text-[11px] leading-snug ${level === 'chat' ? 'text-[var(--warn-ink)]' : 'text-[var(--ink-muted)]'}`}>
                        {pairingLevelDescription(level, lang)}
                      </p>
                    </fieldset>

                    <div className="space-y-1.5">
                      <button type="button" className={`${BTN_PRIMARY} w-full`} disabled={!canGenerateQr} onClick={handleGenerateQr}>
                        {op.busy ? <LoaderCircle size={14} aria-hidden="true" className="shrink-0 animate-spin"/> : <QrCode size={14}/>}
                        <span>{op.busy ? (op.stage || t('처리 중…', 'Working…')) : status.enabled ? (invite ? t('새 페어링 QR 다시 생성', 'Regenerate pairing QR') : t('페어링 QR 생성', 'Generate pairing QR')) : t('원격 접속 켜기 & QR 생성', 'Enable remote access & generate QR')}</span>
                      </button>
                      {needsInstall && <p role="status" className="text-[11px] text-[var(--warn-ink)]">{t('cloudflared 설치 후 [확인]을 눌러 주세요.', 'Install cloudflared and press Check.')}</p>}
                    </div>
                  </div>

                  {/* Right column: Always-visible QR stage + paired devices */}
                  <div className="flex min-w-0 flex-col gap-3">
                    <div ref={qrStageRef} className="te-well rounded-[8px] p-3">
                      <div className="mb-2 flex items-center justify-between gap-2">
                        <span className="te-label flex items-center gap-1.5"><QrCode size={12}/>{t('QR 스캔 스테이지', 'QR Pairing Stage')}</span>
                        {invite && status.enabled && !joined && seconds > 0 && (
                          <Tag tone={seconds < 60 ? TAG.warn : TAG.ok}>{t('만료', 'Expires')} {Math.floor(seconds / 60)}:{String(seconds % 60).padStart(2, '0')}</Tag>
                        )}
                      </div>

                      {pairing && status.enabled ? (
                        joined ? (
                          <div role="status" className={`flex items-center gap-3 rounded-[7px] border p-3.5 ${joined.connected === true ? TAG.ok : TAG.warn}`}>
                            {joined.connected === true ? <CircleCheck size={26} aria-hidden="true" className="shrink-0"/> : <Smartphone size={26} aria-hidden="true" className="shrink-0"/>}
                            <div className="min-w-0 flex-1">
                              <p className="text-sm font-semibold">{joined.connected === true ? t('✓ 연결됨', '✓ Connected') : joined.connected === false ? t('페어링 완료 · 앱 연결 대기 중…', 'Paired · waiting for socket…') : t('페어링 완료', 'Paired')}</p>
                              <p className="mt-0.5 text-[11px] text-[var(--ink-secondary)]">{[joined.name, joined.allow_write ? LEVELS.chat[ko ? 0 : 1] : !joined.allow_approvals && LEVELS.view[ko ? 0 : 1], joined.allow_approvals && t('도구 승인', 'Tool approvals')].filter(Boolean).join(' · ')}</p>
                            </div>
                            <button type="button" className={BTN} onClick={() => setPairing(null)}>{t('완료', 'Done')}</button>
                          </div>
                        ) : invite && seconds > 0 ? (
                          <div className="flex flex-col items-center gap-3 sm:flex-row sm:items-stretch">
                            <PairingQR uri={invite.pair_uri} ko={ko}/>
                            <div className="flex min-w-0 flex-1 flex-col justify-between gap-2 self-stretch">
                              <div className="space-y-1.5">
                                {copyRow(t('주소', 'Endpoint'), invite.endpoint)}
                                {copyRow(t('페어링 코드', 'Pairing code'), invite.code, true)}
                              </div>
                              <button type="button" className={`${BTN} w-full`} onClick={() => copy(invite.pair_uri)}>
                                <Copy size={12}/>{t('페어링 링크 복사', 'Copy Pairing Link')}
                              </button>
                            </div>
                          </div>
                        ) : (
                          <div className="flex items-center justify-between gap-2 rounded-[7px] border border-[var(--warn-border)] bg-[var(--warn-bg)] px-3 py-2.5 text-[var(--warn-ink)]">
                            <span>{t('초대가 만료되었습니다. 새 QR을 생성하세요.', 'Invite expired. Generate a new QR.')}</span>
                            <button type="button" className={BTN} disabled={!canGenerateQr} onClick={handleGenerateQr}>{t('새 QR', 'New QR')}</button>
                          </div>
                        )
                      ) : (
                        <div className="flex min-h-[146px] flex-col items-center justify-center gap-2 rounded-[7px] border border-dashed border-[var(--border-strong)] bg-[var(--surface)] px-4 py-4 text-center">
                          <div className="flex size-10 items-center justify-center rounded-[8px] border border-[var(--border)] bg-[var(--surface-subtle)] text-[var(--ink-muted)]">
                            <QrCode size={20}/>
                          </div>
                          <p className="max-w-[260px] text-[11.5px] leading-relaxed text-[var(--ink-muted)]">
                            {t('왼쪽에서 권한을 선택한 뒤 [페어링 QR 생성]을 누르면 스캔용 QR 코드가 스크롤 없이 바로 여기에 표시됩니다.', 'Choose permissions on the left and press Generate QR — the scannable code appears right here.')}
                          </p>
                        </div>
                      )}
                    </div>

                    <section className="flex min-h-0 flex-1 flex-col space-y-2 rounded-[8px] border border-[var(--border)] bg-[var(--surface)] p-3">
                      <div className="flex items-center justify-between gap-2">
                        <h3 className="font-semibold text-[var(--ink)]">{t('페어링된 기기', 'Paired devices')}</h3>
                        <Tag tone={deviceList.some(d => isDeviceOnline(d, now)) ? TAG.ok : TAG.plain}>{ko ? `${deviceList.length}대` : `${deviceList.length}`}</Tag>
                      </div>
                      {!deviceList.length ? (
                        <p className="py-2 text-[var(--ink-muted)]">{t('등록된 기기가 없습니다.', 'No paired devices.')}</p>
                      ) : (
                        <ul className="max-h-44 space-y-1.5 overflow-y-auto pr-0.5">{deviceList.map(d => {
                          const revoking = failedRevocations.has(d.device_id), online = isDeviceOnline(d, now);
                          return (
                            <li key={d.device_id} className={CARD_ROW}>
                              <div className="min-w-0 flex-1 basis-28">
                                <p className="flex items-center gap-1.5 font-medium">
                                  <span aria-hidden="true" className="relative flex size-2 shrink-0">
                                    {online && <span className="absolute inline-flex size-full animate-ping rounded-full bg-[var(--ok-ink)] opacity-60"/>}
                                    <span className={`relative inline-flex size-2 rounded-full ${online ? 'bg-[var(--ok-ink)]' : 'bg-[var(--border-strong)]'}`}/>
                                  </span>
                                  <span className="truncate">{d.name}</span>
                                </p>
                                <p className="mt-0.5 flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-[10.5px] text-[var(--ink-muted)]">
                                  <span className={online ? 'font-medium text-[var(--ok-ink)]' : ''}>{online ? t('온라인', 'Online') : t('오프라인', 'Offline')}</span>
                                  <span>· {lastSeen(d.last_seen_at, now, ko)}</span>
                                  {!d.allow_write && !d.allow_approvals && <span>· {t('보기 전용', 'View only')}</span>}
                                  {!d.allow_approvals && <Tag tone={TAG.warn}>{t('승인 Mac 전용', 'Mac approvals')}</Tag>}
                                </p>
                              </div>
                              <div className="flex flex-wrap items-center gap-1">
                                {([['allow_write', LEVELS.chat[ko ? 0 : 1], d.allow_write], ['allow_approvals', t('도구 승인', 'Approvals'), d.allow_approvals]] as const).map(([field, lbl, on]) => (
                                  <button key={field} type="button" role="switch" aria-checked={on} disabled={revoking}
                                    title={field === 'allow_write' ? basicControls(lang) : undefined}
                                    className="inline-flex cursor-pointer items-center gap-1 rounded-[5px] border border-[var(--border)] py-1 pl-1.5 pr-2 text-[10.5px] font-medium text-[var(--ink-muted)] transition-colors hover:bg-[var(--surface-hover)] disabled:opacity-45 aria-checked:border-[var(--ok-border)] aria-checked:bg-[var(--ok-bg)] aria-checked:text-[var(--ok-ink)]"
                                    onClick={() => act(async () => { const saved = await api.updateRemoteDevicePermissions(d.device_id, field === 'allow_write' ? { allow_write: !on } : { allow_approvals: !on }); storeStatus(c => c && { ...c, devices: c.devices.map(dev => (dev.device_id === saved.device_id ? saved : dev)) }); })}>
                                    <span aria-hidden="true" className={`size-1.5 rounded-full ${on ? 'bg-[var(--ok-ink)]' : 'bg-[var(--border-strong)]'}`}/>{lbl}
                                  </button>
                                ))}
                                <button type="button" className="te-key inline-flex cursor-pointer items-center rounded-[5px] px-2 py-1 text-[10.5px] font-medium disabled:opacity-45" onClick={() => act(async () => {
                                  failedRevocations.set(d.device_id, d); const res = await api.revokeRemoteDevice(d.device_id); setStatus(res.status);
                                  if (joined?.device_id === d.device_id) setPairing(null);
                                  if (!res.ok) throw Error(t('해제 저장을 확인하지 못했습니다. 다시 시도하세요.', 'Revocation could not be confirmed. Retry.'));
                                  // A retry may confirm only this device. Other removals can still be waiting for disk.
                                  failedRevocations.delete(d.device_id);
                                })}>{revoking ? t('재시도', 'Retry') : t('해제', 'Revoke')}</button>
                              </div>
                            </li>
                          );
                        })}</ul>
                      )}
                    </section>
                  </div>
                </div>

                {isoRows && (
                  <section className="space-y-2 border-t border-dashed border-[var(--border)] pt-2.5">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex items-center gap-2">
                        <h3 className="flex items-center gap-1.5 font-semibold"><ShieldCheck size={14} aria-hidden="true"/>{t('계정 공유 안전 보호 (로컬 전용)', 'Shared-account privacy guard (local only)')}</h3>
                        <Tag tone={isolation.any_cloud_bridge_active ? TAG.warn : TAG.ok}>{isolation.any_cloud_bridge_active ? t('외부 원격 감지', 'Cloud bridge active') : t('안전', 'Protected')}</Tag>
                      </div>
                      <span className="hidden text-[10.5px] text-[var(--ink-muted)] sm:inline">{t('이 Mac 전용 게이트웨이로만 직접 연결됩니다', 'Connects directly to this Mac only')}</span>
                    </div>
                    <ul className="grid grid-cols-1 gap-2 sm:grid-cols-3">
                      {isoRows.map(r => (
                        <li key={r.key} className="flex items-center justify-between gap-2 rounded-[7px] border border-[var(--border)] bg-[var(--surface-subtle)] px-2.5 py-2">
                          <div className="min-w-0 flex-1">
                            <p className="flex flex-wrap items-center gap-1.5 font-medium leading-tight">
                              <span className="truncate">{r.title}</span>
                              <Tag tone={r.ok ? TAG.ok : TAG.warn}>{r.badge}</Tag>
                            </p>
                            <p className="mt-0.5 truncate text-[10.5px] text-[var(--ink-muted)]" title={r.detail}>{r.detail}</p>
                          </div>
                          {r.canAct && (
                            <button type="button" className="te-key shrink-0 cursor-pointer rounded-[5px] px-2 py-1 text-[10.5px] font-medium" onClick={() => act(async () => { setIsolation(await api.runLocalIsolationAction(r.key)); setFeedback(r.doneMsg); })}>
                              {r.actLabel}
                            </button>
                          )}
                        </li>
                      ))}
                    </ul>
                  </section>
                )}
              </fieldset>
            ) : <p hidden={!!loadError} className="py-6 text-center text-[var(--ink-muted)]">{t('게이트웨이 상태 확인 중…', 'Checking gateway status…')}</p>}
          </>
        )}
      </div>
    </ModalShell>
  );
}
