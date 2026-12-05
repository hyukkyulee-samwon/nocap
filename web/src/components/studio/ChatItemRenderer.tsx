import { Children, memo, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import {
  Bot, Check, Circle, CircleDot, Copy, FileText, Globe, ListChecks, LoaderCircle, Pencil, Search, Terminal,
  TriangleAlert, Wrench, type LucideIcon,
} from 'lucide-react';
import type { ChatItem, JsonValue, PlanStep, ProviderKind, SessionMessage } from '../../types';
import { formatShortDate } from '../../utils';
import { LazyMarkdownContent } from '../LazyMarkdownContent';
import { DiffStat, UnifiedDiff } from './DiffDrawer';
import { accentStyle, accentTint, providerStyle } from './ProviderControlsBar';

const panel = 'min-w-0 space-y-2 rounded-xl border border-[var(--border)] bg-[var(--surface-subtle)] px-3 py-2.5 text-xs';
const terminal = 'overflow-hidden rounded-lg bg-zinc-900 font-mono text-[11px] text-zinc-100';

export function PlanCard({ steps, text, ko }: { steps: PlanStep[]; text?: string; ko: boolean }) {
  return <section className={panel}>
    <h3 className="font-semibold">{ko ? '계획' : 'Plan'}</h3>
    {text && <p className="whitespace-pre-wrap">{text}</p>}
    <ol className="space-y-1.5">{steps.map((s, i) => {
      const done = s.status === 'completed';
      const active = ['inProgress', 'in_progress', 'running'].includes(s.status);
      const Icon = done ? Check : active ? CircleDot : Circle;
      return <li key={i} className="flex items-start gap-2">
        <Icon aria-label={s.status} size={13} className={'mt-0.5 shrink-0 ' + (done ? 'text-[var(--ok-ink)]' : '')}/>
        <span className={done ? 'text-[var(--ink-muted)] line-through' : ''}>{s.step}</span>
      </li>;
    })}</ol>
  </section>;
}

function userMessageStyle(provider: ProviderKind) {
  if (provider === 'claude') return 'max-w-full border-l-2 border-[color-mix(in_srgb,var(--accent)_60%,transparent)] bg-[color-mix(in_srgb,var(--accent)_5%,transparent)] px-4 py-2.5';
  return 'max-w-[85%] rounded-2xl px-4 py-2.5 ' + (provider === 'antigravity' ? accentTint : 'bg-[var(--surface-subtle)]');
}

function CopyButton({ text, ko }: { text: string; ko: boolean }) {
  const [copied, setCopied] = useState(false);
  const Icon = copied ? Check : Copy;
  return <button type="button" className="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 hover:text-[var(--ink)]"
    onClick={() => {
      navigator.clipboard.writeText(text).then(() => {
        setCopied(true);
        window.setTimeout(() => setCopied(false), 1500);
      }).catch(() => {});
    }}>
    <Icon size={12} aria-hidden="true"/>{copied ? (ko ? '복사됨' : 'Copied') : (ko ? '복사' : 'Copy')}
  </button>;
}

// One message, identical whether it comes from the archive or a live thread:
// user prompts are plain text, assistant replies are Markdown, and both carry
// a timestamp and a copy action.
export const ChatMessage = memo(function ChatMessage({ role, text, provider, timestamp, ko, redacted }: {
  role: ChatItem['role']; text: string; provider: ProviderKind; timestamp?: string | null; ko: boolean; redacted?: boolean;
}) {
  const [full, setFull] = useState(false);
  const user = role === 'user';
  const limit = user ? 4000 : 16000;
  const clipped = !full && text.length > limit;
  const shown = clipped ? text.slice(0, limit) + (user ? '\n…' : '\n\n…') : text;
  const time = timestamp ? formatShortDate(timestamp, ko ? 'ko' : 'en') : '';
  const expand = clipped && !redacted && <button type="button" onClick={() => setFull(true)}
    className="rounded-md px-1.5 py-0.5 text-[11px] font-medium text-[var(--ink-secondary)] underline-offset-2 hover:underline">
    {ko ? `전체 보기 (${text.length.toLocaleString()}자)` : `Show all (${text.length.toLocaleString()} chars)`}
  </button>;
  const actions = !redacted && <span className="opacity-0 transition group-hover:opacity-100 group-focus-within:opacity-100">
    <CopyButton text={text} ko={ko}/>
  </span>;
  if (user) {
    return <article style={accentStyle(provider)} className={'group flex flex-col gap-1 ' + (provider === 'claude' ? 'items-start' : 'items-end')}>
      <div className={'whitespace-pre-wrap break-words text-sm leading-relaxed ' + userMessageStyle(provider)}>
        {redacted ? (ko ? '[프라이버시 모드에서 프롬프트를 숨겼습니다]' : '[Prompt hidden in privacy mode]') : shown}
      </div>
      <footer className="flex items-center gap-1 px-1 text-[10px] text-[var(--ink-muted)]">
        {expand}
        {time && <span className="font-mono-num opacity-0 transition group-hover:opacity-100 group-focus-within:opacity-100">{time}</span>}
        {actions}
      </footer>
    </article>;
  }
  return <article className="group space-y-1.5">
    <header className="flex items-center gap-2 text-[11px] font-medium text-[var(--ink-muted)]">
      <span aria-hidden="true" className="size-2 rounded-full" style={{ background: providerStyle[provider].color }}/>
      <span>{role === 'assistant' ? providerStyle[provider].name : role}</span>
      {time && <span className="font-mono-num">· {time}</span>}
    </header>
    <div className="pl-0.5">
      {redacted ? <p className="text-sm text-[var(--ink-secondary)]">
        {ko ? '[프라이버시 모드에서 응답을 숨겼습니다]' : '[Response hidden in privacy mode]'}
      </p> : <LazyMarkdownContent text={shown}/>}
    </div>
    {!redacted && <footer className="flex items-center gap-1 text-[11px] text-[var(--ink-muted)]">{expand}{actions}</footer>}
  </article>;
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
    {messages.map((m, i) => <ChatMessage key={i} role={m.role} text={m.text} timestamp={m.timestamp} provider={provider} ko={ko}/>)}
    <div role="separator" className="flex items-center gap-3 text-[10px] font-medium text-[var(--ink-muted)]">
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
    lines.push(`@@ -${hunk.oldStart},${hunk.oldLines} +${hunk.newStart},${hunk.newLines} @@`,
      ...hunk.lines.filter((line): line is string => typeof line === 'string'));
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

function StatusMark({ status, ko }: { status?: string; ko: boolean }) {
  if (!status) return null;
  const state = status.toLowerCase().replace(/[\s_-]/g, '');
  if (['inprogress', 'running', 'pending', 'started', 'active'].includes(state))
    return <LoaderCircle size={12} aria-label={ko ? '진행 중' : 'In progress'} className="shrink-0 animate-spin text-[var(--ink-muted)]"/>;
  if (['completed', 'complete', 'success', 'succeeded', 'done'].includes(state))
    return <Check size={12} aria-label={ko ? '완료' : 'Done'} className="shrink-0 text-[var(--ok-ink)]"/>;
  if (['failed', 'error', 'errored'].includes(state))
    return <span className="shrink-0 text-[var(--danger-ink)]">{ko ? '실패' : 'Failed'}</span>;
  if (['declined', 'denied', 'cancelled', 'canceled', 'interrupted'].includes(state))
    return <span className="shrink-0 text-[var(--ink-muted)]">{ko ? '중단됨' : 'Stopped'}</span>;
  return <span className="shrink-0 text-[var(--ink-muted)]">{status}</span>;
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
  const { icon: Icon, name, detail, call } = toolSummary(item, provider, ko);
  const brief = detail?.trim().split('\n')[0].slice(0, 160);
  const patch = itemDiff(item);
  return <details className={panel} open={open} onToggle={e => setOpen(e.currentTarget.open)}>
    <summary className="flex cursor-pointer list-none items-center gap-2 [&::-webkit-details-marker]:hidden"
      onClick={e => { e.preventDefault(); chosen.current = true; setOpen(value => !value); }}>
      <Icon size={13} aria-hidden="true" className="shrink-0 text-[var(--ink-secondary)]"/>
      <span title={detail} className="min-w-0 flex-1 truncate">
        <span className={'font-semibold ' + (call ? 'font-mono' : '')}>{name}</span>
        {brief && (call ? <span className="font-mono text-[var(--ink-secondary)]">({brief})</span>
          : <span className="ml-1.5 font-mono text-[var(--ink-secondary)]">{brief}</span>)}
      </span>
      {patch && <DiffStat diff={patch}/>}
      <StatusMark status={item.status} ko={ko}/>
    </summary>
    {open && <>
      {patch ? <UnifiedDiff diff={patch}/> : item.text && (item.kind === 'subagent'
        ? <LazyMarkdownContent compact text={item.text}/>
        : <pre className="max-h-60 overflow-auto whitespace-pre-wrap break-words font-mono text-[11px] text-[var(--ink-secondary)]">{item.text}</pre>)}
      {hasChildren && <div className="space-y-2 border-l border-[var(--border-strong)] pl-3">{children}</div>}
      {item.metadata != null && <div>
        <button type="button" aria-expanded={raw} onClick={() => setRaw(value => !value)}
          className="rounded px-1 text-[10px] font-medium text-[var(--ink-muted)] hover:text-[var(--ink)]">Raw</button>
        {raw && <pre className="mt-1 max-h-60 overflow-auto rounded-lg bg-[var(--surface)] p-2 font-mono text-[10.5px]">{JSON.stringify(item.metadata, null, 2)}</pre>}
      </div>}
    </>}
  </details>;
}

const Block = memo(function Block({ item, provider, ko, children }: {
  item: ChatItem; provider: ProviderKind; ko: boolean; children?: ReactNode;
}) {
  const { kind, text, title } = item;
  switch (kind) {
    case 'message': return <ChatMessage role={item.role} text={text} timestamp={item.timestamp} provider={provider} ko={ko}/>;
    case 'reasoning':
      return <details className={panel}><summary className="cursor-pointer font-medium">
        {provider === 'claude' ? (ko ? '사고 과정' : 'Thinking') : provider === 'antigravity'
          ? (ko ? '생각' : 'Thought') : (ko ? '추론' : 'Reasoning')}
      </summary><LazyMarkdownContent compact text={text}/></details>;
    case 'command':
      return <section className={terminal}>
        <header className="flex items-center gap-2 border-b border-white/15 px-3 py-2 text-zinc-300">
          {provider === 'codex' && <span className="shrink-0 font-sans font-semibold text-zinc-100">{ko ? '실행함' : 'Ran'}</span>}
          <span title={item.command} className="min-w-0 flex-1 truncate">{item.command ? '$ ' + item.command : title || 'Terminal'}</span>
          <StatusMark status={item.status} ko={ko}/>
        </header>
        {item.cwd && <p className="truncate px-3 pt-2 text-zinc-400">{item.cwd}</p>}
        <pre className="max-h-96 overflow-auto p-3">{text}</pre>
      </section>;
    case 'file_change':
    case 'diff': {
      const diff = itemDiff(item);
      const changes = record(item.metadata)?.changes;
      const paths = Array.isArray(changes) ? changes.flatMap(change => string(record(change)?.path) ?? []) : [];
      const files = paths.map(path => path.split('/').pop()).join(', ');
      return <section className={panel}>
        <h3 className="flex items-center gap-2 font-semibold">
          <Pencil size={13} aria-hidden="true" className="shrink-0 text-[var(--ink-secondary)]"/>
          <span title={paths.join('\n') || undefined} className="min-w-0 flex-1 truncate">
            {title || (files ? <>{ko ? '수정함' : 'Edited'} <span className="font-mono font-normal text-[var(--ink-secondary)]">{files}</span></>
              : (ko ? '파일 변경' : 'File changes'))}
          </span>
          <DiffStat diff={diff}/>
        </h3>
        <UnifiedDiff diff={diff}/>
      </section>;
    }
    case 'tool_call':
    case 'subagent':
      return <ToolGroup item={item} provider={provider} ko={ko}>{children}</ToolGroup>;
    case 'plan': return <PlanCard steps={item.plan_steps ?? []} text={text} ko={ko}/>;
    case 'artifact':
      return <details className={panel}><summary className="cursor-pointer font-semibold">
        <FileText size={14} className="mr-2 inline"/>{title || (ko ? '산출물' : 'Artifact')}
      </summary><LazyMarkdownContent text={text}/></details>;
    case 'error':
      return <section role="alert" className={panel + ' text-[var(--danger-ink)]'}>
        <strong><TriangleAlert size={14} className="mr-2 inline"/>{title || (ko ? '오류' : 'Error')}</strong>
        <p className="whitespace-pre-wrap">{text}</p>
      </section>;
  }
});

export default function ChatItemRenderer({ items, provider, ko }: {
  items: ChatItem[]; provider: ProviderKind; ko: boolean;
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
  function render(item: ChatItem): ReactNode {
    return <Block key={item.id} item={item} provider={provider} ko={ko}>{children.get(item.id)?.map(render)}</Block>;
  }
  return <div className="space-y-5">{roots.map(render)}</div>;
}
