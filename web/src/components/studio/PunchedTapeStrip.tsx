import { memo, useLayoutEffect, useMemo, useRef, type ReactNode } from 'react';
import type { ApprovalRequest, ChatItem, JsonValue, ThreadRunStatus } from '../../types';
import { isChangePhase, phaseOf } from './itemPhase';

type Phase = 'PLAN' | 'READ' | 'EDIT' | 'TEST' | 'REPLY';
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

const TapeCell = memo(function TapeCell({ id, phase, label, active, cell, onSelect }: { id: string; phase: Phase; label: string; active: boolean; cell: string; onSelect: (id: string) => void }) {
  return <button type="button" title={label} aria-label={label} aria-current={active ? 'step' : undefined}
    className={cell + (active ? ' border-[var(--ink)] bg-[var(--ink)] text-[var(--surface)]' : ' border-[var(--border)] bg-[var(--surface)] text-[var(--ink-secondary)]')}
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
  onSelectItem: (itemId: string) => void;
}

const perforations = {
  backgroundImage: 'radial-gradient(circle, var(--border-strong) 1px, transparent 1.4px)',
  backgroundSize: '7px 5px',
};

export default memo(function PunchedTapeStrip({ items, approvals = [], status, presentationMode, compact, onSelectItem }: Props) {
  const rail = useRef<HTMLDivElement>(null);
  const { events, fileCount } = useMemo(() => {
    const files = new Set<string>();
    const events = items.flatMap(item => {
      const { phase, files: edited } = factsOf(item);
      if (!phase) return [];
      edited?.forEach(f => files.add(f));
      return [{ id: item.id, phase, title: presentationMode ? undefined : item.title || item.tool_name }];
    });
    return { events, fileCount: files.size };
  }, [items, presentationMode]);
  const last = events.at(-1)?.id;
  useLayoutEffect(() => {
    if (rail.current) rail.current.scrollLeft = rail.current.scrollWidth;
  }, [last]);
  if (!events.length && !approvals.length) return null;
  const summary = `${events.length} STEP${events.length === 1 ? '' : 'S'}` + (fileCount ? ` · ${fileCount} FILE${fileCount === 1 ? '' : 'S'}` : '');
  const cell = 'shrink-0 cursor-pointer rounded-[3px] border font-semibold tracking-[0.04em] hover:border-[var(--ink-muted)] focus-visible:outline-1 focus-visible:-outline-offset-2 ' +
    (compact ? 'px-1 py-0.5 text-[9px]' : 'px-2 py-0.5 text-[10px]');
  return <div role="group" aria-label={`Execution tape · ${summary}`}
    className={'@container flex min-w-0 shrink-0 items-center gap-2 bg-[var(--surface-subtle)] font-mono ' + (compact ? 'rounded-[5px] px-1' : 'border-b border-[var(--border)] px-3')}>
    {!compact && <span className="hidden shrink-0 text-[10px] tabular-nums text-[var(--ink-muted)] @[390px]:inline">{summary}</span>}
    <div className="relative min-w-0 flex-1">
      <div aria-hidden="true" style={perforations} className="absolute inset-x-0 top-0 h-[5px]"/>
      <div ref={rail} className="flex gap-1 overflow-x-auto overscroll-x-contain py-1.5 [scrollbar-width:thin]">
        {events.map(({ id, phase, title }, i) => {
          const active = status === 'running' && id === items.at(-1)?.id;
          const label = `${i + 1} · ${phase}` + (title ? ' · ' + title : '');
          return <TapeCell key={id} id={id} phase={phase} label={label} active={active} cell={cell} onSelect={onSelectItem}/>;
        })}
      </div>
      <div aria-hidden="true" style={perforations} className="absolute inset-x-0 bottom-0 h-[5px]"/>
    </div>
    {approvals.length > 0 && <div className="flex max-w-[55%] gap-1 overflow-x-auto">
      {approvals.map((a, i) => <button key={a.approval_id} type="button" onClick={() => onSelectItem(a.approval_id)}
        title={presentationMode ? undefined : a.title} aria-label={`Approval ${i + 1}`}
        className={cell + ' inline-flex items-center gap-1 border-[var(--signal)] text-[var(--ink)]'}>
        <span aria-hidden="true" className="text-[var(--signal,#ef641f)]">◆</span>APPROVE
      </button>)}
    </div>}
  </div>;
});

// Keep prompts, output, metadata and paths out of the rendered tree in Demo.
export function AnonymousTimeline({ items, selected }: { items: ChatItem[]; selected?: TapeSelection }) {
  return <div className="space-y-2">{items.map((it, i) =>
    <TapeAnchor key={it.id} selected={it.id === selected?.id ? selected : undefined}>
      <div className="te-well flex items-center gap-3 rounded-[7px] px-3 py-2.5 font-mono text-[11px]">
        <span className="tabular-nums text-[var(--ink-muted)]">{String(i + 1).padStart(2, '0')}</span>
        <span>{toolPhase(it) ?? (it.role === 'user' ? 'INPUT' : it.kind.toUpperCase())}</span>
        <span className="ml-auto text-[var(--ink-muted)]">{it.plan_steps?.length ? `${it.plan_steps.length} STEPS` : '•••'}</span>
      </div>
    </TapeAnchor>)}</div>;
}
