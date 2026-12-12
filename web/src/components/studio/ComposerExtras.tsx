import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { AtSign, DollarSign, Ellipsis, File, Folder, Image as ImageIcon, Paperclip, Settings, Slash, X } from 'lucide-react';
import { api } from '../../api';
import type { AttachmentRef, ProviderCapabilities, ProviderKind, SlashCommandInfo, WorkspaceFileEntry } from '../../types';

export const sideCommandFor = (provider: ProviderKind): 'side' | 'btw' => (provider === 'codex' ? 'side' : 'btw');
type Builtin = [[en: string, ko: string], hint?: string, aliases?: string[]];

const S: Record<string, Builtin> = {
  compact: [['Summarize conversation to free context', '대화 요약으로 컨텍스트 확보']],
  plan: [['Plan a task before editing', '수정 전 작업 계획 세우기']],
  diff: [['Inspect changes from this turn', '이번 턴 변경 사항 보기']],
  fork: [['Branch from this conversation', '현재 대화에서 분기']],
  clear: [['Start over with empty context', '컨텍스트를 비우고 새로 시작']],
  copy: [['Copy latest reply', '마지막 답변 복사']],
  export: [['Save conversation as Markdown', 'Markdown으로 저장']],
  effort: [['Set reasoning effort', '추론 강도 설정']],
  mcp: [['List connected MCP servers', '연결된 MCP 서버 보기']],
  skills: [['List available skills', '사용 가능한 스킬 보기']],
  help: [['List available commands', '사용 가능한 명령 보기']],
};

const BUILTINS: Record<ProviderKind, Record<string, Builtin>> = {
  codex: {
    side: [['Start a side conversation', '사이드 대화 시작'], '[question]'],
    review: [['Review current changes', '현재 변경 사항 리뷰'], '[instructions]'],
    compact: S.compact, fork: S.fork, diff: S.diff, new: [['Start a new chat here', '이 폴더에서 새 대화']],
    clear: S.clear, copy: S.copy, export: S.export,
    status: [['Show model, effort, speed and tokens', '모델·강도·속도·토큰 보기']],
    usage: [['Show token usage and limits', '토큰 사용량과 한도 보기']],
    mcp: S.mcp, skills: S.skills, worktree: [['New chat in isolated Git worktree', '격리된 Git Worktree에서 새 대화']], help: S.help,
  },
  claude: {
    btw: [['Ask a side question without interrupting', '중단 없이 사이드 질문'], '[question]'],
    compact: [S.compact[0], '[instructions]'], clear: [S.clear[0], undefined, ['reset', 'new']], plan: [S.plan[0], '[prompt]'],
    'security-review': [['Security review of pending changes', '변경 사항 보안 점검']],
    'code-review': [['Review current changes for bugs', '변경 사항 버그 리뷰']],
    ultrareview: [['Deep multi-agent review in cloud', '클라우드 심층 멀티 에이전트 리뷰']],
    context: [['Inspect context usage', '컨텍스트 사용량 보기']],
    usage: [['Show plan usage and session stats', '요금제 사용량·비용·통계 보기'], undefined, ['cost', 'stats']],
    status: [['Show model, permission mode and tokens', '모델·권한·토큰 보기']],
    effort: [S.effort[0], '[level]'], fast: [['Toggle fast mode', '빠른 모드 전환']],
    diff: S.diff, fork: S.fork, branch: S.fork, export: S.export, mcp: S.mcp, skills: S.skills,
    init: [['Write CLAUDE.md for this repo', '저장소의 CLAUDE.md 작성']], help: S.help,
  },
  antigravity: {
    btw: [['Ask a side question without interrupting', '중단 없이 사이드 질문'], '[question]'],
    goal: [['Set a goal to work toward', '달성할 목표 설정'], '[goal]'],
    compact: S.compact, plan: [S.plan[0], '[prompt]'],
    browser: [['Use browser for this task', '브라우저 사용']], computer: [['Use computer for this task', '컴퓨터 제어 사용']],
    'grill-me': [['Stress-test plan with questions', '작업 전 계획 검증 질문']], teamwork: [['Work as a team of agents', '에이전트 팀으로 작업']],
    learn: [['Save lessons for next time', '배운 내용 기록']], boost: [['Put more effort into task', '더 많은 노력 투입']],
    schedule: [['Run task on a schedule', '작업 예약 실행']], diff: S.diff, fork: S.fork, clear: S.clear, copy: S.copy,
    usage: [['Show usage and limits', '사용량과 한도 보기'], undefined, ['quota']], skills: S.skills,
    swarm: [['Run parallel agent swarm', '병렬 에이전트 스웜 실행']], automation: [['Manage automations', '자동화 관리']], help: S.help,
  },
};

