import { useEffect, useRef, useState } from 'react';
import { ArrowLeft, Monitor, RefreshCw, Unplug, X } from 'lucide-react';
import { ModalShell, useEscape } from '../modalShared';

interface Host { id: string; host: string }
interface Row {
  thread_id: string;
  provider: string;
  title: string;
  status: 'idle' | 'running' | 'needs_approval' | 'stopping' | 'error';
  updated_at: string;
}
interface Connection extends Host { rows: Row[]; offline?: boolean; loading?: boolean }
interface Entry extends Row { peer: Host }
interface Message { role: 'user' | 'assistant'; text: string }

const status = {
  idle: ['Idle', '대기'], running: ['Working', '작업 중'], needs_approval: ['Needs approval', '승인 필요'],
  stopping: ['Stopping', '중단 중'], error: ['Failed', '실패'],
};

export function peerMatches(connections: Connection[], query: string): Entry[] {
  const key = query.toLowerCase().trim();
  return connections.filter(c => !c.offline)
    .flatMap(({ id, host, rows }) => rows.map(row => ({ ...row, peer: { id, host } })))
    .filter(row => [row.peer.host, row.provider, row.title, ...status[row.status]].some(s => s.toLowerCase().includes(key)))
    .sort((a, b) => b.updated_at.localeCompare(a.updated_at));
}

async function local<T>(path: string, signal?: AbortSignal, body?: object, remove = false): Promise<T> {
  const response = await fetch('/api/peers/' + path, {
    cache: 'no-store', redirect: 'error', signal, method: body ? 'POST' : remove ? 'DELETE' : 'GET',
    ...(body && { headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }),
  });
  if (!response.ok) throw response.status;
  return response.status === 204 ? undefined as T : await response.json();
}

const button = 'te-key inline-flex cursor-pointer items-center justify-center gap-1 rounded-md px-2.5 py-2 text-xs disabled:opacity-40';
const input = 'te-well min-w-0 flex-1 rounded-md border border-[var(--border)] px-3 py-2 text-sm outline-none focus:border-[var(--ink)]';

export function PeerSessions({ ko, className }: { ko: boolean; className: string }) {
  const title = ko ? '다른 컴퓨터 세션' : 'Other computers';
  const [open, setOpen] = useState(false);
  return <>
    <button type="button" className={className} aria-label={title} title={title} onClick={() => setOpen(true)}><Monitor size={14}/></button>
    {open && <PeerDialog title={title} ko={ko} close={() => setOpen(false)}/>}
  </>;
}

