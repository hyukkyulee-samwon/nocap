import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { AtSign, DollarSign, File, Folder, Image as ImageIcon, Paperclip, Slash, X } from 'lucide-react';
import { api } from '../../api';
import type { AttachmentRef, ProviderCapabilities, ProviderKind, SlashCommandInfo, WorkspaceFileEntry } from '../../types';

/** Each app's own word for a side conversation: Codex forks with `/side`, Claude and Antigravity ask with `/btw`. */
export const sideCommandFor = (provider: ProviderKind): 'side' | 'btw' => provider === 'codex' ? 'side' : 'btw';

type Text = [en: string, ko: string];
/** A built-in the composer knows without asking the daemon. */
interface Builtin { text: Text; hint?: string; aliases?: string[] }

// Wording the apps share. Which app offers which command is decided per provider below.
const shared = {
  compact: ['Summarize the conversation to free up context', '대화를 요약해 컨텍스트 확보'],
  plan: ['Plan a task before editing', '수정 전에 작업 계획 세우기'],
  diff: ['Inspect changes from this turn', '이번 턴의 변경 사항 보기'],
  fork: ['Branch from this conversation', '현재 대화에서 분기'],
  clear: ['Start over with an empty context', '컨텍스트를 비우고 새로 시작'],
  copy: ['Copy the latest reply', '마지막 답변 복사'],
  export: ['Save this conversation as Markdown', '대화를 Markdown으로 저장'],
  effort: ['Set the reasoning effort', '추론 강도 설정'],
  mcp: ['List connected MCP servers', '연결된 MCP 서버 보기'],
  skills: ['List available skills', '사용 가능한 스킬 보기'],
  help: ['List available commands', '사용 가능한 명령 보기'],
} satisfies Record<string, Text>;

// One table per app, in menu order. Nothing is shared between them, so a command
// can only appear in the app that really has it: `/side` is Codex's, `/btw` is not.
const builtins: Record<ProviderKind, Record<string, Builtin>> = {
  codex: {
    side: { text: ['Start a side conversation', '사이드 대화 시작 (임시 분기)'], hint: '[question]' },
    review: { text: ['Review the current changes', '현재 변경 사항 리뷰'], hint: '[instructions]' },
    compact: { text: shared.compact },
    fork: { text: ['Fork this conversation into a new thread', '현재 대화를 새 스레드로 분기'] },
    diff: { text: shared.diff },
    new: { text: ['Start a new conversation here', '이 폴더에서 새 대화 시작'] },
    clear: { text: shared.clear },
    copy: { text: shared.copy },
    export: { text: shared.export },
    status: { text: ['Show model, effort, speed tier and token usage', '모델·추론 강도·속도 등급·토큰 사용량 보기'] },
    usage: { text: ['Show session token usage and limits', '세션 토큰 사용량과 한도 보기'] },
    mcp: { text: ['List configured MCP tools', '설정된 MCP 도구 보기'] },
    skills: { text: shared.skills },
    worktree: { text: ['Start a new chat in an isolated Git worktree', '격리된 Git Worktree에서 새 대화 시작'] },
    help: { text: shared.help },
  },
  claude: {
    btw: { text: ['Ask a side question without interrupting Claude', '작업 중단 없이 사이드 질문'], hint: '[question]' },
    compact: { text: shared.compact, hint: '[instructions]' },
    clear: { text: shared.clear, aliases: ['reset', 'new'] },
    plan: { text: shared.plan, hint: '[prompt]' },
    'security-review': { text: ['Check pending changes for security issues', '변경 사항 보안 점검'] },
    'code-review': { text: ['Review the current changes for bugs', '현재 변경 사항의 버그 리뷰'] },
    ultrareview: { text: ['Run a deep multi-agent review in the cloud', '클라우드에서 심층 멀티 에이전트 리뷰 실행'] },
    context: { text: ['Inspect context usage', '컨텍스트 사용량 보기'] },
    usage: { text: ['Show plan usage, session cost and stats', '요금제 사용량·세션 비용·통계 보기'], aliases: ['cost', 'stats'] },
    status: { text: ['Show model, permission mode, and token usage', '모델·권한 모드·토큰 사용량 보기'] },
    effort: { text: shared.effort, hint: '[level]' },
    fast: { text: ['Toggle fast mode', '빠른 모드 전환'] },
    diff: { text: shared.diff },
    fork: { text: shared.fork },
    branch: { text: ['Branch this conversation into a new one', '현재 대화를 새 대화로 분기'] },
    export: { text: shared.export },
    mcp: { text: shared.mcp },
    skills: { text: shared.skills },
    init: { text: ['Write a CLAUDE.md for this repo', '이 저장소의 CLAUDE.md 작성'] },
    help: { text: shared.help },
  },
  antigravity: {
    btw: { text: ['Ask a side question without interrupting the current task', '현재 작업 중단 없이 사이드 질문'], hint: '[question]' },
    goal: { text: ['Set a goal to work toward', '달성할 목표 설정'], hint: '[goal]' },
    compact: { text: shared.compact },
    plan: { text: shared.plan, hint: '[prompt]' },
    browser: { text: ['Use the browser for this task', '이 작업에 브라우저 사용'] },
    computer: { text: ['Use the computer for this task', '이 작업에 컴퓨터 제어 사용'] },
    'grill-me': { text: ['Get questioned on the plan before work starts', '작업 전에 계획을 질문으로 검증'] },
    teamwork: { text: ['Work on the task as a team of agents', '에이전트 팀으로 작업'] },
    learn: { text: ['Keep what was learned for next time', '배운 내용을 다음 작업을 위해 기록'] },
    boost: { text: ['Put more effort into this task', '이 작업에 더 많은 노력 투입'] },
    schedule: { text: ['Run a task on a schedule', '작업 예약 실행'] },
    diff: { text: shared.diff },
    fork: { text: shared.fork },
    clear: { text: shared.clear },
    copy: { text: shared.copy },
    usage: { text: ['Show usage and limits', '사용량과 한도 보기'], aliases: ['quota'] },
    skills: { text: shared.skills },
    swarm: { text: ['Run a swarm of parallel agents', '병렬 에이전트 스웜 실행'] },
    automation: { text: ['Manage automations', '자동화 관리'] },
    help: { text: shared.help },
  },
};
// Another app's built-ins. A daemon that still lists one is not echoed here;
// a project command or skill of the same name is the user's own and stays.
const foreign: Record<ProviderKind, string[]> = {
  codex: ['btw'], claude: ['side', 'review'], antigravity: ['side', 'status'],
};
const sourceLabel = {
  builtin: ['Built-in', '기본'], project: ['Project', '프로젝트'], skill: ['Skill', '스킬'],
};
const groupOrder = ['builtin', 'project', 'skill'] as const;
const cache = new Map<string, { expires: number; commands: SlashCommandInfo[] }>();
const requests = new Map<string, Promise<SlashCommandInfo[]>>();

