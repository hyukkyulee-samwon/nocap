import { useEffect, useRef, useState } from 'react';
import type { ApprovalRequest, ApprovalResolution, ProviderKind } from '../../types';
import { LazyMarkdownContent } from '../LazyMarkdownContent';
import { UnifiedDiff } from './DiffDrawer';
import { ProviderMark } from './ProviderControlsBar';

// The daemon sends `accept*`; `allow*` is the same decision under its UI name.
type Rank = 'allow' | 'allow_session' | 'decline' | 'cancel' | 'other';
const ranks: Record<string, Rank> = {
  allow: 'allow', accept: 'allow', answer: 'allow', allow_session: 'allow_session', accept_session: 'allow_session',
  decline: 'decline', deny: 'decline', cancel: 'cancel',
};
const order: Rank[] = ['allow', 'allow_session', 'other', 'decline', 'cancel'];
// The card docks on the composer and wears the same skin: its corners, its
// button shape and the way each app words the request are the provider's own.
const skins: Record<ProviderKind, { card: string; button: string; ask: [string, string]; input: [string, string] }> = {
  codex: { card: 'rounded-[22px]', button: 'rounded-full', ask: ['Codex needs your approval', 'Codex가 승인을 요청합니다'], input: ['Codex needs your input', 'Codex가 응답을 기다립니다'] },
  claude: { card: 'rounded-2xl', button: 'rounded-lg', ask: ['Claude needs your permission', 'Claude가 권한을 요청합니다'], input: ['Claude has a question', 'Claude가 질문합니다'] },
  antigravity: { card: 'rounded-[18px]', button: 'rounded-full', ask: ['Antigravity needs your approval', 'Antigravity가 승인을 요청합니다'], input: ['Antigravity needs your input', 'Antigravity가 응답을 기다립니다'] },
};
const base = 'inline-flex items-center gap-1.5 px-3.5 py-1.5 font-medium transition-colors disabled:opacity-45 ';
const quiet = base + 'border border-[var(--border-strong)] bg-[var(--chat-raised)] text-[var(--ink)] enabled:hover:bg-[var(--surface-hover)]';
// Emphasis follows the decision, never the style string a server happens to send.
const styles: Record<Rank, string> = {
  allow: base + 'bg-[var(--btn-primary-bg)] font-semibold text-[var(--btn-primary-ink)] enabled:hover:bg-[var(--btn-primary-hover)]',
  allow_session: quiet,
  other: quiet,
  decline: base + 'border border-[var(--danger-border)] text-[var(--danger-ink)] enabled:hover:bg-[var(--danger-bg)]',
  cancel: 'ml-auto rounded-lg px-2 py-1.5 text-[11.5px] text-[var(--ink-muted)] underline-offset-2 hover:text-[var(--ink)] hover:underline disabled:opacity-45',
};
const code = 'overflow-hidden rounded-lg border border-[var(--chat-term-border)] bg-[var(--chat-term-bg)] font-mono text-[11.5px] text-[var(--chat-term-ink)]';
const key = 'rounded border border-current/25 px-1 font-mono text-[10px] font-normal';
// App modals are plain `role="dialog"` overlays as well as native <dialog>s.
const modal = '[role="dialog"], [aria-modal="true"], dialog[open]';
const shown = (selector: string) => Array.from(document.querySelectorAll(selector)).some(el => el.getClientRects().length > 0);

