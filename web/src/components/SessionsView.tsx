import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowDown,
  ArrowLeftRight,
  ArrowUp,
  ArrowUpRight,
  Bot,
  ChevronDown,
  Columns2,
  Copy,
  Download,
  FileText,
  Folder,
  FolderOpen,
  GitBranch,
  GitFork,
  KeyRound,
  MessageSquareDashed,
  Mic,
  MicOff,
  Maximize2,
  Minimize2,
  PanelLeftClose,
  Plus,
  RefreshCw,
  Search,
  Smartphone,
  Square,
  Volume2,
  VolumeX,
  X,
} from 'lucide-react';
import { api, HttpError } from '../api';
import type { Lang } from '../i18n';
import type { ApiCreditAccountSummary, BurnRecommendation, ChatItem, CreateHarnessThreadRequest, GitStatusInfo, HarnessThreadSummary, LiveRateLimit, ProviderCapabilities, ProviderKind, ProviderSettings, PublicAccount, SessionDetail, SessionMessage, SessionSummary, ThreadRunStatus, TurnTokenUsage } from '../types';
import { is5hSessionWindow, isAggregateWeeklyWindow, maskIdentity, resolveSession5hMode } from '../utils';
import { useCommandId, useHarnessStream, type StudioSnapshot } from './studio/useHarnessStream';
import { useVoice } from './studio/useVoice';
import ProviderControlsBar, { accentStyle, apiCreditSettings, AvailabilityBanner, defaultSettingsFor, ProviderMark, providerStyle } from './studio/ProviderControlsBar';
import ChatItemRenderer, { isCompletedReply, itemDiff, reconcileHistory, PlanCard, PriorConversation, ReplyAudioProvider, Transcript, type HistoryBoundary } from './studio/ChatItemRenderer';
import { replySpeechId } from './studio/voiceText';
import { ComposerToolbar, composeTurn, flattenTurn, sideCommandFor, useComposerImages, useComposerPicker, type ComposedTurn } from './studio/ComposerExtras';
import SideChatPanel, { emptySideChat, sideChatTitle, type SideChatSession } from './studio/SideChatPanel';
import ApprovalCard from './studio/ApprovalCard';
import { DiffPanel, DiffStat, type DiffLineComment } from './studio/DiffDrawer';
import {
  ClaudeProfilePill, countChats, detectWorktree, OrcaHerdrSidebar, providerOrder, stripMarkdownPreview, toRows, type ChatRow,
} from './studio/SessionTree';
import {
  ConversationSearch, iconButton, isFarFromTop, readingWidth, ScrollTopButton, SIDEBAR_WIDTH_VAR,
  SidebarReopen, SidebarResizeHandle, StatusDot, useSidebarResize, useStoredFlag, useStoredState, WorkspaceLanding,
} from './studio/sessionChrome';

// How far from the end a transcript may sit before "jump to latest" is offered.
const LATEST_THRESHOLD = 80;
const fieldClass = 'w-full rounded-xl border border-[var(--border-strong)] bg-[var(--surface-subtle)] px-3 py-2 text-xs text-[var(--ink)] outline-none transition-shadow focus:border-[var(--ink-muted)] focus:ring-2 focus:ring-[var(--ink)]/10';
const latestButton = 'absolute bottom-3 left-1/2 z-10 inline-flex -translate-x-1/2 items-center gap-1 rounded-full border border-[var(--border-strong)] bg-[var(--surface)] px-3 py-1.5 text-xs font-medium text-[var(--ink)] shadow-md hover:bg-[var(--surface-hover)]';

// Pane chrome. Colours resolve inside the pane's `data-provider-skin` scope.
const headerPill = 'inline-flex shrink-0 items-center gap-1.5 border border-[var(--chat-pill-border)] bg-[var(--chat-pill-bg)] px-2 py-0.5 text-[11px] font-medium text-[var(--ink-secondary)]';
const headerAction = ' transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:opacity-45';
/** A 28px control in the 44px pane header: an icon, or an icon with a short label. */
const paneTool = 'inline-flex h-7 min-w-7 shrink-0 cursor-pointer items-center justify-center gap-1 rounded-md px-1.5 text-[11.5px] font-medium text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:cursor-default disabled:opacity-40 disabled:hover:bg-transparent aria-pressed:bg-[color-mix(in_srgb,var(--ink)_8%,transparent)] aria-pressed:text-[var(--ink)]';
const metaChip = 'min-w-0 shrink items-center gap-1 rounded-[5px] border border-[var(--chat-pill-border)] px-1.5 text-[10.5px] leading-[18px] text-[var(--ink-secondary)]';

export type SessionsNavigation = { kind: 'new' | 'pairing' } | { kind: 'thread'; threadId: string };

type ApiSessionLaunch = { provider: ProviderKind; accountId: string; seq: number; commandId: string };

interface SessionsViewProps {
  apiCreditSummaries?: ApiCreditAccountSummary[];
  apiCreditPins?: Partial<Record<ProviderKind, string>>;
  pendingApiSessionLaunch?: ApiSessionLaunch | null;
  onApiSessionLaunchConsumed?: (seq: number) => void;
  navigation: SessionsNavigation | null;
  onNavigated: (request: SessionsNavigation) => void;
  privacyRef: React.RefObject<boolean>;
  onActivateClaude: (account: PublicAccount) => void;
  onActivateAntigravity: (account: PublicAccount) => void;
  lang: Lang;
  privacy: boolean;
  accounts: PublicAccount[];
  recommendations: BurnRecommendation[];
  onActivateCodex: (account: PublicAccount) => void;
  onOpenPairing: () => void;
  onToast: (msg: string) => void;
}

function useComposerGuard() {
  const composing = useRef<EventTarget | null>(null);
  const imeKey = useRef(false);
  const composingTap = useRef(false);
  const isComposing = () => composing.current instanceof Element && composing.current.isConnected;
  const formEvents = {
    onCompositionStart: (e: React.CompositionEvent) => { composing.current = e.target; },
    onCompositionEnd: () => { composing.current = null; },
    onKeyDownCapture: (e: React.KeyboardEvent) => {
      composingTap.current = false;
      imeKey.current = e.nativeEvent.isComposing || e.keyCode === 229;
    },
    onKeyUpCapture: () => { imeKey.current = false; },
    onPointerDownCapture: () => {
      // A submit button may blur the field and end composition before its click.
      composingTap.current = isComposing() || imeKey.current;
      imeKey.current = false;
    },
    onClickCapture: (e: React.MouseEvent) => {
      if (composingTap.current && e.target instanceof Element && e.target.closest('button[type="submit"]')) {
        e.preventDefault();
      }
      composingTap.current = false;
    },
    onBlur: (e: React.FocusEvent) => {
      if (composing.current === e.target) composing.current = null;
      imeKey.current = false;
    },
  };
  const blocked = () => isComposing() || imeKey.current;
  return { formEvents, blocked, submit: (event: React.FormEvent, action: () => void) => {
    event.preventDefault();
    if (!blocked()) action();
  } };
}

// Case- and normalization-insensitive: macOS paths arrive as decomposed Hangul.
const fold = (text: string) => text.normalize('NFC').toLowerCase();

type PaneId = 'a' | 'b';

/** Find-in-conversation belongs to one pane at a time. */
interface FindState { open: boolean; nonce: number; pane: PaneId; key: string | null; }

// Which archived conversation each live thread continues. Kept across launches,
// so a thread lost to a daemon restart falls back to its own archive.
const THREAD_ARCHIVES_KEY = 'nocap-sessions-thread-archives';
const THREAD_ARCHIVES_KEPT = 200;

function readThreadArchives(): Record<string, string> {
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(THREAD_ARCHIVES_KEY) || '{}');
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
    return Object.fromEntries(Object.entries(parsed).filter((entry): entry is [string, string] => typeof entry[1] === 'string'));
  } catch {
    return {};
  }
}

function rememberThreadArchive(threadId: string, archiveKey: string) {
  const stored = readThreadArchives();
  if (stored[threadId] === archiveKey) return;
  delete stored[threadId];
  const entries = [...Object.entries(stored), [threadId, archiveKey]].slice(-THREAD_ARCHIVES_KEPT);
  try { localStorage.setItem(THREAD_ARCHIVES_KEY, JSON.stringify(Object.fromEntries(entries))); }
  catch { /* Storage is full or unavailable: the link simply lasts for this launch only. */ }
}

// The daemon answers with stable codes; each gets a sentence a person can act on.
const harnessErrors: Record<string, [string, string]> = {
  antigravity_desktop_only: ['This chat lives in the Antigravity app. Continue it in a CLI chat, or open the app.', 'Antigravity 앱 전용 대화입니다. CLI에서 이어가거나 앱에서 열어 주세요.'],
  workspace_required: ['Select a project folder to start an API credit coding session', 'API 크레딧 코딩 세션을 시작하려면 작업 폴더를 선택해 주세요'],
  cwd_not_found: ['That workspace folder does not exist. Check the path.', '프로젝트 폴더를 찾을 수 없습니다. 경로를 확인해 주세요.'],
  not_a_git_repo: ['Choose a Git repository to run in a worktree.', 'Worktree에서 실행하려면 Git 저장소를 선택해 주세요.'],
  git_repo_has_no_commits: ['Create the first commit before starting a worktree.', 'Worktree를 만들려면 먼저 첫 커밋을 만들어 주세요.'],
  worktree_create_failed: ['Could not create the worktree. Check the repository and folder permissions.', 'Worktree를 만들 수 없습니다. 저장소와 폴더 권한을 확인해 주세요.'],
  worktree_not_found: ['The worktree could not be found. Refresh the list.', 'Worktree를 찾을 수 없습니다. 목록을 새로고침해 주세요.'],
  not_a_nocap_worktree: ['Choose a worktree created by nocap to remove it.', '삭제하려면 nocap에서 만든 Worktree를 선택해 주세요.'],
  worktree_remove_failed: ['Could not remove the worktree. Check the repository and folder permissions.', 'Worktree를 삭제할 수 없습니다. 저장소와 폴더 권한을 확인해 주세요.'],
  git_unavailable: ['Git is unavailable. Check that nocap can run Git.', 'Git을 사용할 수 없습니다. nocap에서 Git을 실행할 수 있는지 확인해 주세요.'],
  remote_cwd_not_allowed: ['That folder is not an allowed workspace.', '허용되지 않은 작업 폴더입니다.'],
  session_unavailable: ['This conversation can no longer be loaded. Refresh and try again.', '이 대화를 불러올 수 없습니다. 새로고침 후 다시 시도해 주세요.'],
  approval_scope_required: ['This device is not allowed to answer approvals.', '이 기기에는 승인 권한이 없습니다.'],
  approval_expired: ['This approval request has expired.', '승인 요청이 만료되었습니다.'],
  approval_not_pending: ['This request is no longer awaiting approval.', '이미 처리되었거나 종료된 승인 요청입니다.'],
  agy_login_required: ['Sign in to Antigravity first (run `agy` once, or open the app).', 'Antigravity 로그인이 필요합니다. 터미널에서 agy를 한 번 실행하거나 앱에서 로그인해 주세요.'],
  thread_already_open: ['This conversation is already open as a live chat.', '이미 라이브로 열려 있는 대화입니다.'],
  thread_not_found: ['This live chat has ended. Start it again from the conversation.', '라이브 대화가 종료되었습니다. 대화에서 다시 시작해 주세요.'],
  thread_initializing: ['This chat is starting. Try again in a moment.', '대화를 준비하고 있습니다. 잠시 후 다시 시도해 주세요.'],
  turn_active: ['Wait for the current reply to finish before starting another.', '현재 답변이 끝난 뒤 다음 메시지를 보내 주세요.'],
  turn_in_progress: ['Wait for the current reply to finish, then try again.', '현재 답변이 끝난 뒤 다시 시도해 주세요.'],
  turn_mismatch: ['The active turn has changed. Check the latest reply and try again.', '진행 중인 턴이 바뀌었습니다. 최신 답변을 확인한 뒤 다시 시도해 주세요.'],
  native_api_runner_unavailable: ['The API runner is unavailable. Check your nocap desktop setup.', 'API 실행기를 사용할 수 없습니다. nocap 데스크톱 설정을 확인해 주세요.'],
  missing_selector: ['Choose an API credit account and try again.', 'API 크레딧 계정을 선택한 뒤 다시 시도해 주세요.'],
  native_resume_unsupported_in_api_mode: ['API credit mode cannot resume this CLI session. Start a new API chat or resume with subscription billing.', 'API 크레딧 모드에서는 이 CLI 세션을 재개할 수 없습니다. 새 API 대화를 시작하거나 구독 모드로 이어가 주세요.'],
  api_credit_mode_desktop_only: ['Open nocap on the desktop to use API credits.', 'API 크레딧을 사용하려면 데스크톱에서 nocap을 열어 주세요.'],
  claude_api_key_resolver_unconfigured: ['nocap is not configured to load a Claude API key. Check the desktop API credit setup.', 'Claude API 키를 불러올 수 있도록 데스크톱의 API 크레딧 설정을 확인해 주세요.'],
  gif_unsupported_for_gemini: ['Gemini cannot use GIF attachments. Attach a PNG or JPEG instead.', 'Gemini는 GIF 첨부 파일을 지원하지 않습니다. PNG 또는 JPEG 파일을 첨부해 주세요.'],
  cli_missing: ['The CLI is not installed.', 'CLI가 설치되어 있지 않습니다.'],
  permission_denied: ['Permission denied.', '권한이 없습니다.'],
  local_only: ['This is only available on the Mac itself.', 'Mac 본체에서만 사용할 수 있습니다.'],
  restart_required: ['Restart nocap to finish applying the change.', '변경을 적용하려면 nocap을 다시 시작해 주세요.'],
  subscription_limit: ['The plan limit has been reached. Switch accounts or wait for the reset.', '요금제 한도에 도달했습니다. 계정을 전환하거나 리셋을 기다려 주세요.'],
  monthly_limit: ['The monthly limit has been reached.', '월간 한도에 도달했습니다.'],
  rate_limit: ['Rate limited. Try again in a moment.', '요청이 너무 많습니다. 잠시 후 다시 시도해 주세요.'],
  request_timeout: ['nocap did not answer in time. Try again.', '응답이 지연되고 있습니다. 다시 시도해 주세요.'],
  rpc_timeout: ['The CLI did not answer in time. Try again.', 'CLI 응답이 지연되고 있습니다. 다시 시도해 주세요.'],
  write_timeout: ['The CLI did not accept the message in time. Try again.', 'CLI가 메시지를 제때 받지 못했습니다. 다시 시도해 주세요.'],
};
const harnessErrorCodes = Object.keys(harnessErrors);

/** The sentence for a daemon error code, wherever it sits in `raw`; undefined for free-form text. */
function knownHarnessError(raw: string, ko: boolean) {
  const code = harnessErrorCodes.find(c => raw.includes(c));
  return code ? harnessErrors[code][ko ? 1 : 0] : undefined;
}

function harnessErrorText(raw: string, ko: boolean) {
  return knownHarnessError(raw, ko) ?? raw;
}

const errorMessage = (e: unknown) => e instanceof Error ? e.message : String(e);

/** A refusal the app words itself, e.g. "use /side here". It is shown as written, and the draft it answers is kept. */
class Notice extends Error {}

/** What to show for a failure. A known code or the app's own notice carries nothing private; other free-form text is withheld in privacy mode. */
function failureText(e: unknown, ko: boolean, hidden: boolean) {
  const raw = errorMessage(e);
  return knownHarnessError(raw, ko) ?? (hidden && !(e instanceof Notice) ? (ko ? '요청 실패' : 'Request failed') : raw);
}

/** The daemon has no such route: it predates the command. A missing thread answers 404 too, but names its code. */
const unsupported = (e: unknown) => e instanceof HttpError &&
  (e.status === 405 || e.status === 501 || (e.status === 404 && (e.message === 'HTTP 404' || e.message === 'endpoint not found')));

/** A command's reply as one toast line. */
function toastLine(text: string) {
  const line = text.split('\n').map(part => part.trim()).filter(Boolean).join(' · ');
  return line.length > 320 ? line.slice(0, 319) + '…' : line;
}

function downloadMarkdown(name: string, markdown: string) {
  const url = URL.createObjectURL(new Blob([markdown], { type: 'text/markdown;charset=utf-8' }));
  const a = document.createElement('a');
  a.href = url;
  a.download = name + '.md';
  document.body.appendChild(a);
  a.click();
  a.remove();
  URL.revokeObjectURL(url);
}

const fileNameFor = (title: string) => title.replace(/[^\p{L}\p{N}\-_ ]/gu, '').trim().slice(0, 48).replace(/\s+/g, '-') || 'session';

function eligibleCreditAccounts(provider: ProviderKind, accounts: PublicAccount[], summaries: ApiCreditAccountSummary[]) {
  const byId = new Map(summaries.filter(s => s.provider === provider).map(s => [s.account_id, s]));
  return accounts.flatMap(account => {
    if (!account.enabled || account.provider !== provider) return [];
    const summary = byId.get(account.id);
    const vault = account.api_credit_vault;
    const allowance = summary?.monthly_allowance_usd ?? account.perks?.monthly_api_credit_usd ?? 0;
    const remaining = summary?.remaining_usd ?? Math.max(0, allowance - (vault?.spent_usd ?? 0));
    if (!(summary?.has_key ?? vault?.has_key) || (summary?.exhausted ?? vault?.exhausted) ||
        summary?.over_allowance || (allowance > 0 && remaining <= 0)) return [];
    return [{ account, allowance, remaining, verified: summary?.verified_models ?? vault?.verified_models ?? [] }];
  });
}

function buildApiCreditChoices(provider: ProviderKind, accounts: PublicAccount[], apiCreditSummaries: ApiCreditAccountSummary[],
  apiCreditPins: Partial<Record<ProviderKind, string>>, ko: boolean, privacy: boolean) {
  const eligible = eligibleCreditAccounts(provider, accounts, apiCreditSummaries);
  const choices = eligible.map(({ account, remaining }) => {
    const amount = remaining.toLocaleString(ko ? 'ko-KR' : 'en-US', { maximumFractionDigits: 2 });
    const balance = ko ? `$${amount} 남음` : `$${amount} left`;
    return { id: account.id, label: `API · ${maskIdentity(account.label, privacy)} · ${balance}` };
  });
  const free = eligible.filter(entry => entry.allowance > 0);
  if (free.length) {
    const pinned = free.find(({ account }) => account.id === apiCreditPins[provider]);
    const pinnedLabel = pinned && maskIdentity(pinned.account.label, privacy);
    choices.unshift({ id: 'auto', label: pinnedLabel
      ? (ko ? `API 자동 · ${pinnedLabel} 우선` : `API Auto · ${pinnedLabel} first`)
      : (ko ? 'API 자동 (만료 임박 순)' : 'API Auto (soonest expiry)') });
  }
  return choices;
}

function isValidProjectWorkspace(cwd?: string | null): boolean {
  const path = cwd?.trim();
  if (!path || !(path.startsWith('/') || path.startsWith('~/'))) return false;
  const parts = path.split('/').filter(part => part && part !== '.');
  if (!parts.length || parts.includes('..')) return false;
  if (parts[0] === '~' || parts[0] === 'root') return parts.length > 1;
  return !['users', 'home'].includes(parts[0].toLowerCase()) || parts.length > 2;
}

const usesNativeApi = (settings?: ProviderSettings) => !!settings?.api_credit_account_id && settings.provider !== 'claude';

function requireApiWorkspace(settings: ProviderSettings | undefined, cwd?: string | null) {
  if (usesNativeApi(settings) && !isValidProjectWorkspace(cwd)) throw Error('workspace_required');
}

function createSessionThread(body: CreateHarnessThreadRequest & { command_id: string }) {
  requireApiWorkspace(body.settings, body.cwd);
  return api.createHarnessThread(body);
}

function capForSettings(cap: ProviderCapabilities | undefined, settings?: ProviderSettings): ProviderCapabilities | undefined {
  if (!settings || !usesNativeApi(settings)) return cap;
  return {
    provider: settings.provider, available: true,
    surface: settings.provider === 'codex' ? 'openai_responses_api' : 'gemini_api',
    supports_streaming: true, supports_interrupt: true, supports_approvals: true, supports_live_settings: true,
    supports_steer: false, slash_commands: [], permission_modes: [], approval_policies: [], sandbox_modes: [],
    // Retain the CLI catalog to validate the model when switching back to subscription.
    models: cap?.models ?? [], observed_at: cap?.observed_at ?? '',
  };
}

/** An Antigravity side question runs on its parent's model and effort. The other apps choose their own. */
const sideSettings = (parent: ProviderSettings): ProviderSettings | undefined =>
  parent.api_credit_account_id ? parent : parent.provider === 'antigravity' ? { provider: 'antigravity', model: parent.model, effort: parent.effort, mode: parent.mode ?? 'auto' } : undefined;

/** Codex's `/status` as one line: model, reasoning effort, speed tier and the tokens used so far. */
function statusLine(settings: ProviderSettings, model: string | undefined, usage: TurnTokenUsage | undefined, ko: boolean) {
  const unset = ko ? '기본값' : 'default';
  const window = usage?.model_context_window;
  const tokens = usage && usage.total_tokens > 0
    ? new Intl.NumberFormat('en', { notation: 'compact', maximumFractionDigits: 1 }).format(usage.total_tokens) + ' tok' +
      (window && window > 0 ? ` (${Math.round(100 * usage.total_tokens / window)}%)` : '')
    : (ko ? '토큰 사용량 없음' : 'no token usage yet');
  return [
    providerStyle[settings.provider].short,
    (ko ? '모델 ' : 'model ') + (model || unset),
    (ko ? '추론 강도 ' : 'effort ') + (settings.effort || unset),
    ...(settings.provider === 'codex' ? [(ko ? '속도 등급 ' : 'speed tier ') + (settings.service_tier || unset)] : []),
    tokens,
  ].join(' · ');
}

/** One ranked account, from either the live socket or the dashboard. */
type CookRank = Pick<BurnRecommendation, 'rank' | 'account_id' | 'provider' | 'label' | 'session_5h_mode'> &
  { session_remaining?: number | null; weekly_remaining?: number | null };

const liveIdOf = (key: string | null | undefined) => key?.startsWith('live:') ? key.slice(5) : null;
const sessionKey = (session: SessionSummary) => `${session.provider}:${session.id}`;
const baseName = (path?: string | null) => path?.split('/').filter(Boolean).pop() ?? '';
/** Whether a sidebar row is the conversation a pane holds, by its key or by its live thread. */
const holds = (row: ChatRow, key: string | null, liveId: string | null) =>
  row.key === key || (!!liveId && row.thread?.thread_id === liveId);

function migrateDraft(drafts: Record<string, string>, archiveKey: string, liveKey: string, sent?: string) {
  const held = drafts[archiveKey];
  if (!held || archiveKey === liveKey) return drafts;
  const next = { ...drafts };
  delete next[archiveKey];
  if (held !== sent) next[liveKey] = next[liveKey]?.trim() ? next[liveKey] + '\n\n' + held : held;
  return next;
}

