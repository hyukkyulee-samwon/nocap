import { useEffect, useMemo, useRef, useState } from 'react';
import type { ApprovalRequest, ApprovalResolution, ProviderKind } from '../../types';
import { LazyMarkdownContent } from '../LazyMarkdownContent';
import { UnifiedDiff } from './DiffDrawer';
import { ProviderMark } from './ProviderControlsBar';

type Rank = 'allow' | 'allow_session' | 'decline' | 'cancel' | 'other';
const RANKS: Record<string, Rank> = { allow: 'allow', accept: 'allow', answer: 'allow', allow_session: 'allow_session', accept_session: 'allow_session', decline: 'decline', deny: 'decline', cancel: 'cancel' };
const ORDER: Rank[] = ['allow', 'allow_session', 'other', 'decline', 'cancel'];
const SKINS: Record<ProviderKind, { card: string; btn: string; ask: [string, string]; input: [string, string] }> = {
  codex: { card: 'rounded-[22px]', btn: 'rounded-full', ask: ['Codex needs your approval', 'Codex가 승인을 요청합니다'], input: ['Codex needs your input', 'Codex가 응답을 기다립니다'] },
  claude: { card: 'rounded-2xl', btn: 'rounded-lg', ask: ['Claude needs your permission', 'Claude가 권한을 요청합니다'], input: ['Claude has a question', 'Claude가 질문합니다'] },
  antigravity: { card: 'rounded-[18px]', btn: 'rounded-full', ask: ['Antigravity needs your approval', 'Antigravity가 승인을 요청합니다'], input: ['Antigravity needs your input', 'Antigravity가 응답을 기다립니다'] },
};
const BASE = 'inline-flex items-center gap-1.5 px-3.5 py-1.5 font-medium transition-colors disabled:opacity-45 ';
const QUIET = BASE + 'border border-[var(--border-strong)] bg-[var(--chat-raised)] text-[var(--ink)] enabled:hover:bg-[var(--surface-hover)]';
const STYLES: Record<Rank, string> = {
  allow: BASE + 'bg-[var(--btn-primary-bg)] font-semibold text-[var(--btn-primary-ink)] enabled:hover:bg-[var(--btn-primary-hover)]',
  allow_session: QUIET, other: QUIET,
  decline: BASE + 'border border-[var(--danger-border)] text-[var(--danger-ink)] enabled:hover:bg-[var(--danger-bg)]',
  cancel: 'ml-auto rounded-lg px-2 py-1.5 text-[11.5px] text-[var(--ink-muted)] underline-offset-2 hover:text-[var(--ink)] hover:underline disabled:opacity-45',
};
const KEY_CLS = 'rounded border border-current/25 px-1 font-mono text-[10px] font-normal';
const INPUT_CLS = 'rounded-lg border border-[var(--border-strong)] bg-[var(--chat-raised)] px-2.5 py-1.5 text-[var(--ink)]';
const OPT_CLS = 'inline-flex cursor-pointer items-center gap-1.5 border border-[var(--border-strong)] bg-[var(--chat-raised)] px-2.5 py-1.5 has-[:checked]:border-[var(--chat-accent)] has-[:checked]:bg-[var(--chat-accent-soft)] has-[:checked]:font-medium has-[:disabled]:cursor-default ';
const MODAL_SEL = '[role="dialog"], [aria-modal="true"], dialog[open]';
const shown = (sel: string) => Array.from(document.querySelectorAll(sel)).some(el => el.getClientRects().length > 0);

