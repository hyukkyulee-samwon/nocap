import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { AtSign, File, Folder, Image as ImageIcon, Paperclip, Slash, X } from 'lucide-react';
import { api } from '../../api';
import type { ProviderCapabilities, ProviderKind, SlashCommandInfo, WorkspaceFileEntry } from '../../types';

const help: Record<string, [string, string]> = {
  btw: ['Ask a side question', '사이드 챗에서 질문'],
  fork: ['Branch from this conversation', '현재 대화에서 분기'],
  new: ['Start a new conversation here', '이 폴더에서 새 대화 시작'],
  clear: ['Start over with an empty context', '컨텍스트를 비우고 새로 시작'],
  diff: ['Inspect changes from this turn', '이번 턴의 변경 사항 보기'],
  plan: ['Plan a task before editing', '수정 전에 작업 계획 세우기'],
  compact: ['Summarize the conversation to free up context', '대화를 요약해 컨텍스트 확보'],
  init: ['Write project instructions for this repo', '이 저장소의 프로젝트 지침 작성'],
  review: ['Review the current changes', '현재 변경 사항 리뷰'],
  'security-review': ['Check pending changes for security issues', '변경 사항 보안 점검'],
  context: ['Inspect context usage', '컨텍스트 사용량 보기'],
  cost: ['Show session token use and cost', '세션 토큰 사용량과 비용 보기'],
  usage: ['Show plan usage and limits', '요금제 사용량과 한도 보기'],
  status: ['Show version, model and account', '버전·모델·계정 상태 보기'],
  model: ['Switch the model', '모델 변경'],
  memory: ['Edit memory files', '메모리 파일 편집'],
  mcp: ['List connected MCP servers', '연결된 MCP 서버 보기'],
  agents: ['Manage subagents', '하위 에이전트 관리'],
  help: ['List available commands', '사용 가능한 명령 보기'],
};
const sourceLabel = {
  builtin: ['Built-in', '기본'], project: ['Project', '프로젝트'], skill: ['Skill', '스킬'],
};
const groupOrder = ['builtin', 'project', 'skill'] as const;
const localCommands = ['btw', 'diff', 'fork', 'new', 'clear'];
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
}

function commandOptions(provider: ProviderKind, cap: ProviderCapabilities | undefined,
  commands: SlashCommandInfo[] | undefined, ko: boolean, privacy: boolean) {
  const names = [...localCommands, ...(provider === 'codex' ? [] : ['plan'])];
  if (!commands) {
    const fallback = provider === 'claude' ? ['compact', 'init', 'context', 'review', 'help'] :
      provider === 'codex' ? ['compact', 'review', 'status'] : ['help'];
    names.push(...fallback, ...(cap?.slash_commands ?? []));
  }
  const options = new Map<string, Suggestion>();
  const add = (name: string, trigger: string, group: keyof typeof sourceLabel, description: string) => {
    const bare = name.replace(/^[/$]/, '');
    const text = trigger + bare;
    if (!bare || (trigger === '$' && provider !== 'codex') || (privacy && group !== 'builtin')) return;
    options.set(text, { text, group, description: group === 'builtin' ? help[bare]?.[ko ? 1 : 0] || description : description });
  };
  for (const name of names) {
    const skill = name.startsWith('$');
    add(name, skill ? '$' : '/', skill ? 'skill' : 'builtin', '');
  }
  for (const c of commands ?? []) add(c.name, c.trigger, c.source === 'builtin' || c.source === 'project' ? c.source : 'skill', c.description);
  return groupOrder.flatMap(group => [...options.values()].filter(o => o.group === group));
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
  const fileResult = files?.cwd === cwd && files?.token === fileToken ? files : undefined;
  const options: Suggestion[] = fileToken
    ? (fileResult?.entries ?? []).map(entry => ({ text: '@' + entry.path, group: 'file', directory: entry.is_dir, description: '' }))
    : commandOpen ? commands.filter(c => c.text.toLowerCase().startsWith(token.toLowerCase())) : [];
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
  function trigger(symbol: '/' | '@') {
    if (symbol === '/') {
      const prefix = draft.startsWith('/') ? '' : /^\S/.test(draft) ? '/ ' : '/';
      insert(0, 0, prefix, 1, false);
      return;
    }
    const start = field.current?.selectionStart ?? draft.length;
    const end = field.current?.selectionEnd ?? start;
    const prefix = start && !/\s/.test(draft[start - 1]) ? ' @' : '@';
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
      // A fully typed CLI command can be submitted directly with Return.
      if (e.key === 'Enter' && highlight < 0 && !fileToken && options.some(o => o.text === draft.trim())) return false;
      complete(options[Math.max(0, selected)]);
    } else return false;
    e.preventDefault();
    return true;
  }
  const fileLabel = ko ? '파일 언급' : 'Mention file';
  const slashLabel = ko ? '슬래시 명령' : 'Slash commands';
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
    buttons: <>
      <button type="button" disabled={locked} title={slashLabel} aria-label={slashLabel} className={toolClass} onClick={() => trigger('/')}><Slash size={14}/></button>
      <button type="button" disabled={locked || !filesAllowed} title={fileLabel} aria-label={fileLabel} className={toolClass} onClick={() => trigger('@')}><AtSign size={14}/></button>
    </>,
    popup: open && <div role="listbox" id={id} aria-label={fileToken ? fileLabel : slashLabel}
      className="absolute bottom-full left-2 z-20 mb-2 max-h-64 w-96 max-w-[calc(100%-1rem)] overflow-auto rounded-xl border border-[var(--border-strong)] bg-[var(--surface)] p-1 shadow-lg">
      {options.map((o, i) => <div key={o.text}>
        {o.group !== 'file' && options[i - 1]?.group !== o.group &&
          <div className="px-2 pb-0.5 pt-1.5"><span className="rounded bg-[var(--surface-subtle)] px-1.5 py-0.5 text-[10px] font-semibold text-[var(--ink-muted)]">{sourceLabel[o.group][ko ? 1 : 0]}</span></div>}
        <button type="button" role="option" id={id + '-' + i} aria-selected={i === selected} tabIndex={-1}
          onMouseDown={e => e.preventDefault()} onClick={() => complete(o)} title={o.description || o.text}
          className="flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs hover:bg-[var(--surface-hover)] aria-selected:bg-[var(--surface-hover)]">
          {o.group === 'file' && (o.directory ? <Folder size={13} className="shrink-0"/> : <File size={13} className="shrink-0"/>)}
          <span className="break-all font-mono">{fileToken ? o.text.slice(1) : o.text}</span>
          {o.description && <span className="min-w-0 truncate text-[11px] text-[var(--ink-muted)]">{o.description}</span>}
        </button>
      </div>)}
      {!options.length && <p role="status" className="px-2 py-1.5 text-xs text-[var(--ink-muted)]">{!fileResult ? (ko ? '검색 중…' : 'Searching…')
        : fileResult.failed ? (ko ? '파일 검색 실패' : 'File search failed') : (ko ? '검색 결과 없음' : 'No matching files')}</p>}
    </div>,
  };
}

interface ImageChip { id: number; name: string; preview: string; path?: string }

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
    setChips(prev => [...prev, { id, preview, name: file.name }]);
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
    withContext: (prompt: string) => [...chips.map(chip => '[Attached image: ' + chip.path + ']'), prompt].filter(Boolean).join('\n'),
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