// ── Git status, asked for only when a pane or the dialog shows a folder ─────

const GIT_TTL_MS = 10_000;
const gitCache = new Map<string, { at: number; value: GitStatusInfo | null }>();
const gitPending = new Map<string, Promise<GitStatusInfo | null>>();

function fetchGitStatus(cwd: string, force: boolean) {
  const cached = gitCache.get(cwd);
  if (!force && cached && Date.now() - cached.at < GIT_TTL_MS) return Promise.resolve(cached.value);
  let pending = gitPending.get(cwd);
  if (!pending || force) {
    // A daemon without the endpoint, or a folder that is gone: simply no badge.
    pending = api.getGitStatus(cwd).catch(() => null).then(value => {
      if (gitPending.get(cwd) !== pending) return value;
      gitCache.delete(cwd);
      gitCache.set(cwd, { at: Date.now(), value });
      if (gitCache.size > 64) gitCache.delete(gitCache.keys().next().value!);
      gitPending.delete(cwd);
      return value;
    });
    gitPending.set(cwd, pending);
  }
  return pending;
}

/** The folder's branch and worktree state. `refreshKey` asks again, e.g. when a turn ends. */
function useGitStatus(cwd: string | null | undefined, refreshKey?: unknown) {
  const [loaded, setLoaded] = useState<{ cwd: string; git: GitStatusInfo | null } | null>(null);
  const previous = useRef({ cwd, refreshKey });
  useEffect(() => {
    const force = previous.current.cwd === cwd && previous.current.refreshKey !== refreshKey;
    previous.current = { cwd, refreshKey };
    if (!cwd) return;
    let current = true;
    void fetchGitStatus(cwd, force).then(git => { if (current) setLoaded({ cwd, git }); });
    return () => { current = false; };
  }, [cwd, refreshKey]);
  return cwd && loaded?.cwd === cwd ? loaded.git : undefined;
}

/** `⎇ main ±3` for a repository, `🌿 feature-x` for an isolated worktree. */
function GitBadge({ cwd, refreshKey, privacy, ko }: { cwd?: string | null; refreshKey?: unknown; privacy: boolean; ko: boolean }) {
  const git = useGitStatus(cwd, refreshKey);
  const worktree = detectWorktree(cwd);
  if (!git?.is_git_repo && !worktree) return null;
  const isolated = !!worktree || !!git?.is_worktree;
  const branch = git?.is_git_repo ? git.branch || (ko ? '분리된 HEAD' : 'detached HEAD') : worktree?.slug;
  const dirty = git?.dirty_files ?? 0;
  const hint = (isolated ? (ko ? '격리된 Git Worktree' : 'Isolated Git worktree') : (ko ? 'Git 브랜치' : 'Git branch'))
    + (privacy ? '' : ' · ' + branch) + (dirty ? (ko ? ` · 미커밋 ${dirty}개` : ` · ${dirty} uncommitted`) : '');
  return <span title={hint} className={metaChip + ' hidden max-w-44 @[440px]:inline-flex'}>
    {isolated ? <span aria-hidden="true" className="text-[10px]">🌿</span> : <GitBranch size={11} aria-hidden="true" className="shrink-0"/>}
    <span className="truncate font-mono-num">{privacy ? (isolated ? 'worktree' : 'branch') : branch}</span>
    {dirty > 0 && <span className="shrink-0 font-mono-num text-[var(--warn-ink)]">±{dirty}</span>}
  </span>;
}

// Codex keeps a running turn diff. The other providers report each edit as
// an item, so their turn diff is the edits of the latest turn that made any.
function turnDiff(snapshot?: StudioSnapshot | null) {
  if (!snapshot) return '';
  if (snapshot.latest_diff) return snapshot.latest_diff;
  const items = snapshot.items;
  let last;
  for (let i = items.length - 1; i >= 0 && !last; i--) if (itemDiff(items[i])) last = items[i];
  if (!last) return '';
  return items.filter(item => item.turn_id === last.turn_id).map(itemDiff).filter(Boolean).join('\n');
}

/** Opens the provider's own app on a conversation and says what happened. Resolves to whether the prompt was copied. */
async function openNativeWithToast({ provider, prompt, appOverride, session, ko, privacyRef, onToast }: {
  provider: ProviderKind; prompt?: string; appOverride?: string; session?: SessionSummary | null;
  ko: boolean; privacyRef: React.RefObject<boolean>; onToast: (message: string) => void;
}) {
  const res = await api.openNativeApp({
    provider,
    prompt: prompt?.trim() || undefined,
    app_override: appOverride,
    resume_id: !appOverride ? session?.resume_id : undefined,
    cwd: !appOverride ? session?.cwd : undefined,
    auto_paste: false,
    auto_send: false,
  });
  const hidden = privacyRef.current;
  if (!res.deep_linked && res.paste_hint) {
    if (!hidden) onToast(res.paste_hint);
    else if (res.copied_prompt) onToast(ko ? '앱에서 대화를 선택하고 복사한 프롬프트를 붙여넣으세요.' : 'Select the conversation in the app and paste the copied prompt.');
    else onToast(ko ? '앱을 열었습니다. 앱에서 대화를 선택하세요.' : 'App opened. Select the conversation in the app.');
    return !!res.copied_prompt;
  }
  const appName = hidden ? providerStyle[provider].short : res.app_opened;
  onToast(
    provider === 'antigravity' && res.copied_prompt
      ? (ko ? '프롬프트를 복사했습니다. 앱에서 대화를 선택하고 붙여넣으세요.' : 'Prompt copied. Select the conversation in Antigravity and paste.')
      : res.deep_linked
        ? (ko ? `${appName}의 해당 대화로 바로 이동했습니다.` : `Opened exact thread in ${appName}.`)
        : provider === 'antigravity'
          ? (ko ? 'Antigravity 앱을 열었습니다. (외부 대화 딥링크 미지원 — 앱에서 대화를 선택해 주세요)' : 'Focused Antigravity app (Antigravity has no external thread deep link yet).')
          : (ko ? `${appName} 앱을 열었습니다.` : `Opened ${appName}`),
  );
  return !!res.copied_prompt;
}

// ── Pane chrome ────────────────────────────────────────────────────────────

/**
 * A command the app carries out itself: `side` is the pane's side chat (`/side`
 * in Codex, `/btw` elsewhere), `compact`, `review`, `mcp` and `skills` are
 * Codex's own thread commands, the rest act on the pane.
 */
type LocalCommand = 'side' | 'diff' | 'fork' | 'clear' | 'new' | 'copy' | 'export' | 'worktree' | 'status'
  | 'compact' | 'review' | 'mcp' | 'skills';

/** What a pane needs to know about the workspace around it. */
interface PaneChrome {
  pane: PaneId;
  split: boolean;
  /** This pane takes sidebar clicks, ⌘F and diff comments. */
  focused: boolean;
  onFocus: () => void;
  onToggleSplit: () => void;
  /** Left out where there is nothing to close. */
  onClose?: () => void;
  /** The diff inspector is open on this pane. */
  diffOpen: boolean;
  onToggleDiff: () => void;
  sideOpen: boolean;
  toggleSide: () => void;
  runCommand: (name: LocalCommand, argument?: string) => Promise<void>;
  privateDraft: boolean;
  sidebarOpen: boolean;
  onOpenSidebar: () => void;
  onNewChat: () => void;
  wide: boolean;
  toggleWide: () => void;
  find: FindState;
  openFind: () => void;
  closeFind: () => void;
}

/**
 * The 44px bar over every pane: who and what on the left, then the pane's own
 * tools (`children`), then diff, split and close. Labels and secondary chips
 * drop away as the pane narrows, so a half-width pane stays as calm as a full one.
 */
function PaneHeader({ chrome, ko, privacy, provider, title, cwd, project, gitKey, status, diff, children, nativeApi, onError }: {
  chrome: PaneChrome; ko: boolean; privacy: boolean; provider?: ProviderKind; title: string;
  cwd?: string | null; project?: string | null; gitKey?: unknown; status?: React.ReactNode;
  /** The pane's turn diff. Left out, the pane has no diff toggle. */
  nativeApi?: boolean; diff?: string; children?: React.ReactNode; onError?: (error: unknown) => void;
}) {
  const folder = project?.trim() || baseName(cwd);
  const sideLabel = provider ? sideChatTitle(provider, ko) : '';
  const splitLabel = chrome.split ? (ko ? '2분할 닫기' : 'Close split view') : (ko ? '2분할로 보기' : 'Split into two panes');
  const diffLabel = ko ? '턴 변경 사항 (Diff)' : 'Turn diff';
  const closeLabel = chrome.split ? (ko ? '이 창 닫기' : 'Close this pane') : (ko ? '대화 닫기' : 'Close chat');
  return <header className="@container relative flex h-11 shrink-0 items-center gap-2 border-b border-[var(--chat-header-border)] bg-[var(--chat-header-bg)] pl-3 pr-1.5">
    {/* In a split, a hairline in the provider's accent marks the pane that has focus. */}
    {chrome.split && chrome.focused && <span aria-hidden="true" className="pointer-events-none absolute inset-x-0 top-0 h-px bg-[var(--chat-accent)] opacity-70"/>}
    {chrome.pane === 'a' && !chrome.sidebarOpen && <SidebarReopen ko={ko} onOpen={chrome.onOpenSidebar} onNewChat={chrome.onNewChat}/>}
    {provider && <ProviderMark provider={provider} size={16} className="text-[var(--ink)]"/>}
    <h2 title={title} className={'min-w-0 truncate text-[13px] font-semibold tracking-[-0.01em] ' +
      (chrome.split && !chrome.focused ? 'text-[var(--ink-secondary)]' : 'text-[var(--ink)]')}>{title}</h2>
    {folder && <span title={privacy ? undefined : cwd ?? folder} className={metaChip + ' hidden max-w-40 @[360px]:inline-flex'}>
      <Folder size={11} aria-hidden="true" className="shrink-0"/><span className="truncate">{privacy ? 'workspace' : folder}</span>
    </span>}
    <GitBadge cwd={cwd} refreshKey={gitKey} privacy={privacy} ko={ko}/>
    {status}
    <div className="ml-auto flex shrink-0 items-center gap-0.5 pl-1">
      {children}
      {provider && !nativeApi && <>
        <button type="button" className={paneTool} onClick={chrome.toggleSide} aria-pressed={chrome.sideOpen}
          title={sideLabel + ' · ⌘⇧B'} aria-label={sideLabel}>
          <MessageSquareDashed size={14}/><span className="hidden @[680px]:inline">{sideLabel}</span>
        </button>
        <button type="button" className={paneTool} onClick={() => void chrome.runCommand('fork').catch(onError)}
          title={ko ? '분기' : 'Fork'} aria-label={ko ? '분기' : 'Fork'}>
          <GitFork size={14}/><span className="hidden @[680px]:inline">{ko ? '분기' : 'Fork'}</span>
        </button>
      </>}
      {diff !== undefined && !privacy && <button type="button" aria-pressed={chrome.diffOpen} onClick={chrome.onToggleDiff}
        title={diffLabel} aria-label={diffLabel} className={paneTool}>
        <span aria-hidden="true" className="font-mono-num text-[13px] leading-none">±</span>
        <span className="hidden @[540px]:inline">Diff</span>
        <DiffStat diff={diff}/>
      </button>}
      <button type="button" aria-pressed={chrome.split} onClick={chrome.onToggleSplit} title={splitLabel} aria-label={splitLabel} className={paneTool}>
        <Columns2 size={14} aria-hidden="true"/><span className="hidden @[540px]:inline">{ko ? '2분할' : 'Split'}</span>
      </button>
      {chrome.onClose && <button type="button" onClick={chrome.onClose} title={closeLabel} aria-label={closeLabel} className={paneTool}>
        <X size={14} aria-hidden="true"/>
      </button>}
    </div>
  </header>;
}

/** Find and reading width, the two tools every transcript shares. Width is moot in a split. */
function TranscriptTools({ chrome, ko }: { chrome: PaneChrome; ko: boolean }) {
  const find = ko ? '대화에서 찾기 (⌘F)' : 'Find in conversation (⌘F)';
  const width = chrome.wide ? (ko ? '기본 너비로 보기' : 'Normal width') : (ko ? '넓게 보기' : 'Wide view');
  return <>
    <button type="button" onClick={chrome.openFind} title={find} aria-label={find} className={paneTool}><Search size={14}/></button>
    {!chrome.split && <button type="button" aria-pressed={chrome.wide} onClick={chrome.toggleWide} title={width} aria-label={width}
      className={paneTool + ' hidden @[480px]:inline-flex'}>
      {chrome.wide ? <Minimize2 size={14}/> : <Maximize2 size={14}/>}
    </button>}
  </>;
}

const paneSection = 'relative flex min-h-0 min-w-0 flex-col';

type CreditControls = {
  apiCreditChoices: { id: string; label: string }[];
  apiModelChoices: string[];
  apiModelsForAccount: (selector: string) => string[];
};

/** State the panes share, so a conversation can move between them without losing anything. */
interface Workspace {
  voice: ReturnType<typeof useVoice>;
  voiceSubmit: React.RefObject<((startedTurnId: string | null) => void) | null>;
  voiceSteerHandoff: React.RefObject<HarnessThreadSummary | null>;
  ko: boolean;
  privacy: boolean;
  onToast: (message: string) => void;
  accounts: PublicAccount[];
  onActivateCodex: (account: PublicAccount) => void;
  stream: ReturnType<typeof useHarnessStream>;
  observedModels: string[];
  creditControlsFor: (settings: ProviderSettings) => CreditControls;
  archiveLinks: Record<string, HistoryBoundary & { threadId: string }>;
  setArchiveLinks: React.Dispatch<React.SetStateAction<Record<string, HistoryBoundary & { threadId: string }>>>;
  archivedSettingsByKey: Record<string, ProviderSettings>;
  setArchivedSettingsByKey: React.Dispatch<React.SetStateAction<Record<string, ProviderSettings>>>;
  setDraftsByKey: React.Dispatch<React.SetStateAction<Record<string, string>>>;
  rememberPrior: (threadId: string, messages: SessionMessage[]) => void;
  privacyRef: React.RefObject<boolean>;
  command: ReturnType<typeof useCommandId>;
  reloadSessions: () => void;
}

