import { useEffect, useRef, useState } from 'react';
import { ShieldQuestion } from 'lucide-react';
import type { ApprovalRequest, ApprovalResolution } from '../../types';
import { UnifiedDiff } from './DiffDrawer';

// The daemon sends `accept*`; `allow*` is the same decision under its UI name.
type Rank = 'allow' | 'allow_session' | 'decline' | 'cancel' | 'other';
const ranks: Record<string, Rank> = {
  allow: 'allow', accept: 'allow', answer: 'allow', allow_session: 'allow_session', accept_session: 'allow_session',
  decline: 'decline', deny: 'decline', cancel: 'cancel',
};
const order: Rank[] = ['allow', 'allow_session', 'other', 'decline', 'cancel'];
const base = 'inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 font-medium transition disabled:opacity-45 ';
// Emphasis follows the decision, never the style string a server happens to send.
const styles: Record<Rank, string> = {
  allow: base + 'bg-[var(--btn-primary-bg)] font-semibold text-[var(--btn-primary-ink)] hover:bg-[var(--btn-primary-hover)]',
  allow_session: base + 'border border-[var(--border)] bg-[var(--surface)] text-[var(--ink-secondary)] hover:bg-[var(--surface-hover)]',
  other: base + 'border border-[var(--border)] bg-[var(--surface)] text-[var(--ink-secondary)] hover:bg-[var(--surface-hover)]',
  decline: base + 'border border-[var(--danger-border)] text-[var(--danger-ink)] hover:bg-[var(--danger-bg)]',
  cancel: 'ml-auto rounded-lg px-2 py-1.5 text-[11px] text-[var(--ink-muted)] underline-offset-2 hover:text-[var(--ink)] hover:underline disabled:opacity-45',
};
const code = 'overflow-hidden rounded-lg bg-zinc-900 font-mono text-[11px] text-zinc-100';
const key = 'rounded border border-current/25 px-1 font-mono text-[10px] font-normal opacity-75';
// App modals are plain `role="dialog"` overlays as well as native <dialog>s.
const modal = '[role="dialog"], [aria-modal="true"], dialog[open]';
const shown = (selector: string) => Array.from(document.querySelectorAll(selector)).some(el => el.getClientRects().length > 0);

