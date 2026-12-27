import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowUpRight,
  Bell,
  BellOff,
  Check,
  CheckCheck,
  CheckSquare,
  Flame,
  Loader2,
  RefreshCw,
  Search,
  Settings,
  ShieldAlert,
  Square,
  Terminal,
  Trash2,
  X,
} from 'lucide-react';
import { api } from '../api';
import type { Lang } from '../i18n';
import type {
  NotificationCategory,
  NotificationCategoryCounts,
  NotificationHistoryItem,
} from '../types';
import { formatRelativeTime, maskIdentity } from '../utils';
import { CloseButton, focusDialog, HOME_PATH_SRC, notificationPreview, tr, trapTab, useEscape, useLatest } from './modalShared';

type FilterTab = 'all' | NotificationCategory;

interface Props {
  open: boolean;
  lang: Lang;
  privacy: boolean;
  onDemoBlocked?: () => void;
  accountLabels?: string[];
  notifEnabled: boolean;
  togglingNotif: boolean;
  onClose: () => void;
  onToggleNotifications: () => Promise<void>;
  onOpenSettings: () => void;
  onUnreadCountChange: (count: number) => void;
  onAction: (item: NotificationHistoryItem) => void;
  onToast: (msg: string) => void;
}

const EMPTY_COUNTS: NotificationCategoryCounts = { quota: 0, session: 0, system: 0 };
const EMPTY_LABELS: string[] = [];