export default function SessionsView({ lang, privacy, privacyRef, accounts, recommendations, onActivateCodex,
  onActivateClaude, onActivateAntigravity, onOpenPairing, onToast, navigation, onNavigated, apiCreditSummaries = [],
  apiCreditPins = {}, pendingApiSessionLaunch, onApiSessionLaunchConsumed }: SessionsViewProps) {
  const ko = lang === 'ko';
  const [sessions, setSessions] = useState<SessionSummary[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [sidebarOpen, setSidebarOpen] = useStoredFlag('nocap-sessions-sidebar', true);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const resize = useSidebarResize(rootRef);
  const [showAgents, setShowAgents] = useStoredFlag('nocap-sessions-show-agents', false);
  const [wide, setWide] = useStoredFlag('nocap-sessions-wide', false);
  const toggleWide = useCallback(() => setWide(v => !v), [setWide]);
  const [query, setQuery] = useState('');
  useLayoutEffect(() => { if (privacy) setQuery(''); }, [privacy]);

  // The workspace: pane A always, pane B beside it while the split is open.
  const restoreKey = (raw: string | null) => raw && raw !== 'live:' ? raw : null;
  const [primaryKey, setPrimaryKey] = useStoredState('nocap-sessions-selected', restoreKey, key => key ?? '');
  const [secondaryKey, setSecondaryKey] = useStoredState('nocap-sessions-split-key', restoreKey, key => key ?? '');
  const restored = useRef({ a: primaryKey, b: secondaryKey });
  const [splitOpen, setSplitOpen] = useStoredFlag('nocap-sessions-split-open', false);
  const [focusedPane, setFocusedPane] = useState<PaneId>('a');
  const [diffOpen, setDiffOpen] = useStoredFlag('nocap-sessions-diff-open', false);
  const paneBKey = secondaryKey === primaryKey ? null : secondaryKey;
  const focus: PaneId = splitOpen ? focusedPane : 'a';
  const focusKey = focus === 'a' ? primaryKey : paneBKey;
  const panes = useRef({ primaryKey, secondaryKey: paneBKey, splitOpen, focus });
  useLayoutEffect(() => { panes.current = { primaryKey, secondaryKey: paneBKey, splitOpen, focus }; });

  const [find, setFind] = useState<FindState>({ open: false, nonce: 0, pane: 'a', key: null });
  const openFind = useCallback((pane: PaneId) => {
    const key = pane === 'a' ? panes.current.primaryKey : panes.current.secondaryKey;
    setFind(f => ({ open: true, nonce: f.nonce + 1, pane, key }));
  }, []);
  const closeFind = useCallback(() => setFind(f => f.open ? { ...f, open: false } : f), []);

  const liveA = liveIdOf(primaryKey);
  const liveB = splitOpen ? liveIdOf(paneBKey) : null;
  const [sideKey, setSideKey] = useState<string | null>(null);
  const [sideSessions, setSideSessions] = useState<Record<string, SideChatSession>>({});
  const [sideBusy, setSideBusy] = useState<ReadonlySet<string>>(new Set());
  const pendingSide = useRef(new Set<string>());
  const pendingBranches = useRef(new Set<string>());
  const sideVisible = !!sideKey && sideKey === focusKey;
  const sideSession = sideVisible ? sideSessions[sideKey] : undefined;
  const sideChatThreadId = sideSession?.threadId;
  const extraThreads = useMemo(() => [...new Set([liveB, sideChatThreadId].filter((id): id is string => !!id && id !== liveA))],
    [liveA, liveB, sideChatThreadId]);
  // The default selection is made once. After that the selection is the user's,
  // including "nothing selected" (the landing).
  const didInitialSelectRef = useRef(false);
  const sessionByKey = useMemo(() => new Map(sessions.map(s => [sessionKey(s), s])), [sessions]);
  // A thread the daemon no longer has (it restarted) gives way to the archive it continued.
  const clearMissingThread = useCallback((id: string) => {
    setSideSessions(prev => {
      const stale = Object.keys(prev).filter(key => prev[key].threadId === id);
      if (!stale.length) return prev;
      const next = { ...prev };
      for (const key of stale) next[key] = { ...prev[key], threadId: undefined };
      return next;
    });
    const archive = readThreadArchives()[id];
    const fallbackKey = archive && (!didInitialSelectRef.current || sessionByKey.has(archive)) ? archive : null;
    const fallBack = (key: string | null) => key === 'live:' + id ? fallbackKey : key;
    setPrimaryKey(fallBack);
    setSecondaryKey(fallBack);
  }, [sessionByKey, setPrimaryKey, setSecondaryKey]);
  const splitHost = useRef<HTMLDivElement>(null);
  const [bothVisible, setBothVisible] = useState(false);
  useLayoutEffect(() => {
    const el = splitHost.current;
    if (!el) return;
    const update = () => setBothVisible(el.getBoundingClientRect().width >= 640);
    update();
    const observer = new ResizeObserver(update);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);
  const [archiveLinks, setArchiveLinks] = useState<Record<string, HistoryBoundary & { threadId: string }>>({});
  const visibleA = focus === 'a' || bothVisible ? primaryKey : null;
  const visibleB = splitOpen && (focus === 'b' || bothVisible) ? paneBKey : null;
  const isVisible = useCallback((thread: HarnessThreadSummary) => thread.thread_id === sideChatThreadId || [visibleA, visibleB].some(key => {
    if (!key) return false;
    if (liveIdOf(key) === thread.thread_id) return true;
    const archive = sessionByKey.get(key);
    return !!archive && isThreadOf(thread, archive, archiveLinks[key]?.threadId);
  }), [visibleA, visibleB, sessionByKey, archiveLinks, sideChatThreadId]);
  // One socket for both panes: each streams live, and neither tears the other down.
  const stream = useHarnessStream(liveA, extraThreads, clearMissingThread, isVisible);
  const command = useCommandId();

  // One ranking for the #1 pill, the #1 badges and the new-chat default: the
  // socket's live order once it has arrived, the dashboard's until then.
  const cookRanking = useMemo<CookRank[]>(() => [...(stream.cookOrder ?? recommendations)].sort((a, b) => a.rank - b.rank),
    [stream.cookOrder, recommendations]);
  const top = cookRanking[0];
  const topAccount = accounts.find(a => a.id === top?.account_id);
  const topMode = top?.session_5h_mode ?? (topAccount && resolveSession5hMode(topAccount));
  const showWeekly = topMode === 'weekly_only' || top?.session_remaining == null;
  const remaining = showWeekly ? top?.weekly_remaining : top?.session_remaining;
  const percent = remaining == null ? '—' : Math.round(remaining) + '%';
  const topRemaining = showWeekly ? (ko ? `주간 ${percent}` : `${percent} weekly`) : `5h ${percent}`;
  const quotaHint = showWeekly && topMode !== 'capped'
    ? topRemaining + (ko ? ' (5h 제한 없음)' : ' (no 5h limit)')
    : topRemaining;
  const needle = fold(query.trim());
  const searching = needle.length > 0;

  const [draftsByKey, setDraftsByKey] = useState<Record<string, string>>({});
  const [privateDrafts, setPrivateDrafts] = useState<Record<string, boolean>>({});
  const [archivedSettingsByKey, setArchivedSettingsByKey] = useState<Record<string, ProviderSettings>>({});
  const [priorMessagesByThreadId, setPriorMessagesByThreadId] = useState<Record<string, SessionMessage[]>>({});
  const setDraftFor = useCallback((key: string, update: React.SetStateAction<string>) => setDraftsByKey(previous => {
    const current = previous[key] ?? '';
    const next = typeof update === 'function' ? update(current) : update;
    return next === current ? previous : { ...previous, [key]: next };
  }), []);

  const voiceSubmit = useRef<((startedTurnId: string | null) => void) | null>(null);
  const voiceSteerHandoff = useRef<HarnessThreadSummary | null>(null);
  const voice = useVoice({
    ko, onError: onToast,
    onLiveDraft: draft => { if (focusKey) setDraftFor(focusKey, draft); },
    onFinalAutoSend: startedTurnId => voiceSubmit.current?.(startedTurnId),
  });
  const { commitForImmediateSend, stopSpeaking } = voice;
  useLayoutEffect(() => () => {
    commitForImmediateSend();
    stopSpeaking();
  }, [focusKey, privacy, commitForImmediateSend, stopSpeaking]);
  useLayoutEffect(() => {
    if (privacy || !voice.voiceMode || voiceSteerHandoff.current?.thread_id !== liveIdOf(focusKey)) voiceSteerHandoff.current = null;
  }, [focusKey, privacy, voice.voiceMode]);

  useEffect(() => {
    setPrivateDrafts(prev => {
      const spent = Object.keys(prev).filter(key => !draftsByKey[key]);
      if (!spent.length) return prev;
      const next = { ...prev };
      for (const key of spent) delete next[key];
      return next;
    });
  }, [draftsByKey]);
  const rememberPrior = useCallback((threadId: string, messages: SessionMessage[]) => {
    setPriorMessagesByThreadId(prev => {
      if (prev[threadId]?.length) return prev;
      const entries = Object.entries(prev).filter(([id]) => id !== threadId);
      return Object.fromEntries([...entries.slice(-29), [threadId, messages]]);
    });
  }, []);

  const newComposer = useComposerGuard();
  const [newChatOpen, setNewChatOpen] = useState(false);
  const [newSettings, setNewSettings] = useState<ProviderSettings>(() => defaultSettingsFor('codex'));
  const stagedFromHandoffRef = useRef(false);
  const newChatProvider = newSettings.provider;
  const newCap = capForSettings(stream.capabilities.find(c => c.provider === newChatProvider), newSettings);
  function apiModelChoicesFor(provider: ProviderKind, selector?: string) {
    const eligible = eligibleCreditAccounts(provider, accounts, apiCreditSummaries);
    const matching = eligible.filter(({ account, allowance }) => selector === 'auto' ? allowance > 0 : account.id === selector);
    return [...new Set(matching.flatMap(entry => entry.verified))];
  }
  function creditControlsFor(settings: ProviderSettings) {
    const provider = settings.provider;
    return {
      apiCreditChoices: buildApiCreditChoices(provider, accounts, apiCreditSummaries, apiCreditPins, ko, privacy),
      apiModelChoices: apiModelChoicesFor(provider, settings.api_credit_account_id),
      apiModelsForAccount: (selector: string) => apiModelChoicesFor(provider, selector),
    };
  }
  const [newChatCwd, setNewChatCwd] = useState('');
  const [newChatCwdError, setNewChatCwdError] = useState('');
  const [newChatPrompt, setNewChatPrompt] = useState('');
  const [newChatIsolate, setNewChatIsolate] = useState(false);
  const [startingNewChat, setStartingNewChat] = useState(false);
  // Until a provider is picked by hand, a new chat starts on the #1 cook-order one.
  const providerPicked = useRef(false);
  const cookProvider = useMemo(() => cookRanking
    .find(r => stream.capabilities.find(c => c.provider === r.provider)?.available !== false)?.provider,
  [cookRanking, stream.capabilities]);

  // The folder field is typed into, so Git is asked once the typing pauses.
  const typedCwd = newChatCwd.trim();
  const [gitCwd, setGitCwd] = useState('');
  useEffect(() => {
    if (!newChatOpen) return;
    const timer = window.setTimeout(() => setGitCwd(typedCwd), 250);
    return () => window.clearTimeout(timer);
  }, [newChatOpen, typedCwd]);
  const newChatGit = useGitStatus(newChatOpen && gitCwd ? gitCwd : null);
  const canIsolate = !!newChatGit?.is_git_repo && newChatGit.has_commits !== false && gitCwd === typedCwd;
  const checkingGit = !!typedCwd && (gitCwd !== typedCwd || newChatGit === undefined);
  const isolationBlocked = newChatIsolate && !canIsolate;

  const searchInputRef = useRef<HTMLInputElement | null>(null);

  // What the global shortcuts act on, kept current without re-binding the listener.
  const shortcuts = useRef({ newChat: () => {}, find: () => {}, toggleSide: () => {}, canFind: false });

  // ⌘K search, ⌘\ sidebar, ⌘N or ⌘⇧O new agent, ⌘F find in the focused pane.
  // Matched by physical key as well: under a Hangul layout the K key can report ㅏ and \ reports ₩.
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (!(e.metaKey || e.ctrlKey) || e.altKey) return;
      const key = e.key.toLowerCase();
      if (document.querySelector('dialog[open], [role="dialog"][aria-modal="true"]')) return;
      if ((key === 'k' || e.code === 'KeyK') && !e.shiftKey) {
        e.preventDefault();
        setSidebarOpen(true);
        setTimeout(() => {
          searchInputRef.current?.focus();
          searchInputRef.current?.select();
        }, 20);
      } else if (e.key === '\\' || e.code === 'Backslash') {
        e.preventDefault();
        setSidebarOpen((v) => !v);
      } else if (((key === 'o' || e.code === 'KeyO') && e.shiftKey) || ((key === 'n' || e.code === 'KeyN') && !e.shiftKey)) {
        e.preventDefault();
        shortcuts.current.newChat();
      } else if ((key === 'b' || e.code === 'KeyB') && e.shiftKey && shortcuts.current.canFind) {
        e.preventDefault();
        if (!e.repeat) shortcuts.current.toggleSide();
      } else if ((key === 'f' || e.code === 'KeyF') && !e.shiftKey && shortcuts.current.canFind) {
        e.preventDefault();
        shortcuts.current.find();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  // A find belongs to the conversation it was opened in.
  const findKey = find.pane === 'a' ? primaryKey : splitOpen ? paneBKey : null;
  useLayoutEffect(() => { if (find.open && find.key !== findKey) closeFind(); }, [find, findKey, closeFind]);

  const sessionsRequest = useRef<{ showAgents: boolean } | null>(null);
  const loadSessions = useCallback(async (showSpinner = false) => {
    if (showSpinner) setRefreshing(true);
    if (sessionsRequest.current?.showAgents === showAgents) return;
    const request = { showAgents };
    sessionsRequest.current = request;
    try {
      // Background agent runs stay out unless asked for; the filter is repeated
      // here in case an older daemon ignores the query parameter.
      const all = await api.getSessions(120, showAgents);
      // A slower, older request must not undo a newer one (the agents toggle changes the query).
      if (request !== sessionsRequest.current) return;
      const list = showAgents ? all : all.filter(s => !s.is_background_worker);
      setSessions(list);
      if (!didInitialSelectRef.current) {
        didInitialSelectRef.current = true;
        setPrimaryKey((prev) => {
          if (liveIdOf(prev)) return prev;
          if (prev && list.some((s) => sessionKey(s) === prev)) return prev;
          // Default selection: prefer actively running session first
          const running = list.find((s) => s.status === 'active') ?? list[0];
          return running ? sessionKey(running) : null;
        });
        setSecondaryKey(prev => !prev || liveIdOf(prev) || list.some(s => sessionKey(s) === prev) ? prev : null);
      }
    } catch (e) {
      console.error(failureText(e, ko, privacyRef.current));
    } finally {
      if (request === sessionsRequest.current) {
        sessionsRequest.current = null;
        setLoading(false);
        setRefreshing(false);
      }
    }
  }, [showAgents, ko, privacyRef, setPrimaryKey, setSecondaryKey]);

  useEffect(() => {
    loadSessions(false);
    const id = setInterval(() => loadSessions(false), 5000);
    const onFocus = () => loadSessions(false);
    window.addEventListener('focus', onFocus);
    return () => {
      clearInterval(id);
      sessionsRequest.current = null;
      window.removeEventListener('focus', onFocus);
    };
  }, [loadSessions]);


  useEffect(() => {
    if (!stream.indexLoaded || !didInitialSelectRef.current) return;
    for (const pane of ['a', 'b'] as const) {
      const key = restored.current[pane];
      restored.current[pane] = null;
      const id = liveIdOf(key);
      if (!id || stream.threads.some(t => t.thread_id === id)) continue;
      const archive = readThreadArchives()[id];
      const fallback = archive && sessionByKey.has(archive) ? archive : null;
      (pane === 'a' ? setPrimaryKey : setSecondaryKey)(prev => prev === key ? fallback : prev);
    }
  }, [stream.indexLoaded, stream.threads, sessionByKey, setPrimaryKey, setSecondaryKey]);

  // Every archived session that already has a live thread, so the sidebar can
  // show one row for the pair instead of two.
  const linkedThreads = useMemo(() => {
    const map = new Map<string, HarnessThreadSummary>();
    for (const s of sessions) {
      const key = sessionKey(s);
      const thread = stream.threads.find(t => isThreadOf(t, s, archiveLinks[key]?.threadId));
      if (thread) map.set(key, thread);
    }
    return map;
  }, [sessions, archiveLinks, stream.threads]);
  const observedModels = useMemo(() => Array.from(new Set(sessions.flatMap(s => {
    const model = s.provider === 'antigravity' && defaultSettingsFor('antigravity', s.model).model;
    return model ? [model] : [];
  }))), [sessions]);

  // Claude and agy threads carry a daemon-assigned ID; the thread summary names
  // the provider's own conversation ID beside it. Either pane's thread is linked
  // to its archive this way.
  const threadA = liveA ? stream.snapshotsById[liveA]?.thread : undefined;
  const threadB = liveB ? stream.snapshotsById[liveB]?.thread : undefined;
  const [providerA, nativeA, providerB, nativeB] = [threadA?.provider, threadA?.native_resume_id, threadB?.provider, threadB?.native_resume_id];
  useEffect(() => {
    const open: [string | null, ProviderKind | undefined, string | undefined][] = [[liveA, providerA, nativeA], [liveB, providerB, nativeB]];
    for (const [liveId, provider, nativeId] of open) {
      if (!liveId || !provider || !nativeId) continue;
      const archive = sessions.find(s => s.provider === provider && (s.resume_id === nativeId || s.id === nativeId));
      if (!archive) continue;
      const key = sessionKey(archive);
      rememberThreadArchive(liveId, key);
      setArchiveLinks(prev => prev[key]?.threadId === liveId ? prev : { ...prev, [key]: { threadId: liveId } });
    }
  }, [liveA, providerA, nativeA, liveB, providerB, nativeB, sessions]);

  // Puts a conversation in a pane. One conversation is never shown twice: if
  // the other pane already holds it, the two panes trade places.
  const linksRef = useRef(linkedThreads);
  useLayoutEffect(() => { linksRef.current = linkedThreads; }, [linkedThreads]);
  const place = useCallback((pane: PaneId, key: string, archiveKey?: string, focusPane = true) => {
    const now = panes.current;
    const target = pane === 'a' ? now.primaryKey : now.secondaryKey;
    const other = pane === 'a' ? now.secondaryKey : now.primaryKey;
    const canonical = (k: string | null) => {
      if (k === archiveKey) return key;
      const thread = k && linksRef.current.get(k);
      return thread ? 'live:' + thread.thread_id : k;
    };
    if (liveIdOf(key)) {
      for (const alias of [archiveKey, target, other]) {
        if (alias && alias !== key && canonical(alias) === key) {
          setDraftsByKey(prev => migrateDraft(prev, alias, key));
          setPrivateDrafts(prev => prev[alias] ? { ...prev, [key]: true } : prev);
        }
      }
    }
    if (pane === 'b' && !target && canonical(other) === canonical(key)) {
      // Opening a split from its only chat leaves the second pane ready for a different chat.
      setPrimaryKey(key);
      setSecondaryKey(null);
      setSplitOpen(true);
      setFocusedPane('b');
      return;
    }
    if (canonical(other) === canonical(key)) {
      const replacement = canonical(target) === canonical(key) ? null : target;
      (pane === 'a' ? setSecondaryKey : setPrimaryKey)(replacement);
    }
    (pane === 'a' ? setPrimaryKey : setSecondaryKey)(key);
    if (pane === 'b') setSplitOpen(true);
    if (focusPane) setFocusedPane(pane);
  }, [setPrimaryKey, setSecondaryKey, setSplitOpen]);

  // A restored pair can predate discovery of the archive's live thread.
  useLayoutEffect(() => {
    if (!primaryKey || !secondaryKey) return;
    if (primaryKey === secondaryKey) { setSecondaryKey(null); return; }
    const a = liveIdOf(primaryKey) || linkedThreads.get(primaryKey)?.thread_id;
    const b = liveIdOf(secondaryKey) || linkedThreads.get(secondaryKey)?.thread_id;
    if (a && a === b) place(focus, 'live:' + a);
  }, [primaryKey, secondaryKey, linkedThreads, place, focus, setSecondaryKey]);

  const filtered = useMemo(() => !needle ? sessions : sessions.filter(s =>
    (privacy ? [providerStyle[s.provider].short] : [s.title, s.project, s.last_user_message, s.last_assistant_message]).some(text => !!text && fold(text).includes(needle))),
  [sessions, needle, privacy]);

  // Live threads that no archived row or side drawer already stands for.
  const sideThreadIds = useMemo(() => new Set(Object.values(sideSessions).flatMap(s => s.threadId ? [s.threadId] : [])), [sideSessions]);
  const sidebarThreads = useMemo(() => {
    const merged = new Set(filtered.flatMap(s => linkedThreads.get(sessionKey(s))?.thread_id ?? []));
    return stream.threads.filter(t => !merged.has(t.thread_id) && !sideThreadIds.has(t.thread_id) &&
      (!needle || (privacy ? [providerStyle[t.provider].short] : [t.title, t.cwd, t.provider]).some(text => !!text && fold(text).includes(needle))));
  }, [filtered, linkedThreads, sideThreadIds, stream.threads, needle, privacy]);

  // Archived sessions and live threads as one list; the sidebar files them by status and by project.
  const rows = useMemo(() => toRows(filtered, linkedThreads, sidebarThreads), [filtered, linkedThreads, sidebarThreads]);
  const isSelectedRow = useCallback((row: ChatRow) => holds(row, primaryKey, liveA), [primaryKey, liveA]);
  const isSplitRow = useCallback((row: ChatRow) => splitOpen && holds(row, secondaryKey, liveB), [splitOpen, secondaryKey, liveB]);
  // The hook marks a finished chat by its `live:` key; a row linked to an archive answers to the bare thread id.
  const unreadDone = useMemo(() => {
    const ids = new Set(stream.unreadDoneIds);
    for (const key of stream.unreadDoneIds) ids.add(key.slice(5));
    return ids;
  }, [stream.unreadDoneIds]);

  // Live-only threads are conversations too, so the landing counts them.
  const counts = useMemo(() => countChats(sessions, linkedThreads, stream.threads.filter(t => !sideThreadIds.has(t.thread_id))), [sessions, linkedThreads, sideThreadIds, stream.threads]);

  // A linked session opens straight into its live thread; its earlier history
  // is fetched once so the transcript reads as one conversation.
  function openLinked(session: SessionSummary, thread: HarnessThreadSummary, pane: PaneId) {
    const key = sessionKey(session);
    const threadId = thread.thread_id;
    setArchiveLinks(prev => prev[key]?.threadId === threadId ? prev : { ...prev, [key]: { threadId } });
    rememberThreadArchive(threadId, key);
    place(pane, 'live:' + threadId, key);
    if (priorMessagesByThreadId[threadId]) return;
    api.getSessionDetail(session.provider, session.id).then(loaded =>
      rememberPrior(threadId, loaded.messages),
    ).catch(() => { /* The live thread still renders without its archive. */ });
  }

  function openRow(row: ChatRow, pane: PaneId) {
    if (row.session && row.thread) openLinked(row.session, row.thread, pane);
    else place(pane, row.key);
  }

  const recentCwds = useMemo(() => {
    const seen = new Set<string>();
    const dirs: string[] = [];
    for (const s of sessions) {
      if (s.cwd && !s.cwd.includes('/scratch-workspaces/') && !seen.has(s.cwd)) {
        seen.add(s.cwd);
        dirs.push(s.cwd);
      }
    }
    return dirs;
  }, [sessions]);

  // A `+` on a project opens the dialog already pointed there:
  // `presetCwd` null means "no workspace", undefined keeps the usual default.
  function openNewChat(presetProvider?: ProviderKind, presetCwd?: string | null) {
    // An unpreset open starts from the usual default, not from wherever the last dialog pointed.
    setNewChatCwd(presetCwd !== undefined ? presetCwd ?? '' : privacy ? '' : recentCwds[0] ?? '');
    setNewChatCwdError('');
    // Isolation is chosen per chat, never carried over.
    setNewChatIsolate(false);
    // Keep settings when reopening the dialog for the same provider.
    const provider = presetProvider ?? (!providerPicked.current && cookProvider ? cookProvider : newSettings.provider);
    setNewSettings(provider !== newSettings.provider ? defaultSettingsFor(provider) : newSettings);
    setNewChatOpen(true);
  }
  const closeNewChat = useCallback(() => {
    setNewChatOpen(false);
    setNewChatCwdError('');
    if (stagedFromHandoffRef.current) {
      stagedFromHandoffRef.current = false;
      setNewSettings(current => defaultSettingsFor(current.provider));
    }
    // A hand-picked provider holds for one dialog; the next open follows the cook order again.
    providerPicked.current = false;
  }, []);
  useLayoutEffect(() => {
    shortcuts.current = {
      newChat: () => openNewChat(),
      find: () => openFind(focus),
      toggleSide: () => { if (focusKey) toggleSide(focusKey); },
      canFind: !!liveIdOf(focusKey) || (!!focusKey && sessionByKey.has(focusKey)),
    };
  });

  useEffect(() => {
    if (!navigation) return;
    if (navigation.kind === 'new') {
      if (!startingNewChat) shortcuts.current.newChat();
    } else {
      closeNewChat();
      if (navigation.kind === 'thread') {
        const key = 'live:' + navigation.threadId;
        const now = panes.current;
        const matches = (held: string | null) => held === key || (!!held && linksRef.current.get(held)?.thread_id === navigation.threadId);
        const pane = now.splitOpen && matches(now.secondaryKey) ? 'b' : matches(now.primaryKey) ? 'a' : now.focus;
        place(pane, key);
        void stream.refresh();
      }
    }
    onNavigated(navigation);
  }, [navigation, onNavigated, closeNewChat, place, startingNewChat, stream.refresh]);

  const launchCwd = newChatOpen ? typedCwd : focusKey ? sourceFor(focusKey)?.cwd?.trim() : undefined;
  const waitingForLaunchCwd = !newChatOpen && !!focusKey && !launchCwd &&
    (liveIdOf(focusKey) ? !stream.indexLoaded && !stream.connectionError : loading);
  const handledApiLaunchSeqRef = useRef<number | null>(null);
  const inFlightApiLaunch = useRef(false);
  const [apiLaunchBusy, setApiLaunchBusy] = useState(false);
  const [apiLaunchError, setApiLaunchError] = useState<{ request: ApiSessionLaunch; cwd?: string } | null>(null);
  const launchApiSession = useCallback(async (request: ApiSessionLaunch, cwd?: string) => {
    if (inFlightApiLaunch.current) return;
    inFlightApiLaunch.current = true;
    handledApiLaunchSeqRef.current = request.seq;
    setApiLaunchBusy(true);
    setApiLaunchError(null);
    const submitPane = panes.current.focus;
    const settings = apiCreditSettings({ provider: request.provider }, request.accountId);
    function selectWorkspace(code: string) {
      providerPicked.current = true;
      stagedFromHandoffRef.current = true;
      setNewSettings(settings);
      setNewChatCwd('');
      setNewChatCwdError(harnessErrorText(code, ko));
      setNewChatIsolate(false);
      setNewChatOpen(true);
    }
    try {
      if (usesNativeApi(settings) && !isValidProjectWorkspace(cwd)) {
        selectWorkspace('workspace_required');
        return;
      }
      const thread = await createSessionThread({
        provider: request.provider, cwd: cwd || undefined, settings,
        command_id: request.commandId,
      });
      stream.remember(thread);
      closeNewChat();
      place(submitPane, 'live:' + thread.thread_id, undefined, false);
    } catch (e) {
      const message = errorMessage(e);
      const workspaceCode = ['workspace_required', 'cwd_not_found', 'remote_cwd_not_allowed'].find(code => message.includes(code));
      if (workspaceCode) selectWorkspace(workspaceCode);
      else setApiLaunchError({ request, cwd });
    } finally {
      inFlightApiLaunch.current = false;
      setApiLaunchBusy(false);
      onApiSessionLaunchConsumed?.(request.seq);
    }
  }, [ko, closeNewChat, place, stream.remember, onApiSessionLaunchConsumed]);
  useEffect(() => {
    if (pendingApiSessionLaunch && !waitingForLaunchCwd && !apiLaunchBusy && handledApiLaunchSeqRef.current !== pendingApiSessionLaunch.seq) {
      void launchApiSession(pendingApiSessionLaunch, launchCwd);
    }
  }, [pendingApiSessionLaunch, launchCwd, waitingForLaunchCwd, apiLaunchBusy, launchApiSession]);

  const handleStartNewChat = async () => {
    const prompt = newChatPrompt.trim();
    if (startingNewChat || !newCap?.available || isolationBlocked) return;
    const submitPane = panes.current.focus;
    setStartingNewChat(true);
    setNewChatCwdError('');
    try {
      const body: CreateHarnessThreadRequest = {
        provider: newChatProvider, cwd: typedCwd || undefined,
        // The daemon cuts a worktree under `<repo>/.nocap-worktrees/` and starts the agent inside it.
        create_worktree: newChatIsolate || undefined,
        initial_prompt: prompt || undefined, settings: newSettings,
      };
      const thread = await command(body, command_id => createSessionThread({ ...body, command_id }));
      stream.remember(thread);
      // A native notification may have moved focus while the launch was pending.
      place(submitPane, 'live:' + thread.thread_id, undefined, false);
      setNewChatPrompt('');
      closeNewChat();
    } catch (e) {
      const raw = errorMessage(e);
      // A bad folder is fixed in the field beside it, so the message goes there.
      if (['workspace_required', 'cwd_not_found', 'remote_cwd_not_allowed', 'not_a_git_repo', 'git_repo_has_no_commits'].some(code => raw.includes(code))) setNewChatCwdError(harnessErrorText(raw, ko));
      else onToast(failureText(e, ko, privacyRef.current));
    } finally {
      setStartingNewChat(false);
    }
  };

  const workspace: Workspace = {
    voice, voiceSubmit, voiceSteerHandoff,
    ko, privacy, onToast, accounts, onActivateCodex, stream, observedModels, creditControlsFor,
    archiveLinks, setArchiveLinks, archivedSettingsByKey, setArchivedSettingsByKey,
    setDraftsByKey, rememberPrior, command, privacyRef, reloadSessions: () => void loadSessions(false),
  };

  // The inspector follows the focused pane: its turn diff, and its composer for line comments.
  const focusLive = liveIdOf(focusKey);
  const focusSnapshot = focusLive ? stream.snapshotsById[focusLive] : undefined;
  const focusDiff = useMemo(() => turnDiff(focusSnapshot), [focusSnapshot]);
  const commentOnLine = useCallback(({ file, line, comment }: DiffLineComment) => {
    if (!focusKey) return;
    const quoted = line.trim().slice(0, 160);
    const note = `[Diff review] ${file || (ko ? '변경' : 'changes')} (${quoted}): ${comment}`;
    setDraftFor(focusKey, previous => previous.trim() ? previous.replace(/\s+$/, '') + '\n' + note : note);
  }, [focusKey, ko, setDraftFor]);

  /** The conversation a pane holds: its provider, its live thread where it has one, and the settings it runs with. */
  function sourceFor(key: string) {
    const liveId = liveIdOf(key);
    const thread = liveId ? stream.snapshotsById[liveId]?.thread ?? stream.threads.find(t => t.thread_id === liveId) : linkedThreads.get(key);
    if (thread) {
      return { provider: thread.provider, id: thread.thread_id, liveId: thread.thread_id as string | undefined, cwd: thread.cwd,
        title: thread.title, settings: thread.settings, model: thread.model ?? thread.settings.model };
    }
    const archive = sessionByKey.get(key);
    if (archive) {
      const settings = archivedSettingsByKey[key] ?? defaultSettingsFor(archive.provider);
      return { provider: archive.provider, id: archive.id, liveId: undefined, cwd: archive.cwd ?? undefined,
        title: archive.title, settings, model: settings.model ?? archive.model ?? undefined };
    }
  }
  type PaneSource = NonNullable<ReturnType<typeof sourceFor>>;
  const retryLater = () => new Notice(ko ? '잠시 후 다시 시도하세요.' : 'Please try again in a moment.');
  // Codex opens `/side` only on a conversation that has begun. Where that cannot be told here, the daemon decides.
  function sideUnavailable(key: string, source: PaneSource) {
    const liveId = source.liveId;
    if (source.provider !== 'codex' || !liveId || sideSessions[key]?.threadId) return false;
    const snapshot = stream.snapshotsById[liveId];
    if (!snapshot || !stream.synchronizedById[liveId]) return false;
    return !snapshot.items.length && !isActiveThread(snapshot.thread) && !priorMessagesByThreadId[liveId]?.length &&
      !Object.values(archiveLinks).some(link => link.threadId === liveId);
  }
  const sideNotStarted = () => new Notice(ko ? '먼저 메시지를 보낸 뒤 /side를 사용해 주세요'
    : "'/side' is unavailable until the current conversation has started.");
  function toggleSide(key: string) {
    if (usesNativeApi(sourceFor(key)?.settings)) return;
    setSideKey(current => current === key ? null : key);
    setDiffOpen(false);
  }
  const patchSide = (key: string, patch: (held: SideChatSession) => Partial<SideChatSession>) =>
    setSideSessions(prev => {
      const held = prev[key] ?? emptySideChat;
      return { ...prev, [key]: { ...held, ...patch(held) } };
    });
  // A side chat is the pane's own app throughout: Claude answers a live thread
  // beside its turn, Codex forks an ephemeral thread, agy seeds one with the
  // conversation. A pane with no live thread falls back to a context-seeded thread.
  async function sendSide(key: string, prompt: string) {
    const source = sourceFor(key);
    if (!source || pendingSide.current.has(key)) throw retryLater();
    if (sideUnavailable(key, source)) throw sideNotStarted();
    const session = sideSessions[key] ?? emptySideChat;
    const { provider, liveId } = source;
    const sendInto = async (thread: HarnessThreadSummary) => {
      requireApiWorkspace(thread.settings, thread.cwd);
      const id = thread.thread_id;
      const result = await command(['side', id, prompt], command_id => api.sendHarnessTurn(id, { prompt, command_id }));
      if (!result.ok) throw Error(ko ? '전송 실패' : 'Send failed');
    };
    pendingSide.current.add(key);
    setSideBusy(new Set(pendingSide.current));
    try {
      const id = session.threadId;
      if (id) {
        const snapshot = stream.snapshotsById[id];
        // A hidden drawer has no subscription. Recheck its thread before a follow-up.
        let thread = snapshot && stream.synchronizedById[id] ? snapshot.thread : undefined;
        if (!thread) {
          try {
            thread = (await api.getHarnessThread(id)).thread;
          } catch (e) {
            if (!(e instanceof HttpError && e.status === 404) && errorMessage(e) !== 'thread_not_found') throw e;
            patchSide(key, () => ({ threadId: undefined }));
          }
        }
        if (thread) {
          if (isActiveThread(thread)) throw new Notice(ko ? '사이드 답변을 기다려 주세요.' : 'Wait for the side reply.');
          await sendInto(thread);
          return;
        }
      }
      // A missing side thread needs a replacement even when Claude also supports /btw.
      if (!id && provider === 'claude' && liveId) {
        patchSide(key, () => ({ asking: prompt }));
        try {
          const reply = await api.askSideQuestion(liveId, prompt, session.exchanges);
          patchSide(key, held => ({ notice: reply.fallback_notice,
            exchanges: [...held.exchanges, { question: prompt, response: reply.response }] }));
          return;
        } catch (e) {
          if (!unsupported(e) && !(e instanceof HttpError && e.message === 'side_question_unsupported')) throw e;
        } finally {
          patchSide(key, () => ({ asking: undefined }));
        }
      }
      if (provider === 'codex' && liveId) {
        const fork = await api.runThreadCommand(liveId, 'side').catch(e => { if (!unsupported(e)) throw e; });
        const thread = fork?.thread;
        if (thread) {
          // Kept before the question goes out, so a failed send retries in this fork.
          stream.remember(thread);
          patchSide(key, () => ({ threadId: thread.thread_id }));
          await sendInto(thread);
          return;
        }
      }
      const body: CreateHarnessThreadRequest = { provider, cwd: source.cwd, initial_prompt: prompt,
        continue_from: { provider, session_id: source.id }, settings: sideSettings(source.settings) };
      const thread = await command(['side', key, body], command_id => createSessionThread({ ...body, command_id }));
      stream.remember(thread);
      patchSide(key, () => ({ threadId: thread.thread_id }));
    } finally {
      pendingSide.current.delete(key);
      setSideBusy(new Set(pendingSide.current));
    }
  }
  /** Gives a side chat a pane of its own. Claude's `/btw` has no thread, so its last question starts one, context included. */
  async function promoteSide(key: string) {
    const session = sideSessions[key];
    let threadId = session?.threadId;
    if (!threadId) {
      const source = sourceFor(key);
      const last = session?.exchanges[session.exchanges.length - 1];
      if (!source || !last) return;
      if (pendingSide.current.has(key)) throw retryLater();
      pendingSide.current.add(key);
      setSideBusy(new Set(pendingSide.current));
      try {
        const body: CreateHarnessThreadRequest = { provider: source.provider, cwd: source.cwd, initial_prompt: last.question,
          continue_from: { provider: source.provider, session_id: source.id },
          settings: source.settings.api_credit_account_id ? source.settings : undefined };
        const thread = await command(['side-fork', key, body], command_id => createSessionThread({ ...body, command_id }));
        stream.remember(thread);
        threadId = thread.thread_id;
      } finally {
        pendingSide.current.delete(key);
        setSideBusy(new Set(pendingSide.current));
      }
    }
    if (panes.current.focus === 'b') setPrimaryKey(key);
    place('b', 'live:' + threadId);
    setSideKey(null);
  }
  /** The pane's conversation, oldest first: an archive as stored, a live thread after whatever its archive held. */
  async function transcriptOf(key: string): Promise<SessionMessage[]> {
    const archive = sessionByKey.get(key);
    if (archive) return (await api.getSessionDetail(archive.provider, archive.id)).messages;
    const liveId = liveIdOf(key);
    if (!liveId) return [];
    const snapshot = stream.snapshotsById[liveId] ?? await api.getHarnessThread(liveId);
    const timeline = snapshot.items.some(item => item.id.startsWith('hist:')) ? { prior: [], items: snapshot.items }
      : reconcileHistory(priorMessagesByThreadId[liveId] ?? [], snapshot.items, Object.values(archiveLinks).find(link => link.threadId === liveId));
    return [...timeline.prior, ...timeline.items.flatMap((item): SessionMessage[] =>
      item.kind === 'message' && (item.role === 'user' || item.role === 'assistant') && item.text
        ? [{ role: item.role, text: item.text, timestamp: item.timestamp, model: null }] : [])];
  }
  async function runLocal(pane: PaneId, key: string, name: LocalCommand, argument = '') {
    if (name === 'diff') {
      if (privacyRef.current) throw new Notice(ko ? 'Diff를 보려면 프라이버시 모드를 꺼 주세요.' : 'Turn off privacy mode to view the diff.');
      setFocusedPane(pane);
      setSideKey(null);
      setDiffOpen(!(diffOpen && focus === pane));
      return;
    }
    const source = sourceFor(key);
    if (!source) throw retryLater();
    if (name === 'side') {
      if (sideUnavailable(key, source)) throw sideNotStarted();
      const held = sideSessions[key];
      // Claude's bare `/btw` reopens what was last asked; with nothing asked yet, it says how to ask.
      if (!argument && source.provider === 'claude' && !held?.threadId && !held?.exchanges.length) {
        throw new Notice(ko ? '사용법: /btw <질문>' : 'Usage: /btw <question>');
      }
      setFocusedPane(pane);
      setDiffOpen(false);
      setSideKey(key);
      if (argument) await sendSide(key, argument);
      return;
    }
    if (name === 'status') {
      onToast(statusLine(source.settings, source.model, source.liveId ? stream.snapshotsById[source.liveId]?.token_usage : undefined, ko));
      return;
    }
    if (name === 'copy' || name === 'export') {
      if (privacyRef.current) throw new Notice(ko ? '프라이버시 모드를 끈 뒤 다시 시도해 주세요.' : 'Turn off privacy mode and try again.');
      const messages = await transcriptOf(key);
      if (name === 'copy') {
        const reply = messages.filter(m => m.role === 'assistant' && m.text.trim()).pop();
        if (!reply) throw new Notice(ko ? '복사할 답변이 아직 없습니다.' : 'There is no reply to copy yet.');
        await navigator.clipboard.writeText(reply.text).catch(() => { throw new Notice(ko ? '복사 실패' : 'Copy failed'); });
        onToast(ko ? '마지막 답변을 복사했습니다.' : 'Copied the latest reply.');
        return;
      }
      if (!messages.length) throw new Notice(ko ? '내보낼 대화가 아직 없습니다.' : 'There is nothing to export yet.');
      const speaker = providerStyle[source.provider].name;
      const file = fileNameFor(source.title);
      downloadMarkdown(file, [`# ${source.title || speaker}`, '',
        ...messages.flatMap(m => [m.role === 'user' ? '## User' : `## ${speaker}`, '', m.text, ''])].join('\n'));
      onToast(ko ? `${file}.md 파일로 저장했습니다.` : `Saved ${file}.md`);
      return;
    }
    if (name === 'compact' || name === 'review' || name === 'mcp' || name === 'skills') {
      // Codex's own thread commands: the app-server runs them, on a thread it holds.
      if (!source.liveId) throw new Notice(ko ? `/${name} 명령은 라이브 대화에서 쓸 수 있습니다. 먼저 메시지를 보내 주세요.` : `/${name} needs a live chat. Send a message first.`);
      const result = await api.runThreadCommand(source.liveId, name, argument || undefined);
      if (!result.ok) throw Error(result.text?.trim() || (ko ? `/${name} 실행 실패` : `/${name} failed`));
      if (result.thread) stream.remember(result.thread);
      void stream.refresh();
      const reply = result.text?.trim();
      onToast(name === 'compact' ? (ko ? '대화를 요약해 컨텍스트를 확보하는 중입니다.' : 'Compacting the conversation to free up context.')
        : name === 'review' ? (ko ? '리뷰를 시작했습니다.' : 'Review started.')
        : !reply ? (ko ? `/${name}: 표시할 항목이 없습니다.` : `/${name}: nothing to show.`)
        : privacyRef.current ? (ko ? '프라이버시 모드에서는 결과를 숨깁니다.' : 'The result is hidden in privacy mode.')
        : toastLine(reply));
      return;
    }
    // What is left puts a new thread in this pane: a fork carries the conversation, the others start clean.
    if (pendingBranches.current.has(key)) throw retryLater();
    if (name === 'worktree' && !source.cwd) throw new Notice(ko ? 'Worktree를 만들 작업 폴더가 없습니다.' : 'This chat has no folder to cut a worktree from.');
    pendingBranches.current.add(key);
    try {
      let thread: HarnessThreadSummary | undefined;
      if (name === 'fork' && source.provider === 'codex' && source.liveId) {
        // A live Codex thread forks natively. An older daemon falls through to a context-seeded one.
        thread = (await api.runThreadCommand(source.liveId, 'fork').catch(e => { if (!unsupported(e)) throw e; }))?.thread;
      }
      if (!thread) {
        const body: CreateHarnessThreadRequest = { provider: source.provider, cwd: source.cwd,
          settings: source.settings.api_credit_account_id ? source.settings : undefined,
          create_worktree: name === 'worktree' || undefined,
          continue_from: name === 'fork' ? { provider: source.provider, session_id: source.id } : undefined };
        thread = await command(['branch', key, body], command_id => createSessionThread({ ...body, command_id }));
      }
      stream.remember(thread);
      const now = panes.current;
      if ((pane === 'a' ? now.primaryKey : now.secondaryKey) === key && (pane === 'a' || now.splitOpen)) {
        place(pane, 'live:' + thread.thread_id, undefined, false);
      }
    } finally { pendingBranches.current.delete(key); }
  }
  const sideSource = sideVisible ? sourceFor(sideKey) : undefined;
  const sideThread = sideChatThreadId ? stream.snapshotsById[sideChatThreadId]?.thread : undefined;
  const sideCanStop = !!sideSource && !!stream.capabilities.find(c => c.provider === sideSource.provider)?.supports_interrupt;
  function insertSideAnswer(key: string, answer: string) {
    if (privacyRef.current) return;
    setDraftFor(key, previous => previous.trim() ? previous.trimEnd() + '\n\n' + answer : answer);
    setPrivateDrafts(prev => ({ ...prev, [key]: true }));
    rootRef.current?.querySelector<HTMLTextAreaElement>(`[data-pane="${focus}"] textarea[data-composer]`)?.focus();
  }
  function renderPane(pane: PaneId) {
    const key = pane === 'a' ? primaryKey : paneBKey;
    const focused = focus === pane;
    const chrome: PaneChrome = {
      pane, split: splitOpen, focused,
      onFocus: () => { if (splitOpen) setFocusedPane(pane); },
      onToggleSplit: () => {
        // Opening onto an empty pane B points the sidebar at it, so the next pick fills it.
        setFocusedPane(splitOpen || paneBKey ? 'a' : 'b');
        setSplitOpen(!splitOpen);
      },
      onClose: pane === 'b' || splitOpen ? () => {
        // Closing pane A leaves pane B's conversation as the only one.
        if (pane === 'a') setPrimaryKey(paneBKey);
        setSecondaryKey(null);
        setSplitOpen(false);
        setFocusedPane('a');
      } : key ? () => setPrimaryKey(null) : undefined,
      sideOpen: !!key && sideKey === key && focused,
      toggleSide: () => { if (key) { setFocusedPane(pane); toggleSide(key); } },
      runCommand: async (name, argument) => { if (key) await runLocal(pane, key, name, argument); },
      privateDraft: !!key && !!privateDrafts[key],
      diffOpen: diffOpen && focused,
      onToggleDiff: () => {
        setSideKey(null);
        setDiffOpen(!(diffOpen && focused));
        if (splitOpen) setFocusedPane(pane);
      },
      sidebarOpen, onOpenSidebar: () => setSidebarOpen(true), onNewChat: () => openNewChat(),
      wide, toggleWide,
      find: find.pane === pane ? find : { ...find, open: false },
      openFind: () => openFind(pane), closeFind,
    };
    const navigate = (liveKey: string, steeredThread?: HarnessThreadSummary) => {
      if (!key) return;
      const now = panes.current;
      const destination = now.primaryKey === key ? 'a' : now.splitOpen && now.secondaryKey === key ? 'b' : null;
      if (!destination) return;
      voiceSteerHandoff.current = steeredThread ?? null;
      place(destination, liveKey, key);
    };
    const liveId = liveIdOf(key);
    if (key && liveId) {
      return <ReplyAudioProvider key={pane + key} scope={key} voice={voice}>
        <LivePane threadId={liveId} workspace={workspace} chrome={chrome}
          draft={draftsByKey[key] ?? ''} setDraft={update => setDraftFor(key, update)}
          priorMessages={priorMessagesByThreadId[liveId]}
          boundary={Object.values(archiveLinks).find(link => link.threadId === liveId)}/>
      </ReplyAudioProvider>;
    }
    const summary = key ? sessionByKey.get(key) : undefined;
    if (key && summary) {
      return <ReplyAudioProvider key={pane + key} scope={key} voice={voice}>
        <ArchivePane paneKey={key} summary={summary} workspace={workspace} chrome={chrome}
          draft={draftsByKey[key] ?? ''} setDraft={update => setDraftFor(key, update)} navigate={navigate}/>
      </ReplyAudioProvider>;
    }
    // The saved selection resolves once the first list arrives; until then, no landing flash.
    return <EmptyPane key={pane + ':empty'} chrome={chrome} ko={ko} loading={loading} counts={counts}
      cookProvider={cookProvider} onNewChat={(provider?: ProviderKind) => { if (splitOpen) setFocusedPane(pane); openNewChat(provider); }}/>;
  }

  const cookPill = 'inline-flex h-[22px] min-w-0 shrink items-center gap-1 rounded-full border border-[var(--border)] bg-[var(--surface)] px-1.5 text-[10.5px] font-medium text-[var(--ink-secondary)]';
  // The top bar is one line at any sidebar width, so its tools are a size smaller than the pane's.
  const barTool = 'cursor-pointer rounded-md p-1 text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:opacity-45';
  const canSwitchTop = topAccount?.has_credentials && !topAccount.is_active_local;
  const activate = { codex: onActivateCodex, claude: onActivateClaude, antigravity: onActivateAntigravity };
  const cookHint = top ? `${ko ? '소진 순서' : 'Cook order'} #1 · ${maskIdentity(top.label, privacy)} · ${quotaHint}` : '';
  const cookBody = top && <>
    <span aria-hidden="true" className="text-[10px] leading-none">🔥</span>
    <strong className="font-mono-num font-semibold text-[var(--ink)]">#1</strong>
    <span className="truncate text-[var(--ink)]">{top.provider === 'antigravity' ? 'AGY' : providerStyle[top.provider].short}</span>
    <span className="shrink-0 font-mono-num">· {topRemaining}</span>
  </>;

  return (
    <div
      ref={rootRef}
      className="relative flex h-[calc(100vh-53px)] w-full overflow-hidden"
      style={{ backgroundColor: 'var(--surface)', ...resize.hostStyle }}
    >
      {(apiLaunchError || apiLaunchBusy) && <div role={apiLaunchError ? 'alert' : 'status'}
        className="absolute inset-x-3 top-2 z-30 mx-auto flex w-fit items-center gap-3 rounded-xl border border-[var(--warn-border)] bg-[var(--warn-bg)] px-3 py-2 text-xs text-[var(--warn-ink)]">
        {apiLaunchError ? <>
          {ko ? 'API 크레딧 대화를 시작하지 못했습니다.' : 'Could not start the API credit chat.'}
          <button type="button" className="font-semibold underline" onClick={() => {
            const commandId = globalThis.crypto?.randomUUID?.() ?? `api-retry-${Date.now()}-${Math.random().toString(36).slice(2)}`;
            void launchApiSession({ ...apiLaunchError.request, commandId }, apiLaunchError.cwd);
          }}>
            {ko ? '다시 시도' : 'Retry'}
          </button>
          <button type="button" aria-label={ko ? '알림 닫기' : 'Dismiss notification'} onClick={() => setApiLaunchError(null)}>
            <X size={14}/>
          </button>
        </> : (ko ? 'API 크레딧 대화 여는 중…' : 'Opening API credit chat…')}
      </div>}
      {/* Zone 1 · Sidebar: folds away to nothing and drags wider from its right edge. */}
      <aside
        aria-label={ko ? '통합 세션' : 'Sessions'}
        aria-hidden={!sidebarOpen}
        inert={!sidebarOpen}
        className={'shrink-0 overflow-hidden motion-reduce:transition-none ' + (resize.dragging ? '' : 'transition-[width] duration-150 ease-out')}
        style={{ width: sidebarOpen ? `var(${SIDEBAR_WIDTH_VAR})` : 0 }}
      >
        {/* Holds its own width, so the contents slide out instead of reflowing. */}
        <div className="flex h-full flex-col border-r border-[var(--border)] bg-[var(--bg)]" style={{ width: `var(${SIDEBAR_WIDTH_VAR})` }}>
          <div className="flex h-11 shrink-0 items-center gap-1 px-2">
            <button type="button" onClick={() => setSidebarOpen(false)} className={barTool}
              title={ko ? '사이드바 닫기 (⌘\\)' : 'Close sidebar (⌘\\)'} aria-label={ko ? '사이드바 닫기' : 'Close sidebar'}>
              <PanelLeftClose size={16}/>
            </button>
            <h2 className="shrink-0 pr-0.5 text-[13px] font-semibold tracking-[-0.01em] text-[var(--ink)]">Sessions</h2>
            {/* The whole quota story in one pill: who to burn first, and how much is left. */}
            {top && (canSwitchTop
              ? <button type="button" onClick={() => activate[topAccount.provider](topAccount)} title={cookHint + (ko ? ' — 눌러서 이 계정으로 전환' : ' — click to switch to it')}
                className={cookPill + ' cursor-pointer transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)]'}>{cookBody}</button>
              : <span title={cookHint} className={cookPill}>{cookBody}</span>)}
            <div className="ml-auto flex shrink-0 items-center">
              <button type="button" aria-pressed={showAgents} onClick={() => setShowAgents(v => !v)}
                title={ko ? '에이전트 작업 표시/숨기기' : 'Show/hide background agents'}
                aria-label={ko ? '에이전트 작업 표시' : 'Show background agents'}
                className={barTool + ' aria-pressed:bg-[var(--surface-hover)] aria-pressed:text-[var(--ink)]'}>
                <Bot size={14}/>
              </button>
              <button type="button" disabled={refreshing} onClick={() => { loadSessions(true); stream.refresh(); }}
                title={ko ? '새로고침' : 'Refresh'} aria-label={ko ? '새로고침' : 'Refresh'} className={barTool}>
                <RefreshCw size={13} className={refreshing ? 'animate-spin' : ''}/>
              </button>
              <button type="button" onClick={onOpenPairing} className={barTool}
                title={ko ? '모바일 페어링' : 'Mobile Pair'} aria-label={ko ? '모바일 페어링' : 'Mobile Pair'}>
                <Smartphone size={13}/>
              </button>
            </div>
          </div>

          <div className="flex items-center gap-1.5 px-2.5 pb-2.5">
            <div className="flex h-[30px] min-w-0 flex-1 items-center gap-2 rounded-lg border border-[var(--border)] bg-[var(--surface)] px-2.5 transition-shadow focus-within:border-[var(--ink-muted)] focus-within:ring-2 focus-within:ring-[var(--ink)]/10">
              <Search className="h-3.5 w-3.5 shrink-0 text-[var(--ink-muted)]" aria-hidden="true"/>
              <input
                ref={searchInputRef}
                type="text"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key !== 'Escape') return;
                  e.preventDefault();
                  if (query) setQuery('');
                  else e.currentTarget.blur();
                }}
                aria-label={ko ? '대화 검색' : 'Search chats'}
                placeholder={ko ? '검색 (⌘K)' : 'Search (⌘K)'}
                className="w-full min-w-0 bg-transparent text-xs text-[var(--ink)] outline-none placeholder:text-[var(--ink-muted)] focus-visible:outline-none"
              />
              {searching && <span aria-live="polite" className="shrink-0 font-mono-num text-[10.5px] text-[var(--ink-muted)]">
                {ko ? `${rows.length}건` : `${rows.length} found`}
              </span>}
              {query && <button type="button" onClick={() => { setQuery(''); searchInputRef.current?.focus(); }}
                title={ko ? '검색 지우기 (Esc)' : 'Clear search (Esc)'} aria-label={ko ? '검색 지우기' : 'Clear search'}
                className="-mr-1 shrink-0 cursor-pointer rounded-md p-0.5 text-[var(--ink-muted)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]">
                <X size={13}/>
              </button>}
            </div>
            <button type="button" onClick={() => openNewChat()}
              title={ko ? '새 에이전트 (⌘N)' : 'New agent (⌘N)'}
              className="inline-flex h-[30px] shrink-0 cursor-pointer items-center gap-1 rounded-lg bg-[var(--btn-primary-bg)] pl-2 pr-2.5 text-[11.5px] font-semibold text-[var(--btn-primary-ink)] transition-colors hover:bg-[var(--btn-primary-hover)]">
              <Plus size={13} strokeWidth={2.5} aria-hidden="true"/>{ko ? '새 에이전트' : 'New agent'}
            </button>
          </div>

          {/* Status inbox on top, then Project → every provider's conversations. */}
          <div className="min-h-0 flex-1 overflow-y-auto px-2 pb-3">
            {loading ? (
              <p className="py-10 text-center text-xs text-[var(--ink-muted)]">{ko ? '세션 불러오는 중...' : 'Loading sessions...'}</p>
            ) : (
              <OrcaHerdrSidebar rows={rows} unreadDoneIds={unreadDone} searching={searching}
                ko={ko} privacy={privacy} isSelected={isSelectedRow} isSplit={isSplitRow}
                onOpen={row => openRow(row, focus)} onOpenSplit={row => openRow(row, 'b')}
                onOpenNative={session => void openNativeWithToast({ provider: session.provider, session, ko, privacyRef, onToast })
                  .catch(e => onToast(failureText(e, ko, privacyRef.current)))}
                onNewChat={openNewChat} newChatProvider={cookProvider}
                onRemoveWorktree={root => {
                  const busy = stream.threads.some(t => isActiveThread(t) && !!t.cwd && (t.cwd === root || t.cwd.startsWith(root + '/')));
                  if (busy) {
                    onToast(ko ? '실행 중인 에이전트가 있어 Worktree를 삭제할 수 없습니다.' : 'Cannot remove a worktree while an agent is still running in it.');
                    return;
                  }
                  const label = privacyRef.current ? 'worktree' : baseName(root) || root;
                  const ok = window.confirm(ko
                    ? `격리된 Git Worktree(${label})를 삭제할까요?\n미커밋 변경 사항도 함께 정리됩니다.`
                    : `Remove isolated Git worktree (${label})?\nUncommitted changes inside it will be discarded.`);
                  if (!ok) return;
                  void api.removeWorktree(root).then(() => {
                    gitCache.clear();
                    void loadSessions(false);
                    onToast(ko ? `Git Worktree(${label})를 정리했습니다.` : `Removed Git worktree (${label}).`);
                  }).catch(e => onToast(failureText(e, ko, privacyRef.current)));
                }}/>
            )}
          </div>
        </div>
      </aside>
      {sidebarOpen && <SidebarResizeHandle resize={resize} ko={ko}/>}

      {/* Zone 2 · Workspace: one pane, or two side by side (auto-collapses to focused pane below 640px). */}
      <div ref={splitHost} className="ws-split-host h-full min-h-0 min-w-0 flex-1">
        <main className={'ws-split-grid h-full w-full min-h-0 min-w-0 overflow-hidden' + (splitOpen ? ' is-split' : '')}>
          <div data-pane="a" className={'grid h-full min-h-0 min-w-0 overflow-hidden' + (splitOpen && focus !== 'a' ? ' ws-pane-unfocused' : '')}>
            {renderPane('a')}
          </div>
          {splitOpen && (
            <div data-pane="b" className={'ws-pane-b grid h-full min-h-0 min-w-0 overflow-hidden' + (focus !== 'b' ? ' ws-pane-unfocused' : '')}>
              {renderPane('b')}
            </div>
          )}
        </main>
      </div>

      {/* Zone 3 · Diff inspector: beside the chat, never over it. A line comment lands in the focused pane's composer. */}
      {/* The side chat is the focused pane's own app: `/side` in Codex, `/btw` in Claude and Antigravity. */}
      {sideVisible && sideSource && !usesNativeApi(sideSource.settings) && <SideChatPanel key={sideKey}
        ko={ko} privacy={privacy} mainTitle={sideSource.title} provider={sideSource.provider} session={sideSession ?? emptySideChat}
        snapshot={sideChatThreadId ? stream.snapshotsById[sideChatThreadId] : undefined}
        error={(sideChatThreadId && stream.errorsById[sideChatThreadId]) || stream.connectionError || undefined}
        busy={sideBusy.has(sideKey)} ready={stream.connected && (!sideChatThreadId || !!stream.synchronizedById[sideChatThreadId])}
        onSend={prompt => sendSide(sideKey, prompt)}
        onStop={sideThread && sideCanStop ? () => void interruptThread(command, sideThread, ko).catch(e => onToast(failureText(e, ko, privacyRef.current))) : undefined}
        onInsert={answer => insertSideAnswer(sideKey, answer)} onError={e => onToast(failureText(e, ko, privacyRef.current))}
        onClear={() => setSideSessions(prev => ({ ...prev, [sideKey]: emptySideChat }))}
        onClose={() => setSideKey(null)}
        onPromote={() => void promoteSide(sideKey).catch(e => onToast(failureText(e, ko, privacyRef.current)))}/>}
      {diffOpen && !sideVisible && !privacy && <div data-provider-skin={focusSnapshot?.thread.provider} className="contents">
        <DiffPanel key={focusKey ?? "none"} threadKey={focusKey ?? undefined} diff={focusDiff} ko={ko} onClose={() => setDiffOpen(false)} onCommentLine={focusKey ? commentOnLine : undefined}/>
      </div>}

      {newChatOpen && (
        <ModalDialog labelledBy="new-chat-title" locked={startingNewChat} onClose={closeNewChat}>
          <div className="flex items-center justify-between border-b border-[var(--border)] px-5 py-3.5">
            <div>
              <h3 id="new-chat-title" className="text-sm font-semibold tracking-[-0.01em]">{ko ? '새 에이전트' : 'New agent'}</h3>
              <p className="mt-0.5 text-[11px] text-[var(--ink-muted)]">
                {ko ? '제공자 · 프로젝트 · 모델을 고르면 바로 시작합니다.' : 'Pick a provider, a project and a model.'}
              </p>
            </div>
            <button
              type="button"
              aria-label={ko ? '닫기 (Esc)' : 'Close (Esc)'}
              title={ko ? '닫기 (Esc)' : 'Close (Esc)'}
              disabled={startingNewChat} onClick={closeNewChat}
              className={iconButton + ' cursor-pointer'}
            >
              <X className="h-4 w-4" />
            </button>
          </div>

          <form
            {...newComposer.formEvents}
            onSubmit={e => newComposer.submit(e, handleStartNewChat)}
            className="space-y-4 p-5"
          >
            <div className="grid grid-cols-3 gap-2">
              {providerOrder.map((id) => (
                <button
                  key={id}
                  type="button"
                  aria-pressed={newChatProvider === id}
                  style={accentStyle(id)}
                  disabled={startingNewChat}
                  onClick={() => { providerPicked.current = true; setNewSettings(defaultSettingsFor(id)); }}
                  className="relative flex cursor-pointer items-center justify-center gap-2 rounded-xl border border-[var(--border)] py-2.5 text-xs font-medium text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] aria-pressed:border-[var(--accent)] aria-pressed:bg-[color-mix(in_srgb,var(--accent)_7%,transparent)] aria-pressed:font-semibold aria-pressed:text-[var(--ink)]"
                >
                  <ProviderMark provider={id} size={15} className="text-[var(--ink)]"/>
                  <span>{providerStyle[id].short}</span>
                  {cookProvider === id && (
                    <span title={ko ? '소진 순서 1순위 — 이 계정부터 쓰세요' : 'First in cook order — burn this one first'}
                      className="absolute -top-2 right-2 rounded-full bg-[var(--btn-primary-bg)] px-1.5 text-[9px] font-bold leading-4 text-[var(--btn-primary-ink)]">🔥 #1</span>
                  )}
                </button>
              ))}
            </div>

            <ProviderControlsBar settings={newSettings} cap={newCap} onChange={setNewSettings} ko={ko} privacy={privacy}
              allowModelInput observedModels={observedModels} disabled={startingNewChat} billingDisabled={startingNewChat}
              {...creditControlsFor(newSettings)}/>
            <AvailabilityBanner cap={newCap} ko={ko} privacy={privacy} onError={e => onToast(failureText(e, ko, privacyRef.current))}/>
            {!newCap && <p role="status" className="text-xs">{stream.connectionError
              ? (ko ? '라이브 연결을 사용할 수 없습니다. nocap이 실행 중인지 확인하세요.' : 'Live connection unavailable. Check that nocap is running.')
              : (ko ? '연결 중…' : 'Connecting…')}</p>}
            <div className="space-y-1.5">
              <label htmlFor="new-chat-cwd" className="flex items-center gap-1.5 text-[11px] font-medium text-[var(--ink-secondary)]">
                <FolderOpen className="h-3.5 w-3.5" />
                <span>{usesNativeApi(newSettings) ? (ko ? '프로젝트 폴더 (필수)' : 'Project folder (required)')
                  : (ko ? '프로젝트 폴더 (선택)' : 'Project folder (optional)')}</span>
              </label>
              <input
                id="new-chat-cwd"
                type={privacy ? 'password' : 'text'}
                autoComplete="off" disabled={startingNewChat}
                value={newChatCwd}
                onChange={(e) => { setNewChatCwd(e.target.value); setNewChatCwdError(''); }}
                placeholder="~/Documents/my-project"
                aria-required={usesNativeApi(newSettings)} aria-invalid={!!newChatCwdError} aria-describedby={newChatCwdError ? 'new-chat-cwd-error' : undefined}
                className={fieldClass + ' font-mono-num aria-invalid:border-[var(--danger-border)]'}
              />
              {newChatCwdError && <p id="new-chat-cwd-error" role="alert" className="text-[11px] text-[var(--danger-ink)]">{newChatCwdError}</p>}
              {recentCwds.length > 0 && !privacy && (
                <div className="flex flex-wrap gap-1 pt-0.5">
                  {recentCwds.slice(0, 5).map((dir) => (
                    <button
                      key={dir}
                      type="button"
                      aria-pressed={newChatCwd === dir}
                      onClick={() => { setNewChatCwd(dir); setNewChatCwdError(''); }}
                      title={dir}
                      className="cursor-pointer rounded-full border border-[var(--border)] px-2 py-0.5 text-[10.5px] text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] aria-pressed:border-transparent aria-pressed:bg-[var(--btn-primary-bg)] aria-pressed:text-[var(--btn-primary-ink)]"
                    >
                      {baseName(dir) || dir}
                    </button>
                  ))}
                </div>
              )}
              {/* Offered only where it can work: the folder is a Git repository. */}
              {gitCwd === typedCwd && newChatGit?.is_git_repo && newChatGit.has_commits === false &&
                <p role="status" className="text-[11px] text-[var(--warn-ink)]">{harnessErrors.git_repo_has_no_commits[ko ? 1 : 0]}</p>}
              {isolationBlocked && !checkingGit && <p role="status" className="text-[11px] text-[var(--warn-ink)]">
                {ko ? '커밋이 있는 Git 폴더를 선택하거나 격리 옵션을 해제해 주세요.' : 'Choose a Git folder with a commit, or uncheck isolation to continue.'}
              </p>}
              {(canIsolate || newChatIsolate) && <label className="mt-1 flex cursor-pointer items-start gap-2.5 rounded-xl border border-[var(--border)] px-3 py-2.5 transition-colors hover:bg-[var(--surface-hover)] has-[:checked]:border-[var(--border-strong)] has-[:checked]:bg-[var(--surface-subtle)]">
                <input type="checkbox" checked={newChatIsolate} disabled={startingNewChat}
                  onChange={e => setNewChatIsolate(e.target.checked)}
                  className="mt-0.5 size-3.5 shrink-0 cursor-pointer accent-[var(--ink)]"/>
                <span className="min-w-0">
                  <span className="block text-xs font-medium text-[var(--ink)]">
                    {ko ? '🌿 새 Git Worktree로 격리 실행 (병렬 충돌 방지)' : '🌿 Run isolated in a new Git worktree (no parallel conflicts)'}
                  </span>
                  {canIsolate && newChatGit && <span className="mt-1 flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-[10.5px] text-[var(--ink-muted)]">
                    <GitBranch size={11} aria-hidden="true" className="shrink-0"/>
                    <span>{ko ? '기준 브랜치' : 'Base branch'}</span>
                    <code className="rounded bg-[var(--surface-subtle)] px-1 font-mono-num text-[var(--ink-secondary)]">
                      {privacy ? 'branch' : newChatGit.branch || (ko ? '분리된 HEAD' : 'detached HEAD')}
                    </code>
                    {newChatGit.dirty_files > 0 && <span className="text-[var(--warn-ink)]">
                      · {ko ? `미커밋 변경 ${newChatGit.dirty_files}개는 원본에 남습니다` : `${newChatGit.dirty_files} uncommitted file${newChatGit.dirty_files > 1 ? 's' : ''} stay behind`}
                    </span>}
                    {newChatGit.worktrees.length > 1 && <span>· {ko ? `worktree ${newChatGit.worktrees.length}개 사용 중` : `${newChatGit.worktrees.length} worktrees in use`}</span>}
                  </span>}
                </span>
              </label>}
            </div>

            <div className="space-y-1.5">
              <label htmlFor="new-chat-prompt" className="block text-[11px] font-medium text-[var(--ink-secondary)]">
                {ko ? '첫 프롬프트 (선택)' : 'First prompt (optional)'}
              </label>
              <textarea
                id="new-chat-prompt"
                rows={3}
                data-autofocus
                disabled={startingNewChat}
                value={newChatPrompt}
                onChange={(e) => setNewChatPrompt(e.target.value)}
                onKeyDown={(e) => {
                  if (newComposer.blocked()) return;
                  // Same as the main composer: ↵ sends, ⇧↵ breaks the line.
                  if (e.key === 'Enter' && !e.shiftKey && (newChatPrompt.trim() || e.metaKey || e.ctrlKey)) {
                    e.preventDefault();
                    e.currentTarget.form?.requestSubmit();
                  }
                }}
                placeholder={ko ? '어떤 작업을 시작할까요?' : 'What would you like to cook?'}
                className={fieldClass + ' resize-none leading-relaxed'}
              />
            </div>

            <div className="flex items-center justify-end gap-2 pt-1">
              <span className="mr-auto text-[10.5px] text-[var(--ink-muted)]">{ko ? '↵ 시작 · ⇧↵ 줄바꿈 · Esc 닫기' : '↵ start · ⇧↵ new line · Esc close'}</span>
              <button
                type="button"
                disabled={startingNewChat} onClick={closeNewChat}
                className="cursor-pointer rounded-lg border border-[var(--border)] px-3 py-1.5 text-xs font-medium text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)]"
              >
                {ko ? '취소' : 'Cancel'}
              </button>
              <button
                type="submit"
                disabled={startingNewChat || !newCap?.available || isolationBlocked}
                className="cursor-pointer rounded-lg bg-[var(--btn-primary-bg)] px-4 py-1.5 text-xs font-semibold text-[var(--btn-primary-ink)] transition-colors hover:bg-[var(--btn-primary-hover)] disabled:cursor-default disabled:opacity-40"
              >
                {startingNewChat ? (ko ? '시작 중...' : 'Starting...') : newChatIsolate && checkingGit ? (ko ? 'Git 확인 중…' : 'Checking Git…') : newChatIsolate ? (ko ? 'Worktree에서 시작' : 'Start in worktree') : (ko ? '에이전트 시작' : 'Start agent')}
              </button>
            </div>
          </form>
        </ModalDialog>
      )}
    </div>
  );
}