export default function ApprovalCard({ approval, ko, resolve, disabled, hotkeys }: {
  approval: ApprovalRequest; ko: boolean; disabled?: boolean; hotkeys?: boolean;
  resolve: (resolution: ApprovalResolution) => Promise<void>;
}) {
  const [answers, setAnswers] = useState<Record<string, string[]>>({});
  const [feedback, setFeedback] = useState('');
  const [busy, setBusy] = useState(false);
  const [resolved, setResolved] = useState(false);
  const [error, setError] = useState('');
  const questions = approval.questions ?? [];
  const asking = questions.length > 0;
  // Claude leaves plan mode by asking to: its plan is the request, and a refusal says what to change.
  const planning = approval.provider === 'claude' && approval.tool_name === 'ExitPlanMode';
  const labels: Record<Rank, string> = {
    allow: planning ? (ko ? '플랜대로 진행' : 'Approve & code') : asking ? (ko ? '응답' : 'Answer') : (ko ? '허용' : 'Allow'),
    allow_session: ko ? '이 세션에서 허용' : 'Allow for session',
    decline: planning ? (ko ? '아니요, 플랜 수정' : 'No, keep planning') : (ko ? '거절' : 'Decline'),
    cancel: ko ? '턴 중단' : 'Stop turn', other: '',
  };
  const choices = (approval.options.length ? approval.options.map(o => ({ id: o.id, label: o.label }))
    : (asking ? ['accept', 'cancel'] : ['accept', 'accept_session', 'decline', 'cancel']).map(id => ({ id, label: id })))
    .map(o => ({ ...o, rank: ranks[o.id] ?? 'other' }))
    // The provider has ruled out a standing rule for this request, however an option words it.
    .filter(o => !approval.suppress_always_allow_rule || (o.rank !== 'allow_session' && !/always/i.test(o.id)))
    .sort((a, b) => order.indexOf(a.rank) - order.indexOf(b.rank));
  const complete = questions.every(q => answers[q.id]?.some(value => value.trim()));
  const locked = disabled || busy || resolved;
  const answering = (rank: Rank) => asking && rank !== 'decline' && rank !== 'cancel';
  const allow = choices.find(o => o.rank === 'allow');
  const decline = choices.find(o => o.rank === 'decline');

  async function decide(decision: string, withAnswers: boolean) {
    if (locked || (withAnswers && !complete)) return;
    const note = planning && decision === decline?.id ? feedback.trim() : '';
    setBusy(true);
    setError('');
    try {
      await resolve({
        decision, revision: approval.revision,
        ...(withAnswers && {
          answers: Object.fromEntries(questions.map(q => [q.id, (answers[q.id] ?? []).filter(value => value.trim())])),
        }),
        // A resolution has no field for a reason, so it travels under `feedback` both ways a harness may read it.
        ...(note && { answers: { feedback: [note] }, updated_input: { feedback: note } }),
      });
      setResolved(true);
    } catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  }

  // The command, or the tool when the title does not already name it. A
  // question's input is the questions themselves, which are rendered below.
  const heading = approval.command ? '$ ' + approval.command : approval.tool_name !== approval.title ? approval.tool_name : undefined;
  const input = asking ? undefined : approval.tool_input;
  const proposed = input && typeof input === 'object' && !Array.isArray(input) ? input.plan : undefined;
  const plan = typeof proposed === 'string' && proposed.trim() ? proposed : approval.description;
  const card = useRef<HTMLElement>(null);
  const feedbackBox = useRef<HTMLInputElement>(null);
  const latest = useRef({ decide, allow, decline, answering });
  latest.current = { decide, allow, decline, answering };
  useEffect(() => {
    if (!hotkeys) return;
    // A modal or the slash-command popup owns Esc and Enter while it is open, a
    // handler that already consumed the key keeps it, and IME keystrokes are never shortcuts.
    const usable = (e: KeyboardEvent) => !e.repeat && !e.defaultPrevented && !e.isComposing && e.keyCode !== 229 &&
      !(e.target instanceof Element && e.target.closest('input, textarea, select, [contenteditable]') && !card.current?.contains(e.target)) &&
      !document.querySelector(modal) && !shown('[role="listbox"]');
    // Capture ⌘↵ so the composer does not also submit its draft.
    const onEnter = (e: KeyboardEvent) => {
      const { decide, allow, decline, answering } = latest.current;
      if (e.key !== 'Enter' || !(e.metaKey || e.ctrlKey) || !allow || !usable(e)) return;
      e.preventDefault();
      e.stopPropagation();
      // From the feedback box ⌘↵ sends the feedback; it never approves the plan being argued with.
      if (decline && e.target === feedbackBox.current) void decide(decline.id, false);
      else void decide(allow.id, answering(allow.rank));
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

  const skin = skins[approval.provider];
  return <section ref={card} aria-label={ko ? '승인 필요' : 'Approval needed'} style={{ boxShadow: 'var(--chat-composer-shadow)' }}
    className={'flex max-h-[min(52vh,30rem)] flex-col overflow-hidden border border-[var(--chat-composer-border)] bg-[var(--chat-composer-bg)] text-[12.5px] text-[var(--ink)] ' + skin.card}>
    <div className="min-h-0 space-y-3 overflow-y-auto p-4 pb-3">
      <header className="space-y-1.5">
        <p className="flex items-center gap-2 text-[12px] font-semibold text-[var(--chat-accent-ink)]">
          <ProviderMark provider={approval.provider} size={16}/>
          {planning ? (ko ? 'Claude의 플랜' : 'Claude’s plan') : (asking ? skin.input : skin.ask)[ko ? 1 : 0]}
        </p>
        <h3 className={'text-[15px] font-semibold ' + (approval.provider === 'claude' ? 'font-serif' : '')}>
          {planning ? (ko ? '코드 작성을 시작할까요?' : 'Ready to code?') : approval.title}
        </h3>
      </header>
      {/* The plan is the whole request, so it is read as written rather than as raw tool input. */}
      {planning ? plan && <div className="chat-prose rounded-lg border border-[var(--chat-card-border)] bg-[var(--chat-card-bg)] px-3.5 py-2.5 text-[13px]">
        <LazyMarkdownContent compact text={plan} ko={ko}/>
      </div> : <>
        {approval.description && <p className="whitespace-pre-wrap text-[var(--ink-secondary)]">{approval.description}</p>}
        {approval.cwd && <p className="break-all font-mono text-[11.5px] text-[var(--ink-muted)]">{approval.cwd}</p>}
        {(heading || input != null) && <div className={code}>
          {heading && <p className="whitespace-pre-wrap break-all border-b border-[var(--chat-term-border)] px-3 py-2 last:border-b-0">{heading}</p>}
          {input != null && <pre className="max-h-64 overflow-auto p-3">{JSON.stringify(input, null, 2)}</pre>}
        </div>}
      </>}
      {approval.diff && <UnifiedDiff diff={approval.diff}/>}
      {questions.map(q => {
        const many = !!q.multi_select;
        const picked = answers[q.id] ?? [];
        return <fieldset key={q.id} disabled={locked} className="space-y-1.5">
          {q.header && <legend className="font-semibold">{q.header}</legend>}
          <p>{q.question}{many && <span className="ml-1.5 text-[var(--ink-muted)]">{ko ? '(여러 개 선택 가능)' : '(choose any)'}</span>}</p>
          {/* The provider rejects free text once it has offered closed options. */}
          {q.options.length ? <div className="flex flex-wrap gap-1.5">{q.options.map(o => <label key={o.label} title={o.description}
            className={'inline-flex cursor-pointer items-center gap-1.5 border border-[var(--border-strong)] bg-[var(--chat-raised)] px-2.5 py-1.5 has-[:checked]:border-[var(--chat-accent)] has-[:checked]:bg-[var(--chat-accent-soft)] has-[:checked]:font-medium has-[:disabled]:cursor-default ' + (approval.provider === 'claude' ? 'rounded-lg' : 'rounded-xl')}>
            <input type={many ? 'checkbox' : 'radio'} name={approval.approval_id + ':' + q.id} className="accent-[var(--chat-accent)]"
              checked={picked.includes(o.label)} onChange={() => toggle(q.id, o.label, many)}/>
            <span>{o.label}{o.description && <small className="block max-w-64 text-[11px] font-normal text-[var(--ink-muted)]">{o.description}</small>}</span>
          </label>)}</div>
          : <input type={q.is_secret ? 'password' : 'text'} autoComplete="off" aria-label={q.question} value={picked[0] ?? ''}
            onChange={e => setAnswers({ ...answers, [q.id]: [e.target.value] })}
            className="block w-full rounded-lg border border-[var(--border-strong)] bg-[var(--chat-raised)] px-2.5 py-1.5 text-[var(--ink)]"/>}
        </fieldset>;
      })}
      {error && <p role="alert" className="text-[var(--danger-ink)]">{error}</p>}
    </div>
    <footer className="flex shrink-0 flex-wrap items-center gap-2 border-t border-[var(--border)] px-4 py-2.5">
      {choices.map(o => {
        // A plan is declined from the feedback row below.
        if (planning && o === decline) return null;
        const withAnswers = answering(o.rank);
        return <button key={o.id} type="button" className={styles[o.rank] + (o.rank === 'cancel' ? '' : ' ' + skin.button)}
          disabled={locked || (withAnswers && !complete)} onClick={() => void decide(o.id, withAnswers)}>
          {labels[o.rank] || o.label}
          {hotkeys && o === allow && <kbd className={key}>⌘↵</kbd>}
          {hotkeys && o === decline && <kbd className={key}>Esc</kbd>}
        </button>;
      })}
      {planning && decline && <form className="flex w-full min-w-0 items-center gap-2"
        onSubmit={e => { e.preventDefault(); void decide(decline.id, false); }}>
        <input ref={feedbackBox} type="text" autoComplete="off" value={feedback} disabled={locked} onChange={e => setFeedback(e.target.value)}
          aria-label={ko ? '플랜에서 수정할 내용' : 'What to change in the plan'}
          placeholder={ko ? '수정할 내용을 입력하세요...' : 'Tell Claude what to change...'}
          className="min-w-0 flex-1 rounded-lg border border-[var(--border-strong)] bg-[var(--chat-raised)] px-2.5 py-1.5 text-[var(--ink)] placeholder:text-[var(--ink-muted)]"/>
        <button type="submit" disabled={locked} className={styles.decline + ' shrink-0 ' + skin.button}>
          {labels.decline}
          {hotkeys && <kbd className={key}>Esc</kbd>}
        </button>
      </form>}
    </footer>
  </section>;
}
