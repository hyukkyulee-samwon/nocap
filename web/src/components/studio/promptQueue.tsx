import { useCallback, useEffect, useLayoutEffect, useRef, useSyncExternalStore } from 'react';
import { Paperclip, SendHorizontal, X } from 'lucide-react';
import type { HarnessThreadSummary } from '../../types';
import { waitingApproval } from './approvalFollowup';
import { flattenTurn, type ComposedTurn } from './ComposerExtras';

/* ---------- Follow-up prompts queued while a turn runs ---------- */

export interface QueuedTurn {
  id: number; turn: ComposedTurn;
  /** Switch to plan mode before sending (`/plan <prompt>`). */
  plan?: boolean;
  /** Only a clean completion of the intended turn may release this request automatically. */
  after: { epoch: string; seq: number; turn?: string };
  /** Sending failed: wait for "Send now". */
  held?: boolean;
  /** "Send now" while a turn was running: send as soon as the thread is idle, however that turn ended. */
  forced?: boolean;
  /** Sent before the running turn's ID arrived. Deliver into that turn as soon as it is known. */
  awaitingTurn?: boolean;
  sending?: boolean;
}
export type QueuedTurns = Record<string, QueuedTurn[]>;

// Lives outside React so a queue, and a send already in flight, survive leaving and re-entering the Sessions view.
let queues: QueuedTurns = {}, nextQueuedId = 0;
const queueListeners = new Set<() => void>();
const subscribeQueues = (fn: () => void) => { queueListeners.add(fn); return () => { queueListeners.delete(fn); }; };
/** Queue keys with a send in flight. */
export const dispatchingQueues = new Set<string>();
export const readQueues = () => queues;
export const useQueuedTurns = () => useSyncExternalStore(subscribeQueues, readQueues);

function writeQueue(key: string, items: QueuedTurn[] | undefined) {
  if (items === queues[key]) return;
  const next = { ...queues };
  if (items?.length) next[key] = items; else delete next[key];
  queues = next; queueListeners.forEach(fn => fn());
  if (!openView) saveQueue(key);
}
export const queueBaseline = (t: HarnessThreadSummary, turn = t.active_turn_id): QueuedTurn['after'] =>
  ({ epoch: t.epoch, seq: t.last_completed_seq ?? 0, turn });

// Capture the first observed ID even if an approval currently prevents steering.
export function bindQueuedTurn(key: string, thread: HarnessThreadSummary) {
  for (const item of queues[key] ?? []) {
    if (!item.awaitingTurn || item.after.turn || item.sending || item.held || item.forced) continue;
    if (thread.epoch !== item.after.epoch || (thread.last_completed_seq ?? 0) !== item.after.seq ||
        (!thread.active_turn_id && !waitingApproval(thread) && thread.status !== 'running')) {
      patchQueued(item.id, { awaitingTurn: false, held: true });
    } else if (thread.active_turn_id) {
      patchQueued(item.id, { after: queueBaseline(thread) });
    }
  }
}
export const enqueueTurn = (key: string, item: Omit<QueuedTurn, 'id'>) => writeQueue(key, [...(queues[key] ?? []), { ...item, id: ++nextQueuedId }]);
/** Ids are unique across queues, so an entry is found even if its queue moved to another key meanwhile. */
export function findQueued(id: number): { key: string; item: QueuedTurn } | undefined {
  for (const [key, items] of Object.entries(queues)) { const item = items.find(q => q.id === id); if (item) return { key, item }; }
}
export function patchQueued(id: number, patch: Partial<QueuedTurn>, toFront = false) {
  const hit = findQueued(id); if (!hit) return;
  const item = { ...hit.item, ...patch }, items = queues[hit.key];
  writeQueue(hit.key, toFront ? [item, ...items.filter(q => q.id !== id)] : items.map(q => (q.id === id ? item : q)));
}
/** Drops an entry. With `after`, the rest of its queue now waits for the turn that entry just started. Entries on hold stay on hold. */
export function removeQueued(id: number, after?: QueuedTurn['after']) {
  const hit = findQueued(id); if (!hit) return undefined;
  writeQueue(hit.key, queues[hit.key].filter(q => q.id !== id).map(q => (after ? { ...q, after, awaitingTurn: q.awaitingTurn && q.after.turn === after.turn } : q)));
  return hit.item;
}
export function migrateQueue(from: string, to: string) {
  const moving = queues[from]; if (!moving?.length || from === to) return;
  writeQueue(from, undefined); writeQueue(to, [...(queues[to] ?? []), ...moving]);
}
/** Empties a queue and returns its prompts as plain draft text. */
export function takeQueueText(key: string): string {
  const text = queueText(queues[key]); writeQueue(key, undefined); return text;
}
const queueText = (items: QueuedTurn[] | undefined) => (items ?? []).map(q => (q.plan ? '/plan ' : '') + flattenTurn(q.turn)).join('\n\n');

