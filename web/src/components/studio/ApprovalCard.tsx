import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { ApprovalRequest, ApprovalResolution, ProviderKind } from '../../types';
import { LazyMarkdownContent } from '../LazyMarkdownContent';
import { sendKeyLabel, useComposerGuard } from './composerInput';
import { UnifiedDiff } from './DiffDrawer';
import { watchWidth } from './paneScroll';
import { ProviderMark } from './ProviderControlsBar';
import { approvalTitle } from './PunchedTapeStrip';

type Rank = 'allow' | 'allow_session' | 'decline' | 'cancel' | 'other';
const RANKS: Record<string, Rank> = {
  allow: 'allow', allow_once: 'allow', accept: 'allow', answer: 'allow',
  allow_session: 'allow_session', allow_always: 'allow_session', accept_session: 'allow_session',
  decline: 'decline', reject_once: 'decline', deny: 'decline',
  cancel: 'cancel', reject_always: 'cancel',
};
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
  // Listed options (or the text of a question without any) and the "Other…" text stay apart, so typing an option's name does not tick it.
  const [presetAnswers, setPresetAnswers] = useState(() => new Map<string, string[]>()), [custom, setCustom] = useState(() => new Map<string, { open: boolean; text: string }>()), [feedback, setFeedback] = useState(''), [op, setOp] = useState({ busy: false, resolved: false, error: '' });
  const questions = approval.questions ?? [], asking = questions.length > 0, planning = approval.provider === 'claude' && approval.tool_name === 'ExitPlanMode';
  const labels: Record<Rank, string> = { allow: planning ? t('Approve & code', '플랜대로 진행') : asking ? t('Answer', '응답') : t('Allow', '허용'), allow_session: t('Allow for session', '이 세션에서 허용'), decline: planning ? t('No, keep planning', '아니요, 플랜 수정') : t('Decline', '거절'), cancel: t('Stop turn', '턴 중단'), other: '' };
  const choices = useMemo(() => {
    const all: { id: string; label: string; style?: string }[] = approval.options.length ? approval.options : (asking ? ['accept', 'cancel'] : ['accept', 'accept_session', 'decline', 'cancel']).map(id => ({ id, label: id }));
    const known = (id: string): Rank | undefined => RANKS[id];
    const raw = all.filter(o => !approval.suppress_always_allow_rule || (known(o.id) !== 'allow_session' && !/always/i.test(o.id)));
    // ACP agents name their own option IDs: the first one styled for a rank takes it, unless an ID already has.
    const styled = (style: string, rank: Rank) => (raw.some(o => known(o.id) === rank) ? undefined : raw.find(o => !known(o.id) && o.style === style));
    const primary = styled('primary', 'allow'), danger = styled('danger', 'decline');
    return raw.map(o => {
      const rank: Rank = known(o.id) ?? (o === primary ? 'allow' : o === danger ? 'decline' : 'other');
      // A label that only spells out a well-known ID ("accept session") is not a name of its own and gets translated.
      const named = !!o.label.trim() && o.label !== o.id && (!known(o.id) || o.label.trim().toLowerCase() !== o.id.replace(/_/g, ' ').toLowerCase());
      return { ...o, rank, named };
    }).sort((a, b) => ORDER.indexOf(a.rank) - ORDER.indexOf(b.rank));
  }, [approval.options, approval.suppress_always_allow_rule, asking]);
  const choiceLabel = (o: (typeof choices)[number]) => (o.named ? o.label : labels[o.rank] || o.label);
  const answersTo = (q: (typeof questions)[number]) => {
    const presets = presetAnswers.get(q.id) ?? [], other = q.options.length ? custom.get(q.id) : undefined;
    return [...(other?.open && !q.multi_select ? [] : presets), ...(other?.open ? [other.text] : [])].filter(v => v.trim());
  };
  const complete = questions.every(q => answersTo(q).length > 0), locked = disabled || op.busy || op.resolved;
  const answering = (rank: Rank) => asking && rank !== 'decline' && rank !== 'cancel', allow = choices.find(o => o.rank === 'allow'), decline = choices.find(o => o.rank === 'decline');
  const noting = planning || (approval.provider === 'claude' && approval.kind === 'tool_use' && !asking && !!decline); // a decline can tell Claude why
  const guard = useComposerGuard('footer button'), sending = useRef(false), [away, setAway] = useState(false), active = !!hotkeys && !disabled;
  async function decide(decision: string, withAnswers: boolean) {
    if (locked || sending.current || (withAnswers && !complete)) return;
    const note = noting && decision === decline?.id ? feedback.trim() : '';
    sending.current = true; // stays set once resolved; the state above only updates on the next render
    setOp(s => ({ ...s, busy: true, error: '' }));
    try {
      await resolve({ decision, revision: approval.revision, ...(withAnswers && { answers: Object.fromEntries(questions.map(q => [q.id, answersTo(q)])) }), ...(note && { answers: { feedback: [note] }, updated_input: { feedback: note } }) });
      setOp({ busy: false, resolved: true, error: '' });
    } catch (e) { sending.current = false; setOp(s => ({ ...s, busy: false, error: e instanceof Error ? e.message : String(e) })); }
  }
  const heading = approval.command ? '$ ' + approval.command : approval.tool_name !== approval.title ? approval.tool_name : undefined;
  const hasPreview = Boolean(approval.diff) || Boolean(approval.command);
  const input = asking ? undefined : approval.tool_input, formattedInput = useMemo(() => (!hasPreview && input != null ? JSON.stringify(input, null, 2) : null), [hasPreview, input]);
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
  const answer = (id: string, value: string, many = false) => {
    if (!many) setCustom(prev => (prev.get(id)?.open ? new Map(prev).set(id, { open: false, text: prev.get(id)?.text ?? '' }) : prev));
    setPresetAnswers(prev => {
      const cur = prev.get(id) ?? [];
      return new Map(prev).set(id, !many ? [value] : cur.includes(value) ? cur.filter(v => v !== value) : [...cur, value]);
    });
  };
  const toggleOther = (id: string, many: boolean) => setCustom(prev => {
    const other = prev.get(id);
    return new Map(prev).set(id, { open: !many || !other?.open, text: other?.text ?? '' });
  });
  const updateOtherText = (id: string, text: string) => setCustom(prev => new Map(prev).set(id, { open: true, text }));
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
        const many = !!q.multi_select, picked = presetAnswers.get(q.id) ?? [], other = custom.get(q.id);
        return <fieldset key={q.id} disabled={locked} className="space-y-1.5">
          {q.header && <legend className="font-semibold">{q.header}</legend>}
          <p>{q.question}{many && <span className="ml-1.5 text-[var(--ink-muted)]">{t('(choose any)', '(여러 개 선택 가능)')}</span>}</p>
          {q.options.length ? <>
            <div className="flex flex-wrap gap-1.5">{q.options.map(o => <label key={o.label} title={o.description} className={OPT_CLS + 'rounded-[6px]'}>
              <input type={many ? 'checkbox' : 'radio'} name={`${approval.approval_id}:${q.id}`} className="accent-[var(--chat-accent)]" checked={(!other?.open || many) && picked.includes(o.label)} onChange={() => answer(q.id, o.label, many)}/>
              <span>{o.label}{o.description && <small className="block max-w-64 text-[11px] font-normal text-[var(--ink-muted)]">{o.description}</small>}</span>
            </label>)}
            <label className={OPT_CLS + 'rounded-[6px]'}>
              <input type={many ? 'checkbox' : 'radio'} name={`${approval.approval_id}:${q.id}`} className="accent-[var(--chat-accent)]" checked={!!other?.open} onChange={() => toggleOther(q.id, many)}/>
              <span>{t('Other…', '기타(직접 입력)…')}</span>
            </label></div>
            {other?.open && <input type={q.is_secret ? 'password' : 'text'} autoComplete="off" aria-label={`${q.question} — ${t('Other', '직접 입력')}`} placeholder={t('Type your answer…', '답변을 직접 입력하세요…')} value={other.text} onChange={e => updateOtherText(q.id, e.target.value)} className={`block w-full ${INPUT_CLS}`}/>}
          </> : <input type={q.is_secret ? 'password' : 'text'} autoComplete="off" aria-label={q.question} value={picked[0] ?? ''} onChange={e => answer(q.id, e.target.value)} className={`block w-full ${INPUT_CLS}`}/>}
        </fieldset>;
      })}
      {op.error && <p role="alert" className="text-[var(--danger-ink)]">{op.error}</p>}
    </div>
    <footer className={'flex shrink-0 flex-wrap items-center border-t border-dashed border-[var(--border)] py-2 ' + (roomy ? 'gap-2 px-4' : 'gap-1.5 px-2.5')}>
      {choices.map(o => {
        if (noting && o === decline) return null; // next to the note below
        const withAnswers = answering(o.rank), dropsNote = noting && !!feedback.trim() && o.rank !== 'decline' && o.rank !== 'cancel'; // only a decline carries the note
        return <button key={o.id} ref={o === allow ? allowButton : undefined} type="button" data-tone={o.rank === 'decline' || (o.rank === 'other' && o.style === 'danger') ? 'danger' : undefined} {...(o === allow ? keyProps('Meta+Enter Control+Enter') : o === decline ? keyProps('Escape') : {})} {...(dropsNote ? { title: t('Send or clear your note first', planning ? '작성한 수정 내용을 먼저 보내거나 지우세요' : '작성한 거절 메모를 먼저 보내거나 지우세요') } : {})}
          className={STYLES[o.rank] + (o.rank === 'cancel' ? '' : ' ' + skin.btn)} disabled={locked || (withAnswers && !complete) || dropsNote} onClick={e => { if (!e.defaultPrevented && e.detail < 2) void decide(o.id, withAnswers); /* a double click may land on the next approval */ }}>
          {choiceLabel(o)}{o === allow && hint(sendKeyLabel('mod_enter'))}{o === decline && hint('Esc')}
        </button>;
      })}
      {noting && decline && <form className="flex w-full min-w-0 items-center gap-2" onSubmit={e => guard.submit(e, () => void decide(decline.id, false))}>
        <input ref={feedbackBox} type="text" autoComplete="off" value={feedback} disabled={locked} onChange={e => setFeedback(e.target.value)} aria-label={planning ? t('What to change in the plan', '플랜에서 수정할 내용') : t('Note for declining (optional)', '거절 메모(선택)')} placeholder={planning ? t('Tell Claude what to change...', '수정할 내용을 입력하세요...') : t('If declining, tell Claude what to do instead (optional)', '거절할 경우 Claude에게 전할 내용(선택)')} className={`min-w-0 flex-1 placeholder:text-[var(--ink-muted)] ${INPUT_CLS}`}/>
        <button type="submit" data-tone="danger" {...keyProps('Escape')} disabled={locked} className={`${STYLES.decline} shrink-0 ${skin.btn}`}>{choiceLabel(decline)}{hint('Esc')}</button>
      </form>}
    </footer>
  </section>;
}