const FOREIGN: Record<ProviderKind, string[]> = { codex: ['btw'], claude: ['side', 'review'], antigravity: ['side', 'status'] };
const SOURCE_LABEL = { builtin: ['Built-in', '기본'], project: ['Project', '프로젝트'], skill: ['Skill', '스킬'] };
const GROUP_ORDER = ['builtin', 'project', 'skill'] as const;
const cache = new Map<string, { expires: number; commands: SlashCommandInfo[] }>(), requests = new Map<string, Promise<SlashCommandInfo[]>>();

function catalog(key: string, provider: ProviderKind, cwd?: string) {
  const hit = cache.get(key); if (hit && hit.expires > Date.now()) return Promise.resolve(hit.commands);
  const pending = requests.get(key); if (pending) return pending;
  const req = api.getHarnessCommands(provider, cwd).then(commands => {
    if (!Array.isArray(commands)) throw Error('Invalid command catalog');
    cache.delete(key); if (cache.size >= 64) cache.delete(cache.keys().next().value!);
    cache.set(key, { expires: Date.now() + 60_000, commands }); return commands;
  }).finally(() => requests.delete(key));
  requests.set(key, req); return req;
}

interface Suggestion { text: string; description: string; group: keyof typeof SOURCE_LABEL | 'file'; directory?: boolean; hint?: string; aliases?: string[]; alias?: string; }

function commandOptions(provider: ProviderKind, cap: ProviderCapabilities | undefined, commands: SlashCommandInfo[] | undefined, ko: boolean, privacy: boolean) {
  const known = BUILTINS[provider], options = new Map<string, Suggestion>();
  const add = (name: string, trigger: string, group: keyof typeof SOURCE_LABEL, info?: SlashCommandInfo) => {
    const bare = name.replace(/^[/$]/, ''), text = trigger + bare;
    if (!bare || (trigger === '$' && provider !== 'codex') || (privacy && group !== 'builtin')) return;
    if (group === 'builtin' && (FOREIGN[provider].includes(bare) || (provider === 'antigravity' && !Object.hasOwn(known, bare)) || (trigger === '/' && info?.execution === 'local' && !known[bare]))) return;
    const local = group === 'builtin' && trigger === '/' ? known[bare] : undefined;
    options.set(text, { text, group, description: (ko && local?.[0][1]) || info?.description || local?.[0][0] || '', hint: info?.argument_hint || local?.[1], aliases: info?.aliases?.length ? info.aliases : local?.[2] });
  };
  for (const name of Object.keys(known)) add(name, '/', 'builtin');
  const entries = commands?.length ? commands : cap?.slash_command_entries;
  if (entries?.length) for (const c of entries) add(c.name, c.trigger === '$' ? '$' : '/', c.source === 'builtin' || c.source === 'project' ? c.source : 'skill', c);
  else for (const name of cap?.slash_commands ?? []) add(name, name.startsWith('$') ? '$' : '/', name.startsWith('$') ? 'skill' : 'builtin');
  return GROUP_ORDER.flatMap(g => [...options.values()].filter(o => o.group === g));
}

function matchCommand(option: Suggestion, token: string, names: Set<string>): Suggestion | undefined {
  const typed = token.toLowerCase();
  if (option.text.toLowerCase().startsWith(typed)) return option;
  const alias = option.aliases?.map(a => option.text[0] + a).find(a => a.toLowerCase().startsWith(typed) && !names.has(a));
  return alias ? { ...option, alias } : undefined;
}
function tokenAt(draft: string, caret: number, provider: ProviderKind, filesAllowed: boolean) {
  const before = draft.slice(0, caret), m = before.match(/^(\/\S*)$/) ?? before.match(/(?:^|\s)([@$][^\s]*)$/);
  if (!m) return null;
  const token = m[1];
  if ((token[0] === '@' && !filesAllowed) || (token[0] === '$' && provider !== 'codex')) return null;
  return { token, start: caret - token.length, end: caret + (draft.slice(caret).match(/^\S*/)?.[0].length ?? 0) };
}