const EMAIL_SRC = String.raw`[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}`;
/** Masks in one pass, so an inserted placeholder is never matched again. */
function notificationTextMasker(privacy: boolean, labels: string[]): (text: string) => string {
  if (!privacy) return text => text;
  const names = [...new Set(labels)].filter(l => l.trim()).sort((a, b) => b.length - a.length);
  const esc = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  // The lookahead keeps the label a@b.co from matching inside a@b.com.
  const pattern = new RegExp([HOME_PATH_SRC, ...names.filter(n => n.includes('@')).map(n => esc(n) + String.raw`(?![A-Za-z0-9-]|\.[A-Za-z0-9])`),
    EMAIL_SRC, ...names.filter(n => !n.includes('@')).map(esc)].join('|'), 'g');
  return text => text.replace(pattern, m => (/^\/(?:Users|home)\//.test(m) ? '~/•••' : maskIdentity(m, true)));
}

export function notificationDisplayText(privacy: boolean, labels: string[], ko = false) {
  const mask = notificationTextMasker(privacy, labels);
  return (item: Pick<NotificationHistoryItem, 'action' | 'title' | 'body'>) => {
    const { title, body } = notificationPreview(item, privacy, ko);
    return { title: mask(title), body: mask(body) };
  };
}

const clockFormat = new Intl.DateTimeFormat([], { hour: '2-digit', minute: '2-digit', hour12: false });

function formatClock(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '';
  return clockFormat.format(d);
}

/** Keeps previous object identities for unchanged polled rows so memoized rows skip rendering. */
function reuseUnchangedItems(prev: NotificationHistoryItem[], next: NotificationHistoryItem[]): NotificationHistoryItem[] {
  const prevById = new Map(prev.map((item) => [item.id, item] as const));
  let changed = prev.length !== next.length;
  const merged = next.map((item, i) => {
    const old = prevById.get(item.id);
    const kept = old !== undefined && JSON.stringify(old) === JSON.stringify(item) ? old : item;
    if (kept !== prev[i]) changed = true;
    return kept;
  });
  return changed ? merged : prev;
}

function dayGroupKey(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return 'unknown';
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
}

function formatDayGroupLabel(iso: string, lang: Lang): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return lang === 'ko' ? '이전' : 'Earlier';
  const now = new Date();
  const today = dayGroupKey(now.toISOString());
  const yestDate = new Date(now);
  yestDate.setDate(now.getDate() - 1);
  const yesterday = dayGroupKey(yestDate.toISOString());
  const key = dayGroupKey(iso);
  if (key === today) return lang === 'ko' ? '오늘' : 'Today';
  if (key === yesterday) return lang === 'ko' ? '어제' : 'Yesterday';
  return d.toLocaleDateString(lang === 'ko' ? 'ko-KR' : 'en-US', {
    month: lang === 'ko' ? 'long' : 'short',
    day: 'numeric',
    weekday: 'short',
  });
}

function actionHint(item: NotificationHistoryItem, ko: boolean): string | null {
  if (item.action === 'open_account_switching') return ko ? '계정 자동 전환' : 'Automatic account switching';
  if (item.action.startsWith('switch_account:')) return ko ? '제안한 계정 확인' : 'Review suggested switch';
  if (item.action.startsWith('open_thread:')) return ko ? '스레드 열기' : 'Open thread';
  if (item.action === 'open_session_chat' && item.session_target) {
    return ko ? '앱에서 열기' : 'Open in app';
  }
  if (item.action === 'open_sessions') return ko ? '통합 세션 보기' : 'Open Sessions';
  if (item.action === 'open_update') return ko ? '업데이트 확인' : 'Check update';
  const a = item.action;
  if (a === 'bot_needs_you' || a.startsWith('bot_needs_you:')) return ko ? '결정 대기함 열기' : 'Open Needs You';
  if (/^bot_run_done:\s*[^\s:]/.test(a)) return ko ? '실행 기록 보기' : 'View runs';
  if (a === 'open_bots' || a === 'bot_run_done' || a.startsWith('bot_run_done:')) return ko ? '봇 보기' : 'Open Bots';
  return null;
}

interface NotificationRowProps {
  item: NotificationHistoryItem;
  title: string;
  body: string;
  relativeTime: string;
  ko: boolean;
  selectMode: boolean;
  isSelected: boolean;
  isDeleting: boolean;
  onToggleSelect: (id: string) => void;
  onMarkRead: (item: NotificationHistoryItem, following?: boolean) => Promise<void>;
  onAction: (item: NotificationHistoryItem) => void;
  onDelete: (item: NotificationHistoryItem) => void;
}

export const isNotificationRowKey = (key: string, target: EventTarget, row: EventTarget) => target === row && (key === 'Enter' || key === ' ');

export function notificationWriteAction(presentationMode: boolean, following = false) {
  if (!presentationMode) return 'write';
  return following ? 'skip' : 'block';
}

const NotificationRow = memo(function NotificationRow({
  item, title, body, relativeTime, ko, selectMode, isSelected, isDeleting,
  onToggleSelect, onMarkRead, onAction, onDelete,
}: NotificationRowProps) {
  const t = tr(ko);
  const hint = actionHint(item, ko);
  const CatIcon =
    item.category === 'session'
      ? Terminal
      : item.category === 'system'
        ? ShieldAlert
        : Flame;
  const catColor =
    item.category === 'session'
      ? 'var(--info-ink, var(--provider-antigravity, #2563eb))'
      : item.category === 'system'
        ? 'var(--warn-ink)'
        : 'var(--ok-ink)';
  const activate = () => {
    if (selectMode) {
      onToggleSelect(item.id);
      return;
    }
    void onMarkRead(item, !!hint);
    if (hint) onAction(item);
  };

  return (
    <div
      className="group relative flex items-start gap-2.5 rounded-[7px] border p-2.5 transition-colors"
      style={{
        backgroundColor: isSelected
          ? 'var(--surface-hover)'
          : item.read
            ? 'var(--surface)'
            : 'var(--surface-subtle)',
        borderColor: isSelected
          ? 'var(--ink)'
          : item.read
            ? 'var(--border)'
            : 'var(--border-strong)',
        opacity: isDeleting ? 0.45 : 1,
      }}
    >
      {selectMode ? (
        <button
          type="button"
          onClick={() => onToggleSelect(item.id)}
          aria-label={isSelected ? t('선택 해제', 'Unselect') : t('선택', 'Select')}
          className="mt-0.5 shrink-0 cursor-pointer"
          style={{ color: isSelected ? 'var(--ink)' : 'var(--ink-muted)' }}
        >
          {isSelected ? (
            <CheckSquare className="h-4 w-4" />
          ) : (
            <Square className="h-4 w-4" />
          )}
        </button>
      ) : (
        <div className="relative mt-0.5 flex h-6 w-6 shrink-0 items-center justify-center rounded-[5px]"
          style={{
            backgroundColor: 'var(--surface)',
            border: '1px solid var(--border)',
            color: catColor,
          }}
        >
          <CatIcon className="h-3.5 w-3.5" />
          {!item.read && (
            <span
              role="status"
              aria-label={t('읽지 않음', 'Unread')}
              className="absolute -right-0.5 -top-0.5 h-2 w-2 rounded-full ring-2 ring-[var(--surface)]"
              style={{ backgroundColor: 'var(--signal)' }}
            />
          )}
        </div>
      )}

      <div
        role="button"
        tabIndex={0}
        className="min-w-0 flex-1 cursor-pointer rounded-md focus-visible:outline-2"
        onClick={activate}
        onKeyDown={(e) => {
          if (!isNotificationRowKey(e.key, e.target, e.currentTarget)) return;
          e.preventDefault();
          activate();
        }}
      >
        <div className="flex items-start justify-between gap-2">
          <p
            className="text-[12px] leading-snug break-words"
            style={{
              fontWeight: item.read ? 600 : 700,
              color: 'var(--ink)',
            }}
          >
            {title}
          </p>
        </div>

        {body && (
          <p
            className="mt-1 whitespace-pre-wrap break-words text-[11.5px] leading-relaxed"
            style={{ color: 'var(--ink-secondary)' }}
          >
            {body}
          </p>
        )}

        <div className="mt-1.5 flex flex-wrap items-center gap-x-2 gap-y-1 text-[10px]" style={{ color: 'var(--ink-muted)' }}>
          <span className="font-mono-num">
            {formatClock(item.created_at)}
          </span>
          <span>·</span>
          <span>{relativeTime}</span>

          {!selectMode && !item.read && (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                void onMarkRead(item);
              }}
              className="inline-flex items-center gap-0.5 rounded px-1 py-0.5 font-medium transition hover:opacity-80 cursor-pointer"
              style={{ color: 'var(--ok-ink)' }}
            >
              <Check className="h-2.5 w-2.5" />
              <span>{t('읽음', 'Read')}</span>
            </button>
          )}

          {!selectMode && hint && (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                activate();
              }}
              className="te-key ml-auto inline-flex items-center gap-0.5 rounded-[5px] px-1.5 py-0.5 font-semibold cursor-pointer"
            >
              <span>{hint}</span>
              <ArrowUpRight className="h-2.5 w-2.5" />
            </button>
          )}
        </div>
      </div>

      {!selectMode && (
        <button
          type="button"
          disabled={isDeleting}
          onClick={(e) => {
            e.stopPropagation();
            onDelete(item);
          }}
          title={t('이 알림 삭제', 'Delete notification')}
          aria-label={t('이 알림 삭제', 'Delete notification')}
          className="shrink-0 rounded-md p-1 opacity-60 transition hover:bg-[var(--danger-bg)] hover:text-[var(--danger-ink)] hover:opacity-100 cursor-pointer disabled:opacity-30"
          style={{ color: 'var(--ink-muted)' }}
        >
          {isDeleting ? (
            <Loader2 className="h-3.5 w-3.5 animate-spin" />
          ) : (
            <Trash2 className="h-3.5 w-3.5" />
          )}
        </button>
      )}
    </div>
  );
});

