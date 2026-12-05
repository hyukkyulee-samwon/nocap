import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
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

declare global {
  interface Window {
    /** Lets the native shell re-establish the chat socket at once, e.g. after the Mac wakes. */
    __nocapReconnect?: () => void;
  }
}

// What a thread needs from the one long-lived socket.
interface Link {
  send(message: WsClientMsg): void;
  /** The socket is open and has said hello. */
  ready(): boolean;
  close(): void;
}

const offline: Link = { send() {}, ready: () => false, close() {} };

interface ThreadSinks {
  snapshot(value: StudioSnapshot | null): void;
  synchronized(value: boolean): void;
  error(value: string): void;
  remember(thread: HarnessThreadSummary): void;
  missing(threadId: string): void;
}

// One open thread's ordered view of its events. It rides whichever socket is
// current, so switching chats only swaps the subscription.
function openThread(threadId: string, link: { current: Link }, sinks: ThreadSinks) {
  let disposed = false;
  let threadEpoch: string | undefined;
  const retired = new Set<string>();
  let current: StudioSnapshot | null = null;
  let synced = false;
  let cursorTarget = 0;
  let fetching: Promise<void> | undefined;
  let generation = 0;
  let gapTimer: number | undefined;
  let lagTimer: number | undefined;
  const gaps = new Map<number, HarnessEvent>();

  function subscribe() {
    if (current && threadEpoch === current.epoch) {
      link.current.send({ op: 'subscribe', targets: [{ thread_id: threadId, epoch: current.epoch, after_seq: current.seq }] });
    }
  }
  function unsynced() {
    synced = false;
    sinks.synchronized(false);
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
    sinks.synchronized(synced && current.seq >= cursorTarget && !gaps.size);
    sinks.snapshot(current);
    sinks.remember(current.thread);
  }
  function install(value: ThreadSnapshot, authoritative = false) {
    if (disposed || value.thread.thread_id !== threadId || retired.has(value.epoch)) return;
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
    if (disposed) return Promise.resolve();
    if (fetching) return fetching;
    const version = generation;
    fetching = api.getHarnessThread(threadId).then(value => {
      if (disposed || generation !== version) return;
      install(value, true);
      subscribe();
      sinks.error('');
    }).catch(e => {
      if (!disposed && version === generation) {
        unsynced();
        if (e instanceof HttpError && e.status === 404) {
          sinks.missing(threadId);
        } else {
          sinks.error(e instanceof Error ? e.message : String(e));
          link.current.close();
        }
      }
    }).finally(() => { if (version === generation) fetching = undefined; });
    return fetching;
  }
  function receive(ev: HarnessEvent) {
    if (disposed || retired.has(ev.epoch)) return;
    if (ev.v !== 1) { link.current.close(); return; }
    if (threadEpoch && ev.epoch !== threadEpoch) {
      unsynced();
      void sync();
      return;
    }
    if ((current && ev.seq <= current.seq) || gaps.has(ev.seq)) return;
    gaps.set(ev.seq, ev);
    if (gaps.size > 512 && ev.seq !== (current?.seq ?? 0) + 1) {
      gaps.clear();
      unsynced();
      void sync();
    } else {
      publish();
      if (gaps.size && gapTimer === undefined) {
        gapTimer = window.setTimeout(() => { gapTimer = undefined; void sync(); }, 500);
      }
    }
  }
  // A hello opens every socket, and follows again once capabilities are probed.
  function hello(threads: HarnessThreadSummary[], serverChanged: boolean) {
    if (disposed) return;
    const advertised = threads.find(t => t.thread_id === threadId);
    if (serverChanged || !advertised || current?.epoch !== advertised.epoch) {
      generation++;
      fetching = undefined;
      if (threadEpoch && threadEpoch !== advertised?.epoch) retired.add(threadEpoch);
      current = null;
      synced = false;
      window.clearTimeout(gapTimer);
      gapTimer = undefined;
      gaps.clear();
      sinks.snapshot(null);
      sinks.synchronized(false);
    }
    cursorTarget = advertised?.last_seq ?? 0;
    threadEpoch = advertised?.epoch ?? current?.epoch;
    if (!advertised) sinks.missing(threadId);
    else if (current && synced) {
      subscribe();
      sinks.synchronized(!gaps.size && current.seq >= cursorTarget);
    } else void sync();
  }
  function index(list: HarnessThreadSummary[]) {
    if (disposed) return;
    const head = list.find(t => t.thread_id === threadId);
    if (!head) { sinks.missing(threadId); return; }
    if (!current) return;
    if (head.epoch !== current.epoch) {
      void sync();
    } else if (head.last_seq > current.seq) {
      // While a turn streams, the index is always a few events ahead of
      // the socket. Refetch only if the socket fails to catch up.
      const streaming = synced && link.current.ready() &&
        (head.status === 'running' || current.thread.status === 'running');
      if (!streaming) void sync();
      else if (lagTimer === undefined) {
        const { epoch, last_seq } = head;
        lagTimer = window.setTimeout(() => {
          lagTimer = undefined;
          if (!disposed && current?.epoch === epoch && current.seq < last_seq) void sync();
        }, 2500);
      }
    } else sinks.remember(current.thread);
  }
  return {
    threadId, install, receive, hello, index, sync,
    expired(epoch: string) {
      if (disposed || retired.has(epoch)) return;
      unsynced();
      void sync();
    },
    // The socket dropped: what is on screen stays, and the next hello resumes from it.
    disconnected() {
      if (disposed) return;
      generation++;
      fetching = undefined;
      sinks.synchronized(false);
    },
    dispose() {
      disposed = true;
      generation++;
      window.clearTimeout(gapTimer);
      window.clearTimeout(lagTimer);
    },
  };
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
  const linkRef = useRef<Link>(offline);
  const sessionRef = useRef<ReturnType<typeof openThread> | null>(null);
  const missingRef = useRef(onMissing);
  useLayoutEffect(() => { missingRef.current = onMissing; }, [onMissing]);
  // Bumped whenever something newer than an in-flight index request is learned.
  const listVersion = useRef(0);
  const noteThread = useCallback((thread: HarnessThreadSummary) => {
    setThreads(list => {
      const old = list.find(t => t.thread_id === thread.thread_id);
      if (old && old.epoch === thread.epoch && old.last_seq > thread.last_seq) return list;
      return [thread, ...list.filter(t => t.thread_id !== thread.thread_id)];
    });
  }, []);
  // A summary handed in by a caller (a thread it just created or changed) must
  // not be undone by an index request that left before it existed.
  const remember = useCallback((thread: HarnessThreadSummary) => {
    listVersion.current++;
    noteThread(thread);
  }, [noteThread]);

  // The connection: one socket for as long as the view is mounted. It keeps
  // `connected`, capabilities, the cook order and the thread index current.
  useEffect(() => {
    let disposed = false;
    let socket: WebSocket | undefined;
    let greeted = false;
    let serverEpoch: string | undefined;
    let capsVersion = 0;
    let retry = 0;
    let lastReceived = Date.now();
    let reconnectTimer: number | undefined;
    let probeTimer: number | undefined;

    function send(message: WsClientMsg) {
      if (socket?.readyState === WebSocket.OPEN) socket.send(JSON.stringify(message));
    }
    async function loadIndex() {
      const version = ++listVersion.current;
      const session = sessionRef.current;
      try {
        const list = await api.getHarnessThreads();
        if (disposed || version !== listVersion.current) return;
        setThreads(list);
        // An answer that predates a chat switch says nothing about the new thread.
        if (session && session === sessionRef.current) session.index(list);
      } catch { /* The next poll or hello supplies the index. */ }
    }
    async function loadCapabilities() {
      const version = ++capsVersion;
      try {
        const caps = await api.getHarnessCapabilities();
        if (!disposed && version === capsVersion) setCapabilities(caps);
      } catch (e) {
        if (!disposed && version === capsVersion) setError(String(e));
      }
    }
    function down() {
      greeted = false;
      sessionRef.current?.disconnected();
      setSynchronized(false);
      setConnected(false);
    }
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
            const serverChanged = serverEpoch !== undefined && serverEpoch !== msg.epoch;
            serverEpoch = msg.epoch;
            retry = 0;
            ++listVersion.current;
            ++capsVersion;
            greeted = true;
            setCapabilities(msg.capabilities);
            setCookOrder(msg.cook_order);
            setThreads(msg.threads);
            setConnected(true);
            setError('');
            sessionRef.current?.hello(msg.threads, serverChanged);
            break;
          }
          case 'snapshot': sessionRef.current?.install(msg.snapshot); break;
          case 'event': {
            const session = sessionRef.current;
            if (session?.threadId === msg.event.thread_id) session.receive(msg.event);
            else if (msg.event.payload.kind === 'thread_updated') noteThread({ ...msg.event.payload.thread, last_seq: msg.event.seq });
            break;
          }
          case 'history_expired':
            if (sessionRef.current?.threadId === msg.thread_id) sessionRef.current.expired(msg.epoch);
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
        down();
        window.clearTimeout(reconnectTimer);
        reconnectTimer = window.setTimeout(connect, Math.min(15000, 500 * 2 ** retry++));
      };
    }
    // Drop the socket without waiting for its close handshake, which a
    // half-dead connection may never finish.
    function replace() {
      if (disposed) return;
      const old = socket;
      socket = undefined;
      old?.close();
      down();
      window.clearTimeout(reconnectTimer);
      connect();
    }
    function reconnectNow() {
      if (disposed) return;
      retry = 0;
      const ws = socket;
      if (ws?.readyState !== WebSocket.OPEN) { replace(); return; }
      // An open socket is kept if it still answers; after sleep it may only look open.
      const probedAt = Date.now();
      send({ op: 'ping', ts: probedAt });
      window.clearTimeout(probeTimer);
      probeTimer = window.setTimeout(() => {
        if (ws === socket && lastReceived < probedAt) replace();
      }, 3000);
      void loadIndex();
    }

    linkRef.current = { send, ready: () => greeted && socket?.readyState === WebSocket.OPEN, close: () => socket?.close() };
    refreshRef.current = async () => { await Promise.all([loadIndex(), sessionRef.current?.sync(), loadCapabilities()]); };
    const reconnectHook = () => reconnectNow();
    window.__nocapReconnect = reconnectHook;
    void loadIndex();
    void loadCapabilities();
    connect();
    const indexTimer = window.setInterval(loadIndex, 5000);
    const heartbeat = window.setInterval(() => {
      if (Date.now() - lastReceived > 45000) replace();
      else send({ op: 'ping', ts: Date.now() });
    }, 15000);
    return () => {
      disposed = true;
      window.clearInterval(indexTimer);
      window.clearInterval(heartbeat);
      window.clearTimeout(reconnectTimer);
      window.clearTimeout(probeTimer);
      socket?.close();
      linkRef.current = offline;
      refreshRef.current = async () => {};
      if (window.__nocapReconnect === reconnectHook) delete window.__nocapReconnect;
    };
  }, [noteThread]);

  // The open thread: a subscription on the socket that is already there.
  useEffect(() => {
    setSnapshot(null);
    setSynchronized(false);
    setError('');
    if (!threadId) return;
    const session = openThread(threadId, linkRef, {
      snapshot: setSnapshot,
      synchronized: setSynchronized,
      error: setError,
      remember: noteThread,
      missing: id => missingRef.current(id),
    });
    sessionRef.current = session;
    // Before the first hello there is nothing to ask yet; the hello starts the sync.
    if (linkRef.current.ready()) void session.sync();
    return () => {
      session.dispose();
      if (sessionRef.current === session) sessionRef.current = null;
      linkRef.current.send({ op: 'unsubscribe', thread_ids: [threadId] });
    };
  }, [threadId, noteThread]);

  const own = snapshot?.thread.thread_id === threadId ? snapshot : null;
  return {
    capabilities, threads, cookOrder, connected, error, refresh, remember,
    synchronized: synchronized && !!own,
    snapshot: own,
  };
}