/** A pane with no conversation: the landing in pane A, a pointer to the sidebar in pane B. */
function EmptyPane({ chrome, ko, loading, counts, cookProvider, onNewChat }: {
  chrome: PaneChrome; ko: boolean; loading: boolean; counts: Record<ProviderKind, number>; cookProvider?: ProviderKind;
  onNewChat: (provider?: ProviderKind) => void;
}) {
  return <section onPointerDownCapture={chrome.onFocus} onFocusCapture={chrome.onFocus} className={paneSection + ' bg-[var(--surface)]'}>
    <PaneHeader chrome={chrome} ko={ko} privacy={false}
      title={chrome.pane === 'b' ? (ko ? '분할 창' : 'Split pane') : (ko ? '새 대화' : 'New chat')}/>
    <div className="min-h-0 flex-1 overflow-y-auto px-4">
      {loading ? <p className="py-24 text-center text-xs text-[var(--ink-muted)]">{ko ? '세션 불러오는 중...' : 'Loading sessions...'}</p>
        : chrome.pane === 'b' ? <div className="mx-auto flex min-h-[60vh] max-w-xs flex-col items-center justify-center py-12 text-center">
          <Columns2 size={22} aria-hidden="true" className="text-[var(--ink-muted)]"/>
          <h3 className="mt-4 text-[14px] font-semibold tracking-[-0.01em] text-[var(--ink)]">{ko ? '나란히 볼 대화를 고르세요' : 'Pick a chat to run alongside'}</h3>
          <p className="mt-1.5 text-[12px] leading-relaxed text-[var(--ink-muted)]">
            {ko ? '사이드바에서 대화를 클릭하거나, 어느 창에서든 ⌥+클릭 · ◫ 로 이 창에 엽니다.'
              : 'Click a chat in the sidebar, or ⌥+Click / ◫ from anywhere to open it here.'}
          </p>
          <button type="button" onClick={() => onNewChat()}
            className="mt-5 inline-flex h-[30px] cursor-pointer items-center gap-1 rounded-lg border border-[var(--border-strong)] pl-2 pr-2.5 text-[11.5px] font-medium text-[var(--ink)] transition-colors hover:bg-[var(--surface-hover)]">
            <Plus size={13} aria-hidden="true"/>{ko ? '새 에이전트' : 'New agent'}
          </button>
        </div>
        : <WorkspaceLanding ko={ko} order={providerOrder} counts={counts} cookProvider={cookProvider} onNewChat={onNewChat}/>}
    </div>
  </section>;
}

