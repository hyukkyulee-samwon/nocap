import { memo, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import type { ApprovalRequest, ChatItem, JsonValue, ThreadRunStatus } from '../../types';
import { isChangePhase, phaseOf } from './itemPhase';

type Phase = 'PLAN' | 'READ' | 'EDIT' | 'TEST' | 'REPLY';
const phaseKo: Record<Phase, string> = { PLAN: '계획', READ: '읽기', EDIT: '수정', TEST: '실행', REPLY: '응답' };
const kindKo: Record<ChatItem['kind'], string> = {
  message: '메시지', reasoning: '추론', command: '명령', file_change: '파일 변경', tool_call: '도구 호출',
  plan: '계획', subagent: '하위 에이전트', diff: '변경 사항', artifact: '결과물', error: '오류',
};
/** Codex names its requests after its own protocol, which tells the user nothing. */
const CODEX_ASKS: Partial<Record<ApprovalRequest['kind'], [string, string]>> = {
  command_execution: ['Run a command', '명령 실행'], file_change: ['Change files', '파일 변경'], permissions: ['Grant permissions', '권한 요청'],
  user_input: ['Answer a question', '질문에 답변'], mcp_elicitation: ['Input for an MCP server', 'MCP 서버의 입력 요청'],
};
export const approvalTitle = (a: ApprovalRequest, ko?: boolean) => (a.provider === 'codex' && CODEX_ASKS[a.kind]?.[ko ? 1 : 0]) || a.title;
const toolPhase = (it: ChatItem): Phase | undefined => {
  if (it.kind === 'message') return it.role === 'assistant' ? 'REPLY' : undefined;
  if (it.kind === 'plan') return it.plan_steps?.length || it.text.trim() ? 'PLAN' : undefined;
  if (it.kind === 'command') return 'TEST';
  if (it.kind === 'diff' || it.kind === 'file_change') return 'EDIT';
  if (it.kind !== 'tool_call') return;
  const name = it.tool_name || it.title || '';
  if (/todo_?write|update_(plan|steps|focus)|planmode/i.test(name)) return 'PLAN';
  if (it.diff || /edit|write[ _-]?(?:to[ _-]?)?file|^write$|replace[ _-]?file|patch|diff|sed_file/i.test(name)) return 'EDIT';
  if (/read|view_file|search|grep|glob|find_by_name|list_dir|webfetch|open_browser_url/i.test(name)) return 'READ';
  if (it.command || /bash|shell|command|write_stdin|terminal/i.test(name)) return 'TEST';
};

function collectFiles(item: ChatItem, files: Set<string>) {
  const record = (v?: JsonValue) => v && typeof v === 'object' && !Array.isArray(v) ? v : undefined;
  const meta = record(item.metadata), result = record(meta?.tool_use_result);
  const input = record(meta?.input) ?? record(meta?.tool_input) ?? (meta?.tool_result ? record(record(meta.block)?.input) : undefined);
  const paths = [result?.filePath ?? meta?.path ?? meta?.file_path ?? input?.file_path ?? input?.path];
  if (Array.isArray(meta?.changes)) for (const change of meta.changes) {
    const c = record(change), kind = record(c?.kind);
    paths.push(kind?.move_path ?? kind?.movePath ?? c?.path);
  }
  for (const p of paths) if (typeof p === 'string' && p && p !== '/dev/null') files.add(p);
  // Native paths win. Otherwise read paired headers, including the old path on deletion.
  if (files.size) return;
  for (const [, from, to] of (item.diff ?? item.text).matchAll(/^--- ([^\t\r\n]+)(?:\t[^\n]*)?\r?\n\+\+\+ ([^\t\r\n]+)/gm)) {
    const path = to === '/dev/null' ? from.replace(/^a\//, '') : to.replace(/^b\//, '');
    if (path && path !== '/dev/null') files.add(path);
  }
}

const itemFacts = new WeakMap<ChatItem, { phase?: Phase; files?: Set<string> }>();
function factsOf(item: ChatItem) {
  let facts = itemFacts.get(item);
  if (!facts) {
    facts = { phase: toolPhase(item) };
    if (facts.phase === 'EDIT' && isChangePhase(phaseOf(item.status))) collectFiles(item, facts.files = new Set<string>());
    itemFacts.set(item, facts);
  }
  return facts;
}

const TapeCell = memo(function TapeCell({ id, phase, label, active, compact, cell, onSelect }: { id: string; phase: string; label: string; active: boolean; compact?: boolean; cell: string; onSelect: (id: string) => void }) {
  const tone = compact
    ? active
      ? ' border-[var(--ink)] bg-[var(--ink)] text-[var(--surface)]'
      : ' border-[var(--border)] bg-[var(--surface)] text-[var(--ink-secondary)] hover:border-[var(--ink-muted)]'
    : active
      ? ' border-[color-mix(in_srgb,var(--chat-accent)_32%,var(--border))] bg-[var(--chat-accent-soft)] font-semibold text-[var(--chat-accent-ink)]'
      : ' border-transparent bg-transparent text-[var(--ink-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]';
  return <button type="button" title={label} aria-label={label} aria-current={active ? 'step' : undefined}
    className={cell + tone}
    onClick={() => onSelect(id)}>{phase}</button>;
});

export type TapeSelection = { id: string };
export function TapeAnchor({ selected, className = '', children }: { selected?: TapeSelection; className?: string; children: ReactNode }) {
  const ref = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (!selected) return;
    const frame = requestAnimationFrame(() => {
      ref.current?.focus({ preventScroll: true });
      ref.current?.scrollIntoView({ block: 'center', inline: 'nearest' });
    });
    return () => cancelAnimationFrame(frame);
  }, [selected]);
  return <div ref={ref} tabIndex={-1} className={'min-w-0 rounded-[7px] outline-none focus:ring-1 focus:ring-[var(--signal)] ' + className}>{children}</div>;
}

