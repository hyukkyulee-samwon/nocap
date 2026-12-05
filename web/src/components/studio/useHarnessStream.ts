import { useCallback, useEffect, useRef, useState } from 'react';
import { api, HttpError } from '../../api';
import type {
  ChatItem, CookOrderProjection, HarnessEvent, HarnessThreadSummary,
  ProviderCapabilities, ThreadSnapshot, WsClientMsg, WsServerMsg,
} from '../../types';

function upsert(items: ChatItem[], item: ChatItem) {
  const index = items.findIndex(existing => existing.id === item.id);
  if (index < 0) return [...items, item];
  const next = items.slice();
  next[index] = item;
  return next;
}

type StudioSnapshot = Omit<ThreadSnapshot, 'latest_diff'> & { latest_diff?: string | null };

// Called only for the next contiguous event, following OrderedThreadState in Rust.
export function applyHarnessEvent(previous: StudioSnapshot, event: HarnessEvent): StudioSnapshot {
  const p = event.payload;
  const thread = { ...previous.thread, updated_at: event.timestamp, last_seq: event.seq };
  const next = { ...previous, thread, seq: event.seq };
  const base = { turn_id: event.turn_id, timestamp: event.timestamp };
  switch (p.kind) {
    case 'thread_updated':
      next.thread = { ...p.thread, last_seq: event.seq };
      break;
    case 'turn_started':
      next.latest_diff = null;
      next.latest_plan = [];
      Object.assign(thread, { status: 'running', active_turn_id: p.turn_id, last_error: undefined });
      if (p.model) thread.model = p.model;
      break;
    case 'turn_completed':
      next.pending_approvals = next.pending_approvals.filter(a => a.turn_id !== p.turn_id);
      thread.pending_approval_count = next.pending_approvals.length;
      if (!thread.active_turn_id || thread.active_turn_id === p.turn_id) {
        delete thread.active_turn_id;
        thread.status = p.status === 'failed' ? 'error' : thread.pending_approval_count ? 'needs_approval' : 'idle';
        thread.last_error = p.error;
      }
      break;
    case 'item_upserted':
      next.items = upsert(next.items, p.item);
      break;
    case 'text_delta':
    case 'reasoning_delta':
    case 'command_output_delta': {
      const old = next.items.find(i => i.id === p.item_id);
      const command = p.kind === 'command_output_delta';
      const reasoning = p.kind === 'reasoning_delta';
      const item: ChatItem = old ?? {
        ...base, id: p.item_id, text: '', status: 'in_progress', role: command ? 'tool' : 'assistant',
        kind: command ? 'command' : reasoning ? 'reasoning' : 'message',
        title: command ? 'Command' : reasoning ? 'Thinking' : undefined,
        tool_name: command ? 'shell' : undefined,
      };
      next.items = upsert(next.items, { ...item, timestamp: event.timestamp, text: item.text + p.delta });
      break;
    }
    case 'plan_updated':
      next.latest_plan = p.steps;
      next.items = upsert(next.items, {
        ...base, id: 'plan:' + (event.turn_id ?? 'current'), kind: 'plan', role: 'assistant',
        text: p.explanation ?? '', title: 'Plan', status: 'in_progress', plan_steps: p.steps,
      });
      break;
    case 'diff_updated': next.latest_diff = p.diff; break;
    case 'token_usage_updated': next.token_usage = p.usage; break;
    case 'rate_limit_updated': next.rate_limit = p.rate_limit; break;
    case 'approval_opened':
      next.pending_approvals = [...next.pending_approvals.filter(a => a.approval_id !== p.approval.approval_id), p.approval];
      thread.pending_approval_count = next.pending_approvals.length;
      thread.status = 'needs_approval';
      break;
    case 'approval_resolved':
      next.pending_approvals = next.pending_approvals.filter(a => a.approval_id !== p.approval_id);
      thread.pending_approval_count = next.pending_approvals.length;
      if (!thread.pending_approval_count && thread.status === 'needs_approval')
        thread.status = thread.active_turn_id ? 'running' : 'idle';
      break;
    case 'error':
      thread.last_error = p.code + ': ' + p.message;
      next.items = upsert(next.items, {
        ...base, id: 'err:' + event.seq, title: p.code, text: p.message, role: 'system', kind: 'error', status: 'failed',
      });
      break;
  }
  return next;
}

// A transport failure can arrive after the daemon committed a command. Reuse
// its id on retry, but assign a new id even to identical successive user turns.
export function useCommandId() {
  const uncertain = useRef(new Map<string, string>());
  return useCallback(async function run<T>(intent: unknown, send: (id: string) => Promise<T>) {
    const key = JSON.stringify(intent);
    const id = uncertain.current.get(key) ?? (crypto.randomUUID?.() ??
      Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, '0')).join(''));
    uncertain.current.set(key, id);
    try {
      let result: T;
      try { result = await send(id); }
      catch (error) {
        if (!(error instanceof TypeError)) throw error;
        result = await send(id);
      }
      uncertain.current.delete(key);
      return result;
    } catch (error) {
      if (error instanceof HttpError && error.status < 500) uncertain.current.delete(key);
      throw error;
    }
  }, []);
}