function catalog(key: string, provider: ProviderKind, cwd?: string) {
  const hit = cache.get(key);
  if (hit && hit.expires > Date.now()) return Promise.resolve(hit.commands);
  const pending = requests.get(key);
  if (pending) return pending;
  const request = api.getHarnessCommands(provider, cwd).then(commands => {
    if (!Array.isArray(commands)) throw new Error('Invalid command catalog');
    cache.delete(key);
    const oldest = cache.keys().next();
    if (cache.size >= 64 && !oldest.done) cache.delete(oldest.value);
    cache.set(key, { expires: Date.now() + 60_000, commands });
    return commands;
  }).finally(() => requests.delete(key));
  requests.set(key, request);
  return request;
}

interface Suggestion {
  text: string;
  description: string;
  group: keyof typeof sourceLabel | 'file';
  directory?: boolean;
  /** Shown beside the name, e.g. `[question]`. */
  hint?: string;
  aliases?: string[];
  /** The alias that was typed, when that is how this command matched. */
  alias?: string;
}

function commandOptions(provider: ProviderKind, cap: ProviderCapabilities | undefined,
  commands: SlashCommandInfo[] | undefined, ko: boolean, privacy: boolean) {
  const known = builtins[provider];
  const options = new Map<string, Suggestion>();
  const add = (name: string, trigger: string, group: keyof typeof sourceLabel, info?: SlashCommandInfo) => {
    const bare = name.replace(/^[/$]/, '');
    const text = trigger + bare;
    if (!bare || (trigger === '$' && provider !== 'codex') || (privacy && group !== 'builtin')) return;
    if (group === 'builtin' && foreign[provider].includes(bare)) return;
    // Older agy catalogs also advertise interactive commands as passthrough.
    if (provider === 'antigravity' && group === 'builtin' && !Object.hasOwn(known, bare)) return;
    // Hide TUI-only local built-ins that this GUI does not implement, so selecting one
    // never sends literal `/stop` or `/ps` text as a billed prompt turn.
    if (group === 'builtin' && trigger === '/' && info?.execution === 'local' && !known[bare]) return;
    const local = group === 'builtin' && trigger === '/' ? known[bare] : undefined;
    // The daemon's wording wins. Korean comes from the table, the only translation there is.
    const description = (ko && local?.text[1]) || info?.description || local?.text[0] || '';
    options.set(text, { text, group, description, hint: info?.argument_hint || local?.hint,
      aliases: info?.aliases?.length ? info.aliases : local?.aliases });
  };
  for (const name of Object.keys(known)) add(name, '/', 'builtin');
  const entries = commands?.length ? commands : cap?.slash_command_entries;
  if (entries?.length) {
    for (const c of entries) add(c.name, c.trigger === '$' ? '$' : '/', c.source === 'builtin' || c.source === 'project' ? c.source : 'skill', c);
  } else {
    // An older daemon names its commands and says nothing more about them.
    for (const name of cap?.slash_commands ?? []) add(name, name.startsWith('$') ? '$' : '/', name.startsWith('$') ? 'skill' : 'builtin');
  }
  return groupOrder.flatMap(group => [...options.values()].filter(o => o.group === group));
}

