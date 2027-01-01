// The draft store owns the text. Never persist prompts, attachment names or server diagnostics here.
const prefix = 'nocap-receipt-v1:';
export interface PendingReceipt {
  id: string; thread: string; digest: string; at: number;
  route: { steer: string } | { flattened: boolean };
  // A verified outcome is an in-memory UI hint. Always consult the server before a retry.
  outcome?: 'accepted' | 'rejected';
  /** A restored send has no trustworthy pre-send transcript in this window. */
  restored?: boolean;
}
const pending = new Map<string, PendingReceipt>();
const inFlight = new Set<string>();
// A sibling window may still be sending. Keep its duplicate guard, but don't offer a resend.
// Expire the UI suppression if that window crashes without a storage event.
const sendingElsewhere = new Map<string, ReturnType<typeof setTimeout>>();
function endRemoteSend(id: string) {
  clearTimeout(sendingElsewhere.get(id));
  sendingElsewhere.delete(id);
}
const listeners = new Set<() => void>();
export function subscribeReceipts(notify: () => void) {
  listeners.add(notify);
  return () => { listeners.delete(notify); };
}
function changed() { listeners.forEach(fn => fn()); }

function restore(key: string, value: string | null, fromWindow = false) {
  if (!key.startsWith(prefix)) return;
  const id = key.slice(prefix.length);
  if (inFlight.has(id)) return;
  endRemoteSend(id);
  if (value === null) { pending.delete(id); return; }
  try {
    const r = JSON.parse(value);
    if (id && r?.id === id && typeof r.thread === 'string' && typeof r.digest === 'string' &&
        typeof r.at === 'number' && (typeof r.route?.steer === 'string' || typeof r.route?.flattened === 'boolean')) {
      pending.set(id, { id, thread: r.thread, digest: r.digest, at: r.at, route: r.route, restored: true });
      if (fromWindow && r.sending === true) {
        sendingElsewhere.set(id, setTimeout(() => { sendingElsewhere.delete(id); changed(); }, 60_000));
      }
    }
  } catch { /* Invalid records cannot be matched. */ }
}
if (typeof window !== 'undefined') {
  try {
    for (let i = 0; i < localStorage.length; i++) {
      const key = localStorage.key(i);
      if (key?.startsWith(prefix)) restore(key, localStorage.getItem(key));
    }
    window.addEventListener?.('storage', event => {
      if (event.key?.startsWith(prefix) && event.storageArea === localStorage) {
        restore(event.key, event.newValue, true);
        changed();
      }
    });
  } catch { /* Private browsing may disable local storage. */ }
}
export function pendingFor(thread: string) {
  return [...pending.values()].filter(e => e.thread === thread && !inFlight.has(e.id) && !sendingElsewhere.has(e.id)).sort((a, b) => a.at - b.at);
}
export function receiptFor(id: string) { return pending.get(id); }
export function finishReceipt(id: string, definitive: boolean) {
  const sentHere = inFlight.delete(id);
  endRemoteSend(id);
  if (!pending.has(id)) return;
  if (definitive && pending.delete(id)) {
    try { localStorage.removeItem(prefix + id); } catch { /* disabled */ }
  } else if (sentHere) {
    try { localStorage.setItem(prefix + id, JSON.stringify(pending.get(id))); } catch { /* disabled */ }
  }
  changed();
}
export async function matchingReceipt(thread: string, intent: string) {
  if (!globalThis.crypto?.subtle) {
    // Do not bypass a restored guard on a browser unable to compute the digest.
    if ([...pending.values()].some(r => r.thread === thread)) throw Error('command_unconfirmed');
    return;
  }
  const bytes = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(intent));
  const digest = Array.from(new Uint8Array(bytes), b => b.toString(16).padStart(2, '0')).join('');
  // Consult the map after hashing, immediately before reserving the id.
  return { digest, get previous() {
    return [...pending.values()].find(p => p.thread === thread && p.digest === digest);
  } };
}
export function trackReceipt(entry: PendingReceipt) {
  pending.set(entry.id, entry);
  inFlight.add(entry.id);
  // Dropping an old unknown outcome can silently turn a retry into a second execution.
  try { localStorage.setItem(prefix + entry.id, JSON.stringify({ ...entry, sending: true })); } catch { /* memory only */ }
}