interface Props {
  items: ChatItem[];
  approvals?: ApprovalRequest[];
  status: ThreadRunStatus;
  presentationMode?: boolean;
  compact?: boolean;
  ko?: boolean;
  onSelectItem: (itemId: string) => void;
}

const perforations = {
  backgroundImage: 'radial-gradient(circle, var(--border-strong) 1px, transparent 1.4px)',
  backgroundSize: '7px 5px',
};

const TAPE_PAGE = 256;
export default memo(function PunchedTapeStrip({ items, approvals = [], status, presentationMode, compact, ko, onSelectItem }: Props) {
  const rail = useRef<HTMLDivElement>(null), distanceFromEnd = useRef<number | null>(null);
  const [limit, setLimit] = useState(TAPE_PAGE);
  const { events, fileCount } = useMemo(() => {
    const files = new Set<string>();
    const events = items.filter(item => {
      const { phase, files: edited } = factsOf(item);
      edited?.forEach(f => files.add(f));
      return !!phase;
    });
    return { events, fileCount: files.size };
  }, [items]);
  const last = events.at(-1)?.id, start = Math.max(0, events.length - limit);
  // Prepend older steps as the user scrolls left, keeping the same step under the pointer.
  const earlier = () => {
    const el = rail.current;
    if (!el || !start || el.scrollLeft > el.clientWidth || distanceFromEnd.current !== null) return;
    distanceFromEnd.current = el.scrollWidth - el.scrollLeft;
    setLimit(n => n + TAPE_PAGE);
  };
  useLayoutEffect(() => {
    if (rail.current) rail.current.scrollLeft = rail.current.scrollWidth - (distanceFromEnd.current ?? 0);
    distanceFromEnd.current = null;
  }, [last, limit]);
  if (!events.length && !approvals.length) return null;
  const summary = ko ? `${events.length}단계` + (fileCount ? ` · 파일 ${fileCount}개` : '')
    : `${events.length} STEP${events.length === 1 ? '' : 'S'}` + (fileCount ? ` · ${fileCount} FILE${fileCount === 1 ? '' : 'S'}` : '');
  const summaryLabel = ko ? summary : summary.toLowerCase();
  const cell = compact
    ? 'shrink-0 cursor-pointer rounded-[3px] border px-1 py-0.5 text-[9px] font-semibold tracking-[0.04em] focus-visible:outline-1 focus-visible:-outline-offset-2'
    : 'shrink-0 cursor-pointer rounded-[4px] border px-1.5 py-0.5 text-[9.5px] font-medium tracking-[0.02em] transition-colors focus-visible:outline-1 focus-visible:-outline-offset-2';
  const approveCell = compact
    ? cell + ' inline-flex items-center gap-1 border-[var(--signal)] bg-[var(--surface)] text-[var(--ink)] hover:border-[var(--ink-muted)]'
    : 'shrink-0 cursor-pointer inline-flex items-center gap-1 rounded-[4px] border border-[var(--signal)] bg-[color-mix(in_srgb,var(--signal)_10%,var(--surface))] px-2 py-0.5 font-mono text-[10px] font-semibold tracking-[0.03em] text-[var(--ink)] transition-colors hover:bg-[color-mix(in_srgb,var(--signal)_18%,var(--surface))] focus-visible:outline-1 focus-visible:-outline-offset-2';
  return <div role="group" aria-label={`${ko ? '실행 테이프' : 'Execution tape'} · ${summary}`}
    className={'@container flex min-w-0 shrink-0 items-center ' + (compact ? 'gap-2 rounded-[5px] bg-[var(--surface-subtle)] px-1 font-mono' : 'gap-2.5 border-b border-[var(--border)]/60 bg-[var(--chat-canvas)] px-4 py-0.5')}>
    {!compact && <>
      <span className="hidden shrink-0 text-[10.5px] font-medium tabular-nums text-[var(--ink-muted)] @[390px]:inline">{summaryLabel}</span>
      {events.length > 0 && <span aria-hidden="true" className="hidden h-2.5 w-px shrink-0 bg-[var(--border)]/70 @[390px]:inline"/>}
    </>}
    <div className="relative min-w-0 flex-1">
      {compact && <div aria-hidden="true" style={perforations} className="absolute inset-x-0 top-0 h-[5px]"/>}
      <div ref={rail} onScroll={earlier} className={'flex overflow-x-auto overscroll-x-contain ' + (compact ? 'gap-1 py-1.5 [scrollbar-width:thin]' : 'items-center gap-0.5 py-0.5 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden')}>
        {events.slice(start).map((item, i) => {
          const { id } = item, phase = factsOf(item).phase!, title = presentationMode ? undefined : item.title || item.tool_name;
          const active = status === 'running' && id === items.at(-1)?.id;
          const name = ko ? phaseKo[phase] : phase;
          const label = `${start + i + 1} · ${name}` + (title ? ' · ' + title : '');
          return <TapeCell key={id} id={id} phase={name} label={label} active={active} compact={compact} cell={cell} onSelect={onSelectItem}/>;
        })}
      </div>
      {compact && <div aria-hidden="true" style={perforations} className="absolute inset-x-0 bottom-0 h-[5px]"/>}
    </div>
    {approvals.length > 0 && <div className="flex max-w-[55%] shrink-0 gap-1 overflow-x-auto">
      {approvals.map((a, i) => <button key={a.approval_id} type="button" onClick={() => onSelectItem(a.approval_id)}
        title={presentationMode ? undefined : approvalTitle(a, ko)} aria-label={`${ko ? '승인' : 'Approval'} ${i + 1}`}
        className={approveCell}>
        <span aria-hidden="true" className="text-[var(--signal,#ef641f)]">◆</span>{ko ? '승인' : 'APPROVE'}
      </button>)}
    </div>}
  </div>;
});