export default function ApprovalCard({ approval, ko, resolve, disabled, hotkeys }: {
  approval: ApprovalRequest; ko: boolean; disabled?: boolean; hotkeys?: boolean; resolve: (resolution: ApprovalResolution) => Promise<void>;
}) {
  const t = (en: string, k: string) => (ko ? k : en);
  const [answers, setAnswers] = useState<Record<string, string[]>>({}), [feedback, setFeedback] = useState(''), [op, setOp] = useState({ busy: false, resolved: false, error: '' });
  const questions = approval.questions ?? [], asking = questions.length > 0, planning = approval.provider === 'claude' && approval.tool_name === 'ExitPlanMode';
  const labels: Record<Rank, string> = { allow: planning ? t('Approve & code', '플랜대로 진행') : asking ? t('Answer', '응답') : t('Allow', '허용'), allow_session: t('Allow for session', '이 세션에서 허용'), decline: planning ? t('No, keep planning', '아니요, 플랜 수정') : t('Decline', '거절'), cancel: t('Stop turn', '턴 중단'), other: '' };
  const choices = useMemo(() => {
    const raw = approval.options.length ? approval.options.map(o => ({ id: o.id, label: o.label })) : (asking ? ['accept', 'cancel'] : ['accept', 'accept_session', 'decline', 'cancel']).map(id => ({ id, label: id }));
    return raw.map(o => ({ ...o, rank: RANKS[o.id] ?? 'other' })).filter(o => !approval.suppress_always_allow_rule || (o.rank !== 'allow_session' && !/always/i.test(o.id))).sort((a, b) => ORDER.indexOf(a.rank) - ORDER.indexOf(b.rank));
  }, [approval.options, approval.suppress_always_allow_rule, asking]);
  const complete = questions.every(q => answers[q.id]?.some(v => v.trim())), locked = disabled || op.busy || op.resolved;
  const answering = (rank: Rank) => asking && rank !== 'decline' && rank !== 'cancel', allow = choices.find(o => o.rank === 'allow'), decline = choices.find(o => o.rank === 'decline');
  async function decide(decision: string, withAnswers: boolean) {
    if (locked || (withAnswers && !complete)) return;
    const note = planning && decision === decline?.id ? feedback.trim() : '';
    setOp(s => ({ ...s, busy: true, error: '' }));
    try {
      await resolve({ decision, revision: approval.revision, ...(withAnswers && { answers: Object.fromEntries(questions.map(q => [q.id, (answers[q.id] ?? []).filter(v => v.trim())])) }), ...(note && { answers: { feedback: [note] }, updated_input: { feedback: note } }) });
      setOp({ busy: false, resolved: true, error: '' });
    } catch (e) { setOp(s => ({ ...s, busy: false, error: e instanceof Error ? e.message : String(e) })); }
  }
  const heading = approval.command ? '$ ' + approval.command : approval.tool_name !== approval.title ? approval.tool_name : undefined;
  const input = asking ? undefined : approval.tool_input, formattedInput = useMemo(() => (input != null ? JSON.stringify(input, null, 2) : null), [input]);
  const proposed = input && typeof input === 'object' && !Array.isArray(input) ? input.plan : undefined;
  const plan = typeof proposed === 'string' && proposed.trim() ? proposed : approval.description;
  const card = useRef<HTMLElement>(null), feedbackBox = useRef<HTMLInputElement>(null), latest = useRef({ decide, allow, decline, answering });
  latest.current = { decide, allow, decline, answering };
  useEffect(() => {
    if (!hotkeys) return;
    const usable = (e: KeyboardEvent) => !e.repeat && !e.defaultPrevented && !e.isComposing && e.keyCode !== 229 && !(e.target instanceof Element && e.target.closest('input, textarea, select, [contenteditable]') && !card.current?.contains(e.target)) && !document.querySelector(MODAL_SEL) && !shown('[role="listbox"]');
    const onEnter = (e: KeyboardEvent) => { const { decide: run, allow: ok, decline: no, answering: ans } = latest.current; if (e.key !== 'Enter' || !(e.metaKey || e.ctrlKey) || !ok || !usable(e)) return; e.preventDefault(); e.stopPropagation(); void (no && e.target === feedbackBox.current ? run(no.id, false) : run(ok.id, ans(ok.rank))); };
    const onEscape = (e: KeyboardEvent) => { const { decide: run, decline: no } = latest.current; if (e.key !== 'Escape' || !no || !usable(e)) return; e.preventDefault(); void run(no.id, false); };
    window.addEventListener('keydown', onEnter, true); window.addEventListener('keydown', onEscape);
    return () => { window.removeEventListener('keydown', onEnter, true); window.removeEventListener('keydown', onEscape); };
  }, [hotkeys]);
  const toggle = (id: string, value: string, many: boolean) => setAnswers(prev => { const cur = prev[id] ?? []; return { ...prev, [id]: !many ? [value] : cur.includes(value) ? cur.filter(v => v !== value) : [...cur, value] }; });
  const skin = SKINS[approval.provider];
  return <section ref={card} aria-label={t('Approval needed', '승인 필요')} style={{ boxShadow: 'var(--chat-composer-shadow)' }} className={`flex max-h-[min(52vh,30rem)] flex-col overflow-hidden border border-[var(--chat-composer-border)] bg-[var(--chat-composer-bg)] text-[12.5px] text-[var(--ink)] ${skin.card}`}>
    <div className="min-h-0 space-y-3 overflow-y-auto p-4 pb-3">
      <header className="space-y-1.5">
        <p className="flex items-center gap-2 text-[12px] font-semibold text-[var(--chat-accent-ink)]"><ProviderMark provider={approval.provider} size={16}/>{planning ? t('Claude’s plan', 'Claude의 플랜') : (asking ? skin.input : skin.ask)[ko ? 1 : 0]}</p>
        <h3 className={`text-[15px] font-semibold ${approval.provider === 'claude' ? 'font-serif' : ''}`}>{planning ? t('Ready to code?', '코드 작성을 시작할까요?') : approval.title}</h3>
      </header>
      {planning ? plan && <div className="chat-prose rounded-lg border border-[var(--chat-card-border)] bg-[var(--chat-card-bg)] px-3.5 py-2.5 text-[13px]"><LazyMarkdownContent compact text={plan} ko={ko}/></div> : <>
        {approval.description && <p className="whitespace-pre-wrap text-[var(--ink-secondary)]">{approval.description}</p>}
        {approval.cwd && <p className="break-all font-mono text-[11.5px] text-[var(--ink-muted)]">{approval.cwd}</p>}
        {(heading || formattedInput != null) && <div className="overflow-hidden rounded-lg border border-[var(--chat-term-border)] bg-[var(--chat-term-bg)] font-mono text-[11.5px] text-[var(--chat-term-ink)]">
          {heading && <p className="whitespace-pre-wrap break-all border-b border-[var(--chat-term-border)] px-3 py-2 last:border-b-0">{heading}</p>}
          {formattedInput != null && <pre className="max-h-64 overflow-auto p-3">{formattedInput}</pre>}
        </div>}
      </>}
      {approval.diff && <UnifiedDiff diff={approval.diff}/>}
      {questions.map(q => {
        const many = !!q.multi_select, picked = answers[q.id] ?? [];
        return <fieldset key={q.id} disabled={locked} className="space-y-1.5">
          {q.header && <legend className="font-semibold">{q.header}</legend>}
          <p>{q.question}{many && <span className="ml-1.5 text-[var(--ink-muted)]">{t('(choose any)', '(여러 개 선택 가능)')}</span>}</p>
          {q.options.length ? <div className="flex flex-wrap gap-1.5">{q.options.map(o => <label key={o.label} title={o.description} className={OPT_CLS + (approval.provider === 'claude' ? 'rounded-lg' : 'rounded-xl')}>
            <input type={many ? 'checkbox' : 'radio'} name={`${approval.approval_id}:${q.id}`} className="accent-[var(--chat-accent)]" checked={picked.includes(o.label)} onChange={() => toggle(q.id, o.label, many)}/>
            <span>{o.label}{o.description && <small className="block max-w-64 text-[11px] font-normal text-[var(--ink-muted)]">{o.description}</small>}</span>
          </label>)}</div> : <input type={q.is_secret ? 'password' : 'text'} autoComplete="off" aria-label={q.question} value={picked[0] ?? ''} onChange={e => setAnswers(p => ({ ...p, [q.id]: [e.target.value] }))} className={`block w-full ${INPUT_CLS}`}/>}
        </fieldset>;
      })}
      {op.error && <p role="alert" className="text-[var(--danger-ink)]">{op.error}</p>}
    </div>
    <footer className="flex shrink-0 flex-wrap items-center gap-2 border-t border-[var(--border)] px-4 py-2.5">
      {choices.map(o => {
        if (planning && o === decline) return null;
        const withAnswers = answering(o.rank);
        return <button key={o.id} type="button" className={STYLES[o.rank] + (o.rank === 'cancel' ? '' : ' ' + skin.btn)} disabled={locked || (withAnswers && !complete)} onClick={() => void decide(o.id, withAnswers)}>
          {labels[o.rank] || o.label}{hotkeys && o === allow && <kbd className={KEY_CLS}>⌘↵</kbd>}{hotkeys && o === decline && <kbd className={KEY_CLS}>Esc</kbd>}
        </button>;
      })}
      {planning && decline && <form className="flex w-full min-w-0 items-center gap-2" onSubmit={e => { e.preventDefault(); void decide(decline.id, false); }}>
        <input ref={feedbackBox} type="text" autoComplete="off" value={feedback} disabled={locked} onChange={e => setFeedback(e.target.value)} aria-label={t('What to change in the plan', '플랜에서 수정할 내용')} placeholder={t('Tell Claude what to change...', '수정할 내용을 입력하세요...')} className={`min-w-0 flex-1 placeholder:text-[var(--ink-muted)] ${INPUT_CLS}`}/>
        <button type="submit" disabled={locked} className={`${STYLES.decline} shrink-0 ${skin.btn}`}>{labels.decline}{hotkeys && <kbd className={KEY_CLS}>Esc</kbd>}</button>
      </form>}
    </footer>
  </section>;
}