const TOOL_CLS = 'inline-flex size-7 cursor-pointer items-center justify-center rounded-[5px] text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] focus-visible:outline-current disabled:opacity-35';
const toolLabels = (ko: boolean) => ({ slash: ko ? '슬래시 명령' : 'Slash commands', skill: ko ? '스킬 ($)' : 'Skills ($)', file: ko ? '파일 언급' : 'Mention file' });

export function useComposerPicker(field: React.RefObject<HTMLTextAreaElement | null>, draft: string, setDraft: (value: string) => void, provider: ProviderKind, cwd: string | null | undefined, cap: ProviderCapabilities | undefined, privacy: boolean, ko: boolean, locked: boolean) {
  const id = useId(), selection = useRef<number | null>(null);
  const [ui, setUi] = useState({ caret: draft.length, dismissed: false, highlight: -1 });
  const [remote, setRemote] = useState<{ key: string; commands: SlashCommandInfo[] }>(), [files, setFiles] = useState<{ cwd: string; token: string; entries: WorkspaceFileEntry[]; failed: boolean }>();
  useLayoutEffect(() => { if (selection.current === null) return; field.current?.focus(); field.current?.setSelectionRange(selection.current, selection.current); selection.current = null; });
  const filesAllowed = !!cwd && !privacy, match = !ui.dismissed && !locked ? tokenAt(draft, ui.caret, provider, filesAllowed) : null;
  const token = match?.token ?? '', fileToken = token.startsWith('@') ? token : '', commandOpen = !!token && !fileToken;
  const catalogCwd = privacy ? undefined : cwd || undefined, key = JSON.stringify([provider, catalogCwd]);
  useEffect(() => {
    if (!commandOpen) return;
    let alive = true;
    catalog(key, provider, catalogCwd).then(commands => { if (alive) setRemote({ key, commands }); }, () => { if (alive) setRemote(undefined); });
    return () => { alive = false; };
  }, [key, provider, catalogCwd, commandOpen]);
  useEffect(() => {
    if (!fileToken || !cwd) return;
    let alive = true;
    const timer = window.setTimeout(() => {
      api.getHarnessFiles(cwd, fileToken.slice(1)).then(entries => { if (alive) setFiles({ cwd, token: fileToken, entries, failed: false }); }, () => { if (alive) setFiles({ cwd, token: fileToken, entries: [], failed: true }); });
    }, 120);
    return () => { clearTimeout(timer); alive = false; };
  }, [fileToken, cwd]);
  const commands = useMemo(() => commandOptions(provider, cap, remote?.key === key ? remote.commands : undefined, ko, privacy), [provider, cap, remote, key, ko, privacy]);
  const commandNames = useMemo(() => new Set(commands.map(c => c.text)), [commands]);
  const fileResult = files?.cwd === cwd && files?.token === fileToken ? files : undefined;
  const options = useMemo<Suggestion[]>(() => fileToken ? (fileResult?.entries ?? []).map(e => ({ text: '@' + e.path, group: 'file', directory: e.is_dir, description: '' })) : commandOpen ? commands.flatMap(c => matchCommand(c, token, commandNames) ?? []) : [], [fileToken, fileResult, commandOpen, commands, token, commandNames]);
  const selected = Math.min(ui.highlight, options.length - 1);
  const insert = useCallback((start: number, end: number, text: string, cursor: number, dismissed: boolean) => { selection.current = cursor; setDraft(draft.slice(0, start) + text + draft.slice(end)); setUi({ caret: cursor, dismissed, highlight: -1 }); }, [draft, setDraft]);
  const complete = (opt: Suggestion) => { if (match) insert(match.start, match.end + (draft[match.end] === ' ' ? 1 : 0), opt.text + ' ', match.start + opt.text.length + 1, true); };
  const trigger = useCallback((sym: '/' | '$' | '@') => {
    if (sym === '/') { insert(0, 0, draft.startsWith('/') ? '' : /^\S/.test(draft) ? '/ ' : '/', 1, false); return; }
    const start = field.current?.selectionStart ?? draft.length, end = field.current?.selectionEnd ?? start;
    const prefix = start && !/\s/.test(draft[start - 1]) ? ' ' + sym : sym, gap = end < draft.length && !/\s/.test(draft[end]) ? ' ' : '';
    insert(start, end, prefix + gap, start + prefix.length, false);
  }, [draft, field, insert]);
  function onKeyDown(e: React.KeyboardEvent<HTMLTextAreaElement>) {
    if (!match || e.shiftKey || e.metaKey || e.ctrlKey || e.altKey) return false;
    if (e.key === 'Escape') setUi(s => ({ ...s, dismissed: true }));
    else if (!options.length) { if (e.key !== 'Enter' || !fileToken || fileResult) return false; }
    else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      const next = e.key === 'ArrowDown' ? (ui.highlight + 1) % options.length : (ui.highlight <= 0 ? options.length - 1 : selected - 1);
      setUi(s => ({ ...s, highlight: next })); document.getElementById(`${id}-${next}`)?.scrollIntoView({ block: 'nearest' });
    } else if (e.key === 'Tab' || e.key === 'Enter') {
      const typed = draft.trim(), exact = (n?: string) => n === typed || (typed.startsWith('/') && n?.toLowerCase() === typed.toLowerCase());
      if (e.key === 'Enter' && ui.highlight < 0 && !fileToken && options.some(o => exact(o.text) || exact(o.alias))) return false;
      complete(options[Math.max(0, selected)]);
    } else return false;
    e.preventDefault(); return true;
  }
  const labels = toolLabels(ko), open = options.length > 0 || !!fileToken;
  return {
    onKeyDown, onEdit: (el: HTMLTextAreaElement) => { setDraft(el.value); setUi({ caret: el.selectionStart, dismissed: false, highlight: -1 }); },
    onSelect: (el: HTMLTextAreaElement) => setUi(s => ({ ...s, caret: el.selectionStart })), dismiss: () => setUi(s => ({ ...s, dismissed: true })),
    aria: { 'aria-autocomplete': 'list' as const, 'aria-controls': open ? id : undefined, 'aria-activedescendant': selected >= 0 ? `${id}-${selected}` : undefined },
    tools: { provider, locked, privacy, filesAllowed, ko, trigger },
    popup: open && <div role="listbox" id={id} aria-label={fileToken ? labels.file : token.startsWith('$') ? labels.skill : labels.slash}
      className="absolute bottom-full left-2 z-20 mb-2 max-h-64 w-96 max-w-[calc(100%-1rem)] overflow-auto rounded-[8px] border border-[var(--border-strong)] bg-[var(--surface)] p-1 shadow-lg">
      {options.map((o, i) => <div key={o.text}>
        {o.group !== 'file' && options[i - 1]?.group !== o.group && <div className="px-2 pb-0.5 pt-1.5"><span className="rounded-[4px] bg-[var(--surface-subtle)] px-1.5 py-0.5 font-mono text-[9.5px] font-semibold uppercase tracking-[0.04em] text-[var(--ink-muted)]">{SOURCE_LABEL[o.group][ko ? 1 : 0]}</span></div>}
        <button type="button" role="option" id={`${id}-${i}`} aria-selected={i === selected} tabIndex={-1} onMouseDown={e => e.preventDefault()} onClick={() => complete(o)} title={o.description || o.text}
          className="flex w-full items-center gap-2 rounded-[5px] px-2 py-1.5 text-left text-xs hover:bg-[var(--surface-hover)] aria-selected:bg-[var(--surface-hover)]">
          {o.group === 'file' && (o.directory ? <Folder size={13} className="shrink-0"/> : <File size={13} className="shrink-0"/>)}
          <span className="break-all font-mono">{fileToken ? o.text.slice(1) : o.alias ?? o.text}</span>
          {o.alias && <span className="shrink-0 font-mono text-[11px] text-[var(--ink-muted)]">→ {o.text}</span>}
          {o.hint && <span className="shrink-0 font-mono text-[11px] text-[var(--ink-muted)]">{o.hint}</span>}
          {o.description && <span className="min-w-0 truncate text-[11px] text-[var(--ink-muted)]">{o.description}</span>}
        </button>
      </div>)}
      {!options.length && <p role="status" className="px-2 py-1.5 text-xs text-[var(--ink-muted)]">{!fileResult ? (ko ? '검색 중…' : 'Searching…') : fileResult.failed ? (ko ? '파일 검색 실패' : 'File search failed') : (ko ? '검색 결과 없음' : 'No matching files')}</p>}
    </div>,
  };
}

