import { finishReceipt, matchingReceipt, trackReceipt } from './pendingReceipts';
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { api, HttpError } from '../../api';
import type { ChatItem, CookOrderProjection, CreateHarnessThreadRequest, HarnessEvent, HarnessThreadSummary, PlanStep, ProviderCapabilities, ProviderKind, ProviderSettings, RemoteSessionDelta, RemoteSessionTranscript, ThreadSnapshot, WsClientMsg, WsServerMsg } from '../../types';

const noIds: string[] = [];
export type StudioSnapshot = Omit<ThreadSnapshot, 'latest_diff'> & { latest_diff?: string | null };
const IMMEDIATE = new Set<HarnessEvent['payload']['kind']>(['turn_started', 'turn_completed', 'approval_opened', 'approval_resolved', 'thread_updated', 'error']);
const DELTAS = new Set<HarnessEvent['payload']['kind']>(['text_delta', 'reasoning_delta', 'command_output_delta']);

/** `published` is the items array React already holds. It is copied before the first write, even when an earlier event of the frame left it alone. */
function applyMutable(snap: StudioSnapshot, index: Map<string, number>, ev: HarnessEvent, cow: boolean, dirty?: Set<string>, published: ChatItem[] | undefined = snap.items): StudioSnapshot {
  const p = ev.payload, meta = { updated_at: ev.timestamp, last_seq: ev.seq };
  const thread = cow ? { ...snap.thread, ...meta } : Object.assign(snap.thread, meta);
  const next = cow ? { ...snap, thread, seq: ev.seq } : Object.assign(snap, { thread, seq: ev.seq });
  const base = { turn_id: ev.turn_id, timestamp: ev.timestamp };
  const items = () => (next.items === published ? (next.items = published.slice()) : next.items);
  const put = (item: ChatItem) => { const arr = items(), pos = index.get(item.id); if (pos === undefined) { index.set(item.id, arr.length); arr.push(item); } else arr[pos] = item; };
  switch (p.kind) {
    case 'thread_updated':
      // These describe the CLI that had the chat before.
      if (p.thread.provider !== snap.thread.provider) { delete next.token_usage; delete next.rate_limit; delete next.account_switched; next.latest_plan = []; next.latest_diff = null; }
      next.thread = { ...p.thread, last_seq: ev.seq }; break;
    case 'turn_started':
      delete next.account_switched;
      next.latest_diff = null; next.latest_plan = [];
      Object.assign(thread, { status: 'running', active_turn_id: p.turn_id, last_error: undefined, interrupted_reason: undefined, ...(p.model ? { model: p.model } : {}) });
      break;
    case 'turn_completed': {
      const terminal = p.status === 'failed' || p.status === 'interrupted' ? p.status : 'completed', arr = items();
      const running = /^(in_?progress|running|active)$/i;
      const settlePlan = (steps: PlanStep[]) => steps.some(s => running.test(s.status))
        ? steps.map(s => running.test(s.status) ? { ...s, status: terminal } : s)
        : steps;
      // Items and approvals without a turn id belong to whichever turn is active, so they settle with it.
      const finishingActive = !thread.active_turn_id || thread.active_turn_id === p.turn_id;
      const settles = (turnId: string | null | undefined) => turnId === p.turn_id || (finishingActive && turnId == null);
      for (let i = 0; i < arr.length; i++) {
        const item = arr[i];
        if (!settles(item.turn_id)) continue;
        const status = running.test(item.status ?? '') ? terminal : item.status;
        const plan = item.plan_steps && settlePlan(item.plan_steps);
        if (status !== item.status || plan !== item.plan_steps) arr[i] = { ...item, status, plan_steps: plan };
      }
      next.pending_approvals = next.pending_approvals.filter(a => !settles(a.turn_id));
      thread.pending_approval_count = next.pending_approvals.length;
      if (finishingActive) {
        next.latest_plan = settlePlan(next.latest_plan);
        delete thread.active_turn_id;
        thread.status = p.status === 'failed' ? 'error' : thread.pending_approval_count ? 'needs_approval' : 'idle';
        if (terminal === 'completed') {
          thread.last_completed_seq = ev.seq;
          thread.last_completed_turn_id = p.turn_id;
          if (!thread.settings.api_credit_account_id) {
            thread.native_synced_at = ev.timestamp;
            delete thread.native_synced_message_count;
          }
        }
        thread.last_error = p.error;
      } else if (!thread.pending_approval_count && thread.status === 'needs_approval') {
        thread.status = 'running';
      }
      break;
    }
    case 'item_upserted': put(p.item); break;
    case 'text_delta': case 'reasoning_delta': case 'command_output_delta': {
      const arr = items(), pos = index.get(p.item_id);
      if (pos !== undefined) {
        const old = arr[pos];
        if (!cow && dirty?.has(old.id)) { old.timestamp = ev.timestamp; old.text += p.delta; }
        else { arr[pos] = { ...old, timestamp: ev.timestamp, text: old.text + p.delta }; dirty?.add(old.id); }
      } else {
        const cmd = p.kind === 'command_output_delta', reas = p.kind === 'reasoning_delta';
        index.set(p.item_id, arr.length); dirty?.add(p.item_id);
        arr.push({ ...base, id: p.item_id, text: p.delta, status: 'in_progress', role: cmd ? 'tool' : 'assistant', kind: cmd ? 'command' : reas ? 'reasoning' : 'message', title: cmd ? 'Command' : reas ? 'Thinking' : undefined, tool_name: cmd ? 'shell' : undefined });
      }
      break;
    }
    case 'plan_updated':
      next.latest_plan = p.steps;
      put({ ...base, id: 'plan:' + (ev.turn_id ?? 'current'), kind: 'plan', role: 'assistant', text: p.explanation ?? '', title: 'Plan', status: 'in_progress', plan_steps: p.steps });
      break;
    case 'diff_updated': next.latest_diff = p.diff; break;
    case 'token_usage_updated': next.token_usage = p.usage; break;
    case 'rate_limit_updated':
      if (p.rate_limit.status === 'account_switched') { delete next.rate_limit; next.account_switched = true; }
      else if (!next.account_switched) next.rate_limit = p.rate_limit;
      break;
    case 'approval_opened':
      next.pending_approvals = [...next.pending_approvals.filter(a => a.approval_id !== p.approval.approval_id), p.approval];
      thread.pending_approval_count = next.pending_approvals.length; thread.status = 'needs_approval';
      break;
    case 'approval_resolved':
      next.pending_approvals = next.pending_approvals.filter(a => a.approval_id !== p.approval_id);
      thread.pending_approval_count = next.pending_approvals.length;
      if (!thread.pending_approval_count && thread.status === 'needs_approval') thread.status = thread.active_turn_id ? 'running' : 'idle';
      break;
    case 'error':
      thread.last_error = p.code + ': ' + p.message;
      put({ ...base, id: 'err:' + ev.seq, title: p.code, text: p.message, role: 'system', kind: 'error', status: 'failed' });
      break;
  }
  return next;
}

