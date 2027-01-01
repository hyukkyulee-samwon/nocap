import { useEffect, useState } from 'react';
import { api } from '../../api';
import type { HarnessThreadSummary } from '../../types';
import { ModalShell, CloseButton } from '../modalShared';

const criteria = { test: ['테스트','Tests'], build: ['빌드','Build'], check: ['정적 검사','Static checks'] };
const labels: Record<string,string[]> = { missing:['기록 없음','No record'], stale:['수정 후 재검사 필요','Edited since check'], failed:['실패','Failed'], unknown:['결과 미확인','No final result'], passed:['통과','Passed'] };
export function CompletionChecks({thread,ko,close}:{thread:HarnessThreadSummary;ko:boolean;close:()=>void}) {
  const l = ko ? 0 : 1;
  const title = ko ? '완료 조건 확인' : 'Completion checks';
  const key = 'nocap-checks-v1:' + thread.thread_id;
  const [required,setRequired] = useState<string[]>(()=>{
    try { const fields=JSON.parse(localStorage.getItem(key) ?? '[]'); if (Array.isArray(fields) && fields.length && fields.every(k=>Object.hasOwn(criteria,k))) return fields; } catch { /* storage unavailable */ }
    return ['test','build'];
  });
  const [result,setResult] = useState<Awaited<ReturnType<typeof api.threadChecks>> | null>();
  const [retry,setRetry] = useState(0);
  useEffect(()=>{
    let live = true;
    setResult(undefined);
    api.threadChecks(thread.thread_id).then(r=>{if(live) setResult(r.epoch===thread.epoch && r.seq>=thread.last_seq ? r : null);},()=>{if(live)setResult(null);});
    return ()=>{live=false;};
  },[thread.thread_id,thread.epoch,thread.last_completed_seq,thread.status,retry]);
  const fresh = result && result.seq >= thread.last_seq;
  const verified = fresh && result.ready && required.every(k=>result.checks[k]?.status==='passed');
  return <ModalShell label={title} onClose={close} className="max-w-md space-y-3 p-5">
    <div className="flex items-center justify-between"><h2 className="font-semibold">{title}</h2><CloseButton label={ko?'닫기':'Close'} onClick={close}/></div>
    <p className="text-xs leading-5 text-[var(--ink-muted)]">{ko?'이번 작업의 실행 기록에서 확인할 항목을 선택하세요. 명령을 새로 실행하지 않습니다.':'Choose which recorded commands matter for this turn. No commands will run.'}</p>
    {Object.entries(criteria).map(([k,names])=>{
      const item=result?.checks[k], checked=required.includes(k);
      return <label key={k} className="flex min-h-10 items-center gap-3 rounded-md bg-[var(--well)] px-3 text-sm">
        <input type="checkbox" checked={checked} disabled={checked && required.length===1} onChange={()=>{
          const next=checked?required.filter(c=>c!==k):[...required,k];
          setRequired(next); try{localStorage.setItem(key,JSON.stringify(next));}catch{ /* current dialog only */ }
        }}/>{names[l]}<span className="ml-auto text-xs">{!fresh?'—':(labels[item?.status ?? 'unknown']??labels.unknown)[l]}{fresh && !!item?.count && ' · '+item.count}</span>
      </label>;
    })}
    <div className="flex items-center gap-3"><span role="status" className="flex-1 text-sm font-semibold">
      {result===undefined ? (ko?'확인 중…':'Checking…') : !result ? (ko?'기록을 읽지 못했습니다':'Unavailable') : !fresh ? (ko?'기록이 변경됐습니다':'Activity changed') : verified ? (ko?'선택 조건 통과':'Selected checks passed') : (ko?'완료 미확인':'Not verified')}
    </span><button className="te-key rounded-md px-3 py-2 text-xs" onClick={()=>setRetry(r=>r+1)}>{ko?'다시 확인':'Refresh'}</button></div>
    <p className="text-xs text-[var(--ink-muted)]">{ko?'지원되는 명령의 종료 결과만 확인합니다. 배포 상태와 화면 동작은 별도 확인이 필요합니다.':'Based on recognized command results. Deployment and UI behavior need separate verification.'}</p>
  </ModalShell>;
}
