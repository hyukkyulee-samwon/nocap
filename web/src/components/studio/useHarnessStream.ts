import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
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

export type StudioSnapshot = Omit<ThreadSnapshot, 'latest_diff'> & { latest_diff?: string | null };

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
    case 'turn_completed': {
      const terminal = p.status === 'failed' || p.status === 'interrupted' ? p.status : 'completed';
      next.items = next.items.map(item => item.turn_id === p.turn_id && /^(in_?progress|running|active)$/i.test(item.status ?? '')
        ? { ...item, status: terminal } : item);
      next.pending_approvals = next.pending_approvals.filter(a => a.turn_id !== p.turn_id);
      thread.pending_approval_count = next.pending_approvals.length;
      if (!thread.active_turn_id || thread.active_turn_id === p.turn_id) {
        delete thread.active_turn_id;
        thread.status = p.status === 'failed' ? 'error' : thread.pending_approval_count ? 'needs_approval' : 'idle';
        if (terminal === 'completed') thread.last_completed_seq = event.seq;
        thread.last_error = p.error;
      }
      break;
    }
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
  remember(thread: HarnessThreadSummary, reset?: boolean): void;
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
  let resetPending = false;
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
  function publish(reset = false) {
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
    sinks.remember(current.thread, reset);
  }
  function resetCursor(epoch?: string) {
    generation++;
    fetching = undefined;
    if (threadEpoch && epoch !== threadEpoch) retired.add(threadEpoch);
    if (epoch) retired.delete(epoch);
    threadEpoch = epoch;
    current = null;
    cursorTarget = 0;
    resetPending = true;
    gaps.clear();
    window.clearTimeout(gapTimer);
    window.clearTimeout(lagTimer);
    gapTimer = lagTimer = undefined;
    unsynced();
    sinks.snapshot(null);
  }
  function install(value: ThreadSnapshot) {
    if (disposed || value.thread.thread_id !== threadId) return;
    if ((threadEpoch && value.epoch !== threadEpoch) || (current && value.seq < current.seq)) {
      resetCursor(value.epoch);
    }
    retired.delete(value.epoch);
    if (resetPending) gaps.clear();
    threadEpoch = value.epoch;
    current = value;
    cursorTarget = value.seq;
    synced = true;
    for (const [seq, ev] of gaps) if (seq <= value.seq || ev.epoch !== value.epoch) gaps.delete(seq);
    sinks.error('');
    publish(resetPending);
    resetPending = false;
  }
  function sync(): Promise<void> {
    if (disposed) return Promise.resolve();
    if (fetching) return fetching;
    const version = generation;
    const atRequest = current;
    fetching = api.getHarnessThread(threadId).then(value => {
      if (disposed || generation !== version) return;
      // The socket may have advanced while HTTP was in flight.
      if (current === atRequest || current?.epoch !== value.epoch || current.seq <= value.seq) install(value);
      subscribe();
    }).catch(e => {
      if (!disposed && version === generation) {
        unsynced();
        if (e instanceof HttpError && e.status === 404) {
          sinks.missing(threadId);
        } else {
          sinks.error(e instanceof Error ? e.message : String(e));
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
    if (serverChanged || !advertised || current?.epoch !== advertised.epoch || current.seq > advertised.last_seq) {
      resetCursor(advertised?.epoch);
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
    if (!current || !synced || head.epoch !== current.epoch || head.last_seq < current.seq) {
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
    threadId, receive, hello, index, sync,
    snapshot(value: ThreadSnapshot) {
      // A queued HTTP response from before this WS snapshot cannot supersede it.
      generation++;
      fetching = undefined;
      const resubscribe = resetPending || current?.epoch !== value.epoch || current.seq > value.seq;
      install(value);
      if (resubscribe) subscribe();
    },
    error(code: string | undefined, message: string, subscriptionFailed = false) {
      if (subscriptionFailed) unsynced();
      if (code === 'thread_not_found') sinks.missing(threadId);
      else sinks.error(message);
    },
    expired(epoch: string) {
      if (disposed) return;
      resetCursor(epoch);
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

type ThreadSession = ReturnType<typeof openThread>;

const noIds: string[] = [];
const without = <T,>(record: Record<string, T>, ids: string[]) => {
  if (!ids.some(id => id in record)) return record;
  const next = { ...record };
  for (const id of ids) delete next[id];
  return next;
};
/** The key a live thread goes by in the sidebar and in `unreadDoneIds`. */
const liveKey = (threadId: string) => 'live:' + threadId;

/**
 * One socket, any number of open threads. `threadId` is the primary pane's
 * thread; `extraThreadIds` are the other panes'. Each streams live at once,
 * and moving a thread between the two never drops its subscription.
 *
 * The second argument may also be the `onMissing` callback, as it was before
 * split panes existed.
 */
export function useHarnessStream(
  threadId: string | null,
  extraThreadIds?: string[] | ((id: string) => void),
  onMissing?: (id: string) => void,
  isVisible?: (thread: HarnessThreadSummary) => boolean,
) {
  const extras = Array.isArray(extraThreadIds) ? extraThreadIds : noIds;
  const missingHandler = typeof extraThreadIds === 'function' ? extraThreadIds : onMissing;
  const [threads, setThreads] = useState<HarnessThreadSummary[]>([]);
  const [capabilities, setCapabilities] = useState<ProviderCapabilities[]>([]);
  const [cookOrder, setCookOrder] = useState<CookOrderProjection[] | null>(null);
  const [snapshotsById, setSnapshots] = useState<Record<string, StudioSnapshot>>({});
  const [syncedById, setSynced] = useState<Record<string, boolean>>({});
  const [errorsById, setErrors] = useState<Record<string, string>>({});
  const [connected, setConnected] = useState(false);
  const [connectionError, setConnectionError] = useState('');
  const [indexLoaded, setIndexLoaded] = useState(false);
  const refreshRef = useRef<() => Promise<void>>(async () => {});
  const refresh = useCallback(() => refreshRef.current(), []);
  const linkRef = useRef<Link>(offline);
  const sessionsRef = useRef(new Map<string, ThreadSession>());
  const missingRef = useRef(missingHandler);
  useLayoutEffect(() => { missingRef.current = missingHandler; }, [missingHandler]);
  // Bumped whenever something newer than an in-flight index request is learned.
  const listVersion = useRef(0);
  const indexRef = useRef(new Map<string, HarnessThreadSummary>());
  const replaceIndex = useCallback((list: HarnessThreadSummary[]) => {
    indexRef.current = new Map(list.map(t => [t.thread_id, t]));
    setThreads(list);
  }, []);
  const noteThread = useCallback((thread: HarnessThreadSummary, reset = false) => {
    const index = indexRef.current;
    const old = index.get(thread.thread_id);
    if (reset && old && (old.epoch !== thread.epoch || old.last_seq > thread.last_seq)) listVersion.current++;
    if (!reset && old?.epoch === thread.epoch && old.last_seq > thread.last_seq) return;
    if (old !== thread) replaceIndex([thread, ...Array.from(index.values()).filter(t => t.thread_id !== thread.thread_id)]);
  }, [replaceIndex]);
  // A summary handed in by a caller (a thread it just created or changed) must
  // not be undone by an index request that left before it existed.
  const remember = useCallback((thread: HarnessThreadSummary) => {
    listVersion.current++;
    noteThread(thread);
  }, [noteThread]);

  // Every thread on screen, the primary first. The joined key changes only
  // when the set does, so a re-render with a fresh array is not a resubscribe.
  const openKey = Array.from(new Set(threadId ? [threadId, ...extras] : extras)).join('\n');
  const openIds = useMemo(() => openKey ? openKey.split('\n') : noIds, [openKey]);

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
    const sessions = sessionsRef.current;

    function send(message: WsClientMsg) {
      if (socket?.readyState === WebSocket.OPEN) socket.send(JSON.stringify(message));
    }
    let indexRequest: Promise<void> | undefined;
    function loadIndex() {
      if (indexRequest) return indexRequest;
      const version = listVersion.current;
      const before = indexRef.current;
      const asked = Array.from(sessions.values());
      indexRequest = api.getHarnessThreads().then(list => {
        if (disposed || version !== listVersion.current) return;
        const merged = new Map(list.map(t => [t.thread_id, t]));
        for (const [id, newer] of indexRef.current) {
          // Preserve a thread that changed via the socket after this poll left.
          const polled = merged.get(id);
          if (before.get(id) !== newer && (!polled || newer.epoch !== polled.epoch || newer.last_seq >= polled.last_seq))
            merged.set(id, newer);
        }
        const latest = Array.from(merged.values());
        replaceIndex(latest);
        setIndexLoaded(true);
        for (const session of asked) if (sessions.get(session.threadId) === session) session.index(latest);
      }).catch(() => { /* The next poll or hello supplies the index. */ })
        .finally(() => { indexRequest = undefined; });
      return indexRequest;
    }
    async function loadCapabilities() {
      const version = ++capsVersion;
      try {
        const caps = await api.getHarnessCapabilities();
        if (!disposed && version === capsVersion) setCapabilities(caps);
      } catch (e) {
        if (!disposed && version === capsVersion) setConnectionError(String(e));
      }
    }
    function down() {
      greeted = false;
      for (const session of sessions.values()) session.disconnected();
      setSynced({});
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
            if (msg.v !== 1) { setConnectionError('Unsupported chat protocol v' + msg.v); ws.close(); return; }
            const serverChanged = serverEpoch !== undefined && serverEpoch !== msg.epoch;
            serverEpoch = msg.epoch;
            retry = 0;
            ++listVersion.current;
            ++capsVersion;
            greeted = true;
            setCapabilities(msg.capabilities);
            setCookOrder(msg.cook_order);
            replaceIndex(msg.threads);
            setIndexLoaded(true);
            setConnected(true);
            setConnectionError('');
            for (const session of Array.from(sessions.values())) session.hello(msg.threads, serverChanged);
            break;
          }
          case 'snapshot': sessions.get(msg.snapshot.thread.thread_id)?.snapshot(msg.snapshot); break;
          case 'event': {
            const session = sessions.get(msg.event.thread_id);
            if (session) session.receive(msg.event);
            else if (msg.event.payload.kind === 'thread_updated') noteThread({ ...msg.event.payload.thread, last_seq: msg.event.seq });
            break;
          }
          case 'history_expired': sessions.get(msg.thread_id)?.expired(msg.epoch); break;
          case 'cook_order_updated': setCookOrder(msg.cook_order); break;
          case 'command_ack':
            if (!msg.ok) {
              const message = msg.error ?? msg.command_id;
              if (msg.thread_id) sessions.get(msg.thread_id)?.error(msg.error, message);
              else setConnectionError(message);
            }
            break;
          case 'error':
            if (msg.thread_id) sessions.get(msg.thread_id)?.error(msg.code, msg.message, true);
            else setConnectionError(msg.message);
            break;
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
    refreshRef.current = async () => {
      await Promise.all([loadIndex(), loadCapabilities(), ...Array.from(sessions.values(), session => session.sync())]);
    };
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
  }, [noteThread, replaceIndex]);

  // The open threads: subscriptions on the socket that is already there. Only
  // the difference is applied, so a thread that stays on screen (or moves from
  // one pane to the other) keeps streaming while its neighbour is swapped out.
  useEffect(() => {
    const sessions = sessionsRef.current;
    const wanted = new Set(openIds);
    const closed: string[] = [];
    for (const [id, session] of sessions) {
      if (wanted.has(id)) continue;
      session.dispose();
      sessions.delete(id);
      closed.push(id);
    }
    if (closed.length) {
      linkRef.current.send({ op: 'unsubscribe', thread_ids: closed });
      setSnapshots(prev => without(prev, closed));
      setSynced(prev => without(prev, closed));
      setErrors(prev => without(prev, closed));
    }
    for (const id of openIds) {
      if (sessions.has(id)) continue;
      const session = openThread(id, linkRef, {
        snapshot: value => setSnapshots(prev => value ? { ...prev, [id]: value } : without(prev, [id])),
        synchronized: value => setSynced(prev => !!prev[id] === value ? prev : { ...prev, [id]: value }),
        error: value => {
          setErrors(prev => (prev[id] ?? '') === value ? prev : { ...prev, [id]: value });
        },
        remember: noteThread,
        missing: missing => missingRef.current?.(missing),
      });
      sessions.set(id, session);
      // Before the first hello there is nothing to ask yet; the hello starts the sync.
      if (linkRef.current.ready()) void session.sync();
    }
  }, [openIds, noteThread]);

  // Leaving the view closes every thread. Runs before a remount reopens them.
  useEffect(() => {
    const sessions = sessionsRef.current;
    return () => {
      const ids = Array.from(sessions.keys());
      for (const session of sessions.values()) session.dispose();
      sessions.clear();
      if (ids.length) linkRef.current.send({ op: 'unsubscribe', thread_ids: ids });
    };
  }, []);

  // A stale error belongs to the conversation it was raised in.
  useEffect(() => { setConnectionError(''); }, [openKey]);

  // A collapsed split keeps both subscriptions but only its visible chat is read.
  const lastSeenCompletedSeq = useRef(new Map<string, { epoch: string; seq: number }>());
  const [unreadDoneIds, setUnread] = useState<Set<string>>(() => new Set());
  useLayoutEffect(() => {
    const seen = lastSeenCompletedSeq.current;
    const nextSeen = new Map<string, { epoch: string; seq: number }>();
    const finished = new Set<string>();
    const clear = new Set<string>();
    for (const thread of threads) {
      const { thread_id: id, epoch, status } = thread;
      const seq = thread.last_completed_seq ?? 0;
      const prior = seen.get(id);
      const sameHistory = prior?.epoch === epoch && prior.seq <= thread.last_seq;
      nextSeen.set(id, { epoch, seq: sameHistory ? Math.max(prior.seq, seq) : seq });
      const visible = isVisible ? isVisible(thread) : openIds.includes(id);
      if (visible || status !== 'idle' || !sameHistory) clear.add(liveKey(id));
      else if (seq > prior.seq) finished.add(liveKey(id));
    }
    lastSeenCompletedSeq.current = nextSeen;
    setUnread(previous => {
      const next = new Set(previous);
      for (const key of previous) if (!nextSeen.has(key.slice(5)) || clear.has(key)) next.delete(key);
      for (const key of finished) next.add(key);
      return next.size === previous.size && [...next].every(key => previous.has(key)) ? previous : next;
    });
  }, [threads, openIds, isVisible]);

  const markRead = useCallback((id: string) => {
    const key = id.startsWith('live:') ? id : liveKey(id);
    setUnread(previous => {
      if (!previous.has(key)) return previous;
      const next = new Set(previous);
      next.delete(key);
      return next;
    });
  }, []);

  const own = threadId ? snapshotsById[threadId] ?? null : null;
  return {
    capabilities, threads, cookOrder, connected, refresh, remember,
    /** The primary thread's view, as before split panes. */
    error: connectionError || (threadId ? errorsById[threadId] ?? '' : ''),
    synchronized: !!own && !!threadId && !!syncedById[threadId],
    snapshot: own,
    /** Every open thread's view, by thread id. */
    snapshotsById, synchronizedById: syncedById, errorsById, connectionError,
    indexLoaded, unreadDoneIds, markRead,
  };
}
