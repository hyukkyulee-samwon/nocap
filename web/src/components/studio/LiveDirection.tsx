import { memo, useEffect, useId, useMemo, useRef, useState } from 'react';
import { Brain, ChevronDown, CircleStop, MessageSquareText, type LucideIcon } from 'lucide-react';
import type { ChatItem, PlanStep, ProviderKind } from '../../types';
import { useNow } from '../../utils';
import { awaitsResult, briefOf, cliSwitch, closingSentence, doingLabel, durationLabel, isActivePhase, isFocus, isLocal, isPrompt, isSubagentCall, PlanCard, pulse, rec, statusOf, stepKinds, toolSummary } from './ChatItemRenderer';
import { phaseOf } from './itemPhase';

const L = (ko: boolean, en: string, kr: string) => (ko ? kr : en);

interface LiveTurn {
  items: ChatItem[]; provider: ProviderKind; activeTurnId?: string; plan?: PlanStep[]; stopping?: boolean;
  /** One line from the server about a session that runs outside nocap. */
  activity?: string;
  /** A message was sent into the turn that is not among its items yet: Codex adds it when it reads it. */
  unread?: boolean;
  /** Nothing was added to the newest reply for a while. */
  still?: boolean;
  ko: boolean;
}
export interface Direction {
  /** Where the agent is heading: its own words, or the plan step it is on. */
  goal?: string;
  state: 'stopping' | 'step' | 'writing' | 'thinking';
  icon: LucideIcon;
  /** What it does right now, and on what. `code` is a raw command or argument. */
  now: string; about?: string; code?: string;
  /** The running step and when it began. */
  step?: { id: string; since: number };
  /** When the user's message started the turn. */
  since?: number;
  plan?: { steps: PlanStep[]; done: number; current?: string };
}

const isReply = (it: ChatItem) => it.kind === 'message' && it.role === 'assistant';
/** Not what a subagent does, nor what nocap answers by itself. */
const isMain = (it: ChatItem) => !it.parent_tool_use_id && !rec(it.metadata)?.agent_id && !isLocal(it);
const isStep = (it: ChatItem) => stepKinds.has(it.kind) && it.kind !== 'reasoning';
const time = (it?: ChatItem) => (it && Date.parse(it.timestamp)) || 0;
const lastIndex = (items: ChatItem[], test: (it: ChatItem) => boolean) => { let i = items.length - 1; while (i >= 0 && !test(items[i])) i--; return i; };
const last = (items: ChatItem[], test: (it: ChatItem) => boolean): ChatItem | undefined => items[lastIndex(items, test)];

/** The main agent's items of the running turn. While the turn's id is unknown it is what follows the user's last message. */
function runningTurn(items: ChatItem[], activeTurnId?: string): { turn: ChatItem[]; since?: number } {
  const first = activeTurnId ? items.findIndex(it => it.turn_id === activeTurnId) : lastIndex(items, it => isPrompt(it) && isMain(it));
  if (first < 0) return { turn: [] };
  const turn = items.slice(first).filter(it => isMain(it) && (!activeTurnId || !it.turn_id || it.turn_id === activeTurnId));
  // A long chat arrives without its oldest items. When that cuts this turn, nobody knows when it began.
  const start = turn.find(isPrompt) ?? (first > 0 ? turn[0] : undefined);
  return { turn: turn.slice(lastIndex(turn, it => !!cliSwitch(it)) + 1), since: time(start) || undefined };
}

/** Claude gets a message sent during the turn together with the next results of its tools. What it was busy with until then still lands below the message: where its answer to it begins, and whether it has the message by now. */
function claudeHeard(turn: ChatItem[], asked: number): [from: number, got: boolean] {
  const response = (it?: ChatItem) => rec(rec(it?.metadata)?.message)?.id, above = response(last(turn.slice(0, asked), it => !!response(it)));
  const busy = response(turn.find((it, i) => (i > asked || response(it) === above) && !!rec(it.metadata)?.tool_result && time(it) >= time(turn[asked])));
  const heard = busy ? turn.findIndex((it, i) => i > asked && !!response(it) && response(it) !== busy) : -1;
  const own = busy ? turn.filter(it => response(it) === busy) : [];
  return heard < 0 ? [turn.length, own.some(it => rec(it.metadata)?.response_ended === true) && !own.some(awaitsResult)] : [heard, true];
}