export default function ApprovalCard({ approval, ko, resolve, disabled, hotkeys }: {
  approval: ApprovalRequest; ko: boolean; disabled?: boolean; hotkeys?: boolean;
  resolve: (resolution: ApprovalResolution) => Promise<void>;
}) {
  const [answers, setAnswers] = useState<Record<string, string[]>>({});
  const [busy, setBusy] = useState(false);
  const [resolved, setResolved] = useState(false);
  const [error, setError] = useState('');
  const questions = approval.questions ?? [];
  const asking = questions.length > 0;
  const labels: Record<Rank, string> = {
    allow: asking ? (ko ? '응답' : 'Answer') : (ko ? '허용' : 'Allow'),
    allow_session: ko ? '이 세션에서 허용' : 'Allow for session',
    decline: ko ? '거절' : 'Decline', cancel: ko ? '턴 중단' : 'Stop turn', other: '',
  };
  const choices = (approval.options.length ? approval.options.map(o => ({ id: o.id, label: o.label }))
    : (asking ? ['accept', 'cancel'] : ['accept', 'accept_session', 'decline', 'cancel']).map(id => ({ id, label: id })))
    .map(o => ({ ...o, rank: ranks[o.id] ?? 'other' }))
    .sort((a, b) => order.indexOf(a.rank) - order.indexOf(b.rank));
  const complete = questions.every(q => answers[q.id]?.some(value => value.trim()));
  const locked = disabled || busy || resolved;
  const answering = (rank: Rank) => asking && rank !== 'decline' && rank !== 'cancel';

  async function decide(decision: string, withAnswers: boolean) {
    if (locked || (withAnswers && !complete)) return;
    setBusy(true);
    setError('');
    try {
      await resolve({ decision, revision: approval.revision, ...(withAnswers && {
        answers: Object.fromEntries(questions.map(q => [q.id, (answers[q.id] ?? []).filter(value => value.trim())])),
      }) });
      setResolved(true);
    } catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  }

  // The command, or the tool when the title does not already name it. A
  // question's input is the questions themselves, which are rendered below.
  const heading = approval.command ? '$ ' + approval.command : approval.tool_name !== approval.title ? approval.tool_name : undefined;
  const input = asking ? undefined : approval.tool_input;
  const allow = choices.find(o => o.rank === 'allow');
  const decline = choices.find(o => o.rank === 'decline');
  const latest = useRef({ decide, allow, decline, answering });
  latest.current = { decide, allow, decline, answering };
  useEffect(() => {
    if (!hotkeys) return;
    // A modal or the slash-command popup owns Esc and Enter while it is open, a
    // handler that already consumed the key keeps it, and IME keystrokes are never shortcuts.
    const usable = (e: KeyboardEvent) => !e.repeat && !e.defaultPrevented && !e.isComposing && e.keyCode !== 229 &&
      !document.querySelector(modal) && !shown('[role="listbox"]');
    // Capture ⌘↵ so the composer does not also submit its draft.
    const onEnter = (e: KeyboardEvent) => {
      const { decide, allow, answering } = latest.current;
      if (e.key !== 'Enter' || !(e.metaKey || e.ctrlKey) || !allow || !usable(e)) return;
      e.preventDefault();
      e.stopPropagation();
      void decide(allow.id, answering(allow.rank));
    };
    // Esc is read last, after a menu or popup had its chance to consume it.
    const onEscape = (e: KeyboardEvent) => {
      const { decide, decline } = latest.current;
      if (e.key !== 'Escape' || !decline || !usable(e)) return;
      e.preventDefault();
      void decide(decline.id, false);
    };
    window.addEventListener('keydown', onEnter, true);
    window.addEventListener('keydown', onEscape);
    return () => {
      window.removeEventListener('keydown', onEnter, true);
      window.removeEventListener('keydown', onEscape);
    };
  }, [hotkeys]);

  function toggle(id: string, value: string, many: boolean) {
    setAnswers(previous => {
      const current = previous[id] ?? [];
      const next = !many ? [value] : current.includes(value) ? current.filter(v => v !== value) : [...current, value];
      return { ...previous, [id]: next };
    });
  }

  return <section aria-label={ko ? '승인 필요' : 'Approval needed'}
    className="flex max-h-[min(52vh,30rem)] flex-col rounded-xl border border-[var(--warn-border)] bg-[var(--warn-bg)] text-xs shadow-sm">
    <div className="min-h-0 space-y-3 overflow-y-auto p-4 pb-3">
      <header className="space-y-1">
        <p className="flex items-center gap-1.5 text-[11px] font-semibold text-[var(--warn-ink)]">
          <ShieldQuestion size={14} aria-hidden="true"/>{asking ? (ko ? '응답 필요' : 'Input needed') : (ko ? '승인 필요' : 'Approval needed')}
        </p>
        <h3 className="text-sm font-semibold">{approval.title}</h3>
      </header>
      {approval.description && <p className="whitespace-pre-wrap">{approval.description}</p>}
      {approval.cwd && <p className="break-all font-mono text-[var(--ink-muted)]">{approval.cwd}</p>}
      {(heading || input != null) && <div className={code}>
        {heading && <p className="whitespace-pre-wrap break-all border-b border-white/15 px-3 py-2 text-zinc-300 last:border-b-0">{heading}</p>}
        {input != null && <pre className="max-h-64 overflow-auto p-3">{JSON.stringify(input, null, 2)}</pre>}
      </div>}
      {approval.diff && <UnifiedDiff diff={approval.diff}/>}
      {questions.map(q => {
        const many = !!q.multi_select;
        const picked = answers[q.id] ?? [];
        return <fieldset key={q.id} disabled={locked} className="space-y-1.5">
          {q.header && <legend className="font-semibold">{q.header}</legend>}
          <p>{q.question}{many && <span className="ml-1.5 text-[var(--ink-muted)]">{ko ? '(여러 개 선택 가능)' : '(choose any)'}</span>}</p>
          {/* The provider rejects free text once it has offered closed options. */}
          {q.options.length ? <div className="flex flex-wrap gap-1.5">{q.options.map(o => <label key={o.label} title={o.description}
            className="inline-flex cursor-pointer items-center gap-1.5 rounded-lg border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1.5 has-[:checked]:border-[var(--warn-border)] has-[:checked]:bg-[var(--warn-bg)] has-[:checked]:font-medium has-[:disabled]:cursor-default">
            <input type={many ? 'checkbox' : 'radio'} name={approval.approval_id + ':' + q.id} className="accent-[var(--warn-ink)]"
              checked={picked.includes(o.label)} onChange={() => toggle(q.id, o.label, many)}/>
            <span>{o.label}{o.description && <small className="block max-w-64 text-[10.5px] font-normal text-[var(--ink-muted)]">{o.description}</small>}</span>
          </label>)}</div>
          : <input type={q.is_secret ? 'password' : 'text'} autoComplete="off" aria-label={q.question} value={picked[0] ?? ''}
            onChange={e => setAnswers({ ...answers, [q.id]: [e.target.value] })}
            className="block w-full rounded-md border border-[var(--border)] bg-[var(--surface)] px-2 py-1.5"/>}
        </fieldset>;
      })}
      {error && <p role="alert" className="text-[var(--danger-ink)]">{error}</p>}
    </div>
    <footer className="flex shrink-0 flex-wrap items-center gap-2 border-t border-[var(--warn-border)] px-4 py-2.5">
      {choices.map(o => {
        const withAnswers = answering(o.rank);
        return <button key={o.id} type="button" className={styles[o.rank]}
          disabled={locked || (withAnswers && !complete)} onClick={() => void decide(o.id, withAnswers)}>
          {labels[o.rank] || o.label}
          {hotkeys && o === allow && <kbd className={key}>⌘↵</kbd>}
          {hotkeys && o === decline && <kbd className={key}>Esc</kbd>}
        </button>;
      })}
    </footer>
  </section>;
}