/** A command the typed token reaches: by its name, or by an alias (`/cost` finds `/usage`). */
function matchCommand(option: Suggestion, token: string, names: Set<string>): Suggestion | undefined {
  const typed = token.toLowerCase();
  if (option.text.toLowerCase().startsWith(typed)) return option;
  // An alias the catalog also lists as a command of its own is already in the menu under that name.
  const alias = option.aliases?.map(a => option.text[0] + a).find(a => a.toLowerCase().startsWith(typed) && !names.has(a));
  return alias ? { ...option, alias } : undefined;
}

function tokenAt(draft: string, caret: number, provider: ProviderKind, filesAllowed: boolean) {
  const before = draft.slice(0, caret);
  const match = before.match(/^(\/\S*)$/) ?? before.match(/(?:^|\s)([@$][^\s]*)$/);
  if (!match) return null;
  const token = match[1];
  if ((token[0] === '@' && !filesAllowed) || (token[0] === '$' && provider !== 'codex')) return null;
  return { token, start: caret - token.length, end: caret + (draft.slice(caret).match(/^\S*/)?.[0].length ?? 0) };
}

const toolClass = 'inline-flex size-7 items-center justify-center rounded-md text-[var(--ink-secondary)] hover:bg-[var(--surface-hover)] focus-visible:outline-current disabled:opacity-35';
const toolLabels = (ko: boolean) => ({
  slash: ko ? '슬래시 명령' : 'Slash commands',
  skill: ko ? '스킬 ($)' : 'Skills ($)',
  file: ko ? '파일 언급' : 'Mention file',
});

