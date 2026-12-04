import { memo, useMemo, type ReactNode } from 'react';
import { Check, Circle, CircleDot, FileText, GitBranch, TriangleAlert } from 'lucide-react';
import type { ChatItem, PlanStep, ProviderKind } from '../../types';
import { LazyMarkdownContent } from '../LazyMarkdownContent';
import { UnifiedDiff } from './DiffDrawer';
import { providerStyle } from './ProviderControlsBar';

const panel = 'min-w-0 space-y-2 rounded-xl border border-[var(--border)] bg-[var(--surface-subtle)] px-3 py-2.5 text-xs';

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

const Block = memo(function Block({ item, provider, ko, children }: {
  item: ChatItem; provider: ProviderKind; ko: boolean; children?: ReactNode;
}) {
  const { kind, text, title } = item;
  const brand = providerStyle[provider];
  switch (kind) {
    case 'message': {
      const userStyle = provider === 'claude'
        ? 'border-l-2 border-amber-600/60 bg-amber-500/5 px-4 py-2.5'
        : provider === 'antigravity' ? 'ml-auto w-fit max-w-[85%] rounded-2xl bg-indigo-500/10 px-4 py-2.5'
        : 'ml-auto w-fit max-w-[85%] rounded-2xl bg-[var(--surface-subtle)] px-4 py-2.5';
      return <article className={item.role === 'user'
        ? userStyle
        : 'space-y-2'}>
        {item.role !== 'user' && <header className="text-[11px] font-semibold text-[var(--ink-muted)]">
          {item.role === 'assistant' ? brand.name : item.role}</header>}
        <LazyMarkdownContent text={text}/>
      </article>;
    }
    case 'reasoning':
      return <details className={panel}><summary className="cursor-pointer font-medium">
        {provider === 'claude' ? (ko ? '사고 과정' : 'Thinking') : provider === 'antigravity'
          ? (ko ? '생각' : 'Thought') : (ko ? '추론' : 'Reasoning')}
      </summary><LazyMarkdownContent compact text={text}/></details>;
    case 'command':
      return <section className="overflow-hidden rounded-lg bg-zinc-900 font-mono text-[11px] text-zinc-100">
        <header className="border-b border-white/15 px-3 py-2 text-zinc-300">{item.command ? '$ ' + item.command : title || 'Terminal'}</header>
        {item.cwd && <p className="truncate px-3 pt-2 text-zinc-400">{item.cwd}</p>}
        <pre className="max-h-96 overflow-auto p-3">{text}</pre>
      </section>;
    case 'file_change':
    case 'diff':
      return <section className={panel}><h3 className="font-semibold">{title || (ko ? '파일 변경' : 'File changes')}</h3>
        <UnifiedDiff diff={item.diff ?? text}/></section>;
    case 'tool_call':
    case 'subagent':
      return <details className={panel} open={children ? true : undefined}>
        <summary className="cursor-pointer"><GitBranch size={13} className="mr-2 inline"/>
          {title || item.tool_name || (kind === 'subagent' ? (ko ? '하위 에이전트' : 'Subagent') : (ko ? '도구 호출' : 'Tool call'))}
          {item.status && <span className="ml-2 text-[var(--ink-muted)]">{item.status}</span>}
        </summary>
        {text && <LazyMarkdownContent compact text={text}/>}
        {item.metadata != null && <pre className="max-h-60 overflow-auto">{JSON.stringify(item.metadata, null, 2)}</pre>}
        {children && <div className="space-y-2 border-l border-[var(--border-strong)] pl-3">{children}</div>}
      </details>;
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
  return <div className="space-y-4">{roots.map(render)}</div>;
}