export const applyHarnessEvent = (previous: StudioSnapshot, event: HarnessEvent): StudioSnapshot =>
  applyMutable(previous, new Map(previous.items.map((it, i) => [it.id, i])), event, true);

const newCommandId = () => crypto.randomUUID?.() ?? Array.from(crypto.getRandomValues(new Uint8Array(16)), b => b.toString(16).padStart(2, '0')).join('');
type TurnRoute = { create: CreateHarnessThreadRequest } | { steer: string } | { flattened: boolean } | { sideSettings: ProviderSettings | undefined };
export function createCommands() {
  const uncertain = new Set<{ id: string; scope: string; intent: string; route?: TurnRoute }>();
  const find = (scope: string, key: string) => {
    for (const sent of uncertain) if (sent.scope === scope && sent.intent === key) return sent;
  };
  const previous = (scope: string, intent: unknown) => uncertain.size ? find(scope, JSON.stringify(intent))?.route : undefined;
  const pendingCreate = (scope: string, match: (body: CreateHarnessThreadRequest) => boolean) => {
    for (const sent of uncertain) {
      if (sent.scope === scope && sent.route && 'create' in sent.route && match(sent.route.create)) return sent.route.create;
    }
  };
  const forget = (scope: string) => { for (const sent of uncertain) if (sent.scope === scope) uncertain.delete(sent); };
  /** Unsent text that moves to another place takes its attempt along, even one that is still on its way. */
  const migrate = (from: string, to: string) => { for (const sent of uncertain) if (sent.scope === from) sent.scope = to; };
  async function run<T>(scope: string, intent: unknown, send: (id: string) => Promise<T>, route?: TurnRoute, onReplay?: (id: string, turn?: string) => void) {
    const key = JSON.stringify(intent);
    const thread = Array.isArray(intent) && intent[0] === 'turn' && typeof intent[1] === 'string' ? intent[1] : undefined;
    const delivery = route && ('steer' in route || 'flattened' in route) ? route : undefined;
    // composeTurn omits empty attachments, while a restored draft may return [].
    const normalized = thread && Array.isArray(intent) && !intent[3]?.length
      ? JSON.stringify(['turn', thread, intent[2], null]) : key;
    const lookup = thread && delivery && typeof window !== 'undefined'
      ? await matchingReceipt(thread, normalized) : undefined;
    let prior = find(scope, key);
    const restored = lookup?.previous;
    if (thread && restored) {
      // A command id alone cannot prevent replay on old servers or after ledger eviction.
      // Confirm by GET, even if the thread changed from running to idle (or vice versa).
      if (prior?.id !== restored.id) {
        if (prior) uncertain.delete(prior);
        prior = { id: restored.id, scope, intent: key, route: restored.route };
        uncertain.add(prior);
      }
      const receipt = await api.turnReceipt(thread, restored.id).catch(() => undefined);
      if (lookup?.previous !== restored || (receipt?.status !== 'accepted' && receipt?.status !== 'rejected')) {
        throw Error('command_unconfirmed');
      }
      finishReceipt(restored.id, true);
      for (const entry of uncertain) if (entry.id === restored.id) uncertain.delete(entry);
      if (receipt.status === 'accepted') {
        onReplay?.(restored.id, receipt.turn_id ?? ('steer' in restored.route ? restored.route.steer : undefined));
        return { ok: true, thread_id: thread, turn_id: receipt.turn_id } as T;
      }
      // The server confirmed the previous operation never ran. This explicit retry may proceed.
      prior = undefined;
    }
    const sent = prior ?? { id: newCommandId(), scope, intent: key, route };
    if (thread && lookup && delivery) {
      trackReceipt({ id: sent.id, thread, digest: lookup.digest, route: delivery, at: Date.now() });
    }
    uncertain.add(sent);
    if (uncertain.size > 32) uncertain.delete(uncertain.keys().next().value!);
    try {
      let res: T;
      try { res = await send(sent.id); }
      catch (e) {
        // A missing reply may follow a successful turn. Preserve its command ID for an explicit retry.
        if (!(e instanceof TypeError) || (sent.route && ('steer' in sent.route || 'flattened' in sent.route))) throw e;
        res = await send(sent.id);
      }
      finishReceipt(sent.id,true);
      if (uncertain.has(sent)) forget(sent.scope);
      return res;
    } catch (e) {
      // A provider transport failure also arrives as HTTP 400. Only preflight
      // errors are definitive for a tracked request (see harness/receipts.rs).
      const rejected = e instanceof HttpError && e.status < 500 && (lookup
        ? /^(turn_active|turn_mismatch|thread_initializing|permission_denied|approval_scope_required|attachment_not_allowed|attachment_not_found|attachments_unsupported|too_many_attachments|settings_provider_mismatch)$/.test(e.message)
          || /CODEX_ACTIVE_WRITER|already has an active writer|thread-store conflict/.test(e.message)
        : e.message !== 'command_unconfirmed' && e.message !== 'command_id_conflict');
      finishReceipt(sent.id,rejected);
      if (rejected) uncertain.delete(sent);
      throw e;
    }
  }
  return Object.assign(run, { forget, migrate, previous, pendingCreate,
    receiptId:(scope:string,intent:unknown)=>find(scope,JSON.stringify(intent))?.id,
    forgetId:(id:string)=>{for(const entry of uncertain) if(entry.id===id) uncertain.delete(entry);},
  });
}
// Queues and drafts outlive the Sessions view. Their receipts must do the same.
const pageCommands = createCommands();
export const useCommandId = () => pageCommands;

