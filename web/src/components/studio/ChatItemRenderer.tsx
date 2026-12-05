import { Children, memo, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import {
  Bot, Brain, Check, ChevronRight, Circle, CircleDot, Copy, FileText, Globe, ListChecks, Pencil, Search, Terminal,
  TriangleAlert, Wrench, type LucideIcon,
} from 'lucide-react';
import type { ChatItem, JsonValue, PlanStep, ProviderKind, SessionMessage } from '../../types';
import { formatShortDate } from '../../utils';
import { LazyMarkdownContent } from '../LazyMarkdownContent';
import { DiffStat, UnifiedDiff } from './DiffDrawer';

// Every provider shares one layout. Colours come from the `data-provider-skin`
// scope the pane sets, so a provider shows only as its micro-accent; the
// provider prop decides wording (how each CLI names a call), never structure.
const card = 'min-w-0 rounded-lg border border-[var(--chat-card-border)] bg-[var(--chat-card-bg)]';
const providerNames: Record<ProviderKind, string> = { codex: 'Codex', claude: 'Claude', antigravity: 'Antigravity' };

export function PlanCard({ steps, text, ko }: { steps: PlanStep[]; text?: string; ko: boolean }) {
  return <section className={card + ' space-y-2 px-3.5 py-3 text-[13px]'}>
    <h3 className="text-[11px] font-medium uppercase tracking-wide text-[var(--ink-muted)]">{ko ? '계획' : 'Plan'}</h3>
    {text && <p className="whitespace-pre-wrap">{text}</p>}
    <ol className="space-y-1.5">{steps.map((s, i) => {
      const done = s.status === 'completed';
      const active = ['inProgress', 'in_progress', 'running'].includes(s.status);
      const Icon = done ? Check : active ? CircleDot : Circle;
      return <li key={i} className="flex items-start gap-2">
        <Icon aria-label={s.status} size={14} className={'mt-0.5 shrink-0 ' + (done ? 'text-[var(--ok-ink)]' : active ? 'text-[var(--chat-accent-ink)]' : 'text-[var(--ink-muted)]')}/>
        <span className={done ? 'text-[var(--ink-muted)] line-through' : ''}>{s.step}</span>
      </li>;
    })}</ol>
  </section>;
}

const userBubble = 'max-w-[80%] rounded-2xl border border-[var(--chat-user-border)] bg-[var(--chat-user-bg)] px-3.5 py-2 text-[var(--chat-user-ink)]';
const prose = 'chat-prose text-[15px] leading-[1.72]';

function CopyButton({ text, ko }: { text: string; ko: boolean }) {
  const [copied, setCopied] = useState(false);
  const Icon = copied ? Check : Copy;
  return <button type="button" className="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]"
    onClick={() => {
      navigator.clipboard.writeText(text).then(() => {
        setCopied(true);
        window.setTimeout(() => setCopied(false), 1500);
      }).catch(() => {});
    }}>
    <Icon size={12} aria-hidden="true"/>{copied ? (ko ? '복사됨' : 'Copied') : (ko ? '복사' : 'Copy')}
  </button>;
}

// Everything the assistant says or does sits in one full-width column. Each
// reply opens with a quiet header: the provider's accent dot, which pulses
// while that reply streams, and its name.
function AssistantRow({ provider, lead, streaming, className = '', children }: {
  provider: ProviderKind; lead?: boolean; streaming?: boolean; className?: string; children: ReactNode;
}) {
  return <div className={'min-w-0 ' + className}>
    {lead && <header className="mb-1.5 flex items-center gap-2 text-[11.5px] font-medium text-[var(--ink-secondary)]">
      <span aria-hidden="true" className={'size-1.5 shrink-0 rounded-full bg-[var(--chat-accent)] ' + (streaming ? 'animate-pulse motion-reduce:animate-none' : '')}/>
      {providerNames[provider]}
    </header>}
    {children}
  </div>;
}

// One message, identical whether it comes from the archive or a live thread:
// user prompts are plain text, assistant replies are Markdown, and both carry
// a timestamp and a copy action.
export const ChatMessage = memo(function ChatMessage({ role, text, provider, timestamp, ko, redacted, lead = true, streaming, bare }: {
  role: ChatItem['role']; text: string; provider: ProviderKind; timestamp?: string | null; ko: boolean; redacted?: boolean;
  /** Whether this opens the assistant's reply, and so carries the mark. */
  lead?: boolean; streaming?: boolean;
  /** Inside a tool group, which already supplies the column. */
  bare?: boolean;
}) {
  const [full, setFull] = useState(false);
  const user = role === 'user';
  const limit = user ? 4000 : 16000;
  const clipped = !full && text.length > limit;
  const shown = clipped ? text.slice(0, limit) + (user ? '\n…' : '\n\n…') : text;
  const time = timestamp ? formatShortDate(timestamp, ko ? 'ko' : 'en') : '';
  const quiet = 'opacity-0 transition group-hover:opacity-100 group-focus-within:opacity-100';
  const expand = clipped && !redacted && <button type="button" onClick={() => setFull(true)}
    className="rounded-md px-1.5 py-0.5 text-[11px] font-medium text-[var(--ink-secondary)] underline-offset-2 hover:underline">
    {ko ? `전체 보기 (${text.length.toLocaleString()}자)` : `Show all (${text.length.toLocaleString()} chars)`}
  </button>;
  const footer = <footer className="flex min-h-4 items-center gap-1 text-[11px] text-[var(--ink-muted)]">
    {expand}
    {time && <span className={'font-mono-num px-1 ' + quiet}>{time}</span>}
    {!redacted && <span className={quiet}><CopyButton text={text} ko={ko}/></span>}
  </footer>;
  if (user) {
    return <article className="group flex flex-col items-end gap-1">
      <div className={userBubble + ' min-w-0 whitespace-pre-wrap break-words text-[14.5px] leading-[1.6]'}>
        {redacted ? (ko ? '[프라이버시 모드에서 프롬프트를 숨겼습니다]' : '[Prompt hidden in privacy mode]') : shown}
      </div>
      {footer}
    </article>;
  }
  const reply = <article className="group min-w-0 space-y-1">
    {role !== 'assistant' && <p className="text-[11px] font-medium uppercase tracking-wide text-[var(--ink-muted)]">{role}</p>}
    <div className={prose}>
      {redacted ? <p className="text-[var(--ink-secondary)]">
        {ko ? '[프라이버시 모드에서 응답을 숨겼습니다]' : '[Response hidden in privacy mode]'}
      </p> : <LazyMarkdownContent text={shown}/>}
    </div>
    {footer}
  </article>;
  // A further part of the same reply sits closer to it than a new turn would.
  return bare ? reply : <AssistantRow provider={provider} lead={lead} streaming={streaming} className={lead ? '' : '-mt-1.5'}>{reply}</AssistantRow>;
});

// A run of archived messages; the mark opens each reply, not each paragraph of it.
export const Transcript = memo(function Transcript({ messages, provider, ko, redacted, streaming }: {
  messages: SessionMessage[]; provider: ProviderKind; ko: boolean; redacted?: boolean; streaming?: boolean;
}) {
  return <>{messages.map((m, i) => <ChatMessage key={i} role={m.role} text={m.text} timestamp={m.timestamp} provider={provider} ko={ko}
    redacted={redacted} lead={i === 0 || messages[i - 1].role === 'user'}
    streaming={streaming && i === messages.length - 1 && m.role === 'assistant'}/>)}</>;
});

export interface HistoryBoundary {
  firstNewTurn?: string;
  initialPrompt?: string;
  capturedAt?: string;
}

// An archive may be a trailing window, and a snapshot may replay only part
// of it. Match ordered messages, keeping tools and all subsequent turns intact.
export function reconcileHistory(prior: SessionMessage[], items: ChatItem[], boundary?: HistoryBoundary) {
  if (!prior.length || !items.length) return { prior, items };
  const cutoff = boundary?.capturedAt ? Date.parse(boundary.capturedAt) : Infinity;
  let endOfReplay = boundary?.firstNewTurn ? items.findIndex(item => item.turn_id === boundary.firstNewTurn) : -1;
  // A fast initial turn can finish before create returns its summary. Its user
  // message still marks the end of replay, even when the prompt was used before.
  if (endOfReplay < 0 && boundary?.initialPrompt) {
    for (let i = items.length - 1; i >= 0; i--) {
      const item = items[i];
      if (item.kind === 'message' && item.role === 'user' && item.text.trim() === boundary.initialPrompt && Date.parse(item.timestamp) <= cutoff) {
        endOfReplay = i;
        break;
      }
    }
  }
  const matched = new Map<number, string>();
  let end = prior.length;
  for (let i = (endOfReplay < 0 ? items.length : endOfReplay) - 1; i >= 0 && end; i--) {
    const item = items[i];
    if (item.kind !== 'message' || (endOfReplay < 0 && Date.parse(item.timestamp) > cutoff)) continue;
    const text = item.text.trim();
    for (let j = end - 1; j >= 0; j--) {
      if (prior[j].role !== item.role || prior[j].text.trim() !== text) continue;
      matched.set(j, item.id);
      end = j;
      break;
    }
  }
  // Leave a hydrated suffix in its native timeline. If replay has a gap,
  // show the intact archive through that gap and omit its duplicate bubbles.
  let count = prior.length;
  while (matched.has(count - 1)) count--;
  const duplicates = new Set(Array.from(matched).filter(([index]) => index < count).map(([, id]) => id));
  return {
    prior: count === prior.length ? prior : prior.slice(0, count),
    items: duplicates.size ? items.filter(item => !duplicates.has(item.id)) : items,
  };
}

export const PriorConversation = memo(function PriorConversation({ messages, provider, ko }: {
  messages: SessionMessage[]; provider: ProviderKind; ko: boolean;
}) {
  if (!messages.length) return null;
  return <div className="space-y-5">
    <Transcript messages={messages} provider={provider} ko={ko}/>
    <div role="separator" className="flex items-center gap-3 text-[10.5px] font-medium text-[var(--ink-muted)]">
      <span className="h-px flex-1 bg-[var(--border)]"/>
      {ko ? '여기서부터 라이브 대화' : 'Live conversation continues here'}
      <span className="h-px flex-1 bg-[var(--border)]"/>
    </div>
  </div>;
});

const record = (value: JsonValue | undefined) =>
  value && typeof value === 'object' && !Array.isArray(value) ? value : undefined;
const string = (value: JsonValue | undefined) => typeof value === 'string' && value.trim() ? value : undefined;

// Claude reports an edit as a tool result carrying structured hunks.
function claudePatch(item: ChatItem) {
  const result = record(record(item.metadata)?.tool_use_result);
  const path = string(result?.filePath);
  const hunks = result?.structuredPatch;
  if (!path || !Array.isArray(hunks)) return '';
  const lines = ['--- ' + path, '+++ ' + path];
  for (const value of hunks) {
    const hunk = record(value);
    if (!hunk || !Array.isArray(hunk.lines)) continue;
    lines.push(`@@ -${hunk.oldStart},${hunk.oldLines} +${hunk.newStart},${hunk.newLines} @@`);
    for (const line of hunk.lines) {
      if (typeof line === 'string') lines.push(line);
    }
  }
  return lines.length > 2 ? lines.join('\n') : '';
}

// The unified diff an item contributes to its turn, whichever provider made it.
export function itemDiff(item: ChatItem) {
  if (item.kind === 'file_change' || item.kind === 'diff') return item.diff ?? item.text;
  return item.kind === 'tool_call' ? claudePatch(item) : '';
}

const toolIcons: Record<string, LucideIcon> = {
  Bash: Terminal, BashOutput: Terminal, Read: FileText, Write: Pencil, Edit: Pencil, MultiEdit: Pencil, NotebookEdit: Pencil,
  Grep: Search, Glob: Search, WebSearch: Globe, WebFetch: Globe, TodoWrite: ListChecks, Task: Bot, Agent: Bot,
};
const claudeArguments = ['file_path', 'notebook_path', 'path', 'command', 'pattern', 'query', 'url', 'description', 'skill', 'prompt'];

// How each CLI itself names a tool call: Claude prints `Read(path)`, Codex a
// past-tense verb, Antigravity the step name.
function toolSummary(item: ChatItem, provider: ProviderKind, ko: boolean) {
  const meta = record(item.metadata);
  const subagent = item.kind === 'subagent';
  const generic = item.title || item.tool_name || (subagent ? (ko ? '하위 에이전트' : 'Subagent') : (ko ? '도구 호출' : 'Tool call'));
  const icon = subagent ? Bot : toolIcons[item.tool_name ?? ''] ?? Wrench;
  if (provider === 'claude' && item.tool_name) {
    const input = record(record(meta?.block)?.input);
    const key = claudeArguments.find(name => string(input?.[name]));
    return { icon, name: item.tool_name, detail: key && string(input?.[key]), call: true };
  }
  if (provider === 'codex') {
    const type = string(meta?.type);
    if (type === 'webSearch') return { icon: Globe, name: ko ? '검색함' : 'Searched', detail: string(meta?.query) };
    if (subagent) return { icon, name: ko ? '에이전트 실행함' : 'Ran agent', detail: string(meta?.prompt) ?? item.tool_name };
    const tool = [string(meta?.server), item.tool_name].filter(Boolean).join('.');
    if (tool) return { icon, name: ko ? '호출함' : 'Called', detail: tool };
  }
  if (provider === 'antigravity') {
    const info = record(meta?.tool_info) ?? record(meta?.subagent_info);
    return { icon, name: generic, detail: string(info?.description) ?? string(info?.summary) };
  }
  return { icon, name: generic };
}

type Phase = 'active' | 'done' | 'failed' | 'stopped' | 'other';
function phaseOf(status?: string): Phase | undefined {
  if (!status) return undefined;
  const state = status.toLowerCase().replace(/[\s_-]/g, '');
  if (['inprogress', 'running', 'pending', 'started', 'active'].includes(state)) return 'active';
  if (['completed', 'complete', 'success', 'succeeded', 'done'].includes(state)) return 'done';
  if (['failed', 'error', 'errored'].includes(state)) return 'failed';
  if (['declined', 'denied', 'cancelled', 'canceled', 'interrupted'].includes(state)) return 'stopped';
  return 'other';
}
const phaseLabels: Record<Phase, [string, string]> = {
  active: ['In progress', '진행 중'], done: ['Done', '완료'], failed: ['Failed', '실패'], stopped: ['Stopped', '중단됨'], other: ['', ''],
};

// The outcomes a glyph alone would not make clear are spelled out.
function StatusNote({ status, ko }: { status?: string; ko: boolean }) {
  const phase = phaseOf(status);
  if (phase === 'failed') return <span className="shrink-0 font-[family-name:var(--chat-font)] text-[11.5px] font-medium text-[var(--danger-ink)]">{phaseLabels.failed[ko ? 1 : 0]}</span>;
  if (phase === 'stopped') return <span className="shrink-0 font-[family-name:var(--chat-font)] text-[11.5px] text-[var(--ink-muted)]">{phaseLabels.stopped[ko ? 1 : 0]}</span>;
  if (phase === 'other') return <span className="shrink-0 font-[family-name:var(--chat-font)] text-[11.5px] text-[var(--ink-muted)]">{status}</span>;
  return null;
}

// One step of the assistant's work: a quiet row — status dot, icon, name, the
// argument as a code chip, `+N −M` — that unfolds its body under a hairline rule.
function Step({ ko, icon: Icon, name, detail, call, status, stat, open, onToggle, preview, children }: {
  ko: boolean; icon: LucideIcon; name: string; detail?: string; call?: boolean; status?: string;
  stat?: ReactNode; open: boolean; onToggle: () => void; preview?: ReactNode; children?: ReactNode;
}) {
  const phase = phaseOf(status);
  const state = phase && phase !== 'other' ? phaseLabels[phase][ko ? 1 : 0] : undefined;
  const brief = detail?.trim().split('\n')[0].slice(0, 160);
  const body = Children.count(children) > 0 ? children : null;
  const below = open ? body : preview;
  const dot = phase === 'active' ? 'animate-pulse motion-reduce:animate-none bg-[var(--chat-accent)]' : phase === 'failed' ? 'bg-[var(--danger-ink)]'
    : phase === 'done' ? 'bg-[var(--ok-ink)]' : 'bg-[var(--border-strong)]';
  const row = <>
    <span role={state ? 'img' : undefined} aria-label={state} aria-hidden={state ? undefined : true} className={'size-1.5 shrink-0 rounded-full ' + dot}/>
    <Icon size={13} aria-hidden="true" className="shrink-0 text-[var(--ink-muted)]"/>
    <span className={'shrink-0 font-medium text-[var(--ink)] ' + (call ? 'font-mono text-[12px]' : '')}>{name}</span>
    {brief && <code title={detail} className="min-w-0 truncate rounded bg-[var(--surface-subtle)] px-1.5 py-px font-mono text-[11.5px] text-[var(--ink-secondary)]">{brief}</code>}
    {stat}
    <StatusNote status={status} ko={ko}/>
  </>;
  const rowClass = 'flex max-w-full min-w-0 items-center gap-2 rounded-md py-0.5 text-left text-[13px] text-[var(--ink-secondary)]';
  return <div className="min-w-0">
    {/* A step with nothing to unfold is a plain line, not a dead button. */}
    {body ? <button type="button" aria-expanded={open} onClick={onToggle} className={rowClass + ' transition-colors hover:text-[var(--ink)]'}>
      {row}
      <ChevronRight size={13} aria-hidden="true" className={'shrink-0 opacity-60 transition-transform ' + (open ? 'rotate-90' : '')}/>
    </button> : <div className={rowClass}>{row}</div>}
    {below && <div className="ml-[2.5px] mt-1.5 min-w-0 space-y-2 border-l border-[var(--border)] pl-[17px]">{below}</div>}
  </div>;
}

function TerminalBlock({ command, cwd, text }: { command?: string; cwd?: string; text: string }) {
  return <div className="overflow-hidden rounded-lg border border-[var(--chat-term-border)] bg-[var(--chat-term-bg)] font-mono text-[11.5px] leading-relaxed text-[var(--chat-term-ink)]">
    {command && <p className="whitespace-pre-wrap break-all border-b border-[var(--chat-term-border)] px-3 py-2">
      <span aria-hidden="true" className="select-none text-[var(--chat-term-muted)]">$ </span>{command}
    </p>}
    {cwd && <p className={'truncate px-3 pt-2 text-[var(--chat-term-muted)] ' + (text ? '' : 'pb-2')}>{cwd}</p>}
    {text && <pre className="max-h-96 overflow-auto p-3">{text}</pre>}
  </div>;
}

const output = 'overflow-auto whitespace-pre-wrap break-words font-mono text-[12px] leading-relaxed text-[var(--ink-secondary)]';

// Left under a collapsed call: the first lines of its result.
function resultPreview(text: string, ko: boolean) {
  const lines = text.trim().split('\n');
  if (!lines[0]) return undefined;
  const rest = lines.length - 3;
  return <>
    <pre className={output + ' max-h-[5.2em] overflow-hidden'}>{lines.slice(0, 3).join('\n').slice(0, 480)}</pre>
    {rest > 0 && <p className="text-[var(--ink-muted)]">{ko ? `… +${rest}줄` : `… +${rest} lines`}</p>}
  </>;
}

function ToolGroup({ item, provider, ko, children }: {
  item: ChatItem; provider: ProviderKind; ko: boolean; children?: ReactNode;
}) {
  const hasChildren = Children.count(children) > 0;
  // Owned here so a streaming re-render cannot reopen a group the user closed.
  const [open, setOpen] = useState(Boolean(hasChildren));
  const [raw, setRaw] = useState(false);
  const chosen = useRef(false);
  useEffect(() => {
    // Reveal the first child of a group once, unless the user already chose.
    if (hasChildren && !chosen.current) setOpen(true);
  }, [hasChildren]);
  const { icon, name, detail, call } = toolSummary(item, provider, ko);
  const patch = itemDiff(item);
  const subagent = item.kind === 'subagent';
  return <Step ko={ko} icon={icon} name={name} detail={detail} call={call} status={item.status}
    stat={patch ? <DiffStat diff={patch}/> : undefined} open={open} onToggle={() => { chosen.current = true; setOpen(value => !value); }}
    preview={provider === 'claude' && !patch && !subagent && item.text ? resultPreview(item.text, ko) : undefined}>
    {patch ? <UnifiedDiff diff={patch} ko={ko}/> : item.text && (subagent
      ? <LazyMarkdownContent compact text={item.text}/>
      : <pre className={output + ' max-h-60'}>{item.text}</pre>)}
    {hasChildren && <div className="space-y-2">{children}</div>}
    {item.metadata != null && <div>
      <button type="button" aria-expanded={raw} onClick={() => setRaw(value => !value)}
        className="rounded px-1 text-[10.5px] font-medium text-[var(--ink-muted)] hover:text-[var(--ink)]">Raw</button>
      {raw && <pre className="mt-1 max-h-60 overflow-auto rounded-lg border border-[var(--chat-card-border)] bg-[var(--chat-code-bg)] p-2 font-mono text-[10.5px] text-[var(--ink-secondary)]">{JSON.stringify(item.metadata, null, 2)}</pre>}
    </div>}
  </Step>;
}

// Reasoning stays folded until asked for.
function Reasoning({ item, ko }: { item: ChatItem; ko: boolean }) {
  const [open, setOpen] = useState(false);
  if (!item.text?.trim()) return null;
  const active = phaseOf(item.status) === 'active';
  return <Step ko={ko} icon={Brain} status={active ? item.status : undefined} open={open} onToggle={() => setOpen(value => !value)}
    name={active ? (ko ? '생각하는 중' : 'Thinking') : (ko ? '생각함' : 'Thought')}>
    <LazyMarkdownContent compact text={item.text}/>
  </Step>;
}

function Command({ item, provider, ko }: { item: ChatItem; provider: ProviderKind; ko: boolean }) {
  const phase = phaseOf(item.status);
  // A finished command folds to its row; a live or failed one shows its output.
  const [open, setOpen] = useState(phase === 'active' || phase === 'failed');
  const label = item.command ?? item.title ?? (ko ? '터미널' : 'Terminal');
  const claude = provider === 'claude';
  const name = claude ? 'Bash' : phase === 'active' ? (ko ? '실행 중' : 'Running') : (ko ? '실행함' : 'Ran');
  return <Step ko={ko} icon={Terminal} name={name} detail={label} call={claude} status={item.status} open={open}
    onToggle={() => setOpen(value => !value)} preview={claude ? resultPreview(item.text, ko) : undefined}>
    {(item.command || item.cwd || item.text) && <TerminalBlock command={item.command} cwd={item.cwd} text={item.text}/>}
  </Step>;
}

function FileChange({ item, provider, ko }: { item: ChatItem; provider: ProviderKind; ko: boolean }) {
  const [open, setOpen] = useState(true);
  const diff = itemDiff(item);
  const changes = record(item.metadata)?.changes;
  const paths = Array.isArray(changes) ? changes.flatMap(change => string(record(change)?.path) ?? []) : [];
  const files = paths.map(path => path.split('/').pop()).join(', ');
  const verb = provider === 'claude' ? 'Update' : (ko ? '수정함' : 'Edited');
  return <Step ko={ko} icon={Pencil} call={provider === 'claude' && !item.title && !!files}
    name={item.title || (files ? verb : (ko ? '파일 변경' : 'File changes'))} detail={item.title ? undefined : files || undefined}
    status={item.status} stat={<DiffStat diff={diff}/>} open={open} onToggle={() => setOpen(value => !value)}>
    {diff && <UnifiedDiff diff={diff} ko={ko}/>}
  </Step>;
}

const Block = memo(function Block({ item, provider, ko, bare, lead, streaming, children }: {
  item: ChatItem; provider: ProviderKind; ko: boolean; bare?: boolean; lead?: boolean; streaming?: boolean; children?: ReactNode;
}) {
  const { kind, text, title } = item;
  switch (kind) {
    case 'message':
      return <ChatMessage role={item.role} text={text} timestamp={item.timestamp} provider={provider} ko={ko}
        bare={bare} lead={lead} streaming={streaming}/>;
    case 'reasoning': return <Reasoning item={item} ko={ko}/>;
    case 'command': return <Command item={item} provider={provider} ko={ko}/>;
    case 'file_change':
    case 'diff': return <FileChange item={item} provider={provider} ko={ko}/>;
    case 'tool_call':
    case 'subagent':
      return <ToolGroup item={item} provider={provider} ko={ko}>{children}</ToolGroup>;
    case 'plan':
      return item.plan_steps?.length || text?.trim() ? <PlanCard steps={item.plan_steps ?? []} text={text} ko={ko}/> : null;
    case 'artifact':
      // Nested artifacts skip the root filter, so an empty one is dropped here too.
      if (!text?.trim()) return null;
      return <details className={card + ' px-3.5 py-2.5 text-[13px]'}><summary className="cursor-pointer font-medium text-[var(--ink-secondary)]">
        <FileText size={14} className="mr-2 inline"/>{title || (ko ? '산출물' : 'Artifact')}
      </summary><div className="pt-2"><LazyMarkdownContent text={text}/></div></details>;
    case 'error':
      return <section role="alert" className="min-w-0 space-y-1 rounded-lg border border-[var(--danger-border)] bg-[var(--danger-bg)] px-3.5 py-2.5 text-[13px] text-[var(--danger-ink)]">
        <strong><TriangleAlert size={14} className="mr-2 inline"/>{title || (ko ? '오류' : 'Error')}</strong>
        <p className="whitespace-pre-wrap break-words">{text}</p>
      </section>;
  }
});

const isPrompt = (item: ChatItem) => item.kind === 'message' && item.role === 'user';
// Harnesses publish bookkeeping (session init, per-turn result, unknown item types) as
// artifacts with no body. They stay in the snapshot for their metadata but are never drawn.
const isHiddenArtifact = (item: ChatItem) =>
  (item.kind === 'artifact' && (item.role === 'system' || !item.text?.trim()))
  // Blocks that would draw nothing must not leave a header or a gap behind.
  || (item.kind === 'reasoning' && !item.text?.trim())
  || (item.kind === 'plan' && !item.plan_steps?.length && !item.text?.trim());
const stepKinds = new Set<ChatItem['kind']>(['reasoning', 'command', 'file_change', 'diff', 'tool_call', 'subagent']);

export default function ChatItemRenderer({ items, provider, ko, streaming }: {
  items: ChatItem[]; provider: ProviderKind; ko: boolean;
  /** A turn is in flight, so the mark on the latest reply breathes. */
  streaming?: boolean;
}) {
  // Native tool ids can differ from timeline item ids. Group by explicit
  // correlation, including children delivered before their parent.
  const { roots, children } = useMemo(() => {
    const parents = new Map<string, ChatItem>();
    for (const item of items) {
      if (item.kind !== 'tool_call' && item.kind !== 'subagent') continue;
      parents.set(item.id, item);
      const data = item.metadata;
      if (data && typeof data === 'object' && !Array.isArray(data) && typeof data.tool_use_id === 'string')
        parents.set(data.tool_use_id, item);
    }
    const roots: ChatItem[] = [];
    const children = new Map<string, ChatItem[]>();
    for (const item of items) {
      if (isHiddenArtifact(item)) continue;
      const parent = item.parent_tool_use_id && parents.get(item.parent_tool_use_id);
      if (!parent || parent === item) roots.push(item);
      else {
        const group = children.get(parent.id) ?? [];
        group.push(item);
        children.set(parent.id, group);
      }
    }
    return { roots, children };
  }, [items]);
  function nested(item: ChatItem): ReactNode {
    return <Block key={item.id} item={item} provider={provider} ko={ko} bare>{children.get(item.id)?.map(nested)}</Block>;
  }
  // The reply still being written is the one after the last prompt.
  let latest = -1;
  if (streaming) for (let i = roots.length - 1; i >= 0 && !isPrompt(roots[i]); i--) latest = i;
  return <div>{roots.map((item, i) => {
    const before = roots[i - 1];
    const lead = !isPrompt(item) && (!before || isPrompt(before));
    // A run of steps stacks tightly; a new turn or a reply gets room to breathe.
    const steps = !!before && stepKinds.has(item.kind) && stepKinds.has(before.kind);
    const gap = !before ? '' : steps ? 'mt-1.5' : isPrompt(item) || isPrompt(before) ? 'mt-6' : 'mt-3.5';
    const block = <Block item={item} provider={provider} ko={ko} lead={lead} streaming={i === latest}>{children.get(item.id)?.map(nested)}</Block>;
    return <div key={item.id} className={gap}>
      {item.kind === 'message' ? block : <AssistantRow provider={provider} lead={lead} streaming={i === latest}>{block}</AssistantRow>}
    </div>;
  })}</div>;
}
