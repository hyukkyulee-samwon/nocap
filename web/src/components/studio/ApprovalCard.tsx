import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { ApprovalRequest, ApprovalResolution, ProviderKind } from '../../types';
import { LazyMarkdownContent } from '../LazyMarkdownContent';
import { sendKeyLabel, useComposerGuard } from './composerInput';
import { UnifiedDiff } from './DiffDrawer';
import { watchWidth } from './paneScroll';
import { ProviderMark } from './ProviderControlsBar';
import { approvalTitle } from './PunchedTapeStrip';

type Rank = 'allow' | 'allow_session' | 'decline' | 'cancel' | 'other';
const RANKS: Record<string, Rank> = { allow: 'allow', accept: 'allow', answer: 'allow', allow_session: 'allow_session', accept_session: 'allow_session', decline: 'decline', deny: 'decline', cancel: 'cancel' };
const ORDER: Rank[] = ['allow', 'allow_session', 'other', 'decline', 'cancel'];
const SKINS: Record<ProviderKind, { card: string; btn: string; ask: [string, string]; input: [string, string] }> = {
  codex: { card: 'rounded-[10px]', btn: 'rounded-[6px]', ask: ['Codex needs your approval', 'Codex가 승인을 요청합니다'], input: ['Codex needs your input', 'Codex가 응답을 기다립니다'] },
  claude: { card: 'rounded-[10px]', btn: 'rounded-[6px]', ask: ['Claude needs your permission', 'Claude가 권한을 요청합니다'], input: ['Claude has a question', 'Claude가 질문합니다'] },
  antigravity: { card: 'rounded-[10px]', btn: 'rounded-[6px]', ask: ['Antigravity needs your approval', 'Antigravity가 승인을 요청합니다'], input: ['Antigravity needs your input', 'Antigravity가 응답을 기다립니다'] },
};
const BASE = 'inline-flex cursor-pointer items-center gap-1.5 px-3.5 py-1.5 font-medium disabled:cursor-default disabled:opacity-45 ';
const QUIET = BASE + 'te-key';
const STYLES: Record<Rank, string> = {
  allow: BASE + 'te-key-signal font-semibold',
  allow_session: QUIET, other: QUIET,
  decline: QUIET, // with data-tone="danger"
  cancel: 'ml-auto cursor-pointer rounded-[6px] px-2 py-1.5 text-[11.5px] text-[var(--ink-muted)] underline-offset-2 hover:text-[var(--ink)] hover:underline enabled:active:bg-[var(--surface-hover)] motion-safe:enabled:active:translate-y-px disabled:cursor-default disabled:opacity-45',
};
const KEY_CLS = 'rounded-[4px] border border-current/25 px-1 font-mono text-[10px] font-normal ';
const INPUT_CLS = 'rounded-[6px] border border-[var(--border-strong)] bg-[var(--chat-raised)] px-2.5 py-1.5 text-[var(--ink)]';
const OPT_CLS = 'inline-flex cursor-pointer items-center gap-1.5 border border-[var(--border-strong)] bg-[var(--chat-raised)] px-2.5 py-1.5 has-[:checked]:border-[var(--chat-accent)] has-[:checked]:bg-[var(--chat-accent-soft)] has-[:checked]:font-medium has-[:disabled]:cursor-default [&:active:not(:has(:disabled))]:bg-[var(--surface-hover)] motion-safe:[&:active:not(:has(:disabled))]:translate-y-px ';
const MODAL_SEL = '[role="dialog"], [aria-modal="true"], dialog[open]', OVERLAY_SEL = '[role="listbox"], [role="menu"], [data-controls-open]';
/** Closer to the user than the card: they take Escape first. Kept out of `usable`, which also gates ⌘Enter. */
const LAYER_SEL = '[data-drawer-open], [role="search"]';
const FIELD_SEL = 'input, textarea, select, [contenteditable]';
/** A second press meant for the last approval must not reach the one that replaced it. */
const ARM_MS = 350;
const shown = (sel: string) => Array.from(document.querySelectorAll(sel)).some(el => el.getClientRects().length > 0);