declare global { interface Window { __nocapReconnect?: () => void; } }
interface Link { send(msg: WsClientMsg): void; ready(): boolean; close(): void; }
const offline: Link = { send() {}, ready: () => false, close() {} };
interface ThreadSinks { snapshot(v: StudioSnapshot | null): void; synchronized(v: boolean): void; error(v: string): void; remember(t: HarnessThreadSummary, reset?: boolean, silent?: boolean): void; missing(id: string): void; }

type LooseSettings = Partial<Record<'provider' | 'model' | 'effort' | 'service_tier' | 'approval_policy' | 'sandbox_mode' | 'permission_mode' | 'mode' | 'api_credit_account_id', string>> & { allowed_tools?: string[] };
const listEq = (a: readonly string[] = noIds, b: readonly string[] = noIds) => a === b || (a.length === b.length && a.every((v, i) => v === b[i]));
/** Polled summaries are fresh JSON every time, so nested values are compared by field instead of by reference. */
export const settingsEq = (x?: ProviderSettings, y?: ProviderSettings) => {
  if (x === y) return true;
  if (!x || !y) return false;
  const a: LooseSettings = x, b: LooseSettings = y;
  return a.provider === b.provider && a.model === b.model && a.effort === b.effort && a.service_tier === b.service_tier &&
    a.approval_policy === b.approval_policy && a.sandbox_mode === b.sandbox_mode && a.permission_mode === b.permission_mode &&
    a.mode === b.mode && a.api_credit_account_id === b.api_credit_account_id && listEq(a.allowed_tools, b.allowed_tools);
};
const apiCreditRouteEq = (a: HarnessThreadSummary['api_credit_route'], b: HarnessThreadSummary['api_credit_route']) =>
  a === b || (a == null && b == null) ||
  (!!a && !!b && a.turn_id === b.turn_id && a.account_id === b.account_id && a.account_label === b.account_label && a.failovers === b.failovers);

const cliSessionsKey = (t: HarnessThreadSummary) => (t.cli_sessions ?? []).map(s => `${s.provider}:${s.native_resume_id ?? ''}:${s.detached ? 1 : 0}`).join();
const threadMetaEq = (a: HarnessThreadSummary, b: HarnessThreadSummary) =>
  a.epoch === b.epoch && a.status === b.status && a.title === b.title && a.model === b.model && a.active_turn_id === b.active_turn_id &&
  a.pending_approval_count === b.pending_approval_count && a.last_completed_seq === b.last_completed_seq &&
  a.last_completed_turn_id === b.last_completed_turn_id && a.last_error === b.last_error &&
  a.remote_shared === b.remote_shared && a.cwd === b.cwd && a.native_resume_id === b.native_resume_id && Boolean(a.detached_from_native) === Boolean(b.detached_from_native) && (a.parent_thread_id ?? null) === (b.parent_thread_id ?? null) &&
  (a.interrupted_reason ?? null) === (b.interrupted_reason ?? null) && settingsEq(a.settings, b.settings) && apiCreditRouteEq(a.api_credit_route, b.api_credit_route) &&
  cliSessionsKey(a) === cliSessionsKey(b);

const DELTA_RESYNC_MS = 1000;

/**
 * Applies a `session_delta` onto the transcript it was computed against. Returns `null` when the baseline does not match.
 * The backend omits fields holding their serde default, so a missing field means that default, never the previous value.
 */
export function applySessionDelta(prev: RemoteSessionTranscript | null, delta: RemoteSessionDelta): RemoteSessionTranscript | null {
  if (!prev || prev.id !== delta.id || prev.provider !== delta.provider) return null;
  const drop = delta.drop_prefix ?? 0, keep = delta.keep_len ?? 0;
  if ((prev.revision ?? 0) !== (delta.base_revision ?? 0) || prev.items.length !== (delta.base_item_count ?? 0)) return null;
  if (!(drop >= 0) || !(keep >= 0) || drop + keep > prev.items.length) return null;
  return {
    id: delta.id, provider: delta.provider, title: delta.title, cwd: delta.cwd ?? null, project: delta.project ?? null,
    cli_resumable: delta.cli_resumable ?? true, status: delta.status ?? '',
    turn_completed: delta.turn_completed ?? false, active_run: delta.active_run ?? false,
    live_activity: delta.live_activity ?? null, updated_at: delta.updated_at ?? null, revision: delta.revision ?? 0,
    latest_plan: delta.latest_plan ?? [], items: [...prev.items.slice(drop, drop + keep), ...(delta.items ?? [])],
  };
}