/** Only input submitted while waiting for the ID can join this running turn. */
export const queueCanSteer = (head: QueuedTurn, thread: HarnessThreadSummary) =>
  !waitingApproval(thread) && !!head.awaitingTurn && !head.held && !head.forced && !!thread.active_turn_id
  && (!head.after.turn || head.after.turn === thread.active_turn_id)
  && head.after.epoch === thread.epoch && head.after.seq === (thread.last_completed_seq ?? 0);

/** Whether the head of a queue may go out now that its thread is idle. */
export const queueReleased = (head: QueuedTurn, thread: HarnessThreadSummary) => !waitingApproval(thread) && (!!head.forced
  || (!head.held && thread.status !== 'error' && !thread.interrupted_reason && !thread.last_error &&
    !!head.after.turn && thread.last_completed_turn_id === head.after.turn &&
    thread.epoch === head.after.epoch && (thread.last_completed_seq ?? 0) > head.after.seq));

const stripBtn = 'te-key inline-flex min-h-5 shrink-0 cursor-pointer items-center gap-1 rounded-[5px] px-1.5 py-px text-[11px] font-medium text-[var(--ink-secondary)] enabled:hover:text-[var(--ink)] disabled:cursor-default disabled:opacity-45';

export function QueuedPromptStrip({ items, active, steering, ko, privacy, readOnly, approvalPending, onSendNow, onCancel }: {
  items: QueuedTurn[]; active: boolean; steering?: boolean; ko: boolean; privacy: boolean; readOnly: boolean; approvalPending?: boolean; onSendNow: (id: number) => void; onCancel: (id: number) => void;
}) {
  // "Send now" can put an entry in front of the one being sent, so look for `sending` anywhere in the queue.
  const head = items[0], moving = items.some(q => q.sending) || !!head?.forced || (active && !head?.held);
  const sendLabel = ko ? '지금 보내기' : 'Send now', cancelLabel = ko ? '취소' : 'Cancel';
  return <ol aria-label={ko ? '대기 중인 메시지' : 'Queued messages'} className="@container mb-2 max-h-28 space-y-1 overflow-y-auto">{items.map((q, i) => {
    const files = q.turn.attachments?.length ?? 0, going = q.sending || q.forced;
    const text = privacy ? (ko ? `메시지 ${i + 1} · 내용 숨김` : `Message ${i + 1} · hidden`) : (q.plan ? '/plan ' : '') + q.turn.prompt || (ko ? '첨부 파일' : 'Attachments');
    // A held entry also blocks everything behind it.
    const onHold = !going && (!moving || items.slice(0, i + 1).some(x => x.held));
    const state = q.sending ? (ko ? '전송 중…' : 'Sending…') : q.forced ? (ko ? '곧 전송' : 'Sending soon') : onHold ? (ko ? '보류됨' : 'On hold') : i === 0 ? (ko ? '다음 차례' : 'Next') : (ko ? '대기 중' : 'Queued');
    return <li key={q.id} aria-busy={q.sending} className="flex min-w-0 items-center gap-2 rounded-[6px] border border-[var(--chat-pill-border)] bg-[var(--chat-pill-bg)] py-1 pl-2 pr-1 text-xs text-[var(--ink-secondary)]">
      <span className="shrink-0 rounded-[4px] border border-[var(--border)] bg-[var(--surface)] px-1 font-mono-num text-[10px] font-semibold text-[var(--ink-secondary)]">#{i + 1}</span>
      <span className={`shrink-0 font-mono-num text-[10px] ${onHold ? 'text-[var(--warn-ink)]' : 'text-[var(--ink-muted)]'}`}>{state}</span>
      <span className="min-w-0 flex-1 truncate text-[var(--ink)]" title={privacy ? undefined : text}>{text}</span>
      {files > 0 && <span className="inline-flex shrink-0 items-center gap-0.5 font-mono-num text-[10.5px] text-[var(--ink-muted)]" title={ko ? `첨부 ${files}개` : `${files} attachment${files === 1 ? '' : 's'}`}><Paperclip size={11} aria-hidden="true"/>{files}</span>}
      {!readOnly && <>
        {!approvalPending && <button type="button" disabled={going} onClick={() => onSendNow(q.id)} className={stripBtn} aria-label={`${sendLabel} #${i + 1}`} title={steering ? (ko ? '진행 중인 작업에 보내기' : 'Send to current task') : active ? (ko ? '실행 중인 턴을 중단하고 바로 보냅니다' : 'Stops the running turn and sends this') : sendLabel}><SendHorizontal size={11} aria-hidden="true"/><span className="@max-xs:hidden">{sendLabel}</span></button>}
        <button type="button" disabled={q.sending} onClick={() => onCancel(q.id)} className={stripBtn} aria-label={`${cancelLabel} #${i + 1}`} title={cancelLabel}><X size={11} aria-hidden="true"/><span className="@max-xs:hidden">{cancelLabel}</span></button>
      </>}
    </li>;
  })}</ol>;
}