/** What the running turn is about, read only from what the CLI reports by itself. */
export function liveDirection({ items, provider, activeTurnId, plan = [], stopping, activity, unread, still, ko }: LiveTurn): Direction {
  const { turn, since } = runningTurn(items, activeTurnId), asked = lastIndex(turn, isPrompt), steered = turn.slice(0, Math.max(0, asked)).some(it => !isPrompt(it)), claude = provider === 'claude';
  const [from, got] = steered && claude ? claudeHeard(turn, asked) : [asked + 1, true], after = turn.slice(from), waits = unread || !got;
  // Claude's items have no status while they are written, which only the newest can be. In restored chats finished ones lack it too.
  const newest = last(turn, it => !isPrompt(it)), isOpen = (it: ChatItem) => (it.status ? isActivePhase(phaseOf(statusOf(it))) : it === newest);
  // A message sent during the turn cuts Antigravity's step off. The others finish theirs, which stands above the message.
  const steps = (provider === 'antigravity' ? after : turn).filter(isStep), open = steps.filter(isOpen);
  // The words that changed last are the current ones. Older ones can stay open for good: a message sent during a Codex reply cuts it off.
  const latest = (claude ? turn : after).filter(it => isReply(it) || it.kind === 'reasoning').reduce<ChatItem | undefined>((a, b) => (time(a) > time(b) ? a : b), undefined);
  // Antigravity leaves a reply open until its next tool call, also while it waits for a command, and on API credits it stays open until the turn ends.
  const unfinished = !!latest && isOpen(latest) && turn.indexOf(latest) > lastIndex(turn, isStep), current = unfinished && !(still && isReply(latest)) ? latest : undefined;
  const writing = current && isReply(current) ? current : undefined;

  const phases = plan.map(s => phaseOf(s.status)), at = phases.includes('active') ? phases.indexOf('active') : phases.indexOf('pending');
  const planned = plan.length ? { steps: plan, done: phases.filter(p => p === 'done').length, current: plan[at]?.step.trim() || undefined } : undefined;

  // What is still being said is on its way to the next step: its words count when they are complete. A final answer speaks to the user, even when the agent goes on after it.
  const words = (it: ChatItem, room = 0) => closingSentence(it.text, unfinished && it === latest, room);
  const said = (test: (it: ChatItem) => boolean) => last(after, it => it !== current && rec(it.metadata)?.phase !== 'final_answer' && test(it) && !!words(it));
  const focus = last(after, it => isFocus(it) && !!it.text.trim()), spoken = focus && time(focus) >= time(said(isReply)) ? undefined : said(it => isReply(it) || it.kind === 'reasoning');
  // Once a long reply is on its way, what was said before it no longer tells where this goes.
  const answering = !!writing && (rec(writing.metadata)?.phase === 'final_answer' || writing.text.length > 600);
  // A plan from before the user's message may be just what they corrected.
  const target = steered && time(last(turn, it => it.kind === 'plan')) < time(turn[asked]) ? undefined : planned?.current;
  const goal = waits ? L(ko, 'Your message counts once the current step is done', '지금 단계가 끝나면 보낸 메시지를 반영합니다')
    : answering ? target : (spoken ? words(spoken, 120) : focus?.text.trim().split('\n', 1)[0]) ?? target ?? (steered ? L(ko, 'Working on your message', '보낸 메시지를 반영하는 중') : undefined);

  const base = { goal, plan: planned, since };
  if (stopping) return { ...base, state: 'stopping', icon: CircleStop, now: L(ko, 'Stopping', '중단하는 중') };
  const summary = (it: ChatItem) => toolSummary(it, provider, ko, true);
  const own = last(open, it => !isSubagentCall(it)), step = own ?? open.at(-1);
  if (step) {
    const s = summary(step), doing = doingLabel(s.icon, ko), began = Number(rec(step.metadata)?.startedAtMs) || time(step), agents = own ? [] : open.map(summary);
    const about = own ? s.say : agents.map(a => a.say ?? briefOf(a.detail)).filter(Boolean).join(' · ') || undefined;
    const more = own && open.length > 1 ? L(ko, `+${open.length - 1} more`, `외 ${open.length - 1}개`) : undefined;
    // A tool nobody here knows is shown by its name, and an edit by its file, which can be its title.
    const code = about ? undefined : [doingLabel(s.icon, false) === 'Using tool' && s.name !== doing && s.name, briefOf(s.detail ?? (step.kind === 'file_change' ? step.title : undefined))].filter(Boolean).join(' ') || undefined;
    return { ...base, state: 'step', icon: s.icon, now: agents.length > 1 ? L(ko, `${agents.length} agents working`, `에이전트 ${agents.length}개 작업 중`) : doing,
      about: [about, more].filter(Boolean).join(' · ') || undefined, code, step: began ? { id: step.id, since: began } : undefined };
  }
  if (writing) return { ...base, state: 'writing', icon: MessageSquareText, now: L(ko, 'Writing', '답변 쓰는 중') };
  const thought = current && closingSentence(current.text, true), ended = steps.at(-1), s = ended && summary(ended), did = s && (s.say ?? [!s.runsCommand && s.name, briefOf(s.detail)].filter(Boolean).join(' '));
  return { ...base, state: 'thinking', icon: Brain, now: L(ko, 'Thinking', '생각하는 중'), about: thought ?? (did ? L(ko, `just did: ${did}`, `방금 한 일: ${did}`) : activity) };
}