export function useComposerPicker(field: React.RefObject<HTMLTextAreaElement | null>, draft: string,
  setDraft: (value: string) => void, provider: ProviderKind, cwd: string | null | undefined,
  cap: ProviderCapabilities | undefined, privacy: boolean, ko: boolean, locked: boolean) {
  const id = useId();
  const [caret, setCaret] = useState(draft.length);
  const [dismissed, setDismissed] = useState(false);
  const [highlight, setHighlight] = useState(-1);
  const [remote, setRemote] = useState<{ key: string; commands: SlashCommandInfo[] }>();
  const [files, setFiles] = useState<{ cwd: string; token: string; entries: WorkspaceFileEntry[]; failed: boolean }>();
  const selection = useRef<number | null>(null);
  useLayoutEffect(() => {
    if (selection.current !== null) {
      field.current?.focus();
      field.current?.setSelectionRange(selection.current, selection.current);
      selection.current = null;
    }
  });
  const filesAllowed = !!cwd && !privacy;
  const match = !dismissed && !locked ? tokenAt(draft, caret, provider, filesAllowed) : null;
  const token = match?.token ?? '';
  const fileToken = token.startsWith('@') ? token : '';
  const commandOpen = !!token && !fileToken;
  const catalogCwd = privacy ? undefined : cwd || undefined;
  const key = JSON.stringify([provider, catalogCwd]);
  useEffect(() => {
    if (!commandOpen) return;
    let current = true;
    catalog(key, provider, catalogCwd).then(commands => {
      if (current) setRemote({ key, commands });
    }, () => { if (current) setRemote(undefined); });
    return () => { current = false; };
  }, [key, provider, catalogCwd, commandOpen]);

  useEffect(() => {
    if (!fileToken || !cwd) return;
    let current = true;
    const timer = window.setTimeout(() => {
      api.getHarnessFiles(cwd, fileToken.slice(1)).then(entries => {
        if (current) setFiles({ cwd, token: fileToken, entries, failed: false });
      }, () => { if (current) setFiles({ cwd, token: fileToken, entries: [], failed: true }); });
    }, 120);
    return () => { window.clearTimeout(timer); current = false; };
  }, [fileToken, cwd]);

  const commands = useMemo(() => commandOptions(provider, cap, remote?.key === key ? remote.commands : undefined, ko, privacy),
    [provider, cap, remote, key, ko, privacy]);
  const commandNames = useMemo(() => new Set(commands.map(c => c.text)), [commands]);
  const fileResult = files?.cwd === cwd && files?.token === fileToken ? files : undefined;
  const options: Suggestion[] = fileToken
    ? (fileResult?.entries ?? []).map(entry => ({ text: '@' + entry.path, group: 'file', directory: entry.is_dir, description: '' }))
    : commandOpen ? commands.flatMap(c => matchCommand(c, token, commandNames) ?? []) : [];
  const selected = Math.min(highlight, options.length - 1);

  function insert(start: number, end: number, text: string, cursor: number, dismiss: boolean) {
    selection.current = cursor;
    setDraft(draft.slice(0, start) + text + draft.slice(end));
    setCaret(cursor);
    setHighlight(-1);
    setDismissed(dismiss);
  }
  function complete(option: Suggestion) {
    if (!match) return;
    const end = match.end + (draft[match.end] === ' ' ? 1 : 0);
    insert(match.start, end, option.text + ' ', match.start + option.text.length + 1, true);
  }
  function trigger(symbol: '/' | '$' | '@') {
    if (symbol === '/') {
      const prefix = draft.startsWith('/') ? '' : /^\S/.test(draft) ? '/ ' : '/';
      insert(0, 0, prefix, 1, false);
      return;
    }
    const start = field.current?.selectionStart ?? draft.length;
    const end = field.current?.selectionEnd ?? start;
    const prefix = start && !/\s/.test(draft[start - 1]) ? ' ' + symbol : symbol;
    const gap = end < draft.length && !/\s/.test(draft[end]) ? ' ' : '';
    insert(start, end, prefix + gap, start + prefix.length, false);
  }
  function onKeyDown(e: React.KeyboardEvent<HTMLTextAreaElement>) {
    if (!match || e.shiftKey || e.metaKey || e.ctrlKey || e.altKey) return false;
    if (e.key === 'Escape') { setDismissed(true); }
    else if (!options.length) {
      if (e.key !== 'Enter' || !fileToken || fileResult) return false;
    }
    else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      const next = e.key === 'ArrowDown' ? (highlight + 1) % options.length
        : (highlight <= 0 ? options.length - 1 : selected - 1);
      setHighlight(next);
      document.getElementById(id + '-' + next)?.scrollIntoView({ block: 'nearest' });
    } else if (e.key === 'Tab' || e.key === 'Enter') {
      // A fully typed CLI command, or one of its aliases, can be submitted directly with Return.
      const typed = draft.trim();
      const exact = (name?: string) => name === typed || (typed.startsWith('/') && name?.toLowerCase() === typed.toLowerCase());
      if (e.key === 'Enter' && highlight < 0 && !fileToken && options.some(o => exact(o.text) || exact(o.alias))) return false;
      complete(options[Math.max(0, selected)]);
    } else return false;
    e.preventDefault();
    return true;
  }
  const labels = toolLabels(ko);
  const open = options.length > 0 || !!fileToken;
  return {
    onKeyDown,
    onEdit: (el: HTMLTextAreaElement) => {
      setDraft(el.value); setCaret(el.selectionStart); setHighlight(-1); setDismissed(false);
    },
    onSelect: (el: HTMLTextAreaElement) => setCaret(el.selectionStart),
    dismiss: () => setDismissed(true),
    aria: {
      'aria-autocomplete': 'list' as const, 'aria-controls': open ? id : undefined,
      'aria-activedescendant': selected >= 0 ? id + '-' + selected : undefined,
    },
    tools: { provider, locked, privacy, filesAllowed, ko, trigger },
    popup: open && <div role="listbox" id={id} aria-label={fileToken ? labels.file : token.startsWith('$') ? labels.skill : labels.slash}
      className="absolute bottom-full left-2 z-20 mb-2 max-h-64 w-96 max-w-[calc(100%-1rem)] overflow-auto rounded-xl border border-[var(--border-strong)] bg-[var(--surface)] p-1 shadow-lg">
      {options.map((o, i) => <div key={o.text}>
        {o.group !== 'file' && options[i - 1]?.group !== o.group &&
          <div className="px-2 pb-0.5 pt-1.5"><span className="rounded bg-[var(--surface-subtle)] px-1.5 py-0.5 text-[10px] font-semibold text-[var(--ink-muted)]">{sourceLabel[o.group][ko ? 1 : 0]}</span></div>}
        <button type="button" role="option" id={id + '-' + i} aria-selected={i === selected} tabIndex={-1}
          onMouseDown={e => e.preventDefault()} onClick={() => complete(o)} title={o.description || o.text}
          className="flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs hover:bg-[var(--surface-hover)] aria-selected:bg-[var(--surface-hover)]">
          {o.group === 'file' && (o.directory ? <Folder size={13} className="shrink-0"/> : <File size={13} className="shrink-0"/>)}
          <span className="break-all font-mono">{fileToken ? o.text.slice(1) : o.alias ?? o.text}</span>
          {o.alias && <span className="shrink-0 font-mono text-[11px] text-[var(--ink-muted)]">→ {o.text}</span>}
          {o.hint && <span className="shrink-0 font-mono text-[11px] text-[var(--ink-muted)]">{o.hint}</span>}
          {o.description && <span className="min-w-0 truncate text-[11px] text-[var(--ink-muted)]">{o.description}</span>}
        </button>
      </div>)}
      {!options.length && <p role="status" className="px-2 py-1.5 text-xs text-[var(--ink-muted)]">{!fileResult ? (ko ? '검색 중…' : 'Searching…')
        : fileResult.failed ? (ko ? '파일 검색 실패' : 'File search failed') : (ko ? '검색 결과 없음' : 'No matching files')}</p>}
    </div>,
  };
}