/**
 * An archived conversation, read from the provider's own history. Sending from
 * here resumes it as a live thread in the same pane; an Antigravity desktop
 * chat continues in a fresh CLI thread seeded with its context.
 */
function ArchivePane({ workspace, chrome, paneKey, summary, draft, setDraft, navigate }: {
  workspace: Workspace; chrome: PaneChrome; paneKey: string; summary: SessionSummary;
  draft: string; setDraft: (update: React.SetStateAction<string>) => void;
  /** Moves this pane to another conversation, given the one it holds now. */
  navigate: (liveKey: string, steeredThread?: HarnessThreadSummary) => void;
}) {
  const { ko, privacy, privacyRef, onToast, stream, accounts, command } = workspace;
  const provider = summary.provider;
  const sessionId = summary.id;
  const [detail, setDetail] = useState<SessionDetail | null>(null);
  const [loadingDetail, setLoadingDetail] = useState(true);
  const [loadError, setLoadError] = useState(false);
  const [launching, setLaunching] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [showScrollBottom, setShowScrollBottom] = useState(false);
  const [showScrollTop, setShowScrollTop] = useState(false);
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);
  const isNearBottomRef = useRef(true);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  const cliCap = stream.capabilities.find(c => c.provider === provider);
  const linkedId = workspace.archiveLinks[paneKey]?.threadId;
  const findLinked = (threads: HarnessThreadSummary[]) => threads.find(t => isThreadOf(t, summary, linkedId));
  const linkedThread = findLinked(stream.threads);
  // The archived model is display-only: a model override can reset saved reasoning and speed on resume.
  const archivedSettings = workspace.archivedSettingsByKey[paneKey] ?? defaultSettingsFor(provider);
  const settings = linkedThread?.settings ?? archivedSettings;
  const cap = capForSettings(cliCap, settings);
  const linkedActive = !!linkedThread && isActiveThread(linkedThread);
  const archiveCanSteer = !!steerTurnId(linkedThread, cap);
  const antigravityDesktopOnly = !usesNativeApi(settings) && provider === 'antigravity' && summary.cli_resumable === false;
  // Without the agy CLI all that is left is copying the prompt into the app.
  // With it, a desktop-only chat continues in a fresh CLI thread instead.
  const safeCopy = provider === 'antigravity' && !cap?.available;
  const canContinueInCli = !archiveCanSteer && antigravityDesktopOnly && !!cap?.available;

  const scrollToBottom = useCallback((smooth = true) => {
    const el = scrollContainerRef.current;
    if (!el) return;
    el.scrollTo({ top: el.scrollHeight, behavior: smooth ? 'smooth' : 'auto' });
    isNearBottomRef.current = true;
    setShowScrollBottom(false);
  }, []);

  const handleThreadScroll = useCallback(() => {
    const el = scrollContainerRef.current;
    if (!el) return;
    const near = el.scrollHeight - el.scrollTop - el.clientHeight <= LATEST_THRESHOLD;
    isNearBottomRef.current = near;
    setShowScrollBottom(!near);
    setShowScrollTop(isFarFromTop(el));
  }, []);

  // Orders answers only: a slower, older fetch must not replace a newer one.
  const requested = useRef(0);
  const applied = useRef(0);
  const loadDetail = useCallback(async (foreground: boolean) => {
    if (foreground) setLoadingDetail(true);
    const seq = ++requested.current;
    try {
      const res = await api.getSessionDetail(provider, sessionId);
      if (!mounted.current || seq < applied.current) return;
      applied.current = seq;
      setDetail(res);
      setLoadError(false);
      setLoadingDetail(false);
    } catch {
      // Only the first load may come up empty; a transient poll hiccup never wipes a visible chat.
      if (mounted.current && foreground && seq > applied.current) {
        setLoadError(true);
        setLoadingDetail(false);
      }
    }
  }, [provider, sessionId]);

  // Load on opening the conversation, and again whenever the index says it changed.
  const opened = useRef(false);
  useEffect(() => {
    void loadDetail(!opened.current);
    opened.current = true;
  }, [summary.updated_at, loadDetail]);

  // An idle archive is settled history; only a conversation that is still
  // being written is worth the fast 2.5s sync.
  const detailIsLive = summary.status === 'active' || !!detail?.active_run;
  useEffect(() => {
    const sync = () => void loadDetail(false);
    const timer = detailIsLive ? window.setInterval(sync, 2500) : undefined;
    window.addEventListener('focus', sync);
    return () => {
      window.clearInterval(timer);
      window.removeEventListener('focus', sync);
    };
  }, [detailIsLive, loadDetail]);

  // Smart scroll: jump to the end on first paint; after that follow only if already near it.
  const painted = useRef(false);
  useEffect(() => {
    if (!detail) return;
    const first = !painted.current;
    painted.current = true;
    if (first || isNearBottomRef.current) {
      const frame = requestAnimationFrame(() => {
        if (first || isNearBottomRef.current) scrollToBottom(false);
      });
      return () => cancelAnimationFrame(frame);
    }
    handleThreadScroll();
  }, [detail, scrollToBottom, handleThreadScroll]);

  function enterLive(thread: HarnessThreadSummary, messages: SessionMessage[], boundary?: HistoryBoundary, steered = false) {
    const threadId = thread.thread_id;
    workspace.rememberPrior(threadId, messages);
    workspace.setArchiveLinks(prev => {
      const earlier = prev[paneKey];
      if (earlier?.threadId === threadId && earlier.capturedAt) return prev;
      return { ...prev, [paneKey]: { threadId, ...boundary, capturedAt: thread.updated_at } };
    });
    rememberThreadArchive(threadId, paneKey);
    // Whatever is still typed here goes along, so a draft held back by a busy turn is not left behind.
    const liveKey = 'live:' + threadId;
    workspace.setDraftsByKey(prev => migrateDraft(prev, paneKey, liveKey));
    stream.remember(thread);
    navigate(liveKey, steered ? thread : undefined);
  }

  // An Antigravity desktop chat cannot be resumed by the CLI, so it continues in
  // a fresh CLI thread that the daemon seeds with this chat's recent turns.
  const continueInCli = async (text: string, settings = archivedSettings) => {
    const prompt = text.trim();
    const body: CreateHarnessThreadRequest = {
      provider: 'antigravity',
      cwd: summary.cwd ?? undefined,
      continue_from: { provider: 'antigravity', session_id: sessionId },
      settings,
      initial_prompt: prompt || undefined,
    };
    const thread = await command(body, command_id => createSessionThread({ ...body, command_id }));
    const liveKey = 'live:' + thread.thread_id;
    stream.remember(thread);
    rememberThreadArchive(thread.thread_id, paneKey);
    // The sent draft is spent; anything typed while the thread was starting follows it into the live chat.
    workspace.setDraftsByKey(prev => migrateDraft(prev, paneKey, liveKey, prompt ? draft : undefined));
    navigate(liveKey);
  };

  const handleContinueInCli = async () => {
    if (!canContinueInCli || launching) return;
    setLaunching(true);
    try {
      await continueInCli(draft);
    } catch (e) {
      onToast(failureText(e, ko, privacyRef.current));
    } finally {
      if (mounted.current) setLaunching(false);
    }
  };

  /** Sends a turn into this conversation, or just opens it in the provider's app. */
  const handleOpenApp = async (turn?: ComposedTurn, settings = linkedThread?.settings ?? archivedSettings): Promise<boolean> => {
    const trimmedPrompt = turn?.prompt.trim() ?? '';
    const hasAttachments = !!turn?.attachments?.length;
    const hasTurn = !!trimmedPrompt || hasAttachments;
    const direct = usesNativeApi(settings) || provider !== 'antigravity' || (cap?.available === true && summary.cli_resumable !== false);
    if (launching) return false;
    setLaunching(true);
    try {
      if (turn && hasTurn && canContinueInCli) {
        await continueInCli(flattenTurn(turn), settings);
        return true;
      }
      if (turn && hasTurn && (direct || (archiveCanSteer && cap?.available))) {
        const messages = detail?.messages ?? (await api.getSessionDetail(provider, sessionId)).messages;
        let thread = linkedThread;
        if (!thread) {
          if (!usesNativeApi(settings) && !summary.resume_id) throw Error(ko ? '이 기록에 원본 대화 ID가 없습니다.' : 'This transcript has no native resume ID.');
          // The create route is text-only. Resume first, then send images via the turn route.
          const body: CreateHarnessThreadRequest = { provider, cwd: summary.cwd ?? undefined,
            ...(usesNativeApi(settings) ? { continue_from: { provider, session_id: sessionId } } : { resume_id: summary.resume_id ?? undefined }),
            settings, initial_prompt: hasAttachments ? undefined : trimmedPrompt };
          try {
            thread = await command(body, command_id => createSessionThread({ ...body, command_id }));
            if (!hasAttachments) {
              // Cleared first: entering the live thread carries along whatever draft is left.
              setDraft(prev => prev === draft ? '' : prev);
              enterLive(thread, messages, { firstNewTurn: thread.active_turn_id, initialPrompt: trimmedPrompt });
              return true;
            }
            // Keep the resumed thread linked so a failed first turn can be retried here.
            const threadId = thread.thread_id;
            workspace.setArchiveLinks(prev => ({ ...prev, [paneKey]: { threadId } }));
            stream.remember(thread);
          } catch (error) {
            // Another window may have resumed it after our last thread-index update.
            if (!(error instanceof Error) || !error.message.includes('thread_already_open')) throw error;
            thread = findLinked(await api.getHarnessThreads());
            if (!thread || thread.settings.api_credit_account_id !== settings.api_credit_account_id) throw error;
          }
        }
        const steerable = !!steerTurnId(thread, cap);
        if (isActiveThread(thread) && !steerable) {
          setDraft(prev => prev === draft ? flattenTurn(turn).trim() : prev);
          enterLive(thread, messages);
          onToast(ko ? '현재 턴이 끝나면 보낼 수 있습니다. 입력한 초안은 라이브 대화에 그대로 있습니다.' : 'A turn is running. Your draft is waiting in the live chat.');
          return false;
        }
        const firstNewTurn = await sendToThread(command, thread, cap, turn, ko, true);
        setDraft(prev => prev === draft ? '' : prev);
        // The steer can finish before the live pane's first snapshot arrives.
        enterLive(thread, messages, { firstNewTurn }, steerable);
        return true;
      }
      const prompt = turn && flattenTurn(turn);
      const copied = await openNativeWithToast({ provider, prompt, session: summary, ko, privacyRef, onToast });
      if (copied && prompt) setDraft(prev => prev === draft ? '' : prev);
      return copied;
    } catch (e) {
      const rawMsg = e instanceof Error ? e.message : 'Failed to send prompt';
      if (rawMsg.startsWith('CODEX_ACTIVE_WRITER:') || rawMsg.includes('already has an active writer')) {
        onToast(
          ko
            ? '이 스레드가 Codex 앱에서 이미 열려 있어 충돌했습니다. 아래 [Codex 해당 스레드 열기]로 바로 이어서 보내세요.'
            : 'This thread is already active in Codex Desktop. Click "Open Thread in Codex" to continue directly.',
        );
      } else {
        onToast(failureText(e, ko, privacyRef.current));
      }
      return false;
    } finally {
      if (mounted.current) setLaunching(false);
    }
  };

  const buildSessionMarkdown = () => {
    if (!detail) return '';
    const s = detail.summary;
    const title = privacy ? `${s.provider_name} Session` : s.title;
    const proj = s.project ? (privacy ? 'workspace' : s.project) : null;
    const lines: string[] = [
      `# ${title}`,
      '',
      `- **Provider**: ${s.provider_name}`,
      ...(proj ? [`- **Project**: \`${proj}\``] : []),
      ...(s.model ? [`- **Model**: \`${s.model}\``] : []),
      `- **Updated**: ${new Date(s.updated_at).toLocaleString()}`,
      '',
      '---',
      '',
    ];
    for (const m of detail.messages) {
      lines.push(m.role === 'user' ? '## User' : `## ${s.provider_name}`);
      if (m.timestamp) lines.push(`*${new Date(m.timestamp).toLocaleString()}*`);
      lines.push('', privacy ? `[${m.role} message redacted in privacy mode]` : m.text, '');
    }
    return lines.join('\n');
  };

  const handleCopySessionMarkdown = async () => {
    const md = buildSessionMarkdown();
    if (!md) return;
    try {
      await navigator.clipboard.writeText(md);
      onToast(ko ? '대화를 Markdown으로 복사했습니다.' : 'Copied session as Markdown.');
    } catch {
      onToast(ko ? '복사 실패' : 'Copy failed');
    }
  };

  const handleDownloadSessionMarkdown = () => {
    const md = buildSessionMarkdown();
    if (!detail || !md) return;
    const safeName = fileNameFor(privacy ? detail.summary.provider : detail.summary.title);
    downloadMarkdown(safeName, md);
    onToast(ko ? `${safeName}.md 파일로 저장했습니다.` : `Saved ${safeName}.md`);
  };

  const handleStopRun = async () => {
    if (stopping) return;
    setStopping(true);
    try {
      if (linkedThread?.active_turn_id && cap?.supports_interrupt) {
        await interruptThread(command, linkedThread, ko);
        await stream.refresh();
        return;
      }
      await api.stopSessionRun({ provider, session_id: sessionId });
      if (!mounted.current) return;
      setDetail(prev => prev ? { ...prev, active_run: false } : prev);
      onToast(ko ? '실행을 중단했습니다.' : 'Stopped active run.');
      window.setTimeout(() => { if (mounted.current) void loadDetail(false); }, 500);
    } catch {
      onToast(ko ? '중단 요청 실패' : 'Failed to stop run');
    } finally {
      if (mounted.current) setStopping(false);
    }
  };

  // Show the applicable quota for the Claude account this conversation would use.
  const claudeAccount = provider === 'claude'
    ? accounts.filter(a => a.enabled && a.provider === 'claude').sort((a, b) => b.burn_score - a.burn_score)[0] : undefined;
  const weeklyOnly = claudeAccount && resolveSession5hMode(claudeAccount) === 'weekly_only';
  const matchesQuota = weeklyOnly ? isAggregateWeeklyWindow : is5hSessionWindow;
  const claudeWindow = claudeAccount?.windows.find(w => matchesQuota(w) && w.remaining_percent != null);
  const windowLabel = weeklyOnly ? (ko ? '주간' : 'Wk') : (ko ? '5시간 잔여' : '5h remaining');
  const archiveRate = claudeAccount && claudeWindow?.remaining_percent != null ? {
    status: maskIdentity(claudeAccount.label, privacy),
    window_label: `${windowLabel} ${Math.round(claudeWindow.remaining_percent)}%`,
    resets_at: claudeWindow.resets_at ?? undefined,
  } : undefined;

  const activeWriter = !!detail?.last_run_error && (detail.last_run_error.startsWith('CODEX_ACTIVE_WRITER:') ||
    detail.last_run_error.includes('already has an active writer'));
  const nativeLabel = provider === 'antigravity'
    ? (ko ? 'Antigravity 앱 열기 (앱에서 대화 선택)' : 'Open the Antigravity app')
    : (ko ? `${summary.provider_name}에서 이 대화 열기` : `Open this thread in ${summary.provider_name}`);

  return <section data-provider-skin={provider} onPointerDownCapture={chrome.onFocus} onFocusCapture={chrome.onFocus} className={paneSection}>
    <PaneHeader chrome={chrome} ko={ko} privacy={privacy} provider={provider} nativeApi={usesNativeApi(settings)} onError={e => onToast(failureText(e, ko, privacyRef.current))}
      title={privacy ? providerStyle[provider].name : stripMarkdownPreview(summary.title)}
      cwd={summary.cwd} project={summary.project} gitKey={summary.updated_at}
      status={<>
        <ClaudeProfilePill session={summary} privacy={privacy} ko={ko} variant="row"/>
        {linkedThread && <button type="button" disabled={!detail || launching}
          onClick={() => detail && enterLive(linkedThread, detail.messages)}
          className={headerPill + headerAction + ' cursor-pointer ' + providerStyle[provider].pill}>
          <StatusDot status={isActiveThread(linkedThread) ? 'working' : 'idle'} decorative/>
          {ko ? '라이브 보기' : 'View live'} <ArrowUpRight size={11}/>
        </button>}
      </>}>
      {!settings.api_credit_account_id && <span className="hidden items-center gap-1.5 pr-1 @[820px]:flex">
        {provider === 'codex' && <CodexAccountPill accounts={accounts} privacy={privacy} ko={ko} onActivate={workspace.onActivateCodex}/>}
        {provider === 'claude' && archiveRate && <RatePill provider="claude" rate={archiveRate} ko={ko}/>}
      </span>}
      <TranscriptTools chrome={chrome} ko={ko}/>
      {detail && detail.messages.length > 0 && <>
        <button type="button" onClick={handleCopySessionMarkdown} className={paneTool + ' hidden @[600px]:inline-flex'}
          title={ko ? '대화 전체 Markdown 복사' : 'Copy full thread as Markdown'} aria-label={ko ? 'Markdown 복사' : 'Copy as Markdown'}>
          <FileText size={14}/>
        </button>
        <button type="button" onClick={handleDownloadSessionMarkdown} className={paneTool + ' hidden @[600px]:inline-flex'}
          title={ko ? '.md 파일로 내보내기' : 'Download .md file'} aria-label={ko ? '.md 파일로 내보내기' : 'Download .md file'}>
          <Download size={14}/>
        </button>
      </>}
      <button type="button" onClick={() => { workspace.reloadSessions(); void loadDetail(false); }} className={paneTool + ' hidden @[480px]:inline-flex'}
        title={ko ? '이 대화 새로고침' : 'Sync this conversation'} aria-label={ko ? '이 대화 새로고침' : 'Sync this conversation'}>
        <RefreshCw size={13}/>
      </button>
      {!settings.api_credit_account_id && <button type="button" disabled={launching} onClick={() => void handleOpenApp()} title={nativeLabel} aria-label={nativeLabel} className={paneTool}>
        <ArrowUpRight size={15}/>
      </button>}
    </PaneHeader>

    <div className="relative min-h-0 flex-1">
      <div ref={scrollContainerRef} onScroll={handleThreadScroll} className="h-full overflow-y-auto px-4">
        <div className={'mx-auto py-6 pb-10 ' + readingWidth(chrome.wide)}>
          {loadingDetail && !detail ? (
            <div className="py-24 text-center text-xs text-[var(--ink-muted)]">{ko ? '대화 불러오는 중...' : 'Loading conversation...'}</div>
          ) : loadError && !detail ? (
            <div role="alert" className="py-24 text-center text-xs text-[var(--danger-ink)]">
              <p>{ko ? '대화를 불러올 수 없습니다.' : 'Could not load this conversation.'}</p>
              <button type="button" className={paneTool} onClick={() => void loadDetail(true)}>{ko ? '다시 시도' : 'Retry'}</button>
            </div>
          ) : !detail || detail.messages.length === 0 ? (
            <div className="py-24 text-center text-xs text-[var(--ink-muted)]">{ko ? '표시할 메시지가 없습니다.' : 'No messages found in this session.'}</div>
          ) : (
            <div className="space-y-5">
              <Transcript messages={detail.messages} provider={provider} ko={ko} redacted={privacy} streaming={detail.active_run}/>

              {detail.active_run && (
                <div className="flex flex-wrap items-center gap-2 pl-10">
                  <div className="inline-flex items-center gap-2 rounded-full border border-[var(--chat-pill-border)] bg-[var(--chat-pill-bg)] px-3 py-1 text-xs font-medium text-[var(--ink-secondary)]">
                    <StatusDot status="working" decorative/>
                    <span>
                      {ko
                        ? `네이티브 ${summary.provider_name}에서 실행 중... (자동 동기화)`
                        : `Cooking in native ${summary.provider_name}... (live sync)`}
                    </span>
                  </div>
                  <button type="button" disabled={stopping} onClick={handleStopRun}
                    className="inline-flex cursor-pointer items-center gap-1 rounded-full border border-[var(--danger-border)] bg-[var(--danger-bg)] px-2.5 py-1 text-[11px] font-semibold text-[var(--danger-ink)] transition hover:underline disabled:opacity-50">
                    <Square className="h-2.5 w-2.5 fill-current" />
                    <span>{ko ? '중단' : 'Stop'}</span>
                  </button>
                </div>
              )}

              {detail.last_run_error && (
                <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-[var(--danger-border)] bg-[var(--danger-bg)] px-3.5 py-2.5 text-xs text-[var(--danger-ink)]">
                  <span className="min-w-0 flex-1 leading-relaxed">
                    {activeWriter
                      ? ko
                        ? '이 스레드가 Codex 앱(또는 다른 터미널)에서 이미 열려 있어 직접 쓰기가 충돌했습니다. Codex 앱에서 해당 스레드를 열어 바로 보내시거나, 앱에서 스레드를 닫은 뒤 다시 시도해 주세요.'
                        : 'This thread is already active in Codex Desktop (or another CLI). Open this thread in Codex Desktop to continue directly, or close it there first.'
                      : privacy ? (ko ? '실행 실패' : 'Run failed') : detail.last_run_error}
                  </span>
                  {!settings.api_credit_account_id && provider === 'codex' && activeWriter && (
                    <button
                      type="button"
                      onClick={async () => {
                        try {
                          const res = await api.openNativeApp({
                            provider: 'codex',
                            prompt: draft.trim() || undefined,
                            resume_id: summary.resume_id,
                            cwd: summary.cwd,
                            auto_paste: false,
                            auto_send: false,
                          });
                          onToast(
                            res.copied_prompt
                              ? (ko ? '프롬프트를 복사하고 Codex 해당 스레드로 바로 이동했습니다 (⌘V로 붙여넣기).' : 'Copied prompt & opened exact thread in Codex (press ⌘V).')
                              : (ko ? 'Codex 해당 스레드로 바로 이동했습니다.' : 'Opened exact thread in Codex.'),
                          );
                        } catch {
                          onToast(ko ? 'Codex 열기 실패' : 'Failed to open Codex');
                        }
                      }}
                      className="inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-lg border border-[var(--danger-border)] bg-[var(--surface)] px-2.5 py-1 text-[11px] font-semibold text-[var(--ink)] transition hover:underline"
                    >
                      <ArrowUpRight className="h-3 w-3" />
                      <span>{ko ? 'Codex 해당 스레드 열기' : 'Open Thread in Codex'}</span>
                    </button>
                  )}
                </div>
              )}
            </div>
          )}
        </div>
      </div>

      {/* Floats over the transcript, so showing it never moves the layout. */}
      {showScrollBottom && <button type="button" onClick={() => scrollToBottom(true)} className={latestButton}>
        <ArrowDown size={13}/>{ko ? '최신 메시지' : 'Latest messages'}
      </button>}
      {showScrollTop && <ScrollTopButton ko={ko}
        onClick={() => scrollContainerRef.current?.scrollTo({ top: 0, behavior: 'smooth' })}/>}
      {chrome.find.open && <ConversationSearch scope={scrollContainerRef}
        focusNonce={chrome.find.nonce} onClose={chrome.closeFind} onReveal={() => { isNearBottomRef.current = false; }} ko={ko}/>}
    </div>
    {linkedThread && (linkedThread.pending_approval_count ?? 0) > 0 && <div className="shrink-0 px-4 pt-2">
      <button type="button" onClick={() => enterLive(linkedThread, detail?.messages ?? [])}
        className={'mx-auto flex w-full cursor-pointer items-center gap-2 rounded-xl border border-[var(--warn-border)] bg-[var(--warn-bg)] px-3 py-2.5 text-left text-sm font-semibold text-[var(--warn-ink)] hover:brightness-95 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--warn-ink)] ' + readingWidth(chrome.wide)}>
        <span aria-hidden="true">🔐</span>
        {ko ? '승인 대기 중 — 클릭하여 확인 및 승인' : 'Approval waiting — click to review'}
      </button>
    </div>}
    {linkedThread && <ThreadFailoverBanner thread={linkedThread} ko={ko} privacy={privacy}/>}
    <StudioComposer
      voice={workspace.voice} voiceSubmit={workspace.voiceSubmit} focused={chrome.focused} activeTurnId={linkedThread?.active_turn_id ?? null}
      settings={settings} runningModel={linkedThread?.model ?? summary.model}
      cap={cap} allowModelInput={!linkedThread} observedModels={workspace.observedModels}
      creditControls={workspace.creditControlsFor(settings)} billingDisabled={linkedActive || !!detail?.active_run || launching || stopping}
      cwd={summary.cwd} projectLabel={summary.project} ko={ko} privacy={privacy} draft={draft} setDraft={setDraft} wide={chrome.wide}
      safeCopy={safeCopy} desktopOnly={antigravityDesktopOnly}
      onContinueInCli={canContinueInCli ? () => void handleContinueInCli() : undefined} continueDisabled={launching}
      onError={e => onToast(failureText(e, ko, privacyRef.current))} steering={archiveCanSteer}
      settingsDisabled={launching || (linkedActive && !cap?.supports_live_settings)}
      // A live thread owns its settings: a send no longer carries any, so a change is saved at once.
      onSettingsChange={async settings => {
        if (linkedThread) stream.remember(await api.updateHarnessSettings(linkedThread.thread_id, settings));
        else workspace.setArchivedSettingsByKey(prev => ({ ...prev, [paneKey]: settings }));
      }}
      canSend={!launching && (!!cap?.available || safeCopy)} active={linkedActive}
      onSend={handleOpenApp} onCommand={chrome.runCommand} privateDraft={chrome.privateDraft} onNotice={onToast}
      onStop={detail?.active_run || (linkedActive && linkedThread.active_turn_id && cap?.supports_interrupt) ? handleStopRun : undefined}
      stopDisabled={stopping || launching || linkedThread?.status === 'stopping'}
    />
  </section>;
}