export function openThread(threadId: string, link: { current: Link }, sinks: ThreadSinks) {
  let disposed = false, threadEpoch: string | undefined, current: StudioSnapshot | null = null, published: ChatItem[] | undefined, itemIndex = new Map<string, number>();
  let frameCommitted = true, pendingReset = false, pendingMeta = false, rafId = 0, lastFlushAt = 0, synced = false, cursorTarget = 0, generation = 0;
  let fetching: Promise<void> | undefined, request: AbortController | undefined, gapTimer: number | undefined, lagTimer: number | undefined;
  // A fetch belongs to this subscription. It must not join a GET left over from before a restart.
  const cancelSync = () => { generation++; request?.abort(); request = fetching = undefined; };
  const retired = new Set<string>(), dirtyItems = new Set<string>(), gaps = new Map<number, HarnessEvent>();
  const clearTimers = () => { if (rafId) { cancelAnimationFrame(rafId); rafId = 0; } clearTimeout(gapTimer); clearTimeout(lagTimer); gapTimer = lagTimer = undefined; };
  const subscribe = () => { if (current && threadEpoch === current.epoch) link.current.send({ op: 'subscribe', targets: [{ thread_id: threadId, epoch: current.epoch, after_seq: current.seq }] }); };
  const unsynced = () => { synced = false; sinks.synchronized(false); };
  const flush = () => {
    if (rafId) { cancelAnimationFrame(rafId); rafId = 0; }
    if (disposed || !current) return;
    frameCommitted = true; published = current.items; dirtyItems.clear(); lastFlushAt = performance.now();
    const isReset = pendingReset, notifyMeta = pendingMeta || isReset; pendingReset = pendingMeta = false;
    sinks.synchronized(synced && current.seq >= cursorTarget && !gaps.size); sinks.snapshot(current); sinks.remember(current.thread, isReset, !notifyMeta);
  };
  const scheduleFlush = () => {
    if (rafId) return;
    const minMs = current?.items.length && current.items[current.items.length - 1].text.length > 3000 ? 32 : 0;
    const tick = (now: number) => { if (minMs && now - lastFlushAt < minMs) { rafId = requestAnimationFrame(tick); return; } rafId = 0; flush(); };
    rafId = requestAnimationFrame(tick);
  };
  function drainGaps(forceImmediate = false) {
    if (!current) return;
    let ev: HarnessEvent | undefined, immediate = forceImmediate, applied = false;
    while ((ev = gaps.get(current.seq + 1))) {
      gaps.delete(ev.seq);
      if (IMMEDIATE.has(ev.payload.kind)) immediate = true;
      if (!DELTAS.has(ev.payload.kind)) pendingMeta = true;
      current = applyMutable(current, itemIndex, ev, frameCommitted, dirtyItems, published);
      frameCommitted = false; applied = true;
    }
    if (!gaps.size) { clearTimeout(gapTimer); gapTimer = undefined; }
    if (!applied && !forceImmediate) { sinks.synchronized(synced && current.seq >= cursorTarget && !gaps.size); return; }
    if (immediate) flush(); else scheduleFlush();
  }
  function resetCursor(epoch?: string) {
    cancelSync(); if (threadEpoch && epoch !== threadEpoch) retired.add(threadEpoch); if (epoch) retired.delete(epoch);
    threadEpoch = epoch; current = null; published = undefined; itemIndex.clear(); dirtyItems.clear(); frameCommitted = true; pendingReset = true; pendingMeta = false; cursorTarget = 0;
    gaps.clear(); clearTimers(); unsynced(); sinks.snapshot(null);
  }
  function install(value: ThreadSnapshot) {
    if (disposed || value.thread.thread_id !== threadId) return false;
    if (current && !pendingReset && current.epoch === value.epoch && value.seq < current.seq) return false;
    if (threadEpoch && value.epoch !== threadEpoch) resetCursor(value.epoch);
    retired.delete(value.epoch); if (pendingReset) gaps.clear();
    threadEpoch = value.epoch; current = value; published = value.items; itemIndex = new Map(value.items.map((it, i) => [it.id, i]));
    dirtyItems.clear(); frameCommitted = true; cursorTarget = Math.max(cursorTarget, value.seq); synced = true;
    for (const [seq, ev] of gaps) if (seq <= value.seq || ev.epoch !== value.epoch) gaps.delete(seq);
    sinks.error(''); pendingMeta = true; drainGaps(true);
    return true;
  }
  function sync(): Promise<void> {
    if (disposed) return Promise.resolve();
    if (fetching) return fetching;
    const ver = generation, atReq = current;
    request = new AbortController();
    return (fetching = api.getHarnessThread(threadId, request.signal).then(v => {
      if (disposed || generation !== ver) return;
      if (current === atReq || current?.epoch !== v.epoch || current.seq <= v.seq) install(v);
      subscribe();
    }).catch(e => {
      if (disposed || ver !== generation) return;
      unsynced(); if (e instanceof HttpError && e.status === 404) sinks.missing(threadId); else sinks.error(e instanceof Error ? e.message : String(e));
    }).finally(() => { if (ver === generation) request = fetching = undefined; }));
  }
  return {
    threadId, sync, seq: () => current?.seq ?? 0,
    receive(ev: HarnessEvent) {
      if (disposed || retired.has(ev.epoch)) return;
      if (ev.v !== 1) { link.current.close(); return; }
      if (threadEpoch && ev.epoch !== threadEpoch) { unsynced(); void sync(); return; }
      if ((current && ev.seq <= current.seq) || gaps.has(ev.seq)) return;
      gaps.set(ev.seq, ev);
      if (gaps.size > 512 && ev.seq !== (current?.seq ?? 0) + 1) { gaps.clear(); unsynced(); void sync(); }
      else { drainGaps(); if (gaps.size && gapTimer === undefined) gapTimer = window.setTimeout(() => { gapTimer = undefined; void sync(); }, 500); }
    },
    hello(threads: HarnessThreadSummary[], serverChanged: boolean) {
      if (disposed) return;
      const adv = threads.find(t => t.thread_id === threadId);
      if (serverChanged || !adv || threadEpoch !== adv.epoch || (current && current.seq > adv.last_seq)) resetCursor(adv?.epoch);
      cursorTarget = adv?.last_seq ?? 0; threadEpoch = adv?.epoch ?? current?.epoch;
      if (!adv) sinks.missing(threadId); else if (current && synced) { subscribe(); sinks.synchronized(!gaps.size && current.seq >= cursorTarget); } else void sync();
    },
    index(list: HarnessThreadSummary[], askedAt = current?.seq ?? 0) {
      if (disposed) return;
      const head = list.find(t => t.thread_id === threadId); if (!head) { sinks.missing(threadId); return; }
      if (!current || !synced || head.epoch !== current.epoch || head.last_seq < Math.min(askedAt, current.seq)) void sync();
      else if (head.last_seq > current.seq) {
        // Only a turn that is still streaming may catch up by itself; a finished one syncs right away.
        if (!(synced && link.current.ready() && head.status === 'running')) { clearTimeout(lagTimer); lagTimer = undefined; void sync(); }
        else if (lagTimer === undefined) { const { epoch, last_seq } = head; lagTimer = window.setTimeout(() => { lagTimer = undefined; if (!disposed && current?.epoch === epoch && current.seq < last_seq) void sync(); }, 2500); }
      } else sinks.remember(current.thread, false, true);
    },
    snapshot(v: ThreadSnapshot) {
      const resub = pendingReset || current?.epoch !== v.epoch;
      if (!install(v)) return;
      cancelSync();
      if (resub) subscribe();
    },
    error(code: string | undefined, message: string, subFail = false) { if (subFail) unsynced(); if (code === 'thread_not_found') sinks.missing(threadId); else sinks.error(message); },
    expired(epoch: string) { if (!disposed) { resetCursor(epoch); void sync(); } },
    disconnected() { if (!disposed) { cancelSync(); if (!frameCommitted) flush(); clearTimers(); sinks.synchronized(false); } },
    dispose() { disposed = true; cancelSync(); clearTimers(); },
  };
}

