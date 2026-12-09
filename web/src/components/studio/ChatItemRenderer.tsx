import { Children, createContext, memo, useContext, useEffect, useId, useMemo, useState, type ReactNode } from 'react';
import {
  Bot, Brain, Check, ChevronRight, Circle, CircleSlash, CircleX, Copy, FileText, Globe, ListChecks, Pencil, Search, Terminal,
  Square, TriangleAlert, Volume2, Wrench, type LucideIcon,
} from 'lucide-react';
import type { ChatItem, JsonValue, PlanStep, ProviderKind, SessionMessage } from '../../types';
import { formatShortDate } from '../../utils';
import { LazyMarkdownContent } from '../LazyMarkdownContent';
import { DiffStat, UnifiedDiff } from './DiffDrawer';
import type { useVoice } from './useVoice';
import { replySpeechId } from './voiceText';

// Every provider shares one layout. Colours come from the `data-provider-skin`
// scope the pane sets, so a provider shows only as its micro-accent; the
// provider prop decides wording (how each CLI names a call), never structure.
const card = 'min-w-0 rounded-lg border border-[var(--chat-card-border)] bg-[var(--chat-card-bg)]';
const providerNames: Record<ProviderKind, string> = { codex: 'Codex', claude: 'Claude', antigravity: 'Antigravity' };

type StepState = 'done' | 'active' | 'skipped' | 'failed' | 'pending';
// Antigravity's `update_steps` and the Codex and Claude plans spell the same states differently.
function stepState(status: string): StepState {
  const state = status.toLowerCase().replace(/[\s_-]/g, '');
  if (['done', 'completed', 'complete'].includes(state)) return 'done';
  if (['inprogress', 'running', 'active'].includes(state)) return 'active';
  if (state === 'skipped') return 'skipped';
  if (['failed', 'error'].includes(state)) return 'failed';
  return 'pending';
}
// The active step has no icon: it is the pulsing accent dot.
const stepLooks: Record<StepState, { icon?: LucideIcon; tone: string; text: string; label: [string, string] }> = {
  done: { icon: Check, tone: 'text-[var(--ok-ink)]', text: 'text-[var(--ink-muted)]', label: ['Done', '완료'] },
  active: { tone: '', text: 'font-medium text-[var(--ink)]', label: ['In progress', '진행 중'] },
  skipped: { icon: CircleSlash, tone: 'text-[var(--ink-muted)]', text: 'text-[var(--ink-muted)] line-through', label: ['Skipped', '건너뜀'] },
  failed: { icon: CircleX, tone: 'text-[var(--danger-ink)]', text: 'text-[var(--danger-ink)]', label: ['Failed', '실패'] },
  pending: { icon: Circle, tone: 'text-[var(--ink-muted)]', text: '', label: ['Pending', '대기'] },
};
const planRows = 7;

export function PlanCard({ steps, text, ko }: { steps: PlanStep[]; text?: string; ko: boolean }) {
  const [all, setAll] = useState(false);
  const states = steps.map(s => stepState(s.status));
  const count = (state: StepState) => states.filter(s => s === state).length;
  const skipped = count('skipped');
  const failed = count('failed');
  const hidden = Math.max(0, steps.length - planRows);
  // Folded, the rows shown follow the step being worked on.
  const current = states.includes('active') ? states.indexOf('active') : states.indexOf('pending');
  const first = all ? 0 : Math.min(Math.max(current - 3, 0), hidden);
  const rows = all ? steps : steps.slice(first, first + planRows);
  return <section className={card + ' space-y-2 px-3.5 py-3 text-[13px]'}>
    <header className="flex flex-wrap items-baseline gap-x-2 text-[11px] font-medium text-[var(--ink-muted)]">
      <h3 className="uppercase tracking-wide">{ko ? '계획' : 'Plan'}</h3>
      {steps.length > 0 && <span className="font-mono-num text-[var(--ink-secondary)]">
        {ko ? `${count('done')}/${steps.length} 단계` : `${count('done')}/${steps.length} steps`}
      </span>}
      {skipped > 0 && <span>· {ko ? `건너뜀 ${skipped}` : `${skipped} skipped`}</span>}
      {failed > 0 && <span className="text-[var(--danger-ink)]">· {ko ? `실패 ${failed}` : `${failed} failed`}</span>}
    </header>
    {text && <p className="whitespace-pre-wrap">{text}</p>}
    <ol className="space-y-1.5">{rows.map((s, i) => {
      const { icon: Icon, tone, text: style, label } = stepLooks[states[first + i]];
      return <li key={first + i} className="flex items-start gap-2">
        {Icon ? <Icon role="img" aria-label={label[ko ? 1 : 0]} size={14} className={'mt-0.5 shrink-0 ' + tone}/>
          : <span role="img" aria-label={label[ko ? 1 : 0]} className="mt-0.5 grid size-3.5 shrink-0 place-items-center">
            <span className="size-2 animate-pulse rounded-full bg-[var(--chat-accent)] motion-reduce:animate-none"/>
          </span>}
        <span className={'min-w-0 break-words ' + style}>{s.step}</span>
      </li>;
    })}</ol>
    {hidden > 0 && <button type="button" aria-expanded={all} onClick={() => setAll(value => !value)}
      className="rounded-md text-[11.5px] font-medium text-[var(--ink-secondary)] underline-offset-2 hover:text-[var(--ink)] hover:underline">
      {all ? (ko ? '접기' : 'Show less') : (ko ? `더 보기 (+${hidden})` : `Show all (+${hidden})`)}
    </button>}
  </section>;
}

