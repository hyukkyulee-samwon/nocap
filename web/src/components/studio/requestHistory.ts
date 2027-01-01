import { isSlashCommandText } from './promptText';
import { pendingFor, receiptFor, subscribeReceipts } from './pendingReceipts';
import { useSyncExternalStore } from 'react';
import type { ChatItem, HarnessThreadSummary } from '../../types';

export const writerConflict = (raw?: string | null) =>
  !!raw && /(?:^CODEX_ACTIVE_WRITER\b|already has (?:an )?active writer\b|thread-store conflict)/i.test(raw);

export type Attention = 'approval' | 'interrupted' | 'writer' | 'error' | 'uncertain' | 'failed';
const labels: Record<Attention, [string, string]> = {
  approval: ['승인 대기', 'Approval needed'], interrupted: ['작업 중단', 'Interrupted'],
  writer: ['Codex 사용 중', 'Codex conflict'], error: ['작업 오류', 'Turn failed'],
  uncertain: ['전송 확인 필요', 'Check delivery'], failed: ['전송 실패', 'Send failed'],
};
export const attentionLabel = (reason: Attention, ko: boolean) => labels[reason][ko ? 0 : 1];

type Delivery = {
  receiptId?: string; confirmed?: 'accepted' | 'rejected'; text: string; turn?: string; status: 'accepted' | 'uncertain' | 'failed' | 'writer';
  seen: ReadonlySet<string>; previousMessage?: string;
};
type History = readonly Delivery[];
const empty: History = [];
const key = (t: HarnessThreadSummary) => JSON.stringify([t.epoch, t.thread_id]);
let deliveries = new Map<string, History>();
const listeners = new Set<() => void>();
const subscribe = (notify: () => void) => { listeners.add(notify); return () => { listeners.delete(notify); }; };
// A restored receipt may be the only status available (including private chats).
subscribeReceipts(() => {
  deliveries = new Map(deliveries);
  listeners.forEach(fn => fn());
});
const get = () => deliveries;
export const useDeliveryLog = () => useSyncExternalStore(subscribe, get, get);
export const historyFor = (t: HarnessThreadSummary, log = deliveries) => log.get(key(t)) ?? empty;

export function attentionFor(t?: HarnessThreadSummary, log = deliveries): Attention | undefined {
  if (!t) return;
  if (t.pending_approval_count > 0 || t.status === 'needs_approval') return 'approval';
  for (const delivery of historyFor(t, log)) {
    const status = deliveryStatus(delivery);
    if (status !== 'accepted') return status;
  }
  for (const pending of pendingFor(t.thread_id)) {
    if (pending.outcome !== 'accepted') return pending.outcome === 'rejected' ? 'failed' : 'uncertain';
  }
  if (t.active_turn_id || t.status === 'running' || t.status === 'stopping') return;
  if (t.interrupted_reason || ['interrupted_by_restart', 'transport_closed'].includes(t.last_error ?? '')) return 'interrupted';
  if (writerConflict(t.last_error)) return 'writer';
  if (t.status === 'error' || t.last_error?.trim()) return 'error';
}

// Only keep gaps between a command response and a native transcript in page memory.
// Never write prompts to browser storage or treat a receipt as model compliance.
function update(t: HarnessThreadSummary, list: History) {
  deliveries = new Map(deliveries);
  deliveries.delete(key(t));
  if (list.length) deliveries.set(key(t), list.slice(-32));
  if (deliveries.size > 64) deliveries.delete(deliveries.keys().next().value!);
  listeners.forEach(fn => fn());
}
const prompt = (it: ChatItem) => it.kind === 'message' && it.role === 'user' && !it.parent_tool_use_id &&
  !/^(hist|local):/.test(it.id) && !!it.text.trim() && !isSlashCommandText(it.text);
export function recordDelivery(t: HarnessThreadSummary, text: string, status: Delivery['status'], before: ChatItem[], turn = t.active_turn_id, receiptId?: string) {
  if (!text.trim() || isSlashCommandText(text)) return;
  const history = historyFor(t);
  // A verified retry can arrive after its echo. Preserve the original baseline, even if the draft survived a route change.
  const retry = receiptId ? history.find(d => d.receiptId === receiptId) : undefined;
  const list = history.filter(d => d !== retry &&
    (d.status === 'accepted' ? d.turn === turn : d.text !== text || !!(d.receiptId && receiptFor(d.receiptId))));
  // If the page was reloaded there is no local baseline, but a replay is never a second send.
  const messages = before.filter(prompt);
  const seen = retry?.seen ?? (receiptId && (status === 'accepted' || receiptFor(receiptId)?.restored) ? new Set<string>()
    : new Set(messages.filter(it => it.text.trim() === text.trim()).map(it => it.id)));
  const previousMessage = retry ? retry.previousMessage : messages.at(-1)?.id;
  update(t, [...list, { text, turn: turn ?? retry?.turn, status, seen, receiptId, previousMessage }]);
}
export function deliveryStatus(d: Delivery): Delivery['status'] {
  const outcome = d.confirmed ?? (d.receiptId && receiptFor(d.receiptId)?.outcome);
  return outcome === 'accepted' ? 'accepted' : outcome === 'rejected' ? 'failed' : d.status;
}
export function confirmDelivery(t: HarnessThreadSummary, id: string, outcome: 'accepted' | 'rejected', turn?: string) {
  const entry = receiptFor(id);
  if (entry && entry.thread !== t.thread_id) return;
  if (entry) entry.outcome = outcome;
  // Keep the verified status even if another window clears the receipt.
  update(t, historyFor(t).map(d => d.receiptId === id
    ? { ...d, confirmed: outcome, turn: turn ?? d.turn } : d));
}
export function clearDelivery(t: HarnessThreadSummary, entry: Delivery) {
  const list = historyFor(t);
  update(t, list.filter(d => d !== entry));
}

export function turnHistory(items: ChatItem[], active: string | undefined, log: History) {
  const messages = items.filter(prompt);
  const last = messages.at(-1);
  const gap = log.filter(d => deliveryStatus(d) === 'accepted' && d.turn && d.previousMessage === last?.id).at(-1);
  const turn = active ?? gap?.turn ?? last?.turn_id;
  const recorded = turn ? messages.filter(m => m.turn_id === turn) : messages.slice(-1);
  const matched = new Set<string>();
  const missing = log.filter(d => {
    if (deliveryStatus(d) !== 'accepted') return true;
    const hit = recorded.find(it => (!d.turn || it.turn_id === d.turn) && !d.seen.has(it.id) && !matched.has(it.id) && it.text.trim() === d.text.trim());
    if (hit) matched.add(hit.id);
    return !hit && (!d.turn || d.turn === turn || (!active && !turn));
  });
  return { recorded, missing };
}