// Position against the pane header or form so the panel stays within its split.
export function ControlsPopover({ ko, header = false, children }: { ko: boolean; header?: boolean; children: React.ReactNode }) {
  const [open, setOpen] = useState(false);
  const panelId = useId(), host = useRef<HTMLDivElement>(null), trigger = useRef<HTMLButtonElement>(null);
  const label = header ? (ko ? '대화 도구' : 'Conversation tools') : (ko ? '설정' : 'Controls');
  useEffect(() => {
    if (!open) return;
    const away = (e: Event) => { if (!host.current?.contains(e.target as Node)) setOpen(false); };
    document.addEventListener('pointerdown', away);
    document.addEventListener('focusin', away);
    return () => { document.removeEventListener('pointerdown', away); document.removeEventListener('focusin', away); };
  }, [open]);
  return <div ref={host} className="shrink-0" onKeyDown={e => {
    if (!open || e.key !== 'Escape') return;
    e.preventDefault(); e.stopPropagation(); setOpen(false); trigger.current?.focus();
  }}>
    <button ref={trigger} type="button" aria-expanded={open} aria-controls={panelId} aria-label={label} title={label}
      className="te-key inline-flex h-7 cursor-pointer items-center gap-1 rounded-[6px] px-2 text-[11px] font-medium aria-expanded:text-[var(--signal)]"
      onClick={() => setOpen(v => !v)}>{header ? <Ellipsis size={14}/> : <><Settings size={13}/>{label}</>}</button>
    <div id={panelId} role="group" aria-label={label} hidden={!open} data-controls-open={open || undefined}
      onClick={e => {
        if (e.target instanceof Element && e.target.closest('button') && !e.target.closest('[role="switch"]')) setOpen(false);
      }}
      className={'absolute z-30 max-h-[min(42vh,20rem)] max-w-[calc(100%-1rem)] overflow-auto rounded-[7px] border border-[var(--border-strong)] bg-[var(--surface)] p-2 shadow-xl ' +
        (header ? 'right-2 top-full mt-1 w-60' : 'bottom-full left-2 mb-2 w-80')}>
      <div className={header
        ? 'flex flex-col items-stretch gap-0.5 [&>button]:justify-start [&>button]:gap-2 [&>button]:text-left [&>button]:after:content-[attr(aria-label)] [&>button[role=switch]]:h-auto [&>button[role=switch]]:py-1.5'
        : 'flex flex-wrap items-center gap-1.5'}>{children}</div>
    </div>
  </div>;
}