export function useHarnessStream(threadId: string | null, onMissing: (id: string) => void) {
  const [threads, setThreads] = useState<HarnessThreadSummary[]>([]);
  const [capabilities, setCapabilities] = useState<ProviderCapabilities[]>([]);
  const [cookOrder, setCookOrder] = useState<CookOrderProjection[] | null>(null);
  const [snapshot, setSnapshot] = useState<StudioSnapshot | null>(null);
  const [synchronized, setSynchronized] = useState(false);
  const [connected, setConnected] = useState(false);
  const [error, setError] = useState('');
  const refreshRef = useRef<() => Promise<void>>(async () => {});
  const refresh = useCallback(() => refreshRef.current(), []);
  const remember = useCallback((thread: HarnessThreadSummary) => {
    setThreads(list => {
      const old = list.find(t => t.thread_id === thread.thread_id);
      if (old && old.epoch === thread.epoch && old.last_seq > thread.last_seq) return list;
      return [thread, ...list.filter(t => t.thread_id !== thread.thread_id)];
    });
  }, []);

  useEffect(() => {
    let disposed = false;
    let socket: WebSocket | undefined;
    let serverEpoch: string | undefined;
    let threadEpoch: string | undefined;
    const retired = new Set<string>();
    let current: StudioSnapshot | null = null;
    let synced = false;
    let cursorTarget = 0;
    let fetching: Promise<void> | undefined;
    let generation = 0;
    let listVersion = 0;
    let capsVersion = 0;
    let retry = 0;
    let lastReceived = Date.now();
    let reconnectTimer: number;
    let gapTimer: number | undefined;
    let lagTimer: number | undefined;
    const gaps = new Map<number, HarnessEvent>();
    setSnapshot(null);
    setConnected(false);
    setSynchronized(false);
    setError('');

    function send(message: WsClientMsg) {
      if (socket?.readyState === WebSocket.OPEN) socket.send(JSON.stringify(message));
    }
    function subscribe() {
      if (threadId && current && threadEpoch === current.epoch) {
        send({ op: 'subscribe', targets: [{ thread_id: threadId, epoch: current.epoch, after_seq: current.seq }] });
      }
    }
    function publish() {
      if (!current) return;
      let event;
      while ((event = gaps.get(current.seq + 1))) {
        gaps.delete(event.seq);
        current = applyHarnessEvent(current, event);
      }
      if (!gaps.size) {
        window.clearTimeout(gapTimer);
        gapTimer = undefined;
      }
      setSynchronized(synced && current.seq >= cursorTarget && !gaps.size);
      setSnapshot(current);
      remember(current.thread);
    }
    function install(value: ThreadSnapshot, authoritative = false) {
      if (value.thread.thread_id !== threadId || retired.has(value.epoch)) return;
      if (threadEpoch && value.epoch !== threadEpoch) {
        if (!authoritative) { void sync(); return; }
        retired.add(threadEpoch);
        cursorTarget = 0;
      }
      if (current?.epoch === value.epoch && current.seq > value.seq) {
        if (authoritative) { synced = true; publish(); }
        return;
      }
      threadEpoch = value.epoch;
      current = value;
      synced = true;
      for (const [seq, ev] of gaps) if (seq <= value.seq || ev.epoch !== value.epoch) gaps.delete(seq);
      publish();
    }
    function sync(): Promise<void> {
      if (!threadId || disposed) return Promise.resolve();
      if (fetching) return fetching;
      const version = generation;
      fetching = api.getHarnessThread(threadId).then(value => {
        if (disposed || generation !== version) return;
        install(value, true);
        subscribe();
        setError('');
      }).catch(e => {
        if (!disposed && version === generation) {
          synced = false;
          setSynchronized(false);
          if (e instanceof HttpError && e.status === 404) {
            onMissing(threadId);
          } else {
            setError(e instanceof Error ? e.message : String(e));
            socket?.close();
          }
        }
      }).finally(() => { if (version === generation) fetching = undefined; });
      return fetching;
    }
    function receive(ev: HarnessEvent) {
      if (ev.thread_id !== threadId) {
        if (ev.payload.kind === 'thread_updated') remember({ ...ev.payload.thread, last_seq: ev.seq });
        return;
      }
      if (retired.has(ev.epoch)) return;
      if (ev.v !== 1) { socket?.close(); return; }
      if (threadEpoch && ev.epoch !== threadEpoch) {
        synced = false;
        setSynchronized(false);
        void sync();
        return;
      }
      if ((current && ev.seq <= current.seq) || gaps.has(ev.seq)) return;
      gaps.set(ev.seq, ev);
      if (gaps.size > 512 && ev.seq !== (current?.seq ?? 0) + 1) {
        gaps.clear();
        synced = false;
        setSynchronized(false);
        void sync();
      } else {
        publish();
        if (gaps.size && gapTimer === undefined) {
          gapTimer = window.setTimeout(() => { gapTimer = undefined; void sync(); }, 500);
        }
      }
    }
    async function loadIndex() {
      const version = ++listVersion;
      try {
        const list = await api.getHarnessThreads();
        if (disposed || version !== listVersion) return;
        setThreads(list);
        if (threadId && !list.some(t => t.thread_id === threadId)) {
          onMissing(threadId);
          return;
        }
        if (current) {
          const head = list.find(t => t.thread_id === threadId);
          if (head && head.epoch !== current.epoch) {
            void sync();
          } else if (head && head.last_seq > current.seq) {
            // While a turn streams, the index is always a few events ahead of
            // the socket. Refetch only if the socket fails to catch up.
            const streaming = synced && socket?.readyState === WebSocket.OPEN &&
              (head.status === 'running' || current.thread.status === 'running');
            if (!streaming) void sync();
            else if (lagTimer === undefined) {
              const { epoch, last_seq } = head;
              lagTimer = window.setTimeout(() => {
                lagTimer = undefined;
                if (!disposed && current?.epoch === epoch && current.seq < last_seq) void sync();
              }, 2500);
            }
          } else remember(current.thread);
        }
      } catch { /* The next poll or hello supplies the index. */ }
    }
    void loadIndex();
    async function loadCapabilities() {
      const version = ++capsVersion;
      try {
        const caps = await api.getHarnessCapabilities();
        if (!disposed && version === capsVersion) setCapabilities(caps);
      } catch (e) {
        if (!disposed && version === capsVersion) setError(String(e));
      }
    }
    void loadCapabilities();
    refreshRef.current = async () => { await Promise.all([loadIndex(), sync(), loadCapabilities()]); };

    function connect() {
      if (disposed) return;
      const ws = new WebSocket((location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/ws/chat');
      socket = ws;
      lastReceived = Date.now();
      ws.onmessage = ({ data }) => {
        if (disposed || ws !== socket) return;
        lastReceived = Date.now();
        let msg: WsServerMsg;
        try { msg = JSON.parse(data); } catch { ws.close(); return; }
        switch (msg.op) {
          case 'hello': {
            if (msg.v !== 1) { setError('Unsupported chat protocol v' + msg.v); ws.close(); return; }
            const advertised = msg.threads.find(t => t.thread_id === threadId);
            if (serverEpoch !== msg.epoch || !advertised || current?.epoch !== advertised.epoch) {
              generation++;
              fetching = undefined;
              if (threadEpoch && threadEpoch !== advertised?.epoch) retired.add(threadEpoch);
              current = null;
              synced = false;
              window.clearTimeout(gapTimer);
              gapTimer = undefined;
              gaps.clear();
              setSnapshot(null);
              setSynchronized(false);
            }
            cursorTarget = advertised?.last_seq ?? 0;
            threadEpoch = advertised?.epoch ?? current?.epoch;
            serverEpoch = msg.epoch;
            retry = 0;
            ++listVersion;
            ++capsVersion;
            setCapabilities(msg.capabilities);
            setCookOrder(msg.cook_order);
            setThreads(msg.threads);
            setConnected(true);
            setError('');
            if (!advertised) {
              if (threadId) onMissing(threadId);
            } else if (current && synced) {
              subscribe();
              setSynchronized(!gaps.size && current.seq >= cursorTarget);
            } else void sync();
            break;
          }
          case 'snapshot': install(msg.snapshot); break;
          case 'event': receive(msg.event); break;
          case 'history_expired':
            if (msg.thread_id === threadId && !retired.has(msg.epoch)) {
              synced = false;
              setSynchronized(false);
              void sync();
            }
            break;
          case 'cook_order_updated': setCookOrder(msg.cook_order); break;
          case 'command_ack': if (!msg.ok) setError(msg.error ?? msg.command_id); break;
          case 'error': setError(msg.message); break;
          case 'pong': break;
        }
      };
      ws.onerror = () => ws.close();
      ws.onclose = () => {
        // A socket that was already replaced must not tear down its successor.
        if (disposed || ws !== socket) return;
        generation++;
        fetching = undefined;
        setSynchronized(false);
        setConnected(false);
        window.clearTimeout(reconnectTimer);
        reconnectTimer = window.setTimeout(connect, Math.min(15000, 500 * 2 ** retry++));
      };
    }
    connect();
    const indexTimer = window.setInterval(loadIndex, 5000);
    const heartbeat = window.setInterval(() => {
      if (Date.now() - lastReceived > 45000) socket?.close();
      else send({ op: 'ping', ts: Date.now() });
    }, 15000);
    return () => {
      disposed = true;
      window.clearInterval(indexTimer);
      window.clearInterval(heartbeat);
      window.clearTimeout(reconnectTimer);
      window.clearTimeout(gapTimer);
      window.clearTimeout(lagTimer);
      socket?.close();
      refreshRef.current = async () => {};
    };
  }, [threadId, remember, onMissing]);
  return {
    capabilities, threads, cookOrder, connected, synchronized, error, refresh, remember,
    snapshot: snapshot?.thread.thread_id === threadId ? snapshot : null,
  };
}