// Keep prompts, output, metadata and paths out of the rendered tree in Demo.
function anonymousLabel(it: ChatItem, ko: boolean) {
  const phase = toolPhase(it);
  if (phase) return ko ? phaseKo[phase] : phase;
  if (it.role === 'user') return ko ? '입력' : 'INPUT';
  return ko ? kindKo[it.kind] : it.kind.toUpperCase();
}

export function AnonymousTimeline({ items, selected, ko = false, offset = 0 }: { ko?: boolean; items: ChatItem[]; selected?: TapeSelection; offset?: number }) {
  return <div className="space-y-2">{items.map((it, i) =>
    <TapeAnchor key={it.id} selected={it.id === selected?.id ? selected : undefined}>
      <div className="te-well flex items-center gap-3 rounded-[7px] px-3 py-2.5 font-mono text-[11px]">
        <span className="tabular-nums text-[var(--ink-muted)]">{String(offset + i + 1).padStart(2, '0')}</span>
        <span>{anonymousLabel(it, ko)}</span>
        <span className="ml-auto text-[var(--ink-muted)]">{it.plan_steps?.length ? ko ? `${it.plan_steps.length}단계` : `${it.plan_steps.length} STEPS` : '•••'}</span>
      </div>
    </TapeAnchor>)}</div>;
}