export default function ApprovalCard({ approval, ko, resolve, disabled, hotkeys }: {
  approval: ApprovalRequest; ko: boolean; disabled?: boolean; hotkeys?: boolean; resolve: (resolution: ApprovalResolution) => Promise<void>;
}) {
  const t = (en: string, k: string) => (ko ? k : en);
  const [answers, setAnswers] = useState(() => new Map<string, string[]>()), [feedback, setFeedback] = useState(''), [op, setOp] = useState({ busy: false, resolved: false, error: '' });
  const questions = approval.questions ?? [], asking = questions.length > 0, planning = approval.provider === 'claude' && approval.tool_name === 'ExitPlanMode';
  const labels: Record<Rank, string> = { allow: planning ? t('Approve & code', '플랜대로 진행') : asking ? t('Answer', '응답') : t('Allow', '허용'), allow_session: t('Allow for session', '이 세션에서 허용'), decline: planning ? t('No, keep planning', '아니요, 플랜 수정') : t('Decline', '거절'), cancel: t('Stop turn', '턴 중단'), other: '' };
  const choices = useMemo(() => {
    const raw = approval.options.length ? approval.options.map(o => ({ id: o.id, label: o.label })) : (asking ? ['accept', 'cancel'] : ['accept', 'accept_session', 'decline', 'cancel']).map(id => ({ id, label: id }));
    return raw.map(o => ({ ...o, rank: RANKS[o.id] ?? 'other' })).filter(o => !approval.suppress_always_allow_rule || (o.rank !== 'allow_session' && !/always/i.test(o.id))).sort((a, b) => ORDER.indexOf(a.rank) - ORDER.indexOf(b.rank));
  }, [approval.options, approval.suppress_always_allow_rule, asking]);
  const complete = questions.every(q => answers.get(q.id)?.some(v => v.trim())), locked = disabled || op.busy || op.resolved;
  const answering = (rank: Rank) => asking && rank !== 'decline' && rank !== 'cancel', allow = choices.find(o => o.rank === 'allow'), decline = choices.find(o => o.rank === 'decline');
  const guard = useComposerGuard('footer button'), sending = useRef(false), [away, setAway] = useState(false), active = !!hotkeys && !disabled;
  async function decide(decision: string, withAnswers: boolean) {
    if (locked || sending.current || (withAnswers && !complete)) return;
    const note = planning && decision === decline?.id ? feedback.trim() : '';
    sending.current = true; // stays set once resolved; the state above only updates on the next render
    setOp(s => ({ ...s, busy: true, error: '' }));
    try {
      await resolve({ decision, revision: approval.revision, ...(withAnswers && { answers: Object.fromEntries(questions.map(q => [q.id, (answers.get(q.id) ?? []).filter(v => v.trim())])) }), ...(note && { answers: { feedback: [note] }, updated_input: { feedback: note } }) });
      setOp({ busy: false, resolved: true, error: '' });
    } catch (e) { sending.current = false; setOp(s => ({ ...s, busy: false, error: e instanceof Error ? e.message : String(e) })); }
  }
  const heading = approval.command ? '$ ' + approval.command : approval.tool_name !== approval.title ? approval.tool_name : undefined;
  const input = asking ? undefined : approval.tool_input, formattedInput = useMemo(() => (input != null ? JSON.stringify(input, null, 2) : null), [input]);
  const proposed = input && typeof input === 'object' && !Array.isArray(input) ? input.plan : undefined;
  const plan = typeof proposed === 'string' && proposed.trim() ? proposed : approval.description;
  const card = useRef<HTMLElement>(null), allowButton = useRef<HTMLButtonElement>(null), feedbackBox = useRef<HTMLInputElement>(null), latest = useRef({ decide, allow, decline, answering, feedback, guard });
  useLayoutEffect(() => { latest.current = { decide, allow, decline, answering, feedback, guard }; }); // only what is on screen
  const [roomy, setRoomy] = useState(false);
  useLayoutEffect(() => watchWidth(card.current, px => setRoomy(px > 460)), []);
  useEffect(() => {
    if (!active) return;
    const armedAt = performance.now() + ARM_MS;
    const foreign = (el: EventTarget | null) => el instanceof Element && (!!el.closest('[data-diff-panel]') || (!!el.closest(FIELD_SEL) && !card.current?.contains(el)));
    const usable = (e: KeyboardEvent) => performance.now() >= armedAt && !e.repeat && !e.defaultPrevented && !e.isComposing && e.keyCode !== 229 && !latest.current.guard.blocked()
      && !foreign(e.target) && !foreign(document.activeElement) && !document.querySelector(MODAL_SEL) && !shown(OVERLAY_SEL);
    // Escape counts only if it was usable before anything handled it: a menu it has just closed is gone by the bubble phase.
    let escape: KeyboardEvent | null = null, covered = false;
    const onCapture = (e: KeyboardEvent) => {
      escape = e.key === 'Escape' && !(e.metaKey || e.ctrlKey || e.altKey || e.shiftKey) && usable(e) ? e : null;
      covered = !!escape && shown(LAYER_SEL);
      const { decide: run, allow: ok, decline: no, answering: ans, feedback: note } = latest.current;
      if (e.key !== 'Enter' || !(e.metaKey || e.ctrlKey) || e.shiftKey || e.altKey || !ok || !usable(e)) return;
      const box = feedbackBox.current, focused = document.activeElement, button = focused?.closest('button');
      if (button && button !== allowButton.current && card.current?.contains(button)) return;
      e.preventDefault(); e.stopPropagation();
      if (no && box && focused === box) void run(no.id, false);
      else if (box && note.trim()) box.focus(); // approving would drop the note
      else void run(ok.id, ans(ok.rank));
    };
    const onEscape = (e: KeyboardEvent) => {
      if (e !== escape || !usable(e)) return;
      const field = e.target instanceof Element ? e.target.closest<HTMLElement>(FIELD_SEL) : null, { decide: run, decline: no } = latest.current;
      if (field) { e.preventDefault(); field.blur(); }
      else if (no && !covered) { e.preventDefault(); void run(no.id, false); }
    };
    // click and keyup also catch focus lost to an element that was removed, which fires no focus event.
    const sync = () => setAway(foreign(document.activeElement)), onFocusOut = (e: FocusEvent) => setAway(foreign(e.relatedTarget)), syncOn = ['focusin', 'click', 'keyup'] as const;
    sync();
    window.addEventListener('keydown', onCapture, true); window.addEventListener('keydown', onEscape);
    document.addEventListener('focusout', onFocusOut); syncOn.forEach(type => document.addEventListener(type, sync));
    return () => {
      window.removeEventListener('keydown', onCapture, true); window.removeEventListener('keydown', onEscape);
      document.removeEventListener('focusout', onFocusOut); syncOn.forEach(type => document.removeEventListener(type, sync));
    };
  }, [active, approval.approval_id, approval.revision]);
  // Runs with or without hotkeys: a held or modified Enter must not press the focused button or submit the form natively.
  const onKeyDownCapture = (e: React.KeyboardEvent) => {
    guard.formEvents.onKeyDownCapture(e);
    if (e.key === 'Enter' && (e.repeat || e.metaKey || e.ctrlKey || e.altKey || e.shiftKey) && !guard.blocked() && e.target instanceof Element && e.target.closest('button, input')) e.preventDefault();
  };
  const hint = (label: string) => hotkeys && <kbd aria-hidden="true" className={KEY_CLS + (away ? 'opacity-40' : '')}>{label}</kbd>;
  const keyProps = (keys: string) => (hotkeys ? { 'aria-keyshortcuts': keys, title: away ? t('Works outside text fields and the diff', '입력창·Diff 밖에서 동작') : undefined } : {});
  const answer = (id: string, value: string, many = false) => setAnswers(prev => {
    const cur = prev.get(id) ?? [];
    return new Map(prev).set(id, !many ? [value] : cur.includes(value) ? cur.filter(v => v !== value) : [...cur, value]);
  });
  const skin = SKINS[approval.provider];
  return <section ref={card} {...guard.formEvents} onKeyDownCapture={onKeyDownCapture} aria-label={t('Approval needed', '승인 필요')} style={{ boxShadow: 'var(--chat-composer-shadow)' }} className={`flex max-h-[38vh] flex-col overflow-y-auto border border-[var(--chat-composer-border)] bg-[var(--chat-composer-bg)] text-[12.5px] text-[var(--ink)] ${skin.card}`}>
    <div className={'min-h-16 overflow-y-auto ' + (roomy ? 'space-y-3 p-4' : 'space-y-2 p-2.5')}>
      <header className="space-y-1.5 border-b border-dashed border-[var(--border)] pb-2.5">
        <p className="flex items-center gap-2 font-mono text-[11px] font-semibold uppercase tracking-[0.04em] text-[var(--chat-accent-ink)]"><ProviderMark provider={approval.provider} size={15}/>{planning ? t('Claude’s plan', 'Claude의 플랜') : (asking ? skin.input : skin.ask)[ko ? 1 : 0]}</p>
        <h3 className={`text-[15px] font-semibold ${approval.provider === 'claude' ? 'font-serif' : ''}`}>{planning ? t('Ready to code?', '코드 작성을 시작할까요?') : approvalTitle(approval, ko)}</h3>
      </header>
      {planning ? plan && <div className="chat-prose rounded-[7px] border border-[var(--chat-card-border)] bg-[var(--chat-card-bg)] px-3.5 py-2.5 text-[13px]"><LazyMarkdownContent compact text={plan} ko={ko}/></div> : <>
        {approval.description && <p className="whitespace-pre-wrap text-[var(--ink-secondary)]">{approval.description}</p>}
        {approval.cwd && <p className="break-all font-mono text-[11.5px] text-[var(--ink-muted)]">{approval.cwd}</p>}
        {(heading || formattedInput != null) && <div className="overflow-hidden rounded-[7px] border border-[var(--chat-term-border)] bg-[var(--chat-term-bg)] font-mono text-[11.5px] text-[var(--chat-term-ink)]">
          {heading && <p className="whitespace-pre-wrap break-all border-b border-dashed border-[var(--chat-term-border)] px-3 py-2 last:border-b-0">{heading}</p>}
          {formattedInput != null && <pre className="max-h-64 overflow-auto p-3">{formattedInput}</pre>}
        </div>}
      </>}
      {approval.diff && <UnifiedDiff diff={approval.diff} ko={ko}/>}
      {questions.map(q => {
        const many = !!q.multi_select, picked = answers.get(q.id) ?? [];
        return <fieldset key={q.id} disabled={locked} className="space-y-1.5">
          {q.header && <legend className="font-semibold">{q.header}</legend>}
          <p>{q.question}{many && <span className="ml-1.5 text-[var(--ink-muted)]">{t('(choose any)', '(여러 개 선택 가능)')}</span>}</p>
          {q.options.length ? <div className="flex flex-wrap gap-1.5">{q.options.map(o => <label key={o.label} title={o.description} className={OPT_CLS + 'rounded-[6px]'}>
            <input type={many ? 'checkbox' : 'radio'} name={`${approval.approval_id}:${q.id}`} className="accent-[var(--chat-accent)]" checked={picked.includes(o.label)} onChange={() => answer(q.id, o.label, many)}/>
            <span>{o.label}{o.description && <small className="block max-w-64 text-[11px] font-normal text-[var(--ink-muted)]">{o.description}</small>}</span>
          </label>)}</div> : <input type={q.is_secret ? 'password' : 'text'} autoComplete="off" aria-label={q.question} value={picked[0] ?? ''} onChange={e => answer(q.id, e.target.value)} className={`block w-full ${INPUT_CLS}`}/>}
        </fieldset>;
      })}
      {op.error && <p role="alert" className="text-[var(--danger-ink)]">{op.error}</p>}
    </div>
    <footer className={'flex shrink-0 flex-wrap items-center border-t border-dashed border-[var(--border)] py-2 ' + (roomy ? 'gap-2 px-4' : 'gap-1.5 px-2.5')}>
      {choices.map(o => {
        if (planning && o === decline) return null;
        const withAnswers = answering(o.rank), dropsNote = planning && !!feedback.trim() && o.rank !== 'decline' && o.rank !== 'cancel'; // only a decline carries the note
        return <button key={o.id} ref={o === allow ? allowButton : undefined} type="button" data-tone={o.rank === 'decline' ? 'danger' : undefined} {...(o === allow ? keyProps('Meta+Enter Control+Enter') : o === decline ? keyProps('Escape') : {})} {...(dropsNote ? { title: t('Send or clear your note first', '작성한 수정 내용을 먼저 보내거나 지우세요') } : {})}
          className={STYLES[o.rank] + (o.rank === 'cancel' ? '' : ' ' + skin.btn)} disabled={locked || (withAnswers && !complete) || dropsNote} onClick={e => { if (!e.defaultPrevented && e.detail < 2) void decide(o.id, withAnswers); /* a double click may land on the next approval */ }}>
          {labels[o.rank] || o.label}{o === allow && hint(sendKeyLabel('mod_enter'))}{o === decline && hint('Esc')}
        </button>;
      })}
      {planning && decline && <form className="flex w-full min-w-0 items-center gap-2" onSubmit={e => guard.submit(e, () => void decide(decline.id, false))}>
        <input ref={feedbackBox} type="text" autoComplete="off" value={feedback} disabled={locked} onChange={e => setFeedback(e.target.value)} aria-label={t('What to change in the plan', '플랜에서 수정할 내용')} placeholder={t('Tell Claude what to change...', '수정할 내용을 입력하세요...')} className={`min-w-0 flex-1 placeholder:text-[var(--ink-muted)] ${INPUT_CLS}`}/>
        <button type="submit" data-tone="danger" {...keyProps('Escape')} disabled={locked} className={`${STYLES.decline} shrink-0 ${skin.btn}`}>{labels.decline}{hint('Esc')}</button>
      </form>}
    </footer>
  </section>;
}
