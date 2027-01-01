import type { NotificationHistoryItem } from './types';
import type { SessionsNavigation } from './components/SessionsView';

export type SessionNotificationRoute = Extract<SessionsNavigation, { kind: 'thread' | 'session' }> | { kind: 'sessions' } | { kind: 'lookup' };

/** Native banners and history rows both carry the same identifiers. Never infer a chat from its title or prompt. */
export function sessionNotificationRoute({ action, session_target: target }: Partial<Pick<NotificationHistoryItem, 'action' | 'session_target'>>): SessionNotificationRoute | undefined {
  if (action?.startsWith('open_thread:')) {
    const threadId = action.slice('open_thread:'.length).trim();
    return threadId ? { kind: 'thread', threadId } : undefined;
  }
  if (action !== 'open_session_chat' && action !== 'open_sessions') return;
  const sessionId = target?.session_id?.trim();
  if (sessionId && target && ['codex', 'claude', 'antigravity'].includes(target.provider)) {
    return { kind: 'session', provider: target.provider, sessionId, resumeId: target.resume_id?.trim() || undefined };
  }
  // Older native banners omit the target but keep the history UUID. Group
  // notices can refer to several conversations without identifying one.
  return action === 'open_session_chat' ? { kind: 'lookup' } : { kind: 'sessions' };
}

type Completion = Pick<NotificationHistoryItem, 'title' | 'action' | 'session_target'> & {
  created_at?: string;
  created_at_ms?: string;
};
let visible = new Set<string>();

// A history poll can run after the user has left and returned to this tab.
export class ViewedSessionHistory {
  private changes: { at: number; keys: ReadonlySet<string> }[] = [];
  record(keys: ReadonlySet<string>, at = Date.now()) {
    if (this.changes.at(-1)?.keys === keys) return;
    this.changes.push({ at, keys });
    if (this.changes.length > 64) this.changes.shift();
  }
  at(time: number) {
    for (let i = this.changes.length - 1; i >= 0; i--) {
      if (this.changes[i].at <= time) return this.changes[i].keys;
    }
  }
}

const history = new ViewedSessionHistory();
const inactive = new Set<string>();
const focused = () => typeof document !== 'undefined' && document.visibilityState === 'visible' && document.hasFocus();
function recordWindow() { history.record(focused() ? visible : inactive); }
if (typeof window !== 'undefined' && typeof document !== 'undefined') {
  window.addEventListener('blur', () => history.record(inactive));
  window.addEventListener('focus', recordWindow);
  document.addEventListener('visibilitychange', recordWindow);
}

export function publishVisibleSessions(keys: string[]) {
  visible = new Set(keys);
  recordWindow();
  if (typeof window !== 'undefined') window.webkit?.messageHandlers?.nocapSync?.postMessage({ action: 'visibleSessions', keys });
}

function viewedAtCompletion(item: Completion) {
  // Timestamped native notices already passed the key-window check in AppKit.
  if (item.created_at_ms) return inactive;
  const at = Date.parse(item.created_at ?? '');
  return Number.isFinite(at) ? history.at(at) ?? inactive : focused() ? visible : inactive;
}

export function isViewedCompletion(item: Completion, keys: ReadonlySet<string> = viewedAtCompletion(item), active = true) {
  if (!active || !item.title.startsWith('✅')) return false;
  if (item.action.startsWith('open_thread:')) return keys.has('live:' + item.action.slice('open_thread:'.length));
  const target = item.session_target;
  return item.action === 'open_session_chat' && !!target && [target.session_id, target.resume_id]
    .some(id => !!id && keys.has(target.provider + ':' + id));
}