export default function NotificationHistoryPanel({
  open,
  lang,
  privacy,
  onDemoBlocked,
  accountLabels = EMPTY_LABELS,
  notifEnabled,
  togglingNotif,
  onClose,
  onToggleNotifications,
  onOpenSettings,
  onUnreadCountChange,
  onAction,
  onToast,
}: Props) {
  const ko = lang === 'ko';
  const t = tr(ko);
  const presentationMode = !!onDemoBlocked;
  const canWrite = useCallback((following = false) => {
    const action = notificationWriteAction(presentationMode, following);
    if (action === 'block') onDemoBlocked?.();
    return action === 'write';
  }, [presentationMode, onDemoBlocked]);

  const [items, setItems] = useState<NotificationHistoryItem[]>([]);
  const [total, setTotal] = useState(0);
  const [unreadCount, setUnreadCount] = useState(0);
  const [categoryCounts, setCategoryCounts] = useState<NotificationCategoryCounts>(EMPTY_COUNTS);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [category, setCategory] = useState<FilterTab>('all');
  const [query, setQuery] = useState('');
  const [selectMode, setSelectMode] = useState(false);
  const [selectedIds, setSelectedIds] = useState<Set<string>>(() => new Set());
  const [deletingIds, setDeletingIds] = useState<Set<string>>(() => new Set());
  const [confirmClear, setConfirmClear] = useState<FilterTab | null>(null);
  const [bulkBusy, setBulkBusy] = useState(false);
  const [testing, setTesting] = useState(false);

  const panelRef = useRef<HTMLElement | null>(null);
  const loadSeqRef = useRef(0);
  const inFlightLoadsRef = useRef(0);
  const mutationsInFlightRef = useRef(0);
  const loadAbortRef = useRef<AbortController | null>(null);
  const unreadRef = useRef(0);
  const mountedRef = useRef(true);
  const hasLoadedRef = useRef(false);
  const koRef = useLatest(ko);
  const privacyRef = useLatest(privacy);
  const onUnreadCountChangeRef = useLatest(onUnreadCountChange);

  const syncUnread = useCallback((next: number) => {
    unreadRef.current = next;
    setUnreadCount(next);
    onUnreadCountChangeRef.current(next);
  }, [onUnreadCountChangeRef]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      loadAbortRef.current?.abort();
    };
  }, []);

  useLayoutEffect(() => {
    if (open && panelRef.current) return focusDialog(panelRef.current);
  }, [open]);

  useEscape(open, () => {
    if (confirmClear !== null) {
      setConfirmClear(null);
      return;
    }
    if (selectMode) {
      setSelectMode(false);
      setSelectedIds(new Set());
      return;
    }
    onClose();
  }, () => bulkBusy);

  const loadHistory = useCallback(async (silent = false) => {
    const seq = ++loadSeqRef.current;
    loadAbortRef.current?.abort();
    const ctrl = new AbortController();
    loadAbortRef.current = ctrl;
    inFlightLoadsRef.current += 1;
    if (!silent) setRefreshing(true);
    try {
      const res = await api.getNotificationHistory('all', 500, ctrl.signal);
      if (!mountedRef.current || seq !== loadSeqRef.current || mutationsInFlightRef.current > 0) return;
      hasLoadedRef.current = true;
      setItems((prev) => reuseUnchangedItems(prev, res.items));
      setTotal(res.total);
      setCategoryCounts(res.category_counts);
      setError(null);
      syncUnread(res.unread_count);
    } catch (e) {
      if (ctrl.signal.aborted || !mountedRef.current || seq !== loadSeqRef.current) return;
      const fallback = koRef.current
        ? '알림 기록을 불러오지 못했습니다.'
        : 'Failed to load notification history.';
      setError(!privacyRef.current && e instanceof Error && e.message ? e.message : fallback);
    } finally {
      inFlightLoadsRef.current = Math.max(0, inFlightLoadsRef.current - 1);
      if (mountedRef.current && (inFlightLoadsRef.current === 0 || seq === loadSeqRef.current)) {
        setLoading(false);
        setRefreshing(false);
      }
    }
  }, [koRef, privacyRef, syncUnread]);

  useEffect(() => {
    if (!open) return;
    if (!hasLoadedRef.current) setLoading(true);
    void loadHistory(false);
    const timer = window.setInterval(() => {
      if (!document.hidden && mutationsInFlightRef.current === 0) void loadHistory(true);
    }, 10_000);
    return () => window.clearInterval(timer);
  }, [open, loadHistory]);

  const visibleItems = useMemo<NotificationHistoryItem[]>(() => (presentationMode ? items.map(item => ({
    ...item, title: item.category.toUpperCase(), body: '',
  })) : items), [items, presentationMode]);

  const maskedText = useMemo(() => {
    const display = notificationDisplayText(privacy, accountLabels, ko);
    return new Map(visibleItems.map(item => [item, display(item)] as const));
  }, [visibleItems, privacy, accountLabels, ko]);

  const filteredItems = useMemo(() => {
    const q = query.trim().toLowerCase();
    return visibleItems.filter((item) => {
      if (category !== 'all' && item.category !== category) return false;
      if (!q) return true;
      const text = maskedText.get(item);
      return text !== undefined && (text.title.toLowerCase().includes(q) || text.body.toLowerCase().includes(q));
    });
  }, [visibleItems, maskedText, category, query]);

  // Keep selections scoped to currently visible filtered items so hidden alerts are never deleted accidentally.
  useEffect(() => {
    if (selectedIds.size === 0) return;
    const visible = new Set(filteredItems.map((i) => i.id));
    setSelectedIds((prev) => {
      let changed = false;
      const next = new Set<string>();
      prev.forEach((id) => {
        if (visible.has(id)) next.add(id);
        else changed = true;
      });
      return changed ? next : prev;
    });
  }, [filteredItems, selectedIds.size]);

  const todayKey = dayGroupKey(new Date().toISOString());
  const grouped = useMemo(() => {
    const groups: { key: string; label: string; items: NotificationHistoryItem[] }[] = [];
    const byKey = new Map<string, NotificationHistoryItem[]>();
    for (const item of filteredItems) {
      const k = dayGroupKey(item.created_at);
      let bucket = byKey.get(k);
      if (!bucket) {
        bucket = [];
        byKey.set(k, bucket);
        groups.push({ key: k, label: formatDayGroupLabel(item.created_at, lang), items: bucket });
      }
      bucket.push(item);
    }
    return groups;
  }, [filteredItems, lang, todayKey]);

  const beginMutation = useCallback((following = false) => {
    if (!canWrite(following)) return false;
    mutationsInFlightRef.current += 1;
    ++loadSeqRef.current;
    loadAbortRef.current?.abort();
    return true;
  }, [canWrite]);

  const endMutation = useCallback(() => {
    mutationsInFlightRef.current = Math.max(0, mutationsInFlightRef.current - 1);
    ++loadSeqRef.current;
  }, []);

  const handleMarkOneRead = useCallback(
    async (item: NotificationHistoryItem, following = false) => {
      if (item.read || !beginMutation(following)) return;
      setItems((prev) => prev.map((it) => (it.id === item.id ? { ...it, read: true } : it)));
      syncUnread(Math.max(0, unreadRef.current - 1));
      let failed = false;
      try {
        const res = await api.markNotificationsRead({ id: item.id });
        if (!mountedRef.current) return;
        setItems((prev) => prev.map((it) => (it.id === item.id ? { ...it, read: true } : it)));
        syncUnread(res.unread_count);
      } catch {
        failed = true;
      } finally {
        endMutation();
      }
      if (failed && mountedRef.current) void loadHistory(true);
    },
    [beginMutation, endMutation, loadHistory, syncUnread],
  );

  const handleMarkAllRead = async () => {
    if (unreadCount === 0 || bulkBusy || !beginMutation()) return;
    setBulkBusy(true);
    try {
      const res = await api.markNotificationsRead({ all: true });
      if (!mountedRef.current) return;
      setItems((prev) => prev.map((it) => ({ ...it, read: true })));
      syncUnread(res.unread_count);
      onToast(t('모든 알림을 읽음 처리했습니다.', 'Marked all notifications as read.'));
    } catch {
      onToast(t('읽음 처리에 실패했습니다.', 'Failed to mark notifications as read.'));
    } finally {
      endMutation();
      if (mountedRef.current) setBulkBusy(false);
    }
  };

  const handleDeleteOne = async (item: NotificationHistoryItem) => {
    if (deletingIds.has(item.id) || !beginMutation()) return;
    setDeletingIds((prev) => new Set(prev).add(item.id));
    setItems((prev) => prev.filter((it) => it.id !== item.id));
    setTotal((prev) => Math.max(0, prev - 1));
    setCategoryCounts((prev) => ({ ...prev, [item.category]: Math.max(0, prev[item.category] - 1) }));
    if (!item.read) syncUnread(Math.max(0, unreadRef.current - 1));
    let failed = false;
    try {
      const res = await api.deleteNotificationHistoryItem(item.id);
      if (!mountedRef.current) return;
      setTotal(res.total);
      setCategoryCounts(res.category_counts);
      syncUnread(res.unread_count);
    } catch {
      failed = true;
      onToast(t('알림을 삭제하지 못했습니다.', 'Failed to delete notification.'));
    } finally {
      endMutation();
      if (mountedRef.current) {
        setDeletingIds((prev) => {
          const next = new Set(prev);
          next.delete(item.id);
          return next;
        });
      }
    }
    if (failed && mountedRef.current) void loadHistory(true);
  };

  const handleDeleteSelected = async () => {
    const visibleIds = filteredItems.filter((it) => selectedIds.has(it.id)).map((it) => it.id);
    if (visibleIds.length === 0 || bulkBusy || !beginMutation()) return;
    setBulkBusy(true);
    let failed = false;
    try {
      const res = await api.deleteNotificationHistoryBatch(visibleIds);
      if (!mountedRef.current) return;
      const removed = new Set(visibleIds);
      setItems((prev) => prev.filter((it) => !removed.has(it.id)));
      setTotal(res.total);
      setCategoryCounts(res.category_counts);
      syncUnread(res.unread_count);
      setSelectedIds(new Set());
      setSelectMode(false);
      onToast(
        t(`알림 ${res.deleted}건을 삭제했습니다.`, `Deleted ${res.deleted} notification${res.deleted === 1 ? '' : 's'}.`),
      );
    } catch {
      failed = true;
      onToast(t('선택한 알림을 삭제하지 못했습니다.', 'Failed to delete selected notifications.'));
    } finally {
      endMutation();
      if (mountedRef.current) setBulkBusy(false);
    }
    if (failed && mountedRef.current) void loadHistory(true);
  };

  const handleConfirmClear = async (scope: FilterTab) => {
    if (bulkBusy || !beginMutation()) return;
    setBulkBusy(true);
    let failed = false;
    try {
      const res = await api.clearNotificationHistory(scope === 'all' ? undefined : scope);
      if (!mountedRef.current) return;
      setItems((prev) =>
        scope === 'all' ? [] : prev.filter((it) => it.category !== scope),
      );
      setTotal(res.total);
      setCategoryCounts(res.category_counts);
      syncUnread(res.unread_count);
      setConfirmClear(null);
      setSelectMode(false);
      setSelectedIds(new Set());
      onToast(
        t(`알림 ${res.deleted}건을 삭제했습니다.`, `Cleared ${res.deleted} notification${res.deleted === 1 ? '' : 's'}.`),
      );
    } catch {
      failed = true;
      onToast(t('알림 기록을 비우지 못했습니다.', 'Failed to clear notification history.'));
    } finally {
      endMutation();
      if (mountedRef.current) setBulkBusy(false);
    }
    if (failed && mountedRef.current) void loadHistory(true);
  };

  const handleSendTest = async () => {
    if (testing || !canWrite()) return;
    setTesting(true);
    try {
      await api.testNotification();
      await loadHistory(true);
      onToast(t('테스트 알림을 보냈습니다.', 'Sent test notification.'));
    } catch {
      onToast(t('테스트 알림 전송 실패', 'Failed to send test alert.'));
    } finally {
      setTesting(false);
    }
  };

  const toggleSelectItem = useCallback((id: string) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }, []);

  const onActionRef = useLatest(onAction);
  const runRowAction = useCallback((item: NotificationHistoryItem) => onActionRef.current(item), [onActionRef]);
  const handleDeleteOneRef = useLatest(handleDeleteOne);
  const deleteRow = useCallback((item: NotificationHistoryItem) => void handleDeleteOneRef.current(item), [handleDeleteOneRef]);

  const allVisibleSelected =
    filteredItems.length > 0 && filteredItems.every((it) => selectedIds.has(it.id));

  const toggleSelectAllVisible = () => {
    if (allVisibleSelected) {
      setSelectedIds((prev) => {
        const next = new Set(prev);
        filteredItems.forEach((it) => next.delete(it.id));
        return next;
      });
    } else {
      setSelectedIds((prev) => {
        const next = new Set(prev);
        filteredItems.forEach((it) => next.add(it.id));
        return next;
      });
    }
  };

  if (!open) return null;

  const tabs: { id: FilterTab; label: string; count: number }[] = [
    { id: 'all', label: t('전체', 'All'), count: total },
    { id: 'quota', label: t('쿼터·리셋', 'Quotas'), count: categoryCounts.quota },
    { id: 'session', label: t('세션·승인', 'Sessions'), count: categoryCounts.session },
    { id: 'system', label: t('시스템', 'System'), count: categoryCounts.system },
  ];

  const clearTargetCount =
    category === 'all' ? total : categoryCounts[category];

  return (
    <>
      <div
        className="fixed inset-0 z-40 bg-black/20 backdrop-blur-[1px]"
        onClick={() => { if (!bulkBusy) onClose(); }}
        aria-hidden="true"
      />
      <aside
        ref={panelRef}
        tabIndex={-1}
        onKeyDown={trapTab}
        role="dialog"
        aria-modal="true"
        aria-label={t('알림 기록', 'Notification History')}
        className="fixed top-14 right-3 sm:right-5 z-50 flex max-h-[calc(100vh-4.5rem)] w-[min(450px,calc(100vw-1.5rem))] flex-col overflow-hidden rounded-[10px] border shadow-2xl outline-none"
        style={{
          backgroundColor: 'var(--surface)',
          borderColor: 'var(--border-strong)',
          color: 'var(--ink)',
        }}
      >
        {/* Header */}
        <div
          className="flex shrink-0 items-center justify-between gap-2 border-b border-dashed px-4 py-3"
          style={{ borderColor: 'var(--border)' }}
        >
          <div className="flex items-center gap-2 min-w-0">
            <div
              className="flex h-7 w-7 shrink-0 items-center justify-center rounded-[6px] border"
              style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)', color: 'var(--ink)' }}
            >
              {notifEnabled ? <Bell className="h-3.5 w-3.5" /> : <BellOff className="h-3.5 w-3.5" style={{ color: 'var(--ink-muted)' }} />}
            </div>
            <div className="min-w-0">
              <div className="flex items-center gap-1.5">
                <h2 className="text-sm font-bold tracking-tight truncate">
                  {t('알림 기록', 'Notifications')}
                </h2>
                {unreadCount > 0 && (
                  <span
                    className="font-mono-num rounded-[4px] px-1.5 py-0.5 text-[10px] font-bold leading-none"
                    style={{ backgroundColor: 'var(--signal)', color: 'var(--signal-ink)' }}
                  >
                    {unreadCount}
                  </span>
                )}
              </div>
              <p className="text-[10.5px] leading-tight" style={{ color: 'var(--ink-muted)' }}>
                {notifEnabled
                  ? t('Mac · 휴대폰 · 텔레그램 알림 + 앱 내 기록', 'Mac, phone and Telegram alerts + in-app history')
                  : t('알림 일시 정지됨 · 이전 기록 보관 중', 'Alerts paused · past history kept')}
              </p>
            </div>
          </div>

          <div className="flex items-center gap-1 shrink-0">
            <button
              type="button"
              disabled={togglingNotif}
              onClick={async () => {
                if (!canWrite()) return;
                await onToggleNotifications();
                await loadHistory(true);
              }}
              title={
                notifEnabled
                  ? t('모든 알림 끄기', 'Mute all alerts')
                  : t('모든 알림 켜기', 'Enable alerts')
              }
              className="te-key inline-flex items-center gap-1 rounded-[5px] px-2 py-1 font-mono text-[10.5px] font-semibold cursor-pointer disabled:opacity-50"
              style={
                notifEnabled
                  ? ({
                      '--te-key-bg': 'var(--ok-bg)',
                      '--te-key-border': 'var(--ok-border)',
                      '--te-key-ink': 'var(--ok-ink)',
                    } as React.CSSProperties)
                  : ({ '--te-key-ink': 'var(--ink-muted)' } as React.CSSProperties)
              }
            >
              {notifEnabled ? <Bell className="h-3 w-3" /> : <BellOff className="h-3 w-3" />}
              <span>{notifEnabled ? 'ON' : 'OFF'}</span>
            </button>

            {unreadCount > 0 && (
              <button
                type="button"
                disabled={bulkBusy}
                onClick={handleMarkAllRead}
                title={t('모두 읽음 처리', 'Mark all as read')}
                className="rounded-[6px] p-1.5 transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] cursor-pointer disabled:opacity-40"
                style={{ color: 'var(--ink-secondary)' }}
              >
                <CheckCheck className="h-3.5 w-3.5" />
              </button>
            )}

            <button
              type="button"
              onClick={() => void loadHistory(false)}
              disabled={refreshing}
              title={t('새로고침', 'Refresh')}
              className="rounded-[6px] p-1.5 transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] cursor-pointer disabled:opacity-40"
              style={{ color: 'var(--ink-secondary)' }}
            >
              <RefreshCw className={`h-3.5 w-3.5 ${refreshing ? 'animate-spin' : ''}`} />
            </button>

            <button
              type="button"
              onClick={() => {
                onClose();
                onOpenSettings();
              }}
              title={t('알림 설정 열기', 'Notification settings')}
              className="rounded-[6px] p-1.5 transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] cursor-pointer"
              style={{ color: 'var(--ink-secondary)' }}
            >
              <Settings className="h-3.5 w-3.5" />
            </button>

            <CloseButton disabled={bulkBusy} onClick={onClose} label={t('닫기', 'Close')} />
          </div>
        </div>

        {/* Category Filter & Search / Bulk Actions */}
        <div
          className="space-y-2 border-b border-dashed px-3.5 py-2.5"
          style={{ backgroundColor: 'var(--surface-subtle)', borderColor: 'var(--border)' }}
        >
          <div className="flex flex-wrap items-center gap-1">
            {tabs.map((tab) => {
              const active = category === tab.id;
              return (
                <button
                  key={tab.id}
                  type="button"
                  aria-pressed={active}
                  onClick={() => {
                    setCategory(tab.id);
                    setConfirmClear(null);
                  }}
                  className={active
                    ? 'te-key-primary inline-flex items-center gap-1 rounded-[5px] px-2 py-1 text-[11px] font-semibold cursor-pointer'
                    : 'te-key inline-flex items-center gap-1 rounded-[5px] px-2 py-1 text-[11px] font-medium cursor-pointer'}
                >
                  <span>{tab.label}</span>
                  <span className="font-mono-num text-[10px] opacity-80">
                    {tab.count}
                  </span>
                </button>
              );
            })}
          </div>

          <div className="flex items-center gap-1.5">
            <div className="relative flex-1 min-w-0">
              <Search
                className="pointer-events-none absolute left-2.5 top-1/2 h-3 w-3 -translate-y-1/2"
                style={{ color: 'var(--ink-muted)' }}
              />
              <input
                type="text"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder={t('알림 내용 검색...', 'Search notifications...')}
                className="te-well w-full rounded-[6px] py-1.5 pl-7 pr-7 text-[11.5px] outline-none focus:border-[var(--border-strong)]"
                style={{ color: 'var(--ink)' }}
              />
              {query && (
                <button
                  type="button"
                  onClick={() => setQuery('')}
                  aria-label={t('검색어 지우기', 'Clear search')}
                  className="absolute right-2 top-1/2 -translate-y-1/2 rounded-[4px] p-0.5 hover:bg-[var(--surface-hover)] cursor-pointer"
                  style={{ color: 'var(--ink-muted)' }}
                >
                  <X className="h-3 w-3" />
                </button>
              )}
            </div>

            {total > 0 && !selectMode && (
              <>
                <button
                  type="button"
                  onClick={() => {
                    setSelectMode(true);
                    setConfirmClear(null);
                  }}
                  className="te-key shrink-0 rounded-[6px] px-2 py-1.5 text-[11px] font-medium cursor-pointer"
                >
                  {t('선택', 'Select')}
                </button>
                {clearTargetCount > 0 && (
                  <button
                    type="button"
                    onClick={() => { if (canWrite()) setConfirmClear(category); }}
                    className="te-key inline-flex shrink-0 items-center gap-1 rounded-[6px] px-2 py-1.5 text-[11px] font-semibold cursor-pointer"
                    style={{
                      '--te-key-bg': 'var(--danger-bg)',
                      '--te-key-border': 'var(--danger-border)',
                      '--te-key-ink': 'var(--danger-ink)',
                    } as React.CSSProperties}
                  >
                    <Trash2 className="h-3 w-3" />
                    <span>{category === 'all' ? t('전체 삭제', 'Clear all') : t('탭 비우기', 'Clear tab')}</span>
                  </button>
                )}
              </>
            )}

            {selectMode && (
              <button
                type="button"
                onClick={() => {
                  setSelectMode(false);
                  setSelectedIds(new Set());
                }}
                className="te-key shrink-0 rounded-[6px] px-2 py-1.5 text-[11px] font-medium cursor-pointer"
              >
                {t('완료', 'Done')}
              </button>
            )}
          </div>

          {/* Multi-select action bar */}
          {selectMode && (
            <div
              className="flex items-center justify-between gap-2 rounded-lg border px-2.5 py-1.5 text-[11px]"
              style={{
                backgroundColor: 'var(--surface)',
                borderColor: 'var(--border-strong)',
              }}
            >
              <button
                type="button"
                onClick={toggleSelectAllVisible}
                disabled={filteredItems.length === 0}
                className="inline-flex items-center gap-1.5 font-medium transition hover:opacity-80 cursor-pointer disabled:opacity-40"
                style={{ color: 'var(--ink-secondary)' }}
              >
                {allVisibleSelected ? (
                  <CheckSquare className="h-3.5 w-3.5" style={{ color: 'var(--ink)' }} />
                ) : (
                  <Square className="h-3.5 w-3.5" />
                )}
                <span>
                  {allVisibleSelected
                    ? t('표시된 항목 해제', 'Unselect visible')
                    : t(`표시된 ${filteredItems.length}건 모두 선택`, `Select all ${filteredItems.length}`)}
                </span>
              </button>

              <button
                type="button"
                disabled={selectedIds.size === 0 || bulkBusy}
                onClick={handleDeleteSelected}
                className="inline-flex items-center gap-1 rounded-md px-2.5 py-1 text-[11px] font-semibold text-white transition hover:opacity-90 cursor-pointer disabled:opacity-40"
                style={{ backgroundColor: 'var(--danger-solid, #b91c1c)' }}
              >
                {bulkBusy ? (
                  <Loader2 className="h-3 w-3 animate-spin" />
                ) : (
                  <Trash2 className="h-3 w-3" />
                )}
                <span>
                  {t(`선택 삭제 (${selectedIds.size})`, `Delete (${selectedIds.size})`)}
                </span>
              </button>
            </div>
          )}

          {/* Inline clear confirmation banner */}
          {confirmClear !== null && (
            <div
              className="flex flex-wrap items-center justify-between gap-2 rounded-lg border px-2.5 py-2 text-[11px]"
              style={{
                backgroundColor: 'var(--danger-bg)',
                borderColor: 'var(--danger-border)',
                color: 'var(--danger-ink)',
              }}
            >
              <span className="font-medium">
                {confirmClear === 'all'
                  ? t(
                      `알림 기록 ${total}건을 모두 삭제할까요?`,
                      total === 1 ? 'Delete 1 notification?' : `Delete all ${total} notifications?`,
                    )
                  : t(
                      `이 카테고리의 알림 ${categoryCounts[confirmClear]}건을 삭제할까요?`,
                      `Delete ${categoryCounts[confirmClear]} notification${categoryCounts[confirmClear] === 1 ? '' : 's'} in this tab?`,
                    )}
              </span>
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  disabled={bulkBusy}
                  onClick={() => setConfirmClear(null)}
                  className="rounded-md border px-2 py-1 text-[10.5px] font-medium cursor-pointer"
                  style={{
                    backgroundColor: 'var(--surface)',
                    borderColor: 'var(--border-strong)',
                    color: 'var(--ink-secondary)',
                  }}
                >
                  {t('취소', 'Cancel')}
                </button>
                <button
                  type="button"
                  disabled={bulkBusy}
                  onClick={() => void handleConfirmClear(confirmClear)}
                  className="inline-flex items-center gap-1 rounded-md px-2.5 py-1 text-[10.5px] font-semibold text-white cursor-pointer disabled:opacity-50"
                  style={{ backgroundColor: 'var(--danger-solid, #b91c1c)' }}
                >
                  {bulkBusy && <Loader2 className="h-3 w-3 animate-spin" />}
                  <span>{t('삭제', 'Delete')}</span>
                </button>
              </div>
            </div>
          )}
        </div>

        {/* Scrollable History List */}
        <div className="min-h-[220px] flex-1 overflow-y-auto px-3 py-2.5">
          {loading ? (
            <div className="flex flex-col items-center justify-center gap-2 py-16 text-xs" style={{ color: 'var(--ink-muted)' }}>
              <Loader2 className="h-4 w-4 animate-spin" />
              <span>{t('알림 기록을 불러오는 중...', 'Loading notification history...')}</span>
            </div>
          ) : error ? (
            <div className="flex flex-col items-center justify-center gap-2 py-14 text-center text-xs">
              <p style={{ color: 'var(--danger-ink)' }}>{error}</p>
              <button
                type="button"
                onClick={() => void loadHistory(false)}
                className="rounded-lg border px-3 py-1.5 text-[11px] font-semibold cursor-pointer"
                style={{
                  backgroundColor: 'var(--surface-subtle)',
                  borderColor: 'var(--border)',
                  color: 'var(--ink)',
                }}
              >
                {t('다시 시도', 'Retry')}
              </button>
            </div>
          ) : filteredItems.length === 0 ? (
            <div className="flex flex-col items-center justify-center gap-2.5 px-4 py-14 text-center">
              <div
                className="flex h-10 w-10 items-center justify-center rounded-[8px] border"
                style={{
                  backgroundColor: 'var(--surface-subtle)',
                  borderColor: 'var(--border)',
                  color: 'var(--ink-muted)',
                }}
              >
                <Bell className="h-4 w-4" />
              </div>
              <div className="space-y-1">
                <p className="text-xs font-semibold">
                  {total === 0
                    ? t('저장된 알림 기록이 없습니다', 'No notification history yet')
                    : t('조건에 맞는 알림이 없습니다', 'No matching notifications')}
                </p>
                <p className="text-[11px] leading-relaxed" style={{ color: 'var(--ink-muted)' }}>
                  {total === 0
                    ? t(
                        '글로벌 리셋, 5h 타이머, 에이전트 작업 완료 등 nocap이 보낸 알림이 이곳에 자동으로 기록됩니다.',
                        'Alerts that nocap sends, such as resets, 5h timers, finished agent sessions and outages, are logged here automatically.',
                      )
                    : t(
                        '다른 카테고리를 선택하거나 검색어를 지워보세요.',
                        'Try switching tabs or clearing your search.',
                      )}
                </p>
              </div>
              {total === 0 ? (
                <button
                  type="button"
                  disabled={testing}
                  onClick={() => void handleSendTest()}
                  className="te-key mt-1 inline-flex items-center gap-1.5 rounded-[6px] px-3 py-1.5 text-[11px] font-semibold cursor-pointer disabled:opacity-50"
                >
                  {testing ? <Loader2 className="h-3 w-3 animate-spin" /> : <Bell className="h-3 w-3" />}
                  <span>{t('테스트 알림 보내기', 'Send Test Alert')}</span>
                </button>
              ) : (
                <button
                  type="button"
                  onClick={() => {
                    setCategory('all');
                    setQuery('');
                  }}
                  className="te-key mt-1 rounded-[6px] px-3 py-1.5 text-[11px] font-semibold cursor-pointer"
                >
                  {t('필터 초기화', 'Reset filters')}
                </button>
              )}
            </div>
          ) : (
            <div className="space-y-3.5">
              {grouped.map((group) => (
                <section key={group.key} className="space-y-1.5">
                  <div className="sticky top-0 z-10 flex items-center gap-2 py-0.5 backdrop-blur-sm">
                    <span
                      className="rounded-[4px] border px-1.5 py-0.5 font-mono text-[10px] font-semibold"
                      style={{
                        backgroundColor: 'var(--surface-subtle)',
                        borderColor: 'var(--border)',
                        color: 'var(--ink-muted)',
                      }}
                    >
                      {group.label}
                    </span>
                    <span className="flex-1 border-t border-dashed" style={{ borderColor: 'var(--border)' }} />
                  </div>

                  {group.items.map((item) => {
                    const text = maskedText.get(item);
                    return (
                      <NotificationRow
                        key={item.id}
                        item={item}
                        title={text?.title ?? ''}
                        body={text?.body ?? ''}
                        relativeTime={formatRelativeTime(item.created_at, lang)}
                        ko={ko}
                        selectMode={selectMode}
                        isSelected={selectedIds.has(item.id)}
                        isDeleting={deletingIds.has(item.id)}
                        onToggleSelect={toggleSelectItem}
                        onMarkRead={handleMarkOneRead}
                        onAction={runRowAction}
                        onDelete={deleteRow}
                      />
                    );
                  })}
                </section>
              ))}
            </div>
          )}
        </div>

        {/* Footer */}
        <div
          className="flex items-center justify-between gap-2 border-t border-dashed px-3.5 py-2 text-[10.5px]"
          style={{
            backgroundColor: 'var(--surface-subtle)',
            borderColor: 'var(--border)',
            color: 'var(--ink-muted)',
          }}
        >
          <span className="font-mono-num">
            {t(`총 ${total}건 · 최대 500건 로컬 보관`, `${total} saved · keeps up to 500 locally`)}
          </span>
          <button
            type="button"
            disabled={testing}
            onClick={() => void handleSendTest()}
            className="te-key inline-flex items-center gap-1 rounded-[5px] px-2 py-1 font-semibold cursor-pointer disabled:opacity-40"
          >
            {testing ? <Loader2 className="h-3 w-3 animate-spin" /> : <Bell className="h-3 w-3" />}
            <span>{t('테스트 알림', 'Send Test')}</span>
          </button>
        </div>
      </aside>
    </>
  );
}