function ThreadFailoverBanner({ thread, ko, privacy }: { thread: HarnessThreadSummary; ko: boolean; privacy: boolean }) {
  const route: (NonNullable<HarnessThreadSummary['api_credit_route']> & { failover_count?: number }) | undefined = thread.api_credit_route;
  const failovers = route?.failover_count ?? route?.failovers ?? 0;
  if (!route || failovers <= 0) return null;
  const storageKey = `nocap:failover-dismissed:${thread.thread_id}:${route.turn_id}:${route.account_id}:${failovers}`;
  return <FailoverNotice key={storageKey} storageKey={storageKey} count={failovers}
    label={maskIdentity(route.account_label, privacy)} ko={ko}/>;
}

function FailoverNotice({ storageKey, count, label, ko }: { storageKey: string; count: number; label: string; ko: boolean }) {
  const [dismissed, setDismissed] = useState(() => {
    try { return sessionStorage.getItem(storageKey) === '1'; } catch { return false; }
  });
  if (dismissed) return null;
  function dismiss() {
    setDismissed(true);
    try { sessionStorage.setItem(storageKey, '1'); } catch { /* Keep the dismissal for this mount. */ }
  }
  return <div role="status"
    className="mx-4 mt-2 flex items-center justify-between gap-2 rounded-xl border border-[var(--warn-border)] bg-[var(--warn-bg)] px-3 py-2 text-xs text-[var(--warn-ink)]">
    {ko ? `이전 계정을 사용할 수 없어 다음 무료 크레딧 계정(${label})으로 자동 전환되었습니다 (${count}회).`
      : `Automatically failed over to the next free-credit account (${label}) (${count}x).`}
    <button type="button" aria-label={ko ? '알림 닫기' : 'Dismiss notification'} onClick={dismiss}>
      <X size={14}/>
    </button>
  </div>;
}