/**
 * The composer's tool row: `/` in every app, `$` skills in Codex alone, `@`
 * wherever a workspace file can be named, then the image attach button.
 */
export function ComposerToolbar({ tools, attach }: {
  tools: ReturnType<typeof useComposerPicker>['tools']; attach: React.ReactNode;
}) {
  const { provider, locked, privacy, filesAllowed, trigger } = tools;
  const labels = toolLabels(tools.ko);
  return <>
    <button type="button" disabled={locked} title={labels.slash} aria-label={labels.slash} className={toolClass} onClick={() => trigger('/')}><Slash size={14}/></button>
    {/* Skills are the user's own, so their list is withheld in privacy mode. */}
    {provider === 'codex' && <button type="button" disabled={locked || privacy} title={labels.skill} aria-label={labels.skill} className={toolClass} onClick={() => trigger('$')}><DollarSign size={14}/></button>}
    {filesAllowed && <button type="button" disabled={locked} title={labels.file} aria-label={labels.file} className={toolClass} onClick={() => trigger('@')}><AtSign size={14}/></button>}
    {attach}
  </>;
}

/** A turn as it is sent: its text, and the images that travel beside it. */
export interface ComposedTurn { prompt: string; attachments?: AttachmentRef[] }

/**
 * Pairs a prompt with its images the way the provider takes them. Codex and
 * Claude receive structured attachments; agy's stream-json input is text
 * blocks only, so there each image stays a path note in the prompt.
 */
export function composeTurn(provider: ProviderKind, prompt: string, images: AttachmentRef[]): ComposedTurn {
  if (!images.length) return { prompt };
  return provider === 'antigravity' ? { prompt: flattenTurn({ prompt, attachments: images }) } : { prompt, attachments: images };
}

/** The turn for a route that carries text alone (a steer, a thread's first prompt, the native app): images become path notes. */
export function flattenTurn({ prompt, attachments = [] }: ComposedTurn) {
  return [...attachments.map(image => '[Attached image: ' + image.path + ']'), prompt].filter(Boolean).join('\n');
}