/* ---------- Unsent drafts that survive a reload ---------- */

const DRAFTS_KEY = 'nocap-sessions-drafts-v1', MAX_DRAFTS = 60;
/** Restored queue text is always draft-only. `queued` and `owner` are the legacy single-slot format. */
interface StoredDraft { text: string; private?: boolean; queued?: string; owner?: string; byOwner?: Record<string, string> }
type StoredDrafts = Record<string, StoredDraft>;

// Keep each window's queue at its own storage key. Two windows can save simultaneously
// without either replacing the other's queue, including when a pagehide flush races an edit.
const LOCK_PREFIX = 'nocap-queue:', QUEUE_PREFIX = DRAFTS_KEY + ':queue:';
const pageId = globalThis.crypto?.randomUUID?.() ?? `${Date.now()}-${Math.random()}`;
let queueLocks: LockManager | undefined;
try {
  queueLocks = navigator.locks;
  void queueLocks?.request(LOCK_PREFIX + pageId, () => new Promise<void>(() => {}))
    .catch(() => { queueLocks = undefined; });
} catch { /* No Web Locks: recover as draft text, never automatically send. */ }

const queueFields = (queued?: string) => queued ? { byOwner: { [pageId]: queued } } : {};
const sameQueue = (a?: StoredDraft, b?: StoredDraft) => a?.queued === b?.queued && a?.owner === b?.owner &&
  JSON.stringify(a?.byOwner) === JSON.stringify(b?.byOwner);

function readStoredDrafts(): StoredDrafts {
  const out: StoredDrafts = Object.create(null);
  try {
    const raw: unknown = JSON.parse(localStorage.getItem(DRAFTS_KEY) || '{}');
    if (raw && typeof raw === 'object' && !Array.isArray(raw)) for (const [key, value] of Object.entries(raw)) {
      const d = value as Partial<StoredDraft> | null, text = typeof d?.text === 'string' ? d.text : '', queued = typeof d?.queued === 'string' ? d.queued : '';
      const owner = typeof d?.owner === 'string' ? d.owner : undefined;
      if (text || queued) out[key] = { text, private: !!text && d?.private !== false, ...(queued ? { queued, owner } : {}) };
    }
  } catch { /* unreadable storage: start empty */ }
  return out;
}

function readOwnedQueues(disk: StoredDrafts) {
  try {
    for (let i = 0; i < localStorage.length; i++) {
      const key = localStorage.key(i);
      if (!key?.startsWith(QUEUE_PREFIX)) continue;
      const owner = key.slice(QUEUE_PREFIX.length);
      try {
        const rows = JSON.parse(localStorage.getItem(key) || '{}');
        if (!rows || typeof rows !== 'object' || Array.isArray(rows)) continue;
        for (const [chat, prompt] of Object.entries(rows)) {
          if (typeof prompt !== 'string' || !prompt) continue;
          const draft = disk[chat] ??= { text: '' };
          (draft.byOwner ??= Object.create(null))[owner] = prompt;
        }
      } catch { /* A damaged record should not hide other windows' drafts. */ }
    }
  } catch { /* local storage unavailable */ }
}