/** A live harness thread: streaming transcript, approvals and a composer, all this pane's own. */
function LivePane({ threadId, workspace, chrome, draft, setDraft, priorMessages, boundary }: {
  threadId: string; workspace: Workspace; chrome: PaneChrome;
  draft: string; setDraft: (update: React.SetStateAction<string>) => void;
  priorMessages?: SessionMessage[]; boundary?: HistoryBoundary;
}) {
  const { ko, privacy, privacyRef, onToast, stream, accounts, command } = workspace;
  const { connected, capabilities } = stream;
  // Each pane reads its own thread off the shared socket.
  const snapshot = stream.snapshotsById[threadId] ?? null;
  const synchronized = !!snapshot && !!stream.synchronizedById[threadId];
  const streamError = stream.errorsById[threadId] || stream.connectionError;
  const listed = stream.threads.find(t => t.thread_id === threadId);
  const thread = listed && (!snapshot || (listed.epoch === snapshot.epoch && listed.last_seq >= snapshot.seq))
    ? listed : snapshot?.thread;
  const cap = capForSettings(capabilities.find(c => c.provider === thread?.provider), thread?.settings);
  const apiMode = !!thread?.settings.api_credit_account_id;
  const [busy, setBusy] = useState(false);
  const [behind, setBehind] = useState(false);
  const [far, setFar] = useState(false);
  const follow = useRef(true);
  const viewport = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const pending = useRef(false);
  const diff = useMemo(() => turnDiff(snapshot), [snapshot]);
  const rate = snapshot?.rate_limit;
  const pendingApprovals = snapshot?.pending_approvals ?? [];
  const ready = !!(connected && synchronized && cap?.available && snapshot);
  const active = !!thread && isActiveThread(thread);
  const speechScope = 'live:' + threadId;
  useAutoSpeakReply(connected && synchronized ? snapshot : null, speechScope, chrome.focused && !privacy, workspace.voice, workspace.voiceSteerHandoff);
  // A thread the daemon seeded with its earlier turns (`hist:` items) already
  // reads as one conversation; laying the archive above it would show it twice.
  const timeline = useMemo(() => {
    const live = snapshot?.items ?? [];
    return live.some(item => item.id.startsWith('hist:'))
      ? { prior: [], items: live }
      : reconcileHistory(priorMessages ?? [], live, boundary);
  }, [priorMessages, snapshot?.items, boundary]);
  const history = timeline.prior;
  const canSteer = !!steerTurnId(thread, cap);
  const canSend = ready && !busy && (!active || canSteer);
  const measure = useCallback(() => {
    const el = viewport.current;
    if (!el) return;
    const distance = el.scrollHeight - el.clientHeight - el.scrollTop;
    follow.current = distance <= 3;
    setBehind(distance > LATEST_THRESHOLD);
    setFar(isFarFromTop(el));
  }, []);
  useLayoutEffect(() => {
    const el = viewport.current;
    const body = content.current;
    if (!el || !body) return;
    // Includes delayed Markdown layout, the composer or approval dock resizing, and the split opening.
    const observer = new ResizeObserver(() => {
      if (follow.current) el.scrollTop = el.scrollHeight;
      else measure();
    });
    observer.observe(body);
    observer.observe(el);
    return () => observer.disconnect();
  }, [measure]);
  useLayoutEffect(() => {
    if (follow.current && viewport.current) viewport.current.scrollTop = viewport.current.scrollHeight;
  }, [snapshot]);
  async function perform(action: () => Promise<void>) {
    if (pending.current) return false;
    pending.current = true;
    setBusy(true);
    try {
      await action();
      await stream.refresh();
      return true;
    } catch (e) { onToast(failureText(e, ko, privacyRef.current)); return false; }
    finally { pending.current = false; setBusy(false); }
  }
  async function sendDraft(turn: ComposedTurn) {
    if (!thread || !canSend) return false;
    return perform(async () => {
      await sendToThread(command, thread, cap, turn, ko);
      setDraft(previous => previous === draft ? '' : previous);
    });
  }
  const needsYou = !!thread && (pendingApprovals.length > 0 || thread.status === 'needs_approval');
  const shareLabel = thread?.remote_shared
    ? (ko ? '페어링된 휴대전화에 이 대화가 보입니다. 눌러서 숨기기' : 'Paired phones can see this chat. Click to hide it')
    : (ko ? '페어링된 휴대전화에서 이 대화가 숨겨져 있습니다. 눌러서 공유' : 'Hidden from paired phones. Click to share it');
  // The pane wears its provider's micro-accent, so two chats side by side are told apart at a glance.
  return <section data-provider-skin={thread?.provider} onPointerDownCapture={chrome.onFocus} onFocusCapture={chrome.onFocus} className={paneSection}>
    <PaneHeader chrome={chrome} ko={ko} privacy={privacy} provider={thread?.provider} nativeApi={usesNativeApi(thread?.settings)} onError={e => onToast(failureText(e, ko, privacyRef.current))}
      title={!thread ? (ko ? '라이브 대화' : 'Live chat') : privacy ? (ko ? '라이브 대화' : 'Live chat') : thread.title || (ko ? '새 대화' : 'New chat')}
      cwd={thread?.cwd} gitKey={thread && thread.status + (thread.last_completed_seq ?? 0)} diff={thread ? diff : undefined}
      status={thread && <span className={'inline-flex shrink-0 items-center gap-1.5 text-[11px] font-medium ' +
        (!connected ? 'text-[var(--ink-muted)]' : needsYou ? 'text-[var(--warn-ink)]'
          : thread.status === 'error' ? 'text-[var(--danger-ink)]' : 'text-[var(--ink-muted)]')}>
        {connected && (needsYou || thread.status === 'running' || thread.status === 'stopping') &&
          <StatusDot status={needsYou ? 'needs_you' : 'working'} decorative/>}
        <span className="hidden @[300px]:inline">{connected ? statusLabel(thread.status, ko) : (ko ? '재연결 중' : 'Reconnecting')}</span>
      </span>}>
      {thread && <>
        {apiMode ? <span className={headerPill + ' rounded-full'}><KeyRound size={12}/>{ko ? 'API 크레딧' : 'API credits'}</span> :
        <span className="hidden items-center gap-1.5 pr-1 @[820px]:flex">
          {thread.provider === 'codex' && <CodexAccountPill accounts={accounts} privacy={privacy} ko={ko} onActivate={workspace.onActivateCodex}/>}
          {rate && <RatePill provider={thread.provider} rate={rate} ko={ko}/>}
        </span>}
        {/* 📱 Whether paired phones see this chat. */}
        <button type="button" role="switch" aria-checked={thread.remote_shared} disabled={busy || !connected} title={shareLabel} aria-label={shareLabel}
          onClick={() => void perform(async () => {
            stream.remember(await api.setThreadRemoteShared(threadId, !thread.remote_shared));
          })}
          className={paneTool + ' aria-checked:bg-[var(--ok-bg)] aria-checked:text-[var(--ok-ink)]'}>
          <Smartphone size={13} aria-hidden="true"/>
          <span className="hidden font-mono-num text-[10.5px] @[600px]:inline">{thread.remote_shared ? 'ON' : 'OFF'}</span>
        </button>
        <TranscriptTools chrome={chrome} ko={ko}/>
        {!apiMode && <button type="button" className={paneTool + ' hidden @[420px]:inline-flex'} title={ko ? '앱 열기' : 'Open native app'} aria-label={ko ? '앱 열기' : 'Open native app'}
          onClick={() => api.openNativeApp({
            provider: thread.provider,
            resume_id: thread.native_resume_id || undefined,
            cwd: thread.cwd,
            auto_paste: false,
            auto_send: false,
          }).then(res => {
            const safeApp = privacyRef.current ? providerStyle[thread.provider].short : res.app_opened;
            if (!res.deep_linked && res.paste_hint) {
              onToast(privacyRef.current
                ? (ko ? '대상 Claude 창을 열었습니다. 앱에서 해당 대화를 선택해 주세요.' : 'Opened the target Claude window. Select the thread in Claude.')
                : res.paste_hint);
            } else if (res.deep_linked) {
              onToast(ko ? `${safeApp}의 해당 대화로 이동했습니다.` : `Opened thread in ${safeApp}.`);
            }
          }).catch(e => onToast(privacyRef.current ? (ko ? '앱을 열지 못했습니다.' : 'Could not open app.') : String(e)))}><ArrowUpRight size={15}/></button>}
      </>}
    </PaneHeader>

    <div className="relative min-h-0 flex-1">
      <div ref={viewport} onScroll={measure} className="h-full overflow-y-auto px-4">
        <div ref={content} className={'mx-auto space-y-5 py-6 ' + readingWidth(chrome.wide)}>
          {streamError && <p role="alert" className="text-xs text-[var(--danger-ink)]">{knownHarnessError(streamError, ko) ?? (privacy ? (ko ? '연결 오류' : 'Connection error') : streamError)}</p>}
          {!privacy && thread && history.length > 0 && <PriorConversation messages={history} provider={thread.provider} ko={ko}/>}
          {!snapshot ? <p role="status" hidden={!!streamError || (!privacy && !!history.length)} className="py-10 text-center text-sm text-[var(--ink-muted)]">
            {connected ? (ko ? '대화 불러오는 중…' : 'Loading conversation…') : (ko ? '연결 중…' : 'Connecting…')}
          </p> : privacy ? <p className="text-center text-sm text-[var(--ink-muted)]">
            {ko ? '프라이버시 모드에서 대화와 승인 세부 정보를 숨깁니다.' : 'Conversation and approval details are hidden in privacy mode.'}
          </p> : <>
            {!history.length && !snapshot.items.length && !pendingApprovals.length && thread &&
              <div className="py-16 text-center">
                <ProviderMark provider={thread.provider} size={32} className="mx-auto mb-4 text-[var(--ink)]"/>
                <h3 className="text-[20px] font-semibold tracking-tight">{providerStyle[thread.provider].name}</h3>
                <p className="mt-2 text-xs text-[var(--ink-muted)]">{thread.cwd || (ko ? '새 대화' : 'New conversation')}</p>
              </div>}
            <ChatItemRenderer items={timeline.items} provider={snapshot.thread.provider} ko={ko} streaming={active} activeTurnId={thread?.active_turn_id}/>
            {!!snapshot.latest_plan.length && !snapshot.items.some(i => i.kind === 'plan') &&
              <div className="pl-10"><PlanCard steps={snapshot.latest_plan} ko={ko}/></div>}
            {thread?.last_error && !snapshot.items.some(i => i.kind === 'error' && thread.last_error?.includes(i.text)) &&
              <p role="alert" className="pl-10 text-sm text-[var(--danger-ink)]">{harnessErrorText(thread.last_error, ko)}</p>}
          </>}
        </div>
      </div>
      {/* Floats over the transcript, so showing it never moves the layout. */}
      {behind && <button type="button" className={latestButton} onClick={() => {
        follow.current = true;
        if (viewport.current) viewport.current.scrollTop = viewport.current.scrollHeight;
        setBehind(false);
      }}><ArrowDown size={13}/>{ko ? '최신 메시지' : 'Latest messages'}</button>}
      {far && <ScrollTopButton ko={ko} onClick={() => {
        follow.current = false;
        viewport.current?.scrollTo({ top: 0, behavior: 'smooth' });
      }}/>}
      {chrome.find.open && <ConversationSearch scope={viewport} focusNonce={chrome.find.nonce} onClose={chrome.closeFind}
        onReveal={() => { follow.current = false; }} ko={ko}/>}
    </div>

    {/* Pending approvals dock on the composer, so they never scroll out of view. */}
    {pendingApprovals.length > 0 && <div className="shrink-0 px-4 pt-2">
      <div className={'mx-auto max-h-[62vh] space-y-2 overflow-y-auto ' + readingWidth(chrome.wide)}>
        {privacy ? <p role="status" className="rounded-xl border border-[var(--warn-border)] bg-[var(--warn-bg)] px-3 py-2 text-xs text-[var(--warn-ink)]">
          {ko ? `승인 대기 ${pendingApprovals.length}건 — 세부 정보를 보려면 프라이버시 모드를 끄세요.`
            : `${pendingApprovals.length} approval${pendingApprovals.length > 1 ? 's' : ''} waiting — turn off privacy mode to review.`}
        </p> : pendingApprovals.map(a => <ApprovalCard key={a.approval_id + ':' + a.revision}
          // With two panes open, Y/N answer only the pane that has focus.
          approval={a} ko={ko} disabled={!ready} hotkeys={pendingApprovals.length === 1 && chrome.focused} resolve={async resolution => {
            const result = await api.resolveHarnessApproval(a.approval_id, resolution);
            if (!result.ok) throw Error(ko ? '승인 처리 실패' : 'Approval request failed');
            stream.refresh();
          }}/>)}
      </div>
    </div>}

    {thread && <ThreadFailoverBanner thread={thread} ko={ko} privacy={privacy}/>}
    {thread && <StudioComposer settings={thread.settings} runningModel={thread.model} cap={cap} observedModels={workspace.observedModels}
      creditControls={workspace.creditControlsFor(thread.settings)} billingDisabled={active || busy || !connected || !synchronized}
      voice={workspace.voice} voiceSubmit={workspace.voiceSubmit} focused={chrome.focused} activeTurnId={thread.active_turn_id ?? null}
      draft={draft} setDraft={setDraft} cwd={thread.cwd} ko={ko} privacy={privacy} onError={e => onToast(failureText(e, ko, privacyRef.current))} wide={chrome.wide}
      settingsDisabled={!ready || busy || (active && !cap?.supports_live_settings)}
      onSettingsChange={async settings => {
        stream.remember(await api.updateHarnessSettings(threadId, settings));
      }} tokenUsage={snapshot?.token_usage} onNotice={onToast} privateDraft={chrome.privateDraft} onCommand={chrome.runCommand}
      canSend={ready && !busy} active={active} steering={canSteer} onSend={sendDraft}
      onStop={active && cap?.supports_interrupt ? () => void perform(() => interruptThread(command, thread, ko)) : undefined}
      stopDisabled={!ready || busy || !thread.active_turn_id || thread.status === 'stopping'}
    />}
  </section>;
}

// A native modal: Esc and the backdrop close it, and focus stays inside.
function ModalDialog({ labelledBy, locked, onClose, children }: {
  labelledBy: string; locked?: boolean; onClose: () => void; children: React.ReactNode;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const pressedBackdrop = useRef(false);
  useEffect(() => {
    dialog.current?.showModal();
    // showModal focuses the first control (Close); start in the marked field instead.
    dialog.current?.querySelector<HTMLElement>('[data-autofocus]')?.focus();
  }, []);
  return <dialog ref={dialog} aria-labelledby={labelledBy} onClose={onClose}
    onCancel={e => { if (locked) e.preventDefault(); }}
    onPointerDown={e => { pressedBackdrop.current = e.target === dialog.current; }}
    onClick={e => { if (pressedBackdrop.current && e.target === dialog.current && !locked) onClose(); }}
    className="fixed inset-0 m-auto max-h-[90dvh] w-[min(32rem,94vw)] overflow-y-auto rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-0 text-[var(--ink)] shadow-2xl backdrop:bg-black/45">
    {children}
  </dialog>;
}

function RatePill({ provider, rate, ko }: { provider: ProviderKind; rate: LiveRateLimit; ko: boolean }) {
  return <span title={rate.resets_at} className={headerPill + ' max-w-full ' + providerStyle[provider].pill}>
    {ko ? '사용 제한' : 'Rate limit'} · {[rate.status, rate.window_label, rate.utilization].filter(v => v != null && v !== '').join(' · ')}
  </span>;
}

// Which account the Codex CLI is signed in as, and a way to move it to another.
function CodexAccountPill({ accounts, privacy, ko, onActivate }: {
  accounts: PublicAccount[]; privacy: boolean; ko: boolean; onActivate: (account: PublicAccount) => void;
}) {
  const codex = accounts.filter(a => a.provider === 'codex' && a.enabled);
  const current = codex.find(a => a.is_active_local);
  const others = codex.filter(a => a !== current && a.has_credentials);
  if (!current && !others.length) return null;
  const name = ko ? 'Codex 계정 전환' : 'Switch Codex account';
  return <label title={name} className={headerPill + ' relative hidden rounded-full focus-within:ring-2 focus-within:ring-current xl:inline-flex ' +
    (others.length ? 'hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]' : '')}>
    <ArrowLeftRight size={12} aria-hidden="true" className="shrink-0 opacity-80"/>
    <span className="max-w-32 truncate">{current ? maskIdentity(current.label, privacy) : (ko ? '계정 선택' : 'Choose account')}</span>
    {others.length > 0 && <>
      <ChevronDown size={11} aria-hidden="true" className="shrink-0 opacity-60"/>
      {/* Choosing an account opens the app's confirmation; the pill follows once it has switched. */}
      <select aria-label={name} value={current?.id ?? ''} className="absolute inset-0 h-full w-full cursor-pointer opacity-0"
        onChange={e => { const next = others.find(a => a.id === e.target.value); if (next) onActivate(next); }}>
        {current ? <option value={current.id}>{maskIdentity(current.label, privacy)} ✓</option> : <option value="" disabled hidden>{name}</option>}
        {others.map(a => <option key={a.id} value={a.id}>{maskIdentity(a.label, privacy)}</option>)}
      </select>
    </>}
  </label>;
}

function statusLabel(status: ThreadRunStatus, ko: boolean) {
  const labels = {
    idle: ['Ready', '준비됨'], running: ['Streaming', '스트리밍 중'], stopping: ['Stopping', '중단 중'],
    needs_approval: ['Needs approval', '승인 필요'], error: ['Failed', '실패'],
  };
  return labels[status][ko ? 1 : 0];
}

// Claude and agy threads carry a daemon ID, with the conversation's own ID beside it.
function isThreadOf(thread: HarnessThreadSummary, session: SessionSummary, linkedId?: string) {
  return thread.provider === session.provider && (thread.thread_id === linkedId ||
    [session.resume_id, session.id].some(id => !!id && (thread.thread_id === id || thread.native_resume_id === id)));
}

function isActiveThread(thread: HarnessThreadSummary) {
  return !!thread.active_turn_id || thread.status === 'running' || thread.status === 'needs_approval' || thread.status === 'stopping';
}

function steerTurnId(thread?: HarnessThreadSummary, cap?: ProviderCapabilities) {
  return cap?.supports_steer && (thread?.status === 'running' || thread?.status === 'needs_approval')
    ? thread.active_turn_id : undefined;
}

function finalVoiceReply(items: ChatItem[], turnId?: string) {
  let reply: ChatItem | undefined;
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i];
    if (item.kind !== 'message' || item.parent_tool_use_id || item.id.startsWith('hist:')) continue;
    // A steer appends a user item to the same turn. Do not read a reply from
    // before that prompt, even when it shares the now-completed turn ID.
    if (item.role === 'user') return reply?.turn_id === item.turn_id ? reply : undefined;
    if (!reply && item.turn_id && (!turnId || item.turn_id === turnId) && isCompletedReply(item)) reply = item;
  }
  return turnId ? reply : undefined;
}

function useAutoSpeakReply(snapshot: StudioSnapshot | null, scope: string, focused: boolean, voice: Workspace['voice'], handoff: Workspace['voiceSteerHandoff']) {
  const previous = useRef<HarnessThreadSummary | null>(null);
  const pending = useRef<ChatItem | undefined>(undefined);
  const { voiceMode, ttsSupported, listening, speakingId, speak } = voice;
  useEffect(() => {
    if (!focused || !snapshot || !voiceMode || !ttsSupported) {
      previous.current = null;
      pending.current = undefined;
      return;
    }
    const thread = snapshot.thread;
    const seed = handoff.current?.thread_id === thread.thread_id ? handoff.current : null;
    if (seed) handoff.current = null;
    const before = previous.current ?? seed;
    previous.current = thread;
    if (!before || before.epoch !== snapshot.epoch || thread.status !== 'idle' || thread.active_turn_id) {
      pending.current = undefined;
      return;
    }
    if ((thread.last_completed_seq ?? 0) > (before.last_completed_seq ?? 0)) {
      pending.current = finalVoiceReply(snapshot.items, before.active_turn_id);
    }
    // A completion must not cut off dictation or replace a reply picked by the user.
    if (listening || !pending.current) return;
    const reply = pending.current;
    pending.current = undefined;
    if (!speakingId) speak(replySpeechId(scope, 'item', reply.id), reply.text);
  }, [snapshot, scope, focused, voiceMode, ttsSupported, listening, speakingId, speak, handoff]);
}

async function sendToThread(command: ReturnType<typeof useCommandId>, thread: HarnessThreadSummary, cap: ProviderCapabilities | undefined,
  turn: ComposedTurn, ko: boolean, allowAttachmentFallback = thread.provider === 'antigravity') {
  requireApiWorkspace(thread.settings, thread.cwd);
  const id = thread.thread_id;
  if (isActiveThread(thread) && (turn.attachments?.length || !isInlineCommand(thread.provider, turn.prompt))) {
    const expectedTurnId = steerTurnId(thread, cap);
    if (!expectedTurnId) throw Error(ko ? '현재 턴이 끝나면 보낼 수 있습니다.' : 'Wait for the current turn to finish before sending.');
    // A steer is text alone, so its images go along as path notes.
    const prompt = flattenTurn(turn);
    const result = await command(['steer', id, expectedTurnId, prompt], command_id =>
      api.steerHarnessTurn(id, { expected_turn_id: expectedTurnId, prompt, command_id }));
    if (!result.ok) throw Error(ko ? '방향 조정 실패' : 'Steer failed');
    return;
  }
  // No settings: a tab holding a stale copy must not undo a safety downgrade made elsewhere.
  const send = ({ prompt, attachments }: ComposedTurn) => command(['send', id, prompt, attachments], command_id =>
    api.sendHarnessTurn(id, { prompt, attachments, command_id }));
  const result = await send(turn).catch(error => {
    if (!allowAttachmentFallback || !turn.attachments?.length || errorMessage(error) !== 'attachments_unsupported') throw error;
    return send({ prompt: flattenTurn(turn) });
  });
  if (!result.ok) throw Error(ko ? '전송 실패' : 'Send failed');
  return result.turn_id ?? undefined;
}

