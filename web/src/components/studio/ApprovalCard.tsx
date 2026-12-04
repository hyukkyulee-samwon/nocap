import { useState } from 'react';
import { ShieldQuestion } from 'lucide-react';
import type { ApprovalRequest, ApprovalResolution } from '../../types';
import { UnifiedDiff } from './DiffDrawer';

export default function ApprovalCard({ approval, ko, resolve, disabled }: {
  approval: ApprovalRequest; ko: boolean; disabled?: boolean;
  resolve: (resolution: ApprovalResolution) => Promise<void>;
}) {
  const [answers, setAnswers] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [resolved, setResolved] = useState(false);
  const [error, setError] = useState('');
  const questions = approval.questions ?? [];
  const labels: Record<string, string> = {
    accept: ko ? '허용' : 'Allow', accept_session: ko ? '이 세션에서 허용' : 'Allow for Session',
    decline: ko ? '거절' : 'Decline', cancel: ko ? '취소' : 'Cancel', answer: ko ? '응답' : 'Answer',
  };
  const choices = approval.options.length ? approval.options : (questions.length
    ? ['accept', 'cancel'] : ['accept', 'accept_session', 'decline', 'cancel']).map(id => ({ id, label: labels[id], style: '' }));
  async function decide(decision: string, answering: boolean) {
    if (busy || resolved) return;
    setBusy(true);
    setError('');
    try {
      await resolve({ decision, revision: approval.revision,
        ...(answering && { answers: Object.fromEntries(questions.map(q => [q.id, [answers[q.id]]])) }) });
      setResolved(true);
    } catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  }
  return <section className="space-y-3 rounded-xl border border-amber-500/40 bg-amber-500/5 p-4 text-xs">
    <h3 className="flex items-center gap-2 font-semibold"><ShieldQuestion size={16} className="text-amber-600"/>{approval.title}</h3>
    {approval.description && <p className="whitespace-pre-wrap">{approval.description}</p>}
    {approval.cwd && <p className="break-all font-mono text-[var(--ink-muted)]">{approval.cwd}</p>}
    {(approval.command || approval.tool_name) && <pre className="overflow-auto rounded-lg bg-zinc-900 p-3 text-zinc-100">{approval.command || approval.tool_name}</pre>}
    {approval.tool_input != null && <pre className="max-h-64 overflow-auto">{JSON.stringify(approval.tool_input, null, 2)}</pre>}
    {approval.diff && <UnifiedDiff diff={approval.diff}/>}
    {questions.map(q => <fieldset key={q.id} disabled={disabled || busy || resolved} className="space-y-1.5">
      <legend className="font-semibold">{q.header}</legend>
      <label className="block space-y-1">
        <span>{q.question}</span>
        <input type={q.is_secret ? 'password' : 'text'} autoComplete="off" value={answers[q.id] ?? ''}
          onChange={e => setAnswers({ ...answers, [q.id]: e.target.value })}
          className="block w-full rounded-md border border-[var(--border)] bg-[var(--surface)] px-2 py-1.5"/>
      </label>
      <div className="flex flex-wrap gap-1">{q.options.map(o => <button key={o.label} type="button" title={o.description}
        aria-pressed={answers[q.id] === o.label} onClick={() => setAnswers({ ...answers, [q.id]: o.label })}
        className="rounded border border-[var(--border)] px-2 py-1 aria-pressed:bg-amber-500/20">{o.label}</button>)}</div>
    </fieldset>)}
    <div className="flex flex-wrap gap-2">{choices.map(o => {
      const answering = questions.length > 0 && !['decline', 'cancel'].includes(o.id);
      return <button key={o.id} type="button"
        disabled={disabled || busy || resolved || (answering && questions.some(q => !answers[q.id]?.trim()))}
        onClick={() => void decide(o.id, answering)}
        className={'rounded-md border border-[var(--border)] px-2.5 py-1.5 font-medium disabled:opacity-45 ' +
          (o.style === 'danger' ? 'text-[var(--danger-ink)]' : 'bg-[var(--surface)]')}>
        {answering && ['accept', 'answer'].includes(o.id) ? labels.answer : labels[o.id] || o.label}
      </button>;
    })}</div>
    {error && <p role="alert" className="text-[var(--danger-ink)]">{error}</p>}
  </section>;
}