export function ComposerToolbar({ tools: { provider, locked, privacy, filesAllowed, ko, trigger }, attach }: { tools: ReturnType<typeof useComposerPicker>['tools']; attach: React.ReactNode }) {
  const labels = toolLabels(ko);
  return <>
    {([[true, locked, labels.slash, '/', <Slash size={14}/>], [provider === 'codex', locked || privacy, labels.skill, '$', <DollarSign size={14}/>], [filesAllowed, locked, labels.file, '@', <AtSign size={14}/>]] as [boolean, boolean, string, '/' | '$' | '@', React.ReactNode][])
      .map(([show, off, lbl, sym, icon]) => show && <button key={sym} type="button" disabled={off} title={lbl} aria-label={lbl} className={TOOL_CLS} onClick={() => trigger(sym)}>{icon}</button>)}
    {attach}
  </>;
}

export interface ComposedTurn { prompt: string; attachments?: AttachmentRef[] }
export const composeTurn = (prompt: string, images: AttachmentRef[]): ComposedTurn => (images.length ? { prompt, attachments: images } : { prompt });
export const flattenTurn = ({ prompt, attachments = [] }: ComposedTurn) => [...attachments.map(img => `[Attached image: ${img.path}]`), prompt].filter(Boolean).join('\n');

interface ImageChip { id: number; name: string; mime: string; preview: string; path?: string }
const readBase64 = (file: File) => new Promise<string>((resolve, reject) => { const r = new FileReader(); r.onload = () => resolve(String(r.result).split(',')[1]); r.onerror = () => reject(r.error); r.readAsDataURL(file); });