async function interruptThread(command: ReturnType<typeof useCommandId>, thread: HarnessThreadSummary, ko: boolean) {
  const id = thread.thread_id;
  const turn_id = thread.active_turn_id;
  const result = await command(['interrupt', id, turn_id], command_id => api.interruptHarnessTurn(id, { turn_id, command_id }));
  if (!result.ok) throw Error(ko ? '중단 실패' : 'Interrupt failed');
}

// What each app's composer carries out itself, by the name typed. A command
// missing from an app's table is that app's CLI's to answer, and is sent as typed:
// Claude renders its own `/compact`, `/usage`, `/context`, `/effort`, `/mcp` and
// reviews, agy its `/goal`, `/browser`, `/grill-me`, `/swarm` and the rest.
const composerCommands: Record<ProviderKind, Record<string, LocalCommand | 'plan'>> = {
  codex: {
    compact: 'compact', review: 'review', fork: 'fork', mcp: 'mcp', skills: 'skills', status: 'status',
    diff: 'diff', new: 'new', clear: 'clear', copy: 'copy', export: 'export', worktree: 'worktree',
  },
  claude: {
    diff: 'diff', clear: 'clear', reset: 'clear', new: 'clear', fork: 'fork', branch: 'fork', plan: 'plan', export: 'export',
  },
  antigravity: {
    diff: 'diff', fork: 'fork', clear: 'clear', new: 'clear', copy: 'copy', plan: 'plan',
  },
};

type ComposerCommand =
  | { kind: 'local'; name: LocalCommand; argument: string }
  | { kind: 'plan'; argument: string }
  | { kind: 'hint'; text: string };

function isInlineCommand(provider: ProviderKind, text: string) {
  const name = text.trim().toLowerCase();
  return (provider === 'claude' && ['/status', '/help', '/skills'].includes(name)) ||
    (provider === 'codex' && ['/usage', '/help'].includes(name));
}

function composerCommand(text: string, provider: ProviderKind, ko: boolean): ComposerCommand | undefined {
  const match = /^\/(\S+)(?:\s+([\s\S]*))?$/.exec(text);
  if (!match) return;
  const [, typed, argument = ''] = match;
  const lower = typed.toLowerCase();
  const side = sideCommandFor(provider);
  if (lower === side) return { kind: 'local', name: 'side', argument };
  if (lower === 'side' || lower === 'btw') {
    const app = providerStyle[provider].short;
    return { kind: 'hint', text: ko ? `${app}에서는 /${side} 명령을 사용하세요`
      : `In ${app}, use /${side} for a side ${side === 'side' ? 'conversation' : 'question'}.` };
  }
  // An own-property test: `/toString` is not a command.
  const name = Object.hasOwn(composerCommands[provider], lower) ? composerCommands[provider][lower] : undefined;
  if (!name) return;
  // agy stacks its own prefixes (`/plan /grill-me …`), and those are for its CLI to unpack.
  if (name === 'plan') return provider === 'antigravity' && argument.startsWith('/') ? undefined : { kind: 'plan', argument };
  if (argument.trim() && name !== 'review' && name !== 'export') {
    return { kind: 'hint', text: ko ? `/${lower} 명령은 추가 인자 없이 사용하세요.` : `/${lower} takes no arguments.` };
  }
  return { kind: 'local', name, argument };
}

function VoiceWaveform({ voice }: { voice: Workspace['voice'] }) {
  const bars = useRef<HTMLSpanElement>(null);
  const meter = useRef(voice);
  useLayoutEffect(() => { meter.current = voice; }, [voice]);
  useEffect(() => {
    const elements = Array.from(bars.current!.children) as HTMLElement[];
    const heights = elements.map(() => 0);
    let frame = 0;
    let previous = performance.now();
    function draw(now: number) {
      const elapsed = Math.min(100, now - previous);
      previous = now;
      const target = meter.current.level;
      // Each bar follows the previous one with a short delay. Animate only compositor transforms.
      for (let i = heights.length - 1; i >= 0; i--) {
        const next = i === 0 ? target : heights[i - 1];
        heights[i] += (next - heights[i]) * (1 - Math.exp(-elapsed / 32));
        elements[i].style.transform = 'scaleY(' + (0.12 + 0.88 * heights[i]) + ')';
      }
      frame = requestAnimationFrame(draw);
    }
    frame = requestAnimationFrame(draw);
    return () => cancelAnimationFrame(frame);
  }, []);
  return <span aria-hidden="true" ref={bars} className="flex h-5 shrink-0 items-center gap-0.5 text-[var(--chat-accent-ink)]">
    {[0, 1, 2, 3, 4].map(i => <span key={i} className="h-5 w-[3px] rounded-full bg-current" style={{ transform: 'scaleY(0.12)' }}/>)}
  </span>;
}

function StudioComposer({ voice, voiceSubmit, focused, activeTurnId, settings, runningModel, cap, observedModels, allowModelInput, billingDisabled, creditControls, draft, setDraft, cwd, projectLabel, ko, privacy, safeCopy, desktopOnly, onContinueInCli, continueDisabled, wide,
  settingsDisabled, onSettingsChange, canSend, active, steering, onSend, onStop, stopDisabled, onError, onCommand, privateDraft, onNotice, tokenUsage }: {
  settings: ProviderSettings; runningModel?: string | null; cap?: ProviderCapabilities; observedModels: string[]; allowModelInput?: boolean;
  billingDisabled: boolean; creditControls: CreditControls;
  voice: Workspace['voice']; voiceSubmit: Workspace['voiceSubmit']; focused: boolean; activeTurnId?: string | null;
  draft: string; setDraft: (value: React.SetStateAction<string>) => void; cwd?: string | null; projectLabel?: string | null; ko: boolean; privacy: boolean;
  /** Matches the transcript's reading width. */
  wide: boolean;
  safeCopy?: boolean; desktopOnly?: boolean;
  /** Offered for an Antigravity desktop chat: carry it into a fresh CLI thread, draft included. */
  onContinueInCli?: () => void; continueDisabled?: boolean;
  settingsDisabled: boolean; onSettingsChange: (settings: ProviderSettings) => Promise<void>;
  onCommand: PaneChrome['runCommand']; privateDraft: boolean; onNotice: (message: string) => void;
  tokenUsage?: TurnTokenUsage;
  canSend: boolean; active: boolean; steering: boolean; onSend: (turn: ComposedTurn, settings?: ProviderSettings) => Promise<boolean>; onStop?: () => void; stopDisabled?: boolean;
  onError: (message: string) => void;
}) {
  const provider = settings.provider;
  const nativeApi = usesNativeApi(settings);
  const brand = providerStyle[provider];
  const guard = useComposerGuard();
  const field = useRef<HTMLTextAreaElement>(null);
  const sendingRef = useRef(false);
  const queuedInline = useRef<string | null>(null);
  const [spokenSubmit, setSpokenSubmit] = useState<{ startedTurnId: string | null } | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const hiddenDraft = privacy && (privateDraft || draft.includes('[Diff review]') || draft.includes('[Attached image:'));
  const visibleDraft = hiddenDraft ? '' : draft;
  const listening = focused && voice.listening;
  useLayoutEffect(() => {
    if (!focused || hiddenDraft) return;
    voiceSubmit.current = startedTurnId => setSpokenSubmit({ startedTurnId });
    return () => { voiceSubmit.current = null; };
  }, [focused, hiddenDraft, voiceSubmit]);
  useLayoutEffect(() => {
    if (focused && hiddenDraft) voice.commitForImmediateSend();
  }, [focused, hiddenDraft, voice.commitForImmediateSend]);
  const picker = useComposerPicker(field, visibleDraft, setDraft, provider, cwd, cap, privacy, ko, hiddenDraft || listening || nativeApi);
  const images = useComposerImages(ko, privacy, onError);
  const text = draft.trim();
  const command = nativeApi ? undefined : composerCommand(text, provider, ko);
  const plan = command?.kind === 'plan' ? command : undefined;
  const local = command?.kind === 'local' ? command : undefined;
  const hint = command?.kind === 'hint' ? command.text : undefined;
  const needsTurn = !local && !hint && (!plan || !!plan.argument || images.hasImages);
  const inline = !nativeApi && isInlineCommand(provider, text) && !images.hasImages;
  const disabled = hiddenDraft || images.pending || submitting || (!text && !images.hasImages) ||
    (plan && settingsDisabled) || (needsTurn && (!canSend || (active && !steering && !inline)));
  const liveSteering = active && steering;
  const steer = liveSteering && needsTurn && !inline;
  const action = safeCopy && needsTurn ? (ko ? '복사 후 앱 열기' : 'Copy and open app') : steer
    ? (ko ? '방향 조정' : 'Steer') : (ko ? '전송' : 'Send');
  // Each app greets its composer in its own words.
  const placeholder = liveSteering ? (ko ? '실행 중 방향 조정 (중지 없이 바로 반영)…' : 'Steer the running turn (no need to stop)…')
    : safeCopy ? (ko ? 'Antigravity에 붙여넣을 메시지…' : 'Draft a message to paste in Antigravity…')
    : provider === 'claude' ? (ko ? 'Claude에게 답장하기...' : 'Reply to Claude...')
    : provider === 'antigravity' ? (ko ? 'Antigravity에게 물어보기...' : 'Ask Antigravity...')
    : (ko ? 'Codex에게 무엇이든 물어보세요' : 'Ask Codex anything');
  const folder = privacy ? (ko ? '작업공간' : 'Workspace') : projectLabel?.trim() || cwd?.split('/').filter(Boolean).pop() || cwd;
  // The send button is each app's signature: a solid circle for Codex and
  // Antigravity, a terracotta rounded square for Claude.
  const button = 'inline-flex size-9 shrink-0 items-center justify-center transition-colors disabled:opacity-35 ' + brand.send;
  const solid = button + ' bg-[var(--chat-send-bg)] text-[var(--chat-send-ink)] enabled:hover:bg-[var(--chat-send-hover)]';
  const outlined = button + ' border border-[var(--border-strong)] text-[var(--ink)] enabled:hover:bg-[var(--surface-hover)]';
  const sending = !onStop || steering || !disabled;
  const micLabel = listening ? (ko ? '음성 입력 마치기' : 'Finish dictation')
    : liveSteering ? (ko ? '음성으로 방향 조정' : 'Dictate a steer') : (ko ? '음성 입력' : 'Dictate message');
  useLayoutEffect(() => {
    const el = field.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = Math.min(144, el.scrollHeight) + 'px';
  }, [visibleDraft]);
  // The backend's inline handler runs at turn start. Editing the pending draft cancels it.
  // The final transcript and its send request commit together, including slash-command parsing.
  useEffect(() => {
    if (spokenSubmit === null) return;
    setSpokenSubmit(null);
    if (focused && voice.voiceMode && spokenSubmit.startedTurnId === (activeTurnId ?? null)) void submit();
  }, [spokenSubmit, focused, voice.voiceMode, activeTurnId, draft]);
  useEffect(() => {
    if (queuedInline.current === null) return;
    if (!inline || draft !== queuedInline.current || hiddenDraft) queuedInline.current = null;
    else if (!active && !disabled) {
      queuedInline.current = null;
      void submit();
    }
  });
  async function submit() {
    if (sendingRef.current) return;
    const committed = listening ? voice.commitForImmediateSend() : null;
    const submitDraft = committed ?? draft;
    const submitText = submitDraft.trim();
    const submitCommand = nativeApi ? undefined : composerCommand(submitText, provider, ko);
    const submitPlan = submitCommand?.kind === 'plan' ? submitCommand : undefined;
    const submitLocal = submitCommand?.kind === 'local' ? submitCommand : undefined;
    const submitHint = submitCommand?.kind === 'hint' ? submitCommand.text : undefined;
    const submitNeedsTurn = !submitLocal && !submitHint && (!submitPlan || !!submitPlan.argument || images.hasImages);
    const submitInline = !nativeApi && isInlineCommand(provider, submitText) && !images.hasImages;
    const submitDisabled = hiddenDraft || images.pending || submitting || (!submitText && !images.hasImages) ||
      (submitPlan && settingsDisabled) || (submitNeedsTurn && (!canSend || (active && !steering && !submitInline)));
    if (submitDisabled) return;
    picker.dismiss();
    // The draft stays: one word of it is wrong, and the rest is still the question.
    if (submitHint) { onNotice(submitHint); return; }
    if (active && submitInline) {
      if (submitDraft !== draft) setDraft(submitDraft);
      queuedInline.current = submitDraft;
      onNotice(ko ? '현재 턴이 끝나면 명령을 실행합니다. 초안을 수정하면 취소됩니다.' : 'This command will run when the turn finishes. Edit the draft to cancel.');
      return;
    }
    sendingRef.current = true;
    setSubmitting(true);
    try {
      if (submitLocal) {
        const side = submitLocal.name === 'side';
        // A side question is asked as text, so its images go along as path notes.
        await onCommand(submitLocal.name, side ? flattenTurn({ prompt: submitLocal.argument, attachments: images.attachments }) : submitLocal.argument);
        if (side) images.clearSent();
      } else {
        let nextSettings: ProviderSettings | undefined;
        if (submitPlan && settings.provider !== 'codex') {
          // agy's CLI calls its permission-mode field "mode".
          nextSettings = settings.provider === 'antigravity' ? { ...settings, mode: 'plan' } : { ...settings, permission_mode: 'plan' };
          await onSettingsChange(nextSettings);
          onNotice(ko ? '계획 모드로 전환했습니다.' : 'Switched to plan mode.');
        }
        const prompt = !nativeApi && provider === 'antigravity' && submitText.toLowerCase() === '/quota' ? '/usage' : submitText;
        const turn = composeTurn(submitPlan ? submitPlan.argument : prompt, images.attachments);
        if ((turn.prompt || turn.attachments) && !await onSend(turn, nextSettings)) return;
        images.clearSent();
      }
      setDraft(previous => (previous === draft || previous === submitDraft) ? '' : previous);
    } catch (e) {
      if (e instanceof Notice) onNotice(e.message);
      else onError(errorMessage(e));
    }
    finally { sendingRef.current = false; setSubmitting(false); }
  }
  async function changeSettings(next: ProviderSettings) {
    if (sendingRef.current) return;
    sendingRef.current = true;
    setSubmitting(true);
    try { await onSettingsChange(next); }
    catch (e) { onError(errorMessage(e)); }
    finally { sendingRef.current = false; setSubmitting(false); }
  }
  return <div className="shrink-0 px-4 pb-3 pt-2">
    <form {...guard.formEvents} {...(!hiddenDraft && images.events)} onSubmit={e => guard.submit(e, () => void submit())}
      style={{ boxShadow: 'var(--chat-composer-shadow)' }}
      className={'relative mx-auto ' + readingWidth(wide) + ' border border-[var(--chat-composer-border)] bg-[var(--chat-composer-bg)] px-3 pb-2.5 pt-3 transition-colors focus-within:border-[var(--chat-composer-focus)] ' + brand.composer}>
      {onContinueInCli ? <div role="status" className="mb-2 flex flex-wrap items-center gap-x-3 gap-y-1 rounded-xl bg-[var(--chat-pill-bg)] px-3 py-1.5 text-[11.5px] text-[var(--ink-secondary)]">
        <span>{ko ? 'Antigravity 앱 대화 · 메시지를 보내면 맥락을 담아 CLI 대화로 이어갑니다'
          : 'Antigravity desktop chat · Sending continues it in a CLI chat, context included'}</span>
        <button type="button" disabled={continueDisabled || hiddenDraft || images.pending || submitting} onClick={() => { if (text || images.hasImages) void submit(); else onContinueInCli(); }}
          className="ml-auto inline-flex cursor-pointer items-center gap-1 font-medium text-[var(--chat-accent-ink)] hover:underline disabled:cursor-default disabled:opacity-45 disabled:no-underline">
          {ko ? 'CLI에서 이어가기 (맥락 포함)' : 'Continue in CLI (with context)'} <ArrowUpRight size={12}/>
        </button>
      </div> : <div className="mb-2 empty:hidden"><AvailabilityBanner cap={cap} ko={ko} privacy={privacy} onError={onError} safeCopy={safeCopy} desktopOnly={desktopOnly}/></div>}
      {images.previews}
      {listening && <div className="mb-2 flex min-w-0 items-center gap-2 rounded-full border border-[var(--chat-pill-border)] bg-[var(--chat-pill-bg)] py-1 pl-3 pr-1.5 text-xs text-[var(--ink-secondary)]">
        <VoiceWaveform voice={voice}/>
        <span role="status">{voice.starting ? (ko ? '마이크 준비 중…' : 'Starting microphone…') : (ko ? '듣고 있어요…' : 'Listening…')}</span>
        <button type="button" className={paneTool + ' ml-auto rounded-full'} onClick={() => { voice.cancelListening(); field.current?.focus(); }}>
          {ko ? '✕ 취소' : '✕ Cancel'}
        </button>
        <button type="button" className={paneTool + ' rounded-full font-medium text-[var(--chat-accent-ink)]'} onClick={() => { voice.finishListening(); field.current?.focus(); }}>
          {ko ? '✓ 완료' : '✓ Done'}
        </button>
      </div>}
      <textarea ref={field} data-composer rows={1} value={visibleDraft} readOnly={hiddenDraft} aria-label={ko ? '메시지' : 'Message'}
        {...picker.aria}
        placeholder={hiddenDraft ? (ko ? '초안을 편집하려면 프라이버시 모드를 꺼 주세요.' : 'Turn off privacy mode to edit this draft.') : placeholder}
        className="block max-h-36 min-h-9 w-full resize-none bg-transparent px-1.5 py-1 text-[15px] leading-relaxed text-[var(--ink)] outline-none placeholder:text-[var(--ink-muted)]"
        onChange={e => { if (listening) voice.commitForImmediateSend(); picker.onEdit(e.currentTarget); }} onSelect={e => picker.onSelect(e.currentTarget)}
        onBlur={picker.dismiss}
        onKeyDown={e => {
          if (guard.blocked() || picker.onKeyDown(e)) return;
          if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); e.currentTarget.form?.requestSubmit(); }
        }}/>
      {picker.popup}
      <div className="mt-1.5 flex items-end gap-2">
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-x-1.5 gap-y-1">
          {nativeApi ? images.button : <ComposerToolbar tools={picker.tools} attach={images.button}/>}
          <ProviderControlsBar settings={settings} runningModel={runningModel} cap={cap} allowModelInput={allowModelInput} observedModels={observedModels}
            billingDisabled={billingDisabled || submitting} {...creditControls} ko={ko} privacy={privacy} disabled={settingsDisabled || submitting} onChange={next => void changeSettings(next)}/>
          {cwd && <span title={privacy ? undefined : cwd} className={'inline-flex min-w-0 max-w-44 items-center gap-1 px-2 py-1 text-[11.5px] text-[var(--ink-muted)] ' + brand.pill +
            (provider === 'antigravity' ? ' border border-[var(--chat-pill-border)]' : '')}>
            <FolderOpen size={12} aria-hidden="true" className="shrink-0"/><span className="truncate font-mono-num">{folder}</span>
          </span>}
        </div>
        <div className="flex shrink-0 gap-1.5">
          <button type="button" aria-pressed={voice.voiceMode} disabled={!voice.sttSupported && !voice.ttsSupported}
            title={ko ? '음성 모드 · 음성 입력 자동 전송 및 자동 음성 답변' : 'Voice mode · Send dictated prompts and read replies aloud'}
            aria-label={ko ? '음성 모드 (자동 음성 답변)' : 'Voice mode (automatic spoken replies)'}
            onClick={() => { if (voice.voiceMode) voice.stopSpeaking(); voice.setVoiceMode(!voice.voiceMode); }}
            className={paneTool + ' size-9 rounded-full aria-pressed:bg-[var(--chat-pill-bg)] aria-pressed:text-[var(--chat-accent-ink)]'}>
            {voice.voiceMode ? <Volume2 size={16}/> : <VolumeX size={16}/>}
          </button>
          <button type="button" aria-pressed={listening} disabled={!voice.sttSupported || hiddenDraft || submitting}
            title={!voice.sttSupported ? (ko ? '이 브라우저에서 음성 입력을 지원하지 않습니다.' : 'Dictation is unavailable in this browser.') : micLabel}
            aria-label={micLabel}
            onClick={() => {
              if (listening) voice.finishListening();
              else voice.startListening(draft, activeTurnId ?? null);
              field.current?.focus();
            }}
            className={paneTool + ' size-9 rounded-full aria-pressed:bg-[var(--danger-bg)] aria-pressed:text-[var(--danger-ink)]'}>
            {listening ? <MicOff size={16} className="motion-safe:animate-pulse"/> : <Mic size={16}/>}
          </button>
          {/* While a turn runs the send button gives way to Stop; a steerable turn keeps both. */}
          {onStop && <button type="button" title={ko ? '중단' : 'Stop'} aria-label={ko ? '중단' : 'Stop'} disabled={stopDisabled}
            onClick={onStop} className={sending ? outlined : solid}><Square size={12} fill="currentColor"/></button>}
          {sending && <button type="submit" title={action} aria-label={action} disabled={disabled} className={solid}>
            {safeCopy && needsTurn ? <Copy size={15}/> : steer ? <ArrowUpRight size={18}/> : <ArrowUp size={18} strokeWidth={2.25}/>}
          </button>}
        </div>
      </div>
    </form>
    <div className={'mx-auto mt-1.5 flex flex-wrap items-center justify-center gap-x-2 px-2 text-[10.5px] text-[var(--ink-muted)] ' + readingWidth(wide)}>
      {cap?.cli_version && <span className="font-mono-num">{provider === 'antigravity' ? 'agy' : provider} {cap.cli_version}</span>}
      {tokenUsage && tokenUsage.total_tokens > 0 && <TokenUsagePill usage={tokenUsage} ko={ko}/>}
    </div>
  </div>;
}

function TokenUsagePill({ usage, ko }: { usage: TurnTokenUsage; ko: boolean }) {
  const total = new Intl.NumberFormat('en', { notation: 'compact', maximumFractionDigits: 1 }).format(usage.total_tokens);
  const percent = usage.model_context_window && usage.model_context_window > 0
    ? Math.round(100 * usage.total_tokens / usage.model_context_window) + '%' : '';
  const detail = [
    [ko ? '입력' : 'Input', usage.input_tokens], [ko ? '출력' : 'Output', usage.output_tokens],
    [ko ? '캐시' : 'Cached', usage.cached_input_tokens], [ko ? '추론' : 'Reasoning', usage.reasoning_tokens],
    ...(percent ? [[ko ? '컨텍스트' : 'Context', percent + ' (' + usage.model_context_window?.toLocaleString() + ' tok)']] : []),
  ].map(([name, value]) => name + ' ' + value.toLocaleString()).join(' · ');
  return <span title={detail} aria-label={total + ' tok · ' + detail}
    className="rounded-full border border-[var(--border)] px-2 py-0.5 font-mono tabular-nums">{total} tok{percent && ' · ' + percent}</span>;
}