const liveKey = (id: string) => 'live:' + id;
const without = <T,>(rec: Record<string, T>, ids: string[]) => {
  if (!ids.some(id => id in rec)) return rec;
  const next = { ...rec }; for (const id of ids) delete next[id]; return next;
};

export interface WatchedSessionTarget { provider: ProviderKind; sessionId: string; }

export function createCapabilityLoader(load: typeof api.getHarnessCapabilities, publish: (caps: ProviderCapabilities[]) => void, report: (error: string) => void, greeted: () => boolean) {
  let loadedAt = -Infinity, pending: Promise<void> | undefined, retryAt = Infinity;
  let accounts: string | undefined, generation = 0, observedAt = -Infinity;
  const accept = (caps: ProviderCapabilities[], retried = false) => {
    // Probes are serialized on the server, but a cached Hello and the HTTP reply can arrive in either order.
    const observed = Date.parse(caps[0]?.observed_at);
    if (observed < observedAt) return;
    if (Number.isFinite(observed)) observedAt = observed;
    loadedAt = Date.now();
    if (retried || !caps.some(c => c.models_stale)) retryAt = Infinity;
    else if (retryAt === Infinity) retryAt = loadedAt + 30_000;
    publish(caps); report('');
  };
  const refresh = (probe = false) => {
    const retry = !probe && Date.now() >= retryAt;
    if (!probe && !retry && Date.now() - loadedAt < 5 * 60_000) return;
    if (!pending) {
      if (retry) retryAt = Infinity;
      const req = load(accounts).then(caps => {
        if (pending !== req) return;
        pending = undefined;
        accept(caps, retry);
      }, e => {
        if (pending === req) { pending = undefined; if (!greeted()) report(String(e)); }
      });
      pending = req;
    }
    if (probe) return pending;
  };
  const setAccounts = (ids: string) => {
    if (accounts === undefined) { if (ids) accounts = ids; return; }
    if (accounts === ids) return;
    accounts = ids; generation++; pending = undefined; loadedAt = observedAt = -Infinity; retryAt = Infinity;
    refresh();
  };
  const hello = (caps: ProviderCapabilities[], requested = generation) => { if (requested === generation) accept(caps); };
  const retry = () => { if (Date.now() >= retryAt) refresh(); };
  return { refresh, retry, setAccounts, hello, get generation() { return generation; }, dispose: () => { pending = undefined; } };
}