export function useComposerImages(ko: boolean, privacy: boolean, onError: (message: string) => void) {
  const input = useRef<HTMLInputElement>(null), nextId = useRef(0), urls = useRef(new Map<number, string>()), [chips, setChips] = useState<ImageChip[]>([]);
  useEffect(() => { const m = urls.current; return () => { m.forEach(u => URL.revokeObjectURL(u)); m.clear(); }; }, []);
  const remove = (id: number) => { const u = urls.current.get(id); if (u) URL.revokeObjectURL(u); urls.current.delete(id); setChips(p => p.filter(c => c.id !== id)); };
  const clearSent = useCallback(() => { urls.current.forEach(u => URL.revokeObjectURL(u)); urls.current.clear(); setChips([]); }, []);
  async function upload(file: File) {
    if (!file.type.startsWith('image/') || !file.size || file.size > 10 * 1024 * 1024) { onError(ko ? '10MB 이하의 이미지 파일을 선택하세요.' : 'Choose an image file up to 10 MB.'); return; }
    const id = ++nextId.current, preview = URL.createObjectURL(file);
    urls.current.set(id, preview); setChips(p => [...p, { id, preview, name: file.name, mime: file.type }]);
    try {
      const data_base64 = await readBase64(file); if (!urls.current.has(id)) return;
      const res = await api.uploadAttachment({ name: file.name, mime: file.type, data_base64 });
      if (urls.current.has(id)) setChips(p => p.map(c => (c.id === id ? { ...c, path: res.path, name: res.name } : c)));
    } catch { if (urls.current.has(id)) { remove(id); onError(ko ? '이미지 업로드 실패. 다시 첨부해 주세요.' : 'Image upload failed. Attach again.'); } }
  }
  const attachments = useMemo(() => chips.flatMap((c): AttachmentRef[] => (c.path ? [{ path: c.path, mime: c.mime }] : [])), [chips]);
  const label = ko ? '이미지 첨부' : 'Attach image';
  return {
    pending: chips.some(c => !c.path), hasImages: chips.length > 0, attachments, clearSent,
    events: {
      onPaste: (e: React.ClipboardEvent) => { const imgs = Array.from(e.clipboardData.items).filter(it => it.kind === 'file' && it.type.startsWith('image/')); if (!imgs.length) return; e.preventDefault(); for (const it of imgs) { const f = it.getAsFile(); if (f) void upload(f); } },
      onDragOver: (e: React.DragEvent) => { if (e.dataTransfer.types.includes('Files')) e.preventDefault(); },
      onDrop: (e: React.DragEvent) => { if (!e.dataTransfer.files.length) return; e.preventDefault(); Array.from(e.dataTransfer.files).forEach(f => void upload(f)); },
    },
    button: <><button type="button" title={label} aria-label={label} onClick={() => input.current?.click()} className={TOOL_CLS}><Paperclip size={15}/></button>
      <input hidden ref={input} type="file" multiple accept="image/*" onChange={e => { Array.from(e.currentTarget.files ?? []).forEach(f => void upload(f)); e.currentTarget.value = ''; }}/></>,
    previews: chips.length > 0 && <ul className="mb-2 flex max-h-24 flex-wrap gap-1.5 overflow-y-auto">{chips.map(c => <li key={c.id} aria-busy={!c.path} className="flex max-w-52 items-center gap-1.5 rounded-[6px] border border-[var(--border)] bg-[var(--surface-subtle)] px-1.5 py-1 text-xs">
      {privacy ? <ImageIcon size={14}/> : <img src={c.preview} alt="" className="size-7 rounded-[4px] object-cover"/>}
      <span className="truncate">{privacy ? (ko ? '이미지' : 'Image') : c.name}</span>
      {!c.path && <span role="status" aria-label={ko ? '업로드 중' : 'Uploading'}>…</span>}
      <button type="button" aria-label={ko ? '첨부 제거' : 'Remove attachment'} onClick={() => remove(c.id)} className="rounded p-1 hover:bg-[var(--surface-hover)]"><X size={12}/></button>
    </li>)}</ul>,
  };
}