/** The only part that is drawn again every second. */
function Elapsed({ since, ko, from = 0, className }: { since: number; ko: boolean; from?: number; className: string }) {
  const sec = Math.max(0, Math.floor((useNow(1000) - since) / 1000));
  return sec < from ? null : <span aria-hidden="true" className={className}>{durationLabel(sec, ko)}</span>;
}

export const newestReply = (items: ChatItem[]) => last(items, it => isReply(it) && isMain(it));
/** Longer than the pauses inside a reply: Antigravity's come in pieces, up to three seconds apart. */
const STILL_MS = 6000;
/** True once nothing was added to the main agent's newest reply for a while. */
function useStill(items: ChatItem[]) {
  const reply = newestReply(items), key = reply ? `${reply.id} ${reply.text.length}` : '', [quiet, setQuiet] = useState(() => (Date.now() - time(reply) > STILL_MS ? key : ''));
  useEffect(() => { const timer = window.setTimeout(() => setQuiet(key), STILL_MS); return () => window.clearTimeout(timer); }, [key]);
  return quiet === key;
}

/** Since when the running step runs. Output moves the time of a running command, so the first one seen counts. While an approval waits, since `waiting`, the clock stands still. */
export function stepClock(clock: { step?: Direction['step']; held?: number }, step: Direction['step'], waiting: string | undefined, now: number) {
  if (waiting !== undefined) { clock.held ??= Date.parse(waiting) || now; return undefined; }
  if (step && clock.held !== undefined) {
    clock.step = { id: step.id, since: Math.min(now, (step.id === clock.step?.id ? clock.step : step).since + now - clock.held) };
    clock.held = undefined;
  } else if (step?.id !== clock.step?.id) clock.step = step;
  return clock.step;
}