const userBubble = 'max-w-[80%] rounded-2xl border border-[var(--chat-user-border)] bg-[var(--chat-user-bg)] px-3.5 py-2 text-[var(--chat-user-ink)]';
const prose = 'chat-prose text-[15px] leading-[1.72]';
const messageAction = 'inline-flex min-h-7 items-center gap-1 rounded-md px-1.5 enabled:cursor-pointer enabled:hover:bg-[var(--surface-hover)] enabled:hover:text-[var(--ink)] focus-visible:outline focus-visible:outline-1 disabled:opacity-50';

type ReplyAudio = Pick<ReturnType<typeof useVoice>, 'speakingId' | 'ttsSupported' | 'speak' | 'stopSpeaking'>;
const ReplyAudioContext = createContext<(ReplyAudio & { scope: string }) | null>(null);

export function ReplyAudioProvider({ scope, voice, children }: { scope: string; voice: ReplyAudio; children: ReactNode }) {
  const { speakingId, ttsSupported, speak, stopSpeaking } = voice;
  const audio = useMemo(() => ({ scope, speakingId, ttsSupported, speak, stopSpeaking }), [scope, speakingId, ttsSupported, speak, stopSpeaking]);
  return <ReplyAudioContext.Provider value={audio}>{children}</ReplyAudioContext.Provider>;
}

function CopyButton({ text, ko }: { text: string; ko: boolean }) {
  const [feedback, setFeedback] = useState<{ copied: boolean }>();
  useEffect(() => {
    if (!feedback) return;
    const timeout = window.setTimeout(() => setFeedback(undefined), 1500);
    return () => window.clearTimeout(timeout);
  }, [feedback]);
  const Icon = feedback?.copied ? Check : feedback ? TriangleAlert : Copy;
  return <button type="button" className={messageAction}
    onClick={async () => {
      try {
        await navigator.clipboard.writeText(text);
        setFeedback({ copied: true });
      } catch {
        setFeedback({ copied: false });
      }
    }}>
    <Icon size={12} aria-hidden="true"/>
    <span aria-live="polite">{feedback?.copied ? (ko ? '복사됨' : 'Copied')
      : feedback ? (ko ? '복사 실패' : 'Copy failed') : (ko ? '복사' : 'Copy')}</span>
  </button>;
}