/** Save ordinary typing and legacy queues separately from the per-window queues. */
function writeStoredDrafts(prev: StoredDrafts, next: StoredDrafts) {
  const keys = new Set([...Object.keys(prev), ...Object.keys(next)]);
  const changed = [...keys].filter(k => prev[k]?.text !== next[k]?.text || !!prev[k]?.private !== !!next[k]?.private || !sameQueue(prev[k], next[k]));
  if (!changed.length) return;
  const disk = readStoredDrafts();
  let dirty = false;
  const recovered = new Set<string>();
  for (const k of changed) {
    const p = prev[k], n = next[k], d = disk[k];
    for (const owner of Object.keys(p?.byOwner ?? {})) if (owner !== pageId) recovered.add(owner);
    const typed = (n?.text ?? '') !== (p?.text ?? '') || !!n?.private !== !!p?.private;
    const clearLegacy = !!p?.queued && p.owner === d?.owner && p.queued === d?.queued && !n?.queued;
    if (!typed && !clearLegacy) continue;
    dirty = true;
    const text = typed && (n?.text || (d?.text ?? '') === (p?.text ?? '')) ? n : d;
    delete disk[k];
    if (text?.text || (!clearLegacy && d?.queued)) disk[k] = {
      text: text?.text ?? '', ...(text?.text ? { private: !!text.private } : {}),
      ...(!clearLegacy && d?.queued ? { queued: d.queued, owner: d.owner } : {}),
    };
  }
  try {
    if (changed.some(k => prev[k]?.byOwner?.[pageId] !== next[k]?.byOwner?.[pageId])) {
      const waiting = Object.entries(next).flatMap(([k, d]) => d.byOwner?.[pageId] ? [[k, d.byOwner[pageId]]] : []);
      if (waiting.length) localStorage.setItem(QUEUE_PREFIX + pageId, JSON.stringify(Object.fromEntries(waiting.slice(-MAX_DRAFTS))));
      else localStorage.removeItem(QUEUE_PREFIX + pageId);
    }
    if (dirty) {
      const entries = Object.entries(disk).slice(-MAX_DRAFTS);
      if (entries.length) localStorage.setItem(DRAFTS_KEY, JSON.stringify(Object.fromEntries(entries)));
      else localStorage.removeItem(DRAFTS_KEY);
    }
    // Only remove abandoned owners after their messages have been saved as editable drafts.
    for (const owner of recovered) localStorage.removeItem(QUEUE_PREFIX + owner);
  } catch { /* storage full or blocked */ }
}

/** What this window last wrote or read. */
let lastSaved: StoredDrafts = {};
/** A queue that moves on while the Sessions view is closed: a prompt that went out must not come back as a draft. */
function saveQueue(key: string) {
  const { byOwner: _, ...kept } = lastSaved[key] ?? { text: '' };
  const next = { ...lastSaved, [key]: { ...kept, ...queueFields(queueText(queues[key])) } };
  writeStoredDrafts(lastSaved, next); lastSaved = next;
}

/** False only until the first mount of this page load: after that the in-memory queues are the truth, not the stored copy. */
let queuesAreCurrent = false;

const liveOwners = new Map<string, boolean>();
let checkingOwners: Promise<void> | undefined;
async function checkOwners(locks: LockManager, owners: string[]) {
  let held: LockInfo[] = [];
  try { held = (await locks.query()).held ?? []; } catch { /* Storage may disallow lock queries. */ }
  for (const id of owners) liveOwners.set(id, held.some(lock => lock.name === LOCK_PREFIX + id));
}

/** The stored drafts as this window's own last save: a prompt that only another window has queued is not this one's to clear. */
function savedHere(): StoredDrafts {
  const disk = readStoredDrafts();
  if (!queuesAreCurrent) readOwnedQueues(disk);
  else for (const key of Object.keys(queues)) disk[key] ??= { text: '' };
  if (!queuesAreCurrent && queueLocks) {
    // Suspend the first Sessions render until ownership is known, then re-read storage in case a queue advanced.
    const unchecked = Object.values(disk).flatMap(d => [d.owner, ...Object.keys(d.byOwner ?? {})])
      .filter((id): id is string => !!id && !liveOwners.has(id));
    if (unchecked.length) {
      checkingOwners ??= checkOwners(queueLocks, unchecked).finally(() => { checkingOwners = undefined; });
      throw checkingOwners;
    }
  }
  for (const [key, d] of Object.entries(disk)) {
    if (queuesAreCurrent || (d.owner && liveOwners.get(d.owner))) {
      delete d.queued;
      delete d.owner;
    }
    if (queuesAreCurrent) Object.assign(d, queueFields(queueText(queues[key])));
    else if (d.byOwner) {
      for (const owner of Object.keys(d.byOwner)) if (owner === pageId || liveOwners.get(owner)) delete d.byOwner[owner];
    }
  }
  return disk;
}

export function restoreDrafts(): { drafts: Record<string, string>; privateDrafts: Record<string, boolean> } {
  const drafts: Record<string, string> = {}, privateDrafts: Record<string, boolean> = {};
  for (const [key, d] of Object.entries(savedHere())) {
    const lost = queuesAreCurrent ? '' : [d.queued, ...Object.values(d.byOwner ?? {})].filter(Boolean).join('\n\n');
    const text = [lost, d.text].filter(Boolean).join('\n\n');
    if (!text) continue;
    drafts[key] = text;
    // Queued prompts are always masked in privacy mode, so they stay masked once they are draft text.
    if (d.private || lost) privateDrafts[key] = true;
  }
  return { drafts, privateDrafts };
}