interface ImageChip { id: number; name: string; mime: string; preview: string; path?: string }

function readBase64(file: File) {
  return new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result).split(',')[1]);
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(file);
  });
}

export function useComposerImages(ko: boolean, privacy: boolean, onError: (message: string) => void) {
  const input = useRef<HTMLInputElement>(null);
  const nextId = useRef(0);
  const urls = useRef(new Map<number, string>());
  const [chips, setChips] = useState<ImageChip[]>([]);
  useEffect(() => {
    const previews = urls.current;
    return () => { previews.forEach(url => URL.revokeObjectURL(url)); previews.clear(); };
  }, []);

  function remove(id: number) {
    const url = urls.current.get(id);
    if (url) URL.revokeObjectURL(url);
    urls.current.delete(id);
    setChips(prev => prev.filter(chip => chip.id !== id));
  }
  async function upload(file: File) {
    if (!file.type.startsWith('image/') || file.size === 0 || file.size > 10 * 1024 * 1024) {
      onError(ko ? '10MB 이하의 이미지 파일을 선택하세요.' : 'Choose an image file up to 10 MB.');
      return;
    }
    const id = ++nextId.current;
    const preview = URL.createObjectURL(file);
    urls.current.set(id, preview);
    setChips(prev => [...prev, { id, preview, name: file.name, mime: file.type }]);
    try {
      const data_base64 = await readBase64(file);
      if (!urls.current.has(id)) return;
      const result = await api.uploadAttachment({ name: file.name, mime: file.type, data_base64 });
      if (urls.current.has(id)) setChips(prev => prev.map(chip => chip.id === id ? { ...chip, path: result.path, name: result.name } : chip));
    } catch {
      if (!urls.current.has(id)) return;
      remove(id);
      onError(ko ? '이미지 업로드 실패. 다시 첨부해 주세요.' : 'Image upload failed. Attach the image again.');
    }
  }
  const label = ko ? '이미지 첨부' : 'Attach image';
  return {
    pending: chips.some(chip => !chip.path), hasImages: chips.length > 0,
    /** The uploaded images, ready for `composeTurn` or `flattenTurn`. */
    attachments: chips.flatMap((chip): AttachmentRef[] => chip.path ? [{ path: chip.path, mime: chip.mime }] : []),
    clearSent: () => chips.forEach(chip => remove(chip.id)),
    events: {
      onPaste: (e: React.ClipboardEvent) => {
        const images = Array.from(e.clipboardData.items).filter(item => item.kind === 'file' && item.type.startsWith('image/'));
        if (!images.length) return;
        e.preventDefault();
        for (const item of images) { const file = item.getAsFile(); if (file) void upload(file); }
      },
      onDragOver: (e: React.DragEvent) => { if (e.dataTransfer.types.includes('Files')) e.preventDefault(); },
      onDrop: (e: React.DragEvent) => {
        if (!e.dataTransfer.files.length) return;
        e.preventDefault();
        Array.from(e.dataTransfer.files).forEach(file => void upload(file));
      },
    },
    button: <>
      <button type="button" title={label} aria-label={label} onClick={() => input.current?.click()} className={toolClass}><Paperclip size={15}/></button>
      <input hidden ref={input} type="file" multiple accept="image/*" onChange={e => {
        Array.from(e.currentTarget.files ?? []).forEach(file => void upload(file));
        e.currentTarget.value = '';
      }}/>
    </>,
    previews: chips.length > 0 && <ul className="mb-2 flex flex-wrap gap-1.5">
      {chips.map(chip => <li key={chip.id} aria-busy={!chip.path} className="flex max-w-52 items-center gap-1.5 rounded-lg border border-[var(--border)] px-1.5 py-1 text-xs">
        {privacy ? <ImageIcon size={14}/> : <img src={chip.preview} alt="" className="size-7 rounded object-cover"/>}
        <span className="truncate">{privacy ? (ko ? '이미지' : 'Image') : chip.name}</span>
        {!chip.path && <span role="status" aria-label={ko ? '업로드 중' : 'Uploading'}>…</span>}
        <button type="button" aria-label={ko ? '첨부 제거' : 'Remove attachment'} onClick={() => remove(chip.id)} className="rounded p-1 hover:bg-[var(--surface-hover)]"><X size={12}/></button>
      </li>)}
    </ul>,
  };
}
