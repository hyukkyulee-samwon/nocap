import { finishReceipt, pendingFor } from './pendingReceipts';
import { useEffect, useMemo, useState } from 'react';
import type { ChatItem, HarnessThreadSummary } from '../../types';
import { api } from '../../api';
import { attentionLabel, clearDelivery, confirmDelivery, deliveryStatus, historyFor, turnHistory, useDeliveryLog } from './requestHistory';

const link = 'shrink-0 cursor-pointer rounded px-1 font-medium text-[var(--ink-secondary)] underline underline-offset-2 disabled:opacity-50';
export default function RequestTrail({ thread, items, ko, refresh, forget, privacy = false }: {
  thread: HarnessThreadSummary; items: ChatItem[]; ko: boolean; refresh: () => Promise<void>; forget?: (id: string) => void; privacy?: boolean;
}) {
  const history = historyFor(thread, useDeliveryLog());
  const log = privacy ? [] : history;
  const { recorded, missing } = useMemo(() => privacy ? { recorded: [], missing: [] }
    : turnHistory(items, thread.active_turn_id, history), [items, thread.active_turn_id, history, privacy]);
  const [open, setOpen] = useState(false);
  const [checking, setChecking] = useState(false);
  const [result, setResult] = useState<{ entry: typeof log[number]; message: string }>();
  const outstanding = pendingFor(thread.thread_id).filter(p => !log.some(d => d.receiptId === p.id));
  const pending = outstanding.find(p => p.outcome !== 'accepted') ?? outstanding[0];
  const restored = useMemo(() => pending ? {
    text: '', status: 'uncertain' as const, receiptId: pending.id, seen: new Set<string>(), turn: undefined,
  } : undefined, [pending]);
  const issue = missing.find(d => deliveryStatus(d) !== 'accepted')
    ?? restored ?? log.find(d => d.status === 'uncertain' && d.receiptId && deliveryStatus(d) === 'accepted' && pendingFor(thread.thread_id).some(p => p.id === d.receiptId));
  const status = issue && deliveryStatus(issue);
  const [lookup, setLookup] = useState(0);
  useEffect(() => {
    const id = issue?.receiptId;
    if (!id || status !== 'uncertain') return;
    let live = true;
    api.turnReceipt(thread.thread_id, id).then(r => {
      if (!live) return;
      if (r.status === 'accepted' || r.status === 'rejected') {
        confirmDelivery(thread, id, r.status, r.turn_id);
      } else {
        setResult({ entry: issue, message: ko ? '접수 여부가 불분명해 재전송을 보류했습니다.' : 'Delivery unconfirmed. Resend paused.' });
      }
    }).catch(() => {
      if (live) setResult({ entry: issue, message: ko ? '접수 기록을 조회할 수 없어 재전송을 보류했습니다.' : 'Receipt unavailable. Resend paused.' });
    });
    return () => { live = false; };
  }, [thread.thread_id, issue, status, lookup, ko]);
  const showOriginal = issue?.text && !missing.includes(issue) && !recorded.some(m =>
    (!issue.turn || m.turn_id === issue.turn) && !issue.seen.has(m.id) && m.text.trim() === issue.text.trim());
  const latest = issue ?? missing.at(-1) ?? recorded.at(-1);
  const count = recorded.length + missing.length;
  // A single instruction is already at hand while work starts. Keep it
  // reachable above the composer once the answer has pushed it off screen.
  if (!latest || (thread.status !== 'idle' && !issue && !missing.length && count <= 1 && !thread.parent_thread_id)) return null;
  const target = privacy ? '' : (thread.parent_thread_id ? (ko ? '분기 · ' : 'Fork · ') : '') + thread.title;
  const label = (status: typeof log[number]['status']) => status === 'accepted' ? (ko ? '전송됨' : 'Sent') : attentionLabel(status, ko);
  const check = async () => {
    if (!issue || checking) return;
    setChecking(true);
    if (issue.receiptId) {
      setLookup(x => x + 1);
      try { await refresh(); } catch { /* The receipt query reports its own error. */ }
      finally { setChecking(false); }
      return;
    }
    try {
      const snap = await api.getHarnessThread(thread.thread_id);
      if (snap.thread.epoch !== thread.epoch) throw Error();
      const found = snap.items.some(it => it.kind === 'message' && it.role === 'user' && !it.parent_tool_use_id &&
        !/^(local|hist):/.test(it.id) && !issue.seen.has(it.id) && (!issue.turn || it.turn_id === issue.turn) && it.text.trim() === issue.text.trim());
      setResult({ entry: issue, message: found
        ? (ko ? '같은 원문이 새로 기록됐습니다. 중복 전송에 주의하세요.' : 'Matching text was recorded. Avoid sending twice.')
        : (ko ? '아직 같은 원문을 찾지 못했습니다.' : 'No matching message yet.') });
      await refresh();
    } catch { setResult({ entry: issue, message: ko ? '기록을 불러올 수 없습니다.' : 'Could not read history.' }); }
    finally { setChecking(false); }
  };
  return <div data-request-trail="" tabIndex={-1} className="mx-auto w-full max-w-4xl shrink-0 px-4 py-1 text-[11.5px] text-[var(--ink-muted)] focus-visible:outline-[var(--signal)]">
    <div className="flex min-w-0 flex-wrap items-center gap-x-2">
      <button type="button" disabled={privacy} aria-expanded={open && !privacy} onClick={() => setOpen(!open)} className="flex min-h-7 min-w-0 flex-1 basis-48 cursor-pointer items-center gap-2 text-left">
        {!privacy && <span aria-hidden="true">{open ? '▾' : '▸'}</span>}
        {issue && status ? <span role="status" className={status === 'accepted' ? 'text-[var(--ink)]' : 'text-[var(--warn-ink)]'}>
          {status === 'accepted' ? (ko ? '서버에서 접수했습니다. 다시 보낼 필요가 없습니다.' : 'Accepted by the server. No need to resend.')
            : status === 'uncertain' ? result?.entry === issue ? result.message : (ko ? '메시지 전달 여부를 확인할 수 없습니다.' : 'Delivery is uncertain.')
            : label(status)}
        </span>
          : <><span className="shrink-0 font-medium text-[var(--ink-secondary)]">{ko ? '보낸 지시' : 'Instructions'} {count}</span>
            {!open && thread.parent_thread_id && <span className="max-w-[32%] truncate" title={target}>{target}</span>}
            {!open && <span className="min-w-0 truncate text-[var(--ink-secondary)]">{latest.text}</span>}</>}
        {issue?.text && <span className={link}>{ko ? '원문 보기' : 'Original'}</span>}
      </button>
      {status === 'uncertain' && <button type="button" className={link} disabled={checking} onClick={check}>{ko ? '기록 다시 확인' : 'Check history'}</button>}
      {issue && <button type="button" className={link} onClick={() => {
        if (issue.receiptId) {
          finishReceipt(issue.receiptId, true);
          forget?.(issue.receiptId);
        }
        clearDelivery(thread, (issue.receiptId && history.find(d => d.receiptId === issue.receiptId)) || issue);
      }}>{issue.receiptId && status === 'uncertain'
        ? (ko ? '확인 후 재전송 허용' : 'Allow resend after review') : (ko ? '닫기' : 'Dismiss')}</button>}
    </div>
    {!privacy && open && <div className="max-h-[min(22vh,12rem)] overflow-y-auto overscroll-contain rounded-lg bg-[var(--well)] px-3 py-2">
      <strong className="block truncate">{thread.provider} · {target}</strong>
      {showOriginal && <div className="mt-1 whitespace-pre-wrap break-words text-[var(--ink)] [overflow-wrap:anywhere]">{issue.text}</div>}
      {[...recorded.map(m => ({ text: m.text, status: ko ? '기록됨' : 'Recorded' })),
        ...missing.map(d => ({ text: d.text, status: label(deliveryStatus(d)) }))].map((item, i) =>
        <div className="mt-1 flex items-baseline gap-2" key={i}><span className="shrink-0">{item.status}</span><span className="whitespace-pre-wrap break-words text-[var(--ink)] [overflow-wrap:anywhere]">{item.text}</span></div>)}
    </div>}
  </div>;
}