type DraftUpdate = (key: string, update: React.SetStateAction<string>, isPrivate?: boolean) => void;
/** The open Sessions view's setter. */
let openView: DraftUpdate | null = null;
/** Updates a draft from a send that may finish after its view is gone: goes to the view open now, else to the saved copy. */
const updateDraft: DraftUpdate = (key, update, isPrivate) => {
  if (openView) { openView(key, update, isPrivate); return; }
  const prev = readStoredDrafts(), cur = prev[key]?.text ?? '', text = typeof update === 'function' ? update(cur) : update;
  if (text === cur) return;
  const next = { ...prev }, kept = { ...prev[key], text, ...(isPrivate ? { private: true } : {}) };
  if (text || kept.queued) next[key] = kept; else delete next[key];
  writeStoredDrafts(prev, next);
};
/** With no Sessions view open: saves text as a chat's draft unless one is waiting there. False if it was not saved. */
export function saveClosedDraft(key: string, text: string, isPrivate: boolean): boolean {
  if (readStoredDrafts()[key]?.text) return false;
  updateDraft(key, text, isPrivate); return readStoredDrafts()[key]?.text === text;
}
export function useDraftUpdater(setDraft: DraftUpdate): DraftUpdate {
  useLayoutEffect(() => { openView = setDraft; return () => { if (openView === setDraft) openView = null; }; }, [setDraft]);
  return updateDraft;
}

/** Saves drafts shortly after an edit, and immediately when the page or view goes away. Never writes while `paused`. */
export function usePersistedDrafts(drafts: Record<string, string>, privateDrafts: Record<string, boolean>, queued: QueuedTurns, paused: boolean) {
  const saved = useRef<StoredDrafts | null>(null), latest = useRef({ drafts, privateDrafts, queued, paused });
  saved.current ??= savedHere();
  const flush = useCallback(() => {
    const now = latest.current; if (now.paused) return;
    const next: StoredDrafts = {};
    for (const key of new Set([...Object.keys(now.queued), ...Object.keys(now.drafts)])) {
      const text = now.drafts[key]?.trim() ? now.drafts[key] : '', waiting = queueText(now.queued[key]);
      if (text || waiting) next[key] = { text, ...(now.privateDrafts[key] ? { private: true } : {}), ...queueFields(waiting) };
    }
    writeStoredDrafts(saved.current ?? {}, next); saved.current = lastSaved = next;
  }, []);
  useLayoutEffect(() => {
    // Save the editable view before Demo cancels its pending debounce.
    if (paused && !latest.current.paused) flush();
    latest.current = { drafts, privateDrafts, queued, paused };
  });
  useEffect(() => { if (paused) return; const t = window.setTimeout(flush, 300); return () => clearTimeout(t); }, [drafts, privateDrafts, queued, paused, flush]);
  useEffect(() => {
    if (paused) return;
    queuesAreCurrent = true;
    window.addEventListener('pagehide', flush);
    return () => { window.removeEventListener('pagehide', flush); flush(); };
  }, [flush, paused]);
}

/* ---------- Recently closed panes (⌘⇧T) ---------- */

const CLOSED_KEY = 'nocap-sessions-closed-mru', MAX_CLOSED = 15;
export interface ClosedPane { key: string; pane: 'a' | 'b' }

export function readClosed(): ClosedPane[] {
  try {
    const raw: unknown = JSON.parse(sessionStorage.getItem(CLOSED_KEY) || '[]');
    return Array.isArray(raw) ? raw.flatMap((e): ClosedPane[] => (typeof e?.key === 'string' && e.key ? [{ key: e.key, pane: e.pane === 'b' ? 'b' : 'a' }] : [])).slice(-MAX_CLOSED) : [];
  } catch { return []; }
}
const writeClosed = (stack: ClosedPane[]) => { try { sessionStorage.setItem(CLOSED_KEY, JSON.stringify(stack.slice(-MAX_CLOSED))); } catch { /* session only */ } };
export const pushClosedPane = (key: string | null, pane: 'a' | 'b') => { if (key) writeClosed([...readClosed().filter(e => e.key !== key), { key, pane }]); };
/** Most recently closed pane that `resolve` can still open. Entries it rejects are dropped for good. */
export function popClosedPane<T>(resolve: (entry: ClosedPane) => T | null): T | null {
  const stack = readClosed();
  while (stack.length) { const hit = resolve(stack.pop()!); if (hit !== null) { writeClosed(stack); return hit; } }
  writeClosed(stack); return null;
}