export function useHarnessStream(
  threadId: string | null,
  extraThreadIds?: string[] | ((id: string) => void),
  onMissing?: (id: string) => void,
  isVisible?: (thread: HarnessThreadSummary) => boolean,
  watchedSession?: WatchedSessionTarget | null,
  activeIds = '',
  onAccountSwitch?: () => void,
) {
  const extras = Array.isArray(extraThreadIds) ? extraThreadIds : noIds, missingHandler = typeof extraThreadIds === 'function' ? extraThreadIds : onMissing;
  const [threads, setThreads] = useState<HarnessThreadSummary[]>([]), [capabilities, setCapabilities] = useState<ProviderCapabilities[]>([]), [cookOrder, setCookOrder] = useState<CookOrderProjection[] | null>(null);
  const [snapshotsById, setSnapshots] = useState<Record<string, StudioSnapshot>>({}), [syncedById, setSynced] = useState<Record<string, boolean>>({}), [errorsById, setErrors] = useState<Record<string, string>>({});
  const [watchEnded, setWatchEnded] = useState(false);
  const [watchedTranscript, setWatchedTranscript] = useState<RemoteSessionTranscript | null>(null);
  const [connected, setConnected] = useState(false), [socketError, setConnectionError] = useState(''), [indexLoaded, setIndexLoaded] = useState(false);
  const [capsError, setCapsError] = useState(''), connectionError = socketError || capsError;
  const capsRef = useRef<ReturnType<typeof createCapabilityLoader> | null>(null), currentIds = useRef(activeIds);
  useLayoutEffect(() => { currentIds.current = activeIds; capsRef.current?.setAccounts(activeIds); }, [activeIds]);
  const switchRef = useRef(onAccountSwitch);
  useLayoutEffect(() => { switchRef.current = onAccountSwitch; }, [onAccountSwitch]);
  const refreshRef = useRef<(probe: boolean) => Promise<void>>(async () => {}), refresh = useCallback((probe = false) => refreshRef.current(probe), []);
  const linkRef = useRef<Link>(offline), sessionsRef = useRef(new Map<string, ReturnType<typeof openThread>>()), missingRef = useRef(missingHandler);
  const watchTargetRef = useRef<WatchedSessionTarget | null>(null), sentWatchRef = useRef<WatchedSessionTarget | null>(null);
  /** Synchronous mirror of `watchedTranscript`: deltas arriving within one render must chain onto each other. */
  const watchedTranscriptRef = useRef<RemoteSessionTranscript | null>(null), resync = useRef<{ at: number; pending: boolean; timer?: number }>({ at: -Infinity, pending: false });
  const commitWatched = useCallback((next: RemoteSessionTranscript | null) => { watchedTranscriptRef.current = next; setWatchedTranscript(next); }, []);
  const endResync = useCallback(() => { clearTimeout(resync.current.timer); resync.current = { at: resync.current.at, pending: false }; }, []);
  /** A missed delta: re-watching makes the backend restart with a full `session_snapshot`. At most one request per second. */
  const requestResync = useCallback(() => {
    const r = resync.current; r.pending = true;
    if (r.timer !== undefined) return;
    r.timer = window.setTimeout(() => {
      r.timer = undefined;
      const wt = watchTargetRef.current;
      if (!wt || !r.pending || !linkRef.current.ready()) return;
      r.at = performance.now(); sentWatchRef.current = wt;
      linkRef.current.send({ op: 'watch_session', provider: wt.provider, session_id: wt.sessionId, supports_delta: true });
    }, Math.max(0, r.at + DELTA_RESYNC_MS - performance.now()));
  }, []);
  useLayoutEffect(() => { missingRef.current = missingHandler; }, [missingHandler]);
  const listVersion = useRef(0), indexRef = useRef(new Map<string, HarnessThreadSummary>());
  const replaceIndex = useCallback((list: HarnessThreadSummary[]) => {
    const prev = indexRef.current; let unchanged = list.length === prev.size, i = 0;
    if (unchanged) for (const old of prev.values()) { const cur = list[i++]; if (!cur || old.thread_id !== cur.thread_id || !threadMetaEq(old, cur)) { unchanged = false; break; } }
    indexRef.current = new Map(list.map(t => [t.thread_id, t]));
    if (!unchanged) setThreads(list);
  }, []);
  const noteThread = useCallback((thread: HarnessThreadSummary, reset = false, silent = false) => {
    const idx = indexRef.current, old = idx.get(thread.thread_id);
    if (reset && old && (old.epoch !== thread.epoch || old.last_seq > thread.last_seq)) listVersion.current++;
    if ((!reset && old?.epoch === thread.epoch && old.last_seq > thread.last_seq) || old === thread) return;
    if (silent && old && threadMetaEq(old, thread)) { idx.set(thread.thread_id, thread); return; }
    const next = [thread, ...Array.from(idx.values()).filter(t => t.thread_id !== thread.thread_id)];
    indexRef.current = new Map(next.map(t => [t.thread_id, t])); setThreads(next);
  }, []);
  const remember = useCallback((t: HarnessThreadSummary) => { listVersion.current++; noteThread(t); }, [noteThread]);
  const openKey = Array.from(new Set(threadId ? [threadId, ...extras] : extras)).join('\n'), openIds = useMemo(() => (openKey ? openKey.split('\n') : noIds), [openKey]);
  useEffect(() => {
    let disposed = false, socket: WebSocket | undefined, greeted = false, serverEpoch: string | undefined, retry = 0, lastRecv = Date.now();
    let reconnTimer: number | undefined, probeTimer: number | undefined, indexReq: Promise<void> | undefined;
    const sessions = sessionsRef.current, send = (m: WsClientMsg) => { if (socket?.readyState === WebSocket.OPEN) socket.send(JSON.stringify(m)); };
    const loadIndex = () => {
      if (indexReq) return indexReq;
      const ver = listVersion.current, before = new Map(indexRef.current), asked = Array.from(sessions.values(), s => [s, s.seq()] as const);
      return (indexReq = api.getHarnessThreads().then(list => {
        if (disposed || ver !== listVersion.current) return;
        const merged = new Map(list.map(t => [t.thread_id, t]));
        for (const [id, newer] of indexRef.current) { const p = merged.get(id); if (before.get(id) !== newer && (!p || newer.epoch !== p.epoch || newer.last_seq >= p.last_seq)) merged.set(id, newer); }
        const latest = Array.from(merged.values()); replaceIndex(latest); setIndexLoaded(true);
        for (const [s, askedAt] of asked) if (sessions.get(s.threadId) === s) s.index(latest, askedAt);
      }).catch(() => {}).finally(() => { indexReq = undefined; }));
    };
    const caps = createCapabilityLoader(api.getHarnessCapabilities, setCapabilities, setCapsError, () => greeted);
    capsRef.current = caps; caps.setAccounts(currentIds.current);
    const down = () => { greeted = false; sentWatchRef.current = null; for (const s of sessions.values()) s.disconnected(); setSynced({}); setConnected(false); };
    const connect = () => {
      if (disposed) return;
      const generation = caps.generation;
      const ws = new WebSocket((location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/ws/chat');
      socket = ws; lastRecv = Date.now(); clearTimeout(probeTimer); probeTimer = undefined;
      ws.onmessage = ({ data }) => {
        if (disposed || ws !== socket) return;
        lastRecv = Date.now(); let msg: WsServerMsg; try { msg = JSON.parse(data); } catch { ws.close(); return; }
        if (msg.op === 'hello') {
          if (msg.v !== 1) { setConnectionError('Unsupported chat protocol v' + msg.v); ws.close(); return; }
          const changed = serverEpoch !== undefined && serverEpoch !== msg.epoch;
          if (changed) { commitWatched(null); setWatchEnded(false); }
          endResync();
          serverEpoch = msg.epoch; retry = 0; ++listVersion.current; greeted = true;
          if (msg.capabilities.length) caps.hello(msg.capabilities, generation);
          setCookOrder(msg.cook_order); replaceIndex(msg.threads); setIndexLoaded(true); setConnected(true); setConnectionError('');
          for (const s of Array.from(sessions.values())) s.hello(msg.threads, changed);
          const wt = watchTargetRef.current;
          if (wt) { setWatchEnded(false); sentWatchRef.current = wt; send({ op: 'watch_session', provider: wt.provider, session_id: wt.sessionId, supports_delta: true }); }
        } else if (msg.op === 'snapshot') sessions.get(msg.snapshot.thread.thread_id)?.snapshot(msg.snapshot);
        else if (msg.op === 'session_snapshot') {
          const tr = msg.transcript, wt = watchTargetRef.current;
          if (wt && wt.provider === tr.provider && wt.sessionId === tr.id) {
            setWatchEnded(false);
            const prev = watchedTranscriptRef.current;
            // A resync replaces the baseline unconditionally; otherwise an older snapshot never rolls the view back.
            if (resync.current.pending || !prev || prev.provider !== tr.provider || prev.id !== tr.id || (prev.revision ?? 0) <= (tr.revision ?? 0)) commitWatched(tr);
            endResync();
          }
        } else if (msg.op === 'session_delta') {
          const wt = watchTargetRef.current;
          if (wt && wt.provider === msg.delta.provider && wt.sessionId === msg.delta.id) {
            const next = applySessionDelta(watchedTranscriptRef.current, msg.delta);
            if (next) { endResync(); setWatchEnded(false); commitWatched(next); } else requestResync();
          }
        } else if (msg.op === 'event') {
          if (msg.event.payload.kind === 'rate_limit_updated' && msg.event.payload.rate_limit.status === 'account_switched') switchRef.current?.();
          const s = sessions.get(msg.event.thread_id);
          if (s) s.receive(msg.event); else if (msg.event.payload.kind === 'thread_updated') noteThread({ ...msg.event.payload.thread, last_seq: msg.event.seq });
        } else if (msg.op === 'history_expired') sessions.get(msg.thread_id)?.expired(msg.epoch);
        else if (msg.op === 'cook_order_updated') setCookOrder(msg.cook_order);
        else if (msg.op === 'command_ack' && !msg.ok) { const m = msg.error ?? msg.command_id; if (msg.thread_id) sessions.get(msg.thread_id)?.error(msg.error, m); else setConnectionError(m); }
        else if (msg.op === 'error') { if (msg.code === 'session_not_found') { setWatchEnded(true); return; } if (msg.thread_id) sessions.get(msg.thread_id)?.error(msg.code, msg.message, true); else setConnectionError(msg.message); }
      };
      ws.onerror = () => ws.close();
      ws.onclose = () => { if (disposed || ws !== socket) return; down(); clearTimeout(reconnTimer); reconnTimer = window.setTimeout(connect, Math.min(15000, 500 * 2 ** retry++)); };
    };
    const replace = () => { if (disposed) return; const old = socket; socket = undefined; old?.close(); down(); clearTimeout(reconnTimer); connect(); };
    /** Pings `ws` and replaces it only when nothing at all has arrived since. */
    const probe = (ws: WebSocket, wait: number) => {
      const at = Date.now(); send({ op: 'ping', ts: at }); clearTimeout(probeTimer);
      probeTimer = window.setTimeout(() => { probeTimer = undefined; if (ws === socket && lastRecv < at) replace(); }, wait);
    };
    const reconnectNow = () => {
      if (disposed) return;
      retry = 0; const ws = socket; if (ws?.readyState !== WebSocket.OPEN) { replace(); return; }
      probe(ws, 3000);
      void loadIndex();
    };
    // A hidden tab's timers run about once a minute, so silence alone says nothing. Only an unanswered ping does.
    // A probe that is still waiting is left alone: restarting it on every beat would keep a dead socket forever.
    const beat = () => {
      const ws = socket, silent = Date.now() - lastRecv > 45000;
      if (ws?.readyState !== WebSocket.OPEN) { if (silent) replace(); }
      else if (!silent) send({ op: 'ping', ts: Date.now() });
      else if (probeTimer === undefined) probe(ws, 10000);
    };
    linkRef.current = { send, ready: () => greeted && socket?.readyState === WebSocket.OPEN, close: () => socket?.close() };
    refreshRef.current = async probe => { await Promise.all([loadIndex(), caps.refresh(probe), ...Array.from(sessions.values(), s => s.sync())]); };
    const onVis = () => { if (!document.hidden) reconnectNow(); };
    window.__nocapReconnect = reconnectNow; document.addEventListener('visibilitychange', onVis);
    void loadIndex(); caps.refresh(); connect();
    const indexTimer = window.setInterval(() => { if (!document.hidden) { void loadIndex(); caps.retry(); } }, 5000);
    const heartbeat = window.setInterval(beat, 15000);
    return () => {
      disposed = true; document.removeEventListener('visibilitychange', onVis);
      clearInterval(indexTimer); clearInterval(heartbeat); clearTimeout(reconnTimer); clearTimeout(probeTimer);
      socket?.close(); caps.dispose(); capsRef.current = null; linkRef.current = offline; refreshRef.current = async () => {};
      if (window.__nocapReconnect === reconnectNow) delete window.__nocapReconnect;
    };
  }, [noteThread, replaceIndex, commitWatched, endResync, requestResync]);
  useEffect(() => {
    const sessions = sessionsRef.current, wanted = new Set(openIds), closed: string[] = [];
    for (const [id, s] of sessions) if (!wanted.has(id)) { s.dispose(); sessions.delete(id); closed.push(id); }
    if (closed.length) { linkRef.current.send({ op: 'unsubscribe', thread_ids: closed }); setSnapshots(p => without(p, closed)); setSynced(p => without(p, closed)); setErrors(p => without(p, closed)); }
    for (const id of openIds) {
      if (sessions.has(id)) continue;
      const s = openThread(id, linkRef, {
        snapshot: v => setSnapshots(p => (v ? { ...p, [id]: v } : without(p, [id]))),
        synchronized: v => setSynced(p => (!!p[id] === v ? p : { ...p, [id]: v })),
        error: v => setErrors(p => ((p[id] ?? '') === v ? p : { ...p, [id]: v })),
        remember: noteThread, missing: m => missingRef.current?.(m),
      });
      sessions.set(id, s); if (linkRef.current.ready()) void s.sync();
    }
  }, [openIds, noteThread]);
  const watchProvider = watchedSession?.provider ?? null, watchId = watchedSession?.sessionId ?? null;
  useEffect(() => {
    const next: WatchedSessionTarget | null = watchProvider && watchId ? { provider: watchProvider, sessionId: watchId } : null;
    watchTargetRef.current = next;
    setWatchEnded(false);
    const prev = sentWatchRef.current;
    if (prev && (!next || prev.provider !== next.provider || prev.sessionId !== next.sessionId)) {
      if (linkRef.current.ready()) linkRef.current.send({ op: 'unwatch_session', provider: prev.provider, session_id: prev.sessionId });
      sentWatchRef.current = null;
    }
    const cur = watchedTranscriptRef.current;
    if (!next || !cur || cur.provider !== next.provider || cur.id !== next.sessionId) { endResync(); if (cur) commitWatched(null); }
    if (next && linkRef.current.ready() && (!sentWatchRef.current || sentWatchRef.current.provider !== next.provider || sentWatchRef.current.sessionId !== next.sessionId)) {
      sentWatchRef.current = next;
      linkRef.current.send({ op: 'watch_session', provider: next.provider, session_id: next.sessionId, supports_delta: true });
    }
  }, [watchProvider, watchId, commitWatched, endResync]);
  useEffect(() => () => { clearTimeout(resync.current.timer); const s = sessionsRef.current, ids = Array.from(s.keys()); for (const x of s.values()) x.dispose(); s.clear(); if (ids.length) linkRef.current.send({ op: 'unsubscribe', thread_ids: ids }); const w = sentWatchRef.current; if (w) { linkRef.current.send({ op: 'unwatch_session', provider: w.provider, session_id: w.sessionId }); sentWatchRef.current = null; } }, []);
  useEffect(() => { setConnectionError(''); setCapsError(''); }, [openKey]);
  const lastSeenSeq = useRef(new Map<string, { epoch: string; seq: number }>()), [unreadDoneIds, setUnread] = useState<Set<string>>(() => new Set());
  useLayoutEffect(() => {
    const seen = lastSeenSeq.current, nextSeen = new Map<string, { epoch: string; seq: number }>(), finished = new Set<string>(), clear = new Set<string>();
    for (const t of threads) {
      const seq = t.last_completed_seq ?? 0, prior = seen.get(t.thread_id), same = prior?.epoch === t.epoch && prior.seq <= t.last_seq;
      nextSeen.set(t.thread_id, { epoch: t.epoch, seq: same ? Math.max(prior.seq, seq) : seq });
      if ((isVisible ? isVisible(t) : openIds.includes(t.thread_id)) || t.status !== 'idle' || !same) clear.add(liveKey(t.thread_id));
      else if (seq > prior.seq) finished.add(liveKey(t.thread_id));
    }
    lastSeenSeq.current = nextSeen;
    setUnread(prev => {
      const next = new Set(prev);
      for (const k of prev) if (!nextSeen.has(k.slice(5)) || clear.has(k)) next.delete(k);
      for (const k of finished) next.add(k);
      return next.size === prev.size && [...next].every(k => prev.has(k)) ? prev : next;
    });
  }, [threads, openIds, isVisible]);
  const markRead = useCallback((id: string) => { const k = id.startsWith('live:') ? id : liveKey(id); setUnread(p => { if (!p.has(k)) return p; const n = new Set(p); n.delete(k); return n; }); }, []);
  const own = threadId ? snapshotsById[threadId] ?? null : null;
  return {
    capabilities, threads, cookOrder, connected, refresh, remember, error: connectionError || (threadId ? errorsById[threadId] ?? '' : ''),
    synchronized: !!own && !!threadId && !!syncedById[threadId], snapshot: own, snapshotsById, synchronizedById: syncedById, errorsById, connectionError, indexLoaded, unreadDoneIds, markRead,
    watchedTranscript, watchEnded,
  };
}