function PeerDialog({ title, ko, close }: { title: string; ko: boolean; close: () => void }) {
  const l = (en: string, kr: string) => ko ? kr : en;
  const [connections, setConnections] = useState<Connection[]>([]);
  const [selected, setSelected] = useState<Entry>();
  const [messages, setMessages] = useState<Message[]>();
  const [query, setQuery] = useState('');
  const [preview, setPreview] = useState<{ link: string; host: string }>();
  const [notice, setNotice] = useState('');
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [revision, setRevision] = useState(0);
  const inFlight = useRef(false);
  const refresh = () => setRevision(n => n + 1);
  const back = () => { setSelected(undefined); setMessages(undefined); setNotice(''); };
  useEscape(true, () => preview ? setPreview(undefined) : selected ? back() : close(), () => inFlight.current);

  useEffect(() => {
    const controller = new AbortController(), signal = controller.signal;
    let timer: number;
    const loadError = l('Could not load shared sessions. Verify the connection and sharing permissions.', '공유 세션을 가져오지 못했습니다. 연결과 공유 권한을 확인하세요.');
    function disconnected(id: string) {
      setConnections(previous => previous.filter(c => c.id !== id));
      if (selected?.peer.id === id) { setMessages(undefined); setSelected(undefined); }
      setNotice(l('A computer disconnected. Pair it again to continue.', '연결이 해제됐습니다. 다시 페어링해 주세요.'));
    }
    function unshared() {
      setMessages(undefined); setSelected(undefined);
      setNotice(l('This session is no longer shared.', '더 이상 공유되지 않는 세션입니다.'));
    }
    function offline(host: Host) {
      // Keep the last confirmed title for the open chat, but clear its messages
      // and exclude the offline computer from search until it reconnects.
      setConnections(previous => previous.map(c => c.id !== host.id ? c : {
        ...host, offline: true, rows: c.rows.filter(row => row.thread_id === selected?.thread_id),
      }));
      if (selected) setMessages(undefined);
    }
    async function loadHost(host: Host) {
      const update = (connection: Connection) => setConnections(previous => previous.map(c => c.id === host.id ? connection : c));
      try {
        // The local server requires a fresh list from this peer before reading its transcript.
        const rows = await local<Row[]>(host.id + '/threads', signal);
        if (signal.aborted) return;
        update({ ...host, rows });
        if (!selected || selected.peer.id !== host.id) return;
        if (!rows.some(row => row.thread_id === selected.thread_id)) { unshared(); return; }
        const history = await local<Message[]>(host.id + '/threads/' + selected.thread_id, signal);
        if (!signal.aborted) setMessages(history);
      } catch (e) {
        if (signal.aborted) return;
        if (e === 410) { disconnected(host.id); return; }
        if (selected && e === 404) { unshared(); return; }
        offline(host);
      }
    }
    async function load() {
      setLoading(true);
      try {
        const hosts = await local<Host[]>('hosts', signal);
        if (signal.aborted) return;
        setNotice(previous => previous === loadError ? '' : previous);
        const visible = selected ? hosts.filter(h => h.id === selected.peer.id) : hosts;
        if (selected && !visible.length) { disconnected(selected.peer.id); return; }
        setConnections(previous => visible.map(host => previous.find(c => c.id === host.id) ?? { ...host, rows: [], loading: true }));
        // Each host publishes its own rows. Only the polling timer waits for the group.
        await Promise.all(visible.map(loadHost));
      } catch {
        if (signal.aborted) return;
        if (selected) offline(selected.peer);
        else setConnections([]);
        setNotice(loadError);
      } finally {
        if (!signal.aborted) { setLoading(false); timer = window.setTimeout(refresh, 30_000); }
      }
    }
    const visibility = () => {
      if (document.hidden) {
        controller.abort(); clearTimeout(timer); setConnections([]); setMessages(undefined); setSelected(undefined); setPreview(undefined);
      } else refresh();
    };
    document.addEventListener('visibilitychange', visibility);
    if (!document.hidden) void load();
    return () => { controller.abort(); clearTimeout(timer); document.removeEventListener('visibilitychange', visibility); };
  }, [selected, revision]);

  async function change(action: 'preview' | 'connect' | 'remove', value: string) {
    if (inFlight.current) return;
    inFlight.current = true; setSaving(true); setNotice('');
    try {
      if (action === 'preview') {
        if (!value.startsWith('nocap://pair?') || value.length > 4096) throw new Error();
        const host = await local<string>('preview', undefined, { link: value });
        if (!document.hidden) setPreview({ link: value, host });
      } else {
        setPreview(undefined);
        if (action === 'connect') await local('connect', undefined, { link: value, confirmed_host: preview?.host });
        else { await local(value, undefined, undefined, true); setConnections(c => c.filter(h => h.id !== value)); }
        refresh();
      }
    } catch (e) {
      setNotice(e === 409 ? l('Already paired or at the connection limit.', '이미 연결되었거나 연결 수 제한에 도달했습니다.')
        : action === 'preview' ? l('Use an HTTPS Tailscale or Cloudflare nocap invite.', 'Tailscale이나 Cloudflare HTTPS 페어링 링크만 사용할 수 있습니다.')
        : l('Could not update the connection. Check the other computer and invite.', '연결을 변경하지 못했습니다. 상대 컴퓨터와 링크를 확인하세요.'));
    } finally { inFlight.current = false; setSaving(false); }
  }

  const matches = peerMatches(connections, query);
  const peer = selected && connections.find(c => c.id === selected.peer.id);
  const current = peer?.rows.find(row => row.thread_id === selected?.thread_id) ?? selected;
  return <ModalShell label={title} framed className="max-w-2xl" canClose={() => !inFlight.current} onClose={close}>
    <header className="flex items-center gap-2 border-b border-[var(--border)] px-4 py-3">
      {selected && <button className={button} aria-label={l('Back', '뒤로')} onClick={back}><ArrowLeft size={14}/></button>}
      <h2 className="min-w-0 flex-1 truncate text-sm font-semibold">{current?.title || title}</h2>
      <span className="text-xs text-[var(--ink-muted)]">{l('Read only', '읽기 전용')}</span>
      <button className={button} disabled={saving || loading} aria-label={l('Refresh', '새로고침')} onClick={() => { setNotice(''); refresh(); }}><RefreshCw size={14}/></button>
      <button className={button} disabled={saving} aria-label={l('Close', '닫기')} onClick={close}><X size={14}/></button>
    </header>
    {notice && <p role="status" className="px-4 pt-3 text-xs text-[var(--warn-ink)]">{notice}</p>}
    <div className="min-h-0 space-y-3 overflow-y-auto p-4">
      {selected && current ? <>
        <p className="text-xs text-[var(--ink-muted)]">{selected.peer.host} · {current.provider} · {l('Last 20 messages', '최근 메시지 20개')}</p>
        {messages?.map((m, i) => <article key={i} className="rounded-lg bg-[var(--surface-subtle)] px-4 py-3">
          <h3 className="mb-1 text-xs font-semibold">{m.role === 'user' ? l('You', '사용자') : current.provider}</h3>
          <p className="whitespace-pre-wrap break-words text-sm leading-relaxed">{m.text}</p>
        </article>)}
        {!messages?.length && <p className="text-sm">{peer?.offline ? l('Offline', '오프라인') : loading ? l('Loading…', '불러오는 중…') : l('No messages.', '메시지가 없습니다.')}</p>}
      </> : <>
        <p className="text-xs leading-relaxed text-[var(--ink-secondary)]">{l('Copy a pairing link from the other computer. Connections are kept only in memory until disconnected or the local server restarts.',
          '다른 컴퓨터의 모바일 페어링에서 링크를 복사하세요. 연결은 메모리에만 보관되며 연결을 끊거나 이 서버를 다시 시작하면 사라집니다.')}</p>
        {preview ? <section className="space-y-2 rounded-lg border border-[var(--border)] p-3 text-sm">
          <strong className="block break-all font-mono">{preview.host}</strong>
          <p>{l('Send the one-time invite code to this host and read its shared chats?', '이 컴퓨터에 일회용 코드를 보내고 공유 대화를 읽을까요?')}</p>
          <div className="flex justify-end gap-2">
            <button className={button} disabled={saving} onClick={() => setPreview(undefined)}>{l('Cancel', '취소')}</button>
            <button className="te-key-signal rounded-md px-3 py-2 text-xs" disabled={saving} onClick={() => void change('connect', preview.link)}>{l('Connect', '연결')}</button>
          </div>
        </section> : <div className="flex">
          <input aria-label={l('Pairing link', '페어링 링크')} className={input} placeholder={l('Paste a nocap pairing link', 'nocap 페어링 링크 붙여넣기')} disabled={saving}
            autoComplete="off" spellCheck={false} value="" onChange={e => void change('preview', e.currentTarget.value.trim())}/>
        </div>}
        {connections.map(c => <div key={c.id} className="flex items-center gap-2 text-xs">
          <Monitor size={14}/><span className="min-w-0 flex-1 truncate font-mono">{c.host}</span>
          <span>{c.loading ? l('Loading…', '불러오는 중…') : c.offline ? l('Offline', '오프라인') : c.rows.length}</span>
          <button className={button} disabled={saving} onClick={() => void change('remove', c.id)}><Unplug size={12}/>{l('Disconnect', '연결 해제')}</button>
        </div>)}
        {!!connections.length && <div className="flex"><input type="search" className={input} value={query} onChange={e => setQuery(e.target.value)}
          placeholder={l('Search by computer, chat, CLI or status', '컴퓨터·세션·CLI·상태 검색')} aria-label={l('Search shared chats', '공유 세션 검색')}/></div>}
        {matches.length > 0 && <ul className="divide-y divide-[var(--border)]">{matches.map(row =>
          <li key={row.peer.id + row.thread_id}><button className="flex w-full items-center gap-3 rounded-md px-2 py-2 text-left hover:bg-[var(--surface-hover)]"
            disabled={saving || !!preview} onClick={() => { setMessages(undefined); setSelected(row); setNotice(''); }}>
            <span className="min-w-0 flex-1"><span className="block truncate text-sm">{row.title || row.provider}</span>
              <span className="block truncate text-xs text-[var(--ink-muted)]">{row.peer.host} · {row.provider}</span></span>
            <span className="text-xs">{status[row.status][ko ? 1 : 0]}</span>
          </button></li>)}</ul>}
        {!matches.length && (!!connections.length || loading) && <p className="text-sm text-[var(--ink-muted)]">{loading ? l('Loading…', '불러오는 중…') : l('No matching shared sessions.', '일치하는 공유 세션이 없습니다.')}</p>}
      </>}
    </div>
  </ModalShell>;
}