function SpeakButton({ messageId, archived, text, ko }: { messageId: string; archived?: boolean; text: string; ko: boolean }) {
  const audio = useContext(ReplyAudioContext);
  if (!audio) return null;
  const id = replySpeechId(audio.scope, archived ? 'archive' : 'item', messageId);
  const speaking = audio.speakingId === id;
  const label = speaking ? (ko ? '중지' : 'Stop') : (ko ? '답변 듣기' : 'Speak');
  const Icon = speaking ? Square : Volume2;
  return <button type="button" className={messageAction + (speaking ? ' text-[var(--chat-accent-ink)]' : '')}
    disabled={!audio.ttsSupported}
    title={!audio.ttsSupported ? (ko ? '이 브라우저에서 음성 재생을 지원하지 않습니다.' : 'Speech playback is unavailable in this browser.') : label}
    onClick={() => { if (speaking) audio.stopSpeaking(); else audio.speak(id, text); }}>
    <Icon size={12} aria-hidden="true"/>{label}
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
// a timestamp and actions under the text.
export const ChatMessage = memo(function ChatMessage({ messageId, archived, role, text, provider, timestamp, ko, redacted, lead = true, streaming, incomplete, completed = !incomplete, bare }: {
  messageId: string; archived?: boolean; incomplete?: boolean; completed?: boolean;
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
  const quiet = 'opacity-75 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100 motion-reduce:transition-none';
  const expand = clipped && !redacted && <button type="button" onClick={() => setFull(true)}
    className="rounded-md px-1.5 py-0.5 text-[11px] font-medium text-[var(--ink-secondary)] underline-offset-2 hover:underline">
    {ko ? `전체 보기 (${text.length.toLocaleString()}자)` : `Show all (${text.length.toLocaleString()} chars)`}
  </button>;
  const footer = <footer className="flex min-h-4 flex-wrap items-center gap-1 text-[11px] text-[var(--ink-muted)]">
    {expand}
    {time && <span className={'font-mono-num px-1 ' + quiet}>{time}</span>}
    {!redacted && !incomplete && !!text.trim() && <div className={'inline-flex items-center gap-0.5 ' + quiet}>
      {role === 'assistant' && completed && <SpeakButton messageId={messageId} archived={archived} text={text} ko={ko}/>}
      <CopyButton text={text} ko={ko}/>
    </div>}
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
  return <>{messages.map((m, i) => {
    const live = streaming && i === messages.length - 1 && m.role === 'assistant';
    return <ChatMessage key={i} messageId={String(i)} archived role={m.role} text={m.text} timestamp={m.timestamp} provider={provider} ko={ko}
      redacted={redacted} lead={i === 0 || messages[i - 1].role === 'user'} streaming={live} incomplete={live}/>;
  })}</>;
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

// A labelled rule across the transcript, where something other than a message happened.
function Divider({ children }: { children: ReactNode }) {
  return <div role="separator" className="flex items-center gap-3 text-[10.5px] font-medium text-[var(--ink-muted)]">
    <span className="h-px flex-1 bg-[var(--border)]"/>
    {children}
    <span className="h-px flex-1 bg-[var(--border)]"/>
  </div>;
}

export const PriorConversation = memo(function PriorConversation({ messages, provider, ko }: {
  messages: SessionMessage[]; provider: ProviderKind; ko: boolean;
}) {
  if (!messages.length) return null;
  return <div className="space-y-5">
    <Transcript messages={messages} provider={provider} ko={ko}/>
    <Divider>{ko ? '여기서부터 라이브 대화' : 'Live conversation continues here'}</Divider>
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
  return item.kind === 'tool_call' ? item.diff || claudePatch(item) : '';
}

const toolIcons: Record<string, LucideIcon> = {
  Bash: Terminal, BashOutput: Terminal, Read: FileText, Write: Pencil, Edit: Pencil, MultiEdit: Pencil, NotebookEdit: Pencil,
  Grep: Search, Glob: Search, WebSearch: Globe, WebFetch: Globe, TodoWrite: ListChecks, Task: Bot, Agent: Bot,
  run_command: Terminal, send_command_input: Terminal, command_status: Terminal, exec_command: Terminal, write_stdin: Terminal,
  read_file: FileText, view_file: FileText,
  edit_file: Pencil, write_file: Pencil, write_to_file: Pencil, replace_file_content: Pencil,
  multi_replace_file_content: Pencil, sed_file: Pencil, notebook_edit: Pencil, apply_patch: Pencil,
  grep_search: Search, find_by_name: Search, list_dir: Search,
  search_web: Globe, read_url_content: Globe, open_browser_url: Globe, read_browser_page: Globe, browser_subagent: Globe,
  invoke_subagent: Bot, define_subagent: Bot, manage_subagents: Bot, update_steps: ListChecks, update_focus: ListChecks,
};
const claudeArguments = ['file_path', 'notebook_path', 'path', 'command', 'pattern', 'query', 'url', 'description', 'skill', 'prompt'];

type StepSummary = {
  icon: LucideIcon; name: string; detail?: string; call?: boolean;
  runsCommand?: boolean; command?: string; output?: string;
};

function shortPath(path?: string) {
  const parts = path?.split(/[/\\]/).filter(Boolean);
  return parts && parts.length > 2 ? '…/' + parts.slice(-2).join('/') : path;
}

function lineNumber(value: JsonValue | undefined) {
  if (typeof value === 'number' && Number.isSafeInteger(value) && value >= 0) return String(value);
  return typeof value === 'string' && /^\d+$/.test(value) ? value : undefined;
}

function amount(value: JsonValue | undefined) {
  const number = typeof value === 'number' ? value : Number(string(value));
  return Number.isFinite(number) && number >= 0 ? number : undefined;
}

const durationOf = (item: ChatItem) => amount(record(item.metadata)?.duration_seconds);

function durationLabel(seconds: number) {
  if (seconds < 60) return `${Number(seconds.toFixed(1))}s`;
  const whole = Math.round(seconds);
  return `${Math.floor(whole / 60)}m ${whole % 60}s`;
}

const subagentTools = new Set(['invoke_subagent', 'Task', 'Agent']);
const isSubagentCall = (item: ChatItem) =>
  item.kind === 'subagent' || (item.kind === 'tool_call' && subagentTools.has(item.tool_name ?? ''));
const subagentsLabel = (count: number, ko: boolean) => ko ? `에이전트 ${count}개 실행` : `Started ${count} subagents`;

// What a finished subagent cost, as its CLI reports it: `Done (3 tools · 12.4k tok · 8s)`.
// The harness publishes the three figures; Claude's own tool result is the fallback.
function subagentStats(item: ChatItem, ko: boolean) {
  const phase = phaseOf(item.status);
  if (!isSubagentCall(item) || (phase && phase !== 'done')) return undefined;
  const meta = record(item.metadata);
  const native = record(meta?.tool_use_result);
  const tools = amount(meta?.tool_uses) ?? amount(native?.totalToolUseCount);
  const tokens = amount(meta?.tokens) ?? amount(native?.totalTokens);
  const millis = amount(native?.totalDurationMs);
  const seconds = amount(meta?.duration) ?? (millis === undefined ? undefined : millis / 1000);
  const parts: string[] = [];
  if (tools !== undefined) parts.push(ko ? `도구 ${tools}개` : `${tools} tool${tools === 1 ? '' : 's'}`);
  if (tokens !== undefined) parts.push((tokens >= 1000 ? Number((tokens / 1000).toFixed(1)) + 'k' : tokens) + (ko ? ' 토큰' : ' tok'));
  if (seconds !== undefined) parts.push(durationLabel(seconds));
  return parts.length ? `${ko ? '완료' : 'Done'} (${parts.join(' · ')})` : undefined;
}

// Headless Antigravity refuses a tool by itself (`denied_actions`); nobody stopped it.
const isAutoDenied = (item: ChatItem, provider: ProviderKind) =>
  provider === 'antigravity' && item.status?.toLowerCase() === 'denied';
const deniedLabel = (ko: boolean) => ko ? '자동 거부됨' : 'Auto-denied';

function toolSummary(item: ChatItem, provider: ProviderKind, ko: boolean): StepSummary {
  const meta = record(item.metadata);
  const subagent = item.kind === 'subagent';
  const generic = item.title || item.tool_name || (subagent ? (ko ? '하위 에이전트' : 'Subagent') : (ko ? '도구 호출' : 'Tool call'));
  if (item.kind === 'reasoning') {
    const active = phaseOf(item.status) === 'active';
    return { icon: Brain, name: active ? (ko ? '생각하는 중' : 'Thinking') : (ko ? '생각함' : 'Thought') };
  }
  if (provider === 'antigravity') {
    const info = record(meta?.tool_info) ?? record(meta?.subagent_info);
    const params = record(info?.parameters);
    const tool = string(info?.name) ?? string(item.tool_name) ?? (item.kind === 'command' ? 'run_command' : item.title);
    const base = { icon: toolIcons[tool ?? ''] ?? (subagent ? Bot : Wrench), output: string(info?.output) };
    const hint = string(params?.toolSummary) ?? string(info?.description) ?? string(info?.summary);
    switch (tool) {
      case 'run_command': {
        const commandLine = string(params?.CommandLine);
        return { ...base, name: ko ? '명령 실행' : 'Ran command', detail: item.command ?? string(params?.toolSummary) ?? commandLine,
          runsCommand: true, command: item.command ?? commandLine };
      }
      case 'read_file':
      case 'view_file': {
        const path = shortPath(string(params?.Path) ?? item.title);
        const start = lineNumber(params?.StartLine);
        const end = lineNumber(params?.EndLine);
        const range = start && end ? `${start}-${end}` : start ?? end;
        return { ...base, name: ko ? '파일 읽기' : 'Read file', detail: (path ?? '') + (range ? '#L' + range : '') };
      }
      case 'edit_file':
      case 'replace_file_content':
      case 'multi_replace_file_content':
      case 'sed_file':
      case 'notebook_edit':
        return { ...base, name: ko ? '파일 수정' : 'Edited file', detail: shortPath(string(params?.Path ?? params?.TargetFile) ?? item.title) };
      case 'write_file':
      case 'write_to_file':
        return { ...base, name: ko ? '파일 작성' : 'Wrote file', detail: shortPath(string(params?.Path ?? params?.TargetFile) ?? item.title) };
      case 'grep_search':
      case 'find_by_name':
      case 'list_dir':
        return { ...base, name: ko ? '검색' : 'Searched', detail: string(params?.Query ?? params?.Pattern ?? params?.Path ?? item.title) };
      case 'search_web':
      case 'read_url_content':
        return { ...base, name: ko ? '웹 검색' : 'Web search', detail: string(params?.query ?? params?.Url ?? item.title) };
      case 'send_command_input': return { ...base, name: ko ? '터미널 입력' : 'Sent terminal input', detail: hint };
      case 'command_status': return { ...base, name: ko ? '명령 상태 확인' : 'Checked command status', detail: hint };
      case 'open_browser_url': return { ...base, name: ko ? '페이지 열기' : 'Opened page', detail: string(params?.Url) ?? hint };
      case 'read_browser_page': return { ...base, name: ko ? '페이지 읽기' : 'Read page', detail: string(params?.Url) ?? hint };
      case 'browser_subagent': return { ...base, name: ko ? '브라우저 작업' : 'Browser task', detail: hint };
      case 'invoke_subagent': return { ...base, name: ko ? '에이전트 실행' : 'Ran agent', detail: hint };
      case 'define_subagent': return { ...base, name: ko ? '에이전트 정의' : 'Defined agent', detail: hint };
      case 'manage_subagents': return { ...base, name: ko ? '에이전트 관리' : 'Managed agents', detail: hint };
      case 'update_steps': return { ...base, name: ko ? '계획 업데이트' : 'Updated plan', detail: hint };
      case 'update_focus': return { ...base, name: ko ? '작업 초점 변경' : 'Updated focus', detail: hint };
    }
    if (item.kind === 'tool_call' || subagent) return { ...base, name: item.title || tool || generic, detail: hint };
  }
  const claude = provider === 'claude';
  if (item.kind === 'command') {
    const active = phaseOf(item.status) === 'active';
    return { icon: Terminal, name: claude ? 'Bash' : active ? (ko ? '실행 중' : 'Running') : (ko ? '실행함' : 'Ran'),
      call: claude, detail: item.command ?? item.title ?? (ko ? '터미널' : 'Terminal'), runsCommand: true, command: item.command };
  }
  if (item.kind === 'file_change' || item.kind === 'diff') {
    const changes = meta?.changes;
    const paths = Array.isArray(changes) ? changes.flatMap(change => string(record(change)?.path) ?? []) : [];
    const files = paths.map(path => path.split('/').pop()).join(', ');
    const verb = claude ? 'Update' : (ko ? '수정함' : 'Edited');
    return { icon: Pencil, name: item.title || (files ? verb : (ko ? '파일 변경' : 'File changes')),
      call: claude && !item.title && !!files, detail: item.title ? undefined : files || undefined };
  }
  const icon = subagent ? Bot : toolIcons[item.tool_name ?? ''] ?? Wrench;
  if (provider === 'claude' && item.tool_name) {
    const input = record(meta?.tool_input) ?? record(record(meta?.block)?.input);
    const key = claudeArguments.find(name => string(input?.[name]));
    const detail = key && string(input?.[key]);
    // Claude Code names an edit by what it does to the file: replacing nothing creates it.
    if (item.tool_name === 'Edit') {
      const name = input?.old_string === '' ? (ko ? '파일 생성' : 'Create') : (ko ? '파일 수정' : 'Update');
      return { icon, name, detail, call: !ko };
    }
    return { icon, name: item.tool_name, detail, call: true, runsCommand: item.tool_name === 'Bash' };
  }
  if (provider === 'codex') {
    const type = string(meta?.type);
    if (type === 'webSearch') return { icon: Globe, name: ko ? '검색함' : 'Searched', detail: string(meta?.query) };
    if (subagent) return { icon, name: ko ? '에이전트 실행함' : 'Ran agent', detail: string(meta?.prompt) ?? item.tool_name };
    const tool = [string(meta?.server), item.tool_name].filter(Boolean).join('.');
    if (tool) return { icon, name: ko ? '호출함' : 'Called', detail: tool,
      runsCommand: item.tool_name === 'exec_command' || item.tool_name === 'run_command' };
  }
  return { icon, name: generic };
}

type Phase = 'active' | 'done' | 'failed' | 'stopped' | 'other';
function phaseOf(status?: string): Phase | undefined {
  if (!status) return undefined;
  const state = status.toLowerCase().replace(/[\s_-]/g, '');
  if (['inprogress', 'running', 'pending', 'started', 'active', 'streaming'].includes(state)) return 'active';
  if (['completed', 'complete', 'success', 'succeeded', 'done'].includes(state)) return 'done';
  if (['failed', 'error', 'errored'].includes(state)) return 'failed';
  if (['declined', 'denied', 'cancelled', 'canceled', 'interrupted'].includes(state)) return 'stopped';
  return 'other';
}

function isWritingReply(item: ChatItem, activeTurnId?: string) {
  if (item.role !== 'assistant' || item.kind !== 'message') return false;
  const phase = phaseOf(item.status);
  return phase === 'active' || (!!activeTurnId && item.turn_id === activeTurnId && (!phase || phase === 'other'));
}

export function isCompletedReply(item: ChatItem, activeTurnId?: string) {
  const phase = phaseOf(item.status);
  return item.kind === 'message' && item.role === 'assistant' && !!item.text.trim()
    && phase !== 'failed' && phase !== 'stopped' && !isWritingReply(item, activeTurnId);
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
function Step({ ko, icon: Icon, name, detail, call, status, denied, duration, stat, open, onToggle, preview, children }: {
  ko: boolean; icon: LucideIcon; name: string; detail?: string; call?: boolean; status?: string; denied?: boolean;
  duration?: number; stat?: ReactNode; open: boolean; onToggle: () => void; preview?: ReactNode; children?: ReactNode;
}) {
  const phase = phaseOf(status);
  const state = denied ? deniedLabel(ko) : phase && phase !== 'other' ? phaseLabels[phase][ko ? 1 : 0] : undefined;
  const brief = detail?.trim().slice(0, 160).split('\n', 1)[0];
  const body = Children.toArray(children).length > 0 ? children : null;
  const below = open ? body : preview;
  const dot = denied ? 'bg-[var(--warn-ink)]' : phase === 'active' ? 'animate-pulse motion-reduce:animate-none bg-[var(--chat-accent)]' : phase === 'failed' ? 'bg-[var(--danger-ink)]'
    : phase === 'done' ? 'bg-[var(--ok-ink)]' : 'bg-[var(--border-strong)]';
  const row = <>
    <span role={state ? 'img' : undefined} aria-label={state} aria-hidden={state ? undefined : true} className={'size-1.5 shrink-0 rounded-full ' + dot}/>
    <Icon size={13} aria-hidden="true" className="shrink-0 text-[var(--ink-muted)]"/>
    <span className={'min-w-0 truncate font-medium text-[var(--ink)] ' + (call ? 'font-mono text-[12px]' : '')}>{name}</span>
    {brief && <code title={detail} className="min-w-0 truncate rounded bg-[var(--surface-subtle)] px-1.5 py-px font-mono text-[11.5px] text-[var(--ink-secondary)]">{brief}</code>}
    {stat}
    {duration !== undefined && <span className="shrink-0 rounded bg-[var(--surface-subtle)] px-1 font-mono text-[10.5px] tabular-nums text-[var(--ink-muted)]">{durationLabel(duration)}</span>}
    {denied ? <span className="shrink-0 rounded border border-[var(--warn-border)] bg-[var(--warn-bg)] px-1.5 font-[family-name:var(--chat-font)] text-[11px] font-medium text-[var(--warn-ink)]">{deniedLabel(ko)}</span>
      : <StatusNote status={status} ko={ko}/>}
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

function WorkStep({ item, provider, ko, children }: {
  item: ChatItem; provider: ProviderKind; ko: boolean; children?: ReactNode;
}) {
  const [choice, setChoice] = useState<boolean>();
  const [raw, setRaw] = useState(false);
  const hasChildren = Children.count(children) > 0;
  const { icon, name, detail, call, command, output: legacyOutput } = toolSummary(item, provider, ko);
  const text = item.text || legacyOutput || '';
  const phase = phaseOf(item.status);
  const tool = item.kind === 'tool_call' || item.kind === 'subagent';
  const file = item.kind === 'file_change' || item.kind === 'diff';
  const patch = itemDiff(item);
  const stats = subagentStats(item, ko);
  const open = choice ?? (hasChildren || file || (item.kind === 'command' && (phase === 'active' || phase === 'failed')));
  const preview = provider === 'claude' && !patch && (item.kind === 'tool_call' || item.kind === 'command')
    ? resultPreview(text, ko) : undefined;

  let content: ReactNode;
  if (patch) content = <UnifiedDiff diff={patch} ko={ko}/>;
  else if (item.kind === 'command' || command) {
    if (command || item.cwd || text) content = <TerminalBlock command={command} cwd={item.cwd} text={text}/>;
  } else if (text) {
    content = item.kind === 'subagent' || item.kind === 'reasoning'
      ? <LazyMarkdownContent compact text={text}/>
      : <pre className={output + ' max-h-60'}>{text}</pre>;
  }

  return <Step ko={ko} icon={icon} name={name} detail={detail} call={call} status={item.status} denied={isAutoDenied(item, provider)}
    duration={stats ? undefined : durationOf(item)} stat={patch ? <DiffStat diff={patch}/>
      : stats && <span className="shrink-0 whitespace-nowrap font-[family-name:var(--chat-font)] text-[11.5px] text-[var(--ink-muted)]">{stats}</span>}
    open={open} onToggle={() => setChoice(!open)} preview={preview}>
    {content}
    {hasChildren && <div className="space-y-2">{children}</div>}
    {tool && item.metadata != null && <div>
      <button type="button" aria-expanded={raw} onClick={() => setRaw(value => !value)}
        className="rounded px-1 text-[10.5px] font-medium text-[var(--ink-muted)] hover:text-[var(--ink)]">Raw</button>
      {raw && <pre className="mt-1 max-h-60 overflow-auto rounded-lg border border-[var(--chat-card-border)] bg-[var(--chat-code-bg)] p-2 font-mono text-[10.5px] text-[var(--ink-secondary)]">{JSON.stringify(item.metadata, null, 2)}</pre>}
    </div>}
  </Step>;
}

const Block = memo(function Block({ item, provider, ko, bare, lead, streaming, activeTurnId, children }: {
  item: ChatItem; provider: ProviderKind; ko: boolean; bare?: boolean; lead?: boolean; streaming?: boolean; activeTurnId?: string; children?: ReactNode;
}) {
  const { kind, text, title } = item;
  switch (kind) {
    case 'message':
      return <ChatMessage messageId={item.id} role={item.role} text={text} timestamp={item.timestamp} provider={provider} ko={ko}
        bare={bare} lead={lead} streaming={streaming} incomplete={isWritingReply(item, activeTurnId)} completed={isCompletedReply(item, activeTurnId)}/>;
    case 'reasoning':
    case 'command':
    case 'file_change':
    case 'diff':
    case 'tool_call':
    case 'subagent':
      return <WorkStep item={item} provider={provider} ko={ko}>{children}</WorkStep>;
    case 'plan':
      return item.plan_steps?.length || text?.trim() ? <PlanCard steps={item.plan_steps ?? []} text={text} ko={ko}/> : null;
    case 'artifact':
      if (isCompactBoundary(item)) return <Divider>{ko ? '대화 컨텍스트가 요약되었습니다' : 'Conversation compacted'}</Divider>;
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
// Antigravity's `update_focus` says what the agent is doing right now. It is a live
// status rather than a step: never counted, and gone once the turn ends.
const isFocus = (item: ChatItem) =>
  item.kind === 'artifact' && (item.title === 'focus' || record(item.metadata)?.focus === true);
// Claude marks where it summarised the conversation so far; the marker carries no text.
const isCompactBoundary = (item: ChatItem) => item.kind === 'artifact' && item.title === 'compact_boundary';
// A prompt or a compaction ends what came before, so the next reply opens afresh.
const isBreak = (item: ChatItem) => isPrompt(item) || isCompactBoundary(item);
// Harnesses publish bookkeeping (session init, per-turn result, unknown item types) as
// artifacts with no body. They stay in the snapshot for their metadata but are never drawn.
const isHiddenArtifact = (item: ChatItem) =>
  (item.kind === 'artifact' && !isCompactBoundary(item) && !item.text?.trim())
  // Blocks that would draw nothing must not leave a header or a gap behind.
  || (item.kind === 'reasoning' && !item.text?.trim())
  || (item.kind === 'plan' && !item.plan_steps?.length && !item.text?.trim());
const stepKinds = new Set<ChatItem['kind']>(['reasoning', 'command', 'file_change', 'diff', 'tool_call', 'subagent']);

// Parent correlation has already been resolved. Only consecutive siblings
// share a disclosure, so messages and plans retain their timeline positions.
function activityRuns(items: ChatItem[]) {
  const rows: ChatItem[][] = [];
  let run: ChatItem[] | undefined;
  for (const item of items) {
    if (stepKinds.has(item.kind)) {
      if (!run) {
        run = [];
        rows.push(run);
      }
      run.push(item);
    } else {
      run = undefined;
      rows.push([item]);
    }
  }
  return rows;
}

function summarizeActivity(items: ChatItem[], descendants: Map<string, ChatItem[]>, provider: ProviderKind, ko: boolean) {
  let count = 0, commands = 0, reads = 0, searches = 0, edits = 0, failed = 0, denied = 0, stopped = 0;
  let duration: number | undefined;
  let active: { position: number; summary: StepSummary } | undefined;
  const patches: string[] = [];
  function visit(item: ChatItem) {
    if (!stepKinds.has(item.kind)) return;
    count++;
    const summary = toolSummary(item, provider, ko);
    if (summary.runsCommand) commands++;
    if (summary.icon === FileText) reads++;
    if (summary.icon === Search) searches++;
    if (summary.icon === Pencil) edits++;
    const phase = phaseOf(item.status);
    if (phase === 'active') active = { position: count, summary };
    if (phase === 'failed') failed++;
    if (isAutoDenied(item, provider)) denied++;
    else if (phase === 'stopped') stopped++;
    const seconds = durationOf(item);
    if (seconds !== undefined) duration = (duration ?? 0) + seconds;
    const patch = itemDiff(item);
    if (patch) patches.push(patch);
    descendants.get(item.id)?.forEach(visit);
  }
  items.forEach(visit);
  const breakdown: string[] = [];
  if (commands) breakdown.push(ko ? `명령 ${commands}회` : `${commands} command${commands === 1 ? '' : 's'}`);
  if (reads) breakdown.push(ko ? `파일 읽기 ${reads}개` : `${reads} file${reads === 1 ? '' : 's'} read`);
  if (searches) breakdown.push(ko ? `검색 ${searches}회` : `${searches} search${searches === 1 ? '' : 'es'}`);
  if (edits) breakdown.push(ko ? `수정 ${edits}개` : `${edits} edit${edits === 1 ? '' : 's'}`);
  if (failed) breakdown.push(ko ? `실패 ${failed}개` : `${failed} failed`);
  if (denied) breakdown.push(ko ? `자동 거부 ${denied}개` : `${denied} auto-denied`);
  if (stopped) breakdown.push(ko ? `중단 ${stopped}개` : `${stopped} stopped`);
  return { count, active, failed, denied, stopped, breakdown, duration, diff: patches.join('\n') };
}

function ActivityGroup({ items, descendants, provider, ko, children }: {
  items: ChatItem[]; descendants: Map<string, ChatItem[]>; provider: ProviderKind; ko: boolean; children: ReactNode;
}) {
  // Defer mounting the timeline until first opened. Keep individual step
  // disclosures and the user's group choice across streaming updates.
  const [open, setOpen] = useState<boolean>();
  const panel = useId();
  const { count, active, failed, denied, stopped, breakdown, duration, diff } = useMemo(
    () => summarizeActivity(items, descendants, provider, ko), [items, descendants, provider, ko]);
  const halted = failed || denied || stopped;
  // A group that is nothing but agents launched together is named for them.
  const outcome = items.every(isSubagentCall) ? subagentsLabel(items.length, ko)
    : ko ? `${count}개 단계${halted ? '' : ' 완료'}` : `${count} steps`;
  const OutcomeIcon = halted ? TriangleAlert : Check;
  return <section className={card}>
    <button type="button" aria-expanded={!!open} aria-controls={panel} onClick={() => setOpen(value => !value)}
      className="flex w-full min-w-0 items-center gap-2 rounded-lg px-3 py-2 text-left text-xs text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)]">
      {active ? <span aria-label={ko ? '진행 중' : 'In progress'} role="img" className="mx-1 size-1.5 shrink-0 animate-pulse rounded-full bg-[var(--chat-accent)] motion-reduce:animate-none"/>
        : <OutcomeIcon size={14} aria-hidden="true" className={'shrink-0 ' + (failed ? 'text-[var(--danger-ink)]' : denied ? 'text-[var(--warn-ink)]' : stopped ? 'text-[var(--ink-muted)]' : 'text-[var(--ok-ink)]')}/>}
      <span className="flex min-w-0 flex-1 flex-wrap items-baseline gap-x-1.5 gap-y-0.5">
        <span className="max-w-full truncate font-medium text-[var(--ink)]">{active ? active.summary.name : outcome}</span>
        {active ? <>
          {active.summary.detail && <code className="max-w-full truncate rounded bg-[var(--surface-subtle)] px-1 font-mono text-[11px]">{active.summary.detail}</code>}
          <span className="text-[var(--ink-muted)]">{ko ? `· ${active.position}/${count}단계 진행 중` : `· Step ${active.position}/${count} in progress`}</span>
        </> : breakdown.map(label => <span key={label} className="whitespace-nowrap text-[var(--ink-muted)]">· {label}</span>)}
        {duration !== undefined && <span className="font-mono text-[10.5px] tabular-nums text-[var(--ink-muted)]">({durationLabel(duration)})</span>}
        {diff && <DiffStat diff={diff}/>}
      </span>
      <ChevronRight size={14} aria-hidden="true" className={'shrink-0 text-[var(--ink-muted)] transition-transform motion-reduce:transition-none ' + (open ? 'rotate-90' : '')}/>
    </button>
    <div id={panel} aria-hidden={!open} className={'grid transition-[grid-template-rows,visibility] duration-200 motion-reduce:transition-none ' +
      (open ? 'visible grid-rows-[1fr]' : 'invisible grid-rows-[0fr]')}>
      <div className="min-h-0 overflow-hidden">{open !== undefined && <ol className="mx-3 mb-2.5 space-y-2 border-l border-[var(--chat-card-border)] pl-3 pt-1">
        {Children.map(children, child => <li className="min-w-0">{child}</li>)}
      </ol>}</div>
    </div>
  </section>;
}

// Two or more subagent calls in a row travel together; every other step stands alone.
function subagentFolds(run: ChatItem[]) {
  const parts: ChatItem[][] = [];
  for (const item of run) {
    const last = parts[parts.length - 1];
    if (last && isSubagentCall(item) && isSubagentCall(last[0])) last.push(item);
    else parts.push([item]);
  }
  return parts;
}

// Agents launched together read as one line until someone asks for each of them.
function SubagentFold({ items, ko, children }: { items: ChatItem[]; ko: boolean; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  const phases = items.map(item => phaseOf(item.status));
  const status = phases.includes('active') ? 'in_progress' : phases.includes('failed') ? 'failed'
    : phases.every(phase => phase === 'done') ? 'completed' : undefined;
  return <Step ko={ko} icon={Bot} name={subagentsLabel(items.length, ko)} status={status} open={open} onToggle={() => setOpen(value => !value)}>
    {children}
  </Step>;
}

export default function ChatItemRenderer({ items, provider, ko, streaming, activeTurnId }: {
  items: ChatItem[]; provider: ProviderKind; ko: boolean;
  /** A turn is in flight, so the mark on the latest reply breathes. */
  streaming?: boolean; activeTurnId?: string;
}) {
  // Native tool ids can differ from timeline item ids. Group by explicit
  // correlation, including children delivered before their parent.
  const { rows, children, focus } = useMemo(() => {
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
    let focus: string | undefined;
    for (const item of items) {
      // A focus belongs to its turn, and never takes a place in the timeline.
      if (isPrompt(item)) focus = undefined;
      if (isFocus(item)) {
        focus = item.text?.trim().split('\n', 1)[0] || focus;
        continue;
      }
      if (isHiddenArtifact(item)) continue;
      const parent = item.parent_tool_use_id && parents.get(item.parent_tool_use_id);
      if (!parent || parent === item) roots.push(item);
      else {
        const group = children.get(parent.id) ?? [];
        group.push(item);
        children.set(parent.id, group);
      }
    }
    return { rows: activityRuns(roots), children, focus };
  }, [items]);
  function renderItem(item: ChatItem, bare: boolean, lead?: boolean, live?: boolean): ReactNode {
    const nested = children.get(item.id);
    return <Block key={item.id} item={item} provider={provider} ko={ko} bare={bare} lead={lead} streaming={live}
      activeTurnId={item.turn_id === activeTurnId ? activeTurnId : undefined}>
      {nested && activityRuns(nested).map(run => renderRun(run, true))}
    </Block>;
  }
  function renderRun(run: ChatItem[], bare: boolean, lead?: boolean, live?: boolean): ReactNode {
    if (run.length === 1) return renderItem(run[0], bare, lead, live);
    return <ActivityGroup key={run[0].id} items={run} descendants={children} provider={provider} ko={ko}>
      {subagentFolds(run).map(part => part.length === 1 || part.length === run.length
        ? part.map(item => renderItem(item, true))
        : <SubagentFold key={part[0].id} items={part} ko={ko}>{part.map(item => renderItem(item, true))}</SubagentFold>)}
    </ActivityGroup>;
  }
  // The reply still being written is the one after the last prompt.
  let latest = -1;
  if (streaming) for (let i = rows.length - 1; i >= 0 && !isBreak(rows[i][0]); i--) latest = i;
  return <div>
    {rows.map((run, i) => {
      const item = run[0];
      const before = rows[i - 1]?.[0];
      const lead = !isBreak(item) && (!before || isBreak(before));
      const gap = !before ? '' : isBreak(item) || isBreak(before) ? 'mt-6' : 'mt-3.5';
      const block = renderRun(run, false, lead, i === latest);
      return <div key={item.id} className={gap}>
        {item.kind === 'message' || isCompactBoundary(item) ? block
          : <AssistantRow provider={provider} lead={lead} streaming={i === latest}>{block}</AssistantRow>}
      </div>;
    })}
    {streaming && focus && <p role="status" title={focus}
      className={'flex min-w-0 items-center gap-2 text-[13px] text-[var(--ink-secondary)] ' + (rows.length ? 'mt-3.5' : '')}>
      <span aria-hidden="true" className="shrink-0 animate-pulse text-[var(--chat-accent)] motion-reduce:animate-none">✦</span>
      <span className="min-w-0 truncate">{focus}</span>
    </p>}
  </div>;
}