/** Pinned above the composer while a turn runs: where the agent is heading and what it does now, so that the user can step in early. While it waits for the user, the approval card says so and needs the room. */
export const LiveDirection = memo(function LiveDirection({ items, provider, activeTurnId, plan, stopping, activity, unread, waiting, ko, privacy, width }: Omit<LiveTurn, 'still'> & { /** When the approval was asked for that the turn waits for. */ waiting?: string; privacy?: boolean; width: string }) {
  const still = useStill(items);
  const d = useMemo(() => liveDirection({ items, provider, activeTurnId, plan, stopping, activity, unread, still, ko }), [items, provider, activeTurnId, plan, stopping, activity, unread, still, ko]);
  const [open, setOpen] = useState(false), panel = useId(), clocked = useRef({}), step = stepClock(clocked.current, d.step, waiting, Date.now());
  if (waiting !== undefined) return null;
  const goal = privacy ? undefined : d.goal, planned = privacy ? undefined : d.plan, Icon = d.icon;
  const dot = <span aria-hidden="true" className="grid h-5 w-3.5 shrink-0 place-items-center"><span className={`size-2 rounded-full ${pulse} bg-[var(--chat-accent)]`}/></span>;
  const clock = d.since !== undefined && <Elapsed since={d.since} ko={ko} className="shrink-0 font-mono text-[11px] leading-5 tabular-nums text-[var(--ink-muted)]"/>;
  // In a low window it gives way to the message box and its Stop button, the plan's list first.
  return <section aria-label={L(ko, 'What the agent is doing', '진행 상황')} className="@container flex min-h-0 flex-col overflow-hidden"><div className="flex min-h-0 flex-col px-2 pt-2 @[461px]:px-4">
    <div className={'mx-auto flex min-h-0 w-full flex-col rounded-lg border border-[var(--chat-card-border)] bg-[var(--chat-card-bg)] px-3 py-2 ' + width}>
      {open && planned && <div id={panel} className="mb-2 max-h-[30vh] min-h-0 overflow-y-auto overscroll-contain"><PlanCard steps={planned.steps} ko={ko}/></div>}
      {goal && <div className="mb-0.5 flex min-w-0 shrink-0 items-start gap-2">
        {dot}<p role="status" title={goal} className="line-clamp-2 min-w-0 flex-1 break-keep wrap-break-word text-[13px] font-medium leading-5 text-[var(--ink)]">{goal}</p>{clock}
      </div>}
      <div className="flex min-w-0 shrink-0 items-center gap-2 text-[12px] leading-5 text-[var(--ink-secondary)]">
        {goal ? <Icon size={13} aria-hidden="true" className="w-3.5 shrink-0 text-[var(--ink-muted)]"/> : dot}
        <span className={'shrink-0 ' + (goal ? '' : 'font-medium text-[var(--ink)]')}>{d.now}</span>
        {!privacy && d.code && <code title={d.code} className="min-w-0 truncate rounded bg-[var(--surface-subtle)] px-1 font-mono text-[11px]">{d.code}</code>}
        {!privacy && d.about && <span title={d.about} className="min-w-0 truncate">{d.about}</span>}
        {step && <Elapsed key={step.id} since={step.since} ko={ko} from={10} className="shrink-0 font-mono text-[11px] tabular-nums text-[var(--ink-muted)]"/>}
        <span className="flex-1"/>
        {planned && <button type="button" aria-expanded={open} aria-controls={open ? panel : undefined} title={planned.current} onClick={() => setOpen(v => !v)}
          className="-mr-1 inline-flex max-w-[45%] shrink-0 cursor-pointer items-center gap-1 rounded-md px-1 text-[11.5px] font-medium transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]">
          <span className="shrink-0">{L(ko, 'Plan', '계획')} <span className="font-mono-num">{planned.done}/{planned.steps.length}</span></span>
          {planned.current && planned.current !== goal && <span className="hidden min-w-0 truncate font-normal @[560px]:inline">· {planned.current}</span>}
          <ChevronDown size={12} aria-hidden="true" className={'shrink-0 opacity-60 transition-transform motion-reduce:transition-none ' + (open ? '' : 'rotate-180')}/>
        </button>}
        {!goal && clock}
      </div>
    </div>
  </div></section>;
});
