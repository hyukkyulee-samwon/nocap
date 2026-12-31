import { useMemo, useState } from 'react';
import type { ChatItem, HarnessThreadSummary } from '../../types';
import { api } from '../../api';
import { attentionLabel, clearDelivery, historyFor, turnHistory, useDeliveryLog } from './requestHistory';

const link = 'shrink-0 cursor-pointer rounded px-1 font-medium text-[var(--ink-secondary)] underline underline-offset-2 disabled:opacity-50';
export default function RequestTrail({ thread, items, ko, refresh }: {
  thread: HarnessThreadSummary; items: ChatItem[]; ko: boolean; refresh: () => Promise<void>;
}) {
  const log = historyFor(thread, useDeliveryLog());
  const { recorded, missing } = useMemo(() => turnHistory(items, thread.active_turn_id, log), [items, thread.active_turn_id, log]);
  const [open, setOpen] = useState(false);
  const [checking, setChecking] = useState(false);
  const [result, setResult] = useState<{ entry: typeof log[number]; message: string }>();
  const issue = missing.find(d => d.status !== 'accepted');
  const latest = issue ?? missing.at(-1) ?? recorded.at(-1);
  const count = recorded.length + missing.length;
  if (!latest || (!issue && !missing.length && count <= 1 && !thread.parent_thread_id)) return null;
  const target = (thread.parent_thread_id ? (ko ? '분기 · ' : 'Fork · ') : '') + thread.title;
  const label = (status: typeof log[number]['status']) => status === 'accepted' ? (ko ? '전송됨' : 'Sent') : attentionLabel(status, ko);
  const check = async () => {
    if (!issue || checking) return;
    setChecking(true);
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
      <button type="button" aria-expanded={open} onClick={() => setOpen(!open)} className="flex min-h-7 min-w-0 flex-1 basis-48 cursor-pointer items-center gap-2 text-left">
        <span aria-hidden="true">{open ? '▾' : '▸'}</span>
        {issue ? <span role="status" className="text-[var(--warn-ink)]">{issue.status === 'uncertain' ? (ko ? '메시지 전달 여부를 확인할 수 없습니다.' : 'Delivery is uncertain.') : label(issue.status)}</span>
          : <><span className="shrink-0 font-medium text-[var(--ink-secondary)]">{ko ? '보낸 지시' : 'Instructions'} {count}</span>
            <span className="max-w-[32%] truncate" title={target}>{target}</span><span className="truncate">{latest.text}</span></>}
        {issue && <span className={link}>{ko ? '원문 보기' : 'Original'}</span>}
      </button>
      {issue?.status === 'uncertain' && <button type="button" className={link} disabled={checking} onClick={check}>{ko ? '기록 다시 확인' : 'Check history'}</button>}
      {issue && <button type="button" className={link} onClick={() => clearDelivery(thread, issue)}>{ko ? '닫기' : 'Dismiss'}</button>}
    </div>
    {result && result.entry === issue && <div role="status">{result.message}</div>}
    {open && <div className="max-h-[min(22vh,12rem)] overflow-y-auto overscroll-contain rounded-lg bg-[var(--well)] px-3 py-2">
      <strong className="block truncate">{thread.provider} · {target}</strong>
      {[...recorded.map(m => ({ text: m.text, status: ko ? '기록됨' : 'Recorded' })),
        ...missing.map(d => ({ text: d.text, status: label(d.status) }))].map((item, i) =>
        <div className="mt-1 flex items-baseline gap-2" key={i}><span className="shrink-0">{item.status}</span><span className="whitespace-pre-wrap break-words text-[var(--ink)] [overflow-wrap:anywhere]">{item.text}</span></div>)}
    </div>}
  </div>;
}
