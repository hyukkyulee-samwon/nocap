import { ChatBotAction } from './bots/ChatBotAction';
import { CompletionChecks } from './studio/CompletionChecks';
import { ListChecks } from 'lucide-react';
import RequestTrail from './studio/RequestTrail';
import { WorkspaceConflict, activeWork, type WorkspaceWork } from './studio/WorkspaceConflict';
import { isSlashCommandText } from './studio/promptText';
import { useDeliveryLog, recordDelivery, writerConflict } from './studio/requestHistory';
import { publishVisibleSessions } from '../sessionVisibility';
import { localSearchFields, readSearchScope, searchScopes } from '../sessionSearch';
import { lazy, memo, Suspense, useCallback, useDeferredValue, useEffect, useLayoutEffect, useMemo, useReducer, useRef, useState, useSyncExternalStore } from 'react';
import { flushSync } from 'react-dom';
import {
  ArrowDown, ArrowLeftRight, ArrowUp, ArrowUpRight, Bot, ChevronDown, Columns2, Copy, Download, FileText, Flame,
  Folder, FolderOpen, GitBranch, GitFork, KeyRound, ListPlus, LoaderCircle, Maximize2, MessageSquareDashed, Mic, Minimize2,
  PanelLeftClose, Plus, RefreshCw, Search, ShieldAlert, Smartphone, Square, Unlink, X,
} from 'lucide-react';
import { api, HttpError, type RelayPreviewRequest } from '../api';
import type { Lang } from '../i18n';
import type {
  ApiCreditAccountSummary, BurnRecommendation, ChatAttachmentMeta, ChatItem, CliSession, CreateHarnessThreadRequest, GitStatusInfo,
  HarnessThreadSummary, ManagedWorktreeInfo, LiveRateLimit, ProviderCapabilities, ProviderKind, ProviderSettings, PublicAccount,
  RemoteSessionTranscript, SessionDetail, SessionMessage, SessionSummary, SwarmSnapshot, ThreadRunStatus, TurnTokenUsage,
} from '../types';
import type { NocapCustomLinkDetail } from './MarkdownContent';
import { shortcutOf } from '../shortcuts';
import { isWindowResetElapsed, maskIdentity, useNow } from '../utils';
import { accountQuota, percent as pctText } from './ThreeChannelMixer';
import { settingsEq, useCommandId, useHarnessStream, type StudioSnapshot } from './studio/useHarnessStream';
import { CloseButton, isModalOpen, ModalShell, useEscape, useSearchEscape } from './modalShared';
import { useVoice } from './studio/useVoice';
import { approvalGate, confirmFollowup, declineChoice, gateKey, isQueueKey, waitingApproval, type ApprovalGate } from './studio/approvalFollowup';
import { useComposerHeight } from './studio/composerInput';
import ProviderControlsBar, { accentStyle, apiCreditSettings, AvailabilityBanner, CliPicker, defaultSettingsFor, ProviderMark, providerStyle } from './studio/ProviderControlsBar';
import ChatItemRenderer, { cliSwitch, ConversationSearchContext, countsAsChange, isLocal, isPrompt, parseAttachments, PlanCard, PriorConversation, PrivateTranscript, ReadingPlaceContext, reconcileHistory, reviewDiff, subscriptionLimitMessage, type HistoryBoundary } from './studio/ChatItemRenderer';
import { PeerSessions } from './studio/PeerSessions';
import { SessionSnooze } from './studio/SessionSnooze';
import { LiveDirection } from './studio/LiveDirection';
import { followsLatest, LATEST_THRESHOLD, scrollsUp } from './studio/paneScroll';
import {
  ComposerToolbar, ControlsPopover, composerAttachments, composeTurn, flattenTurn, inferAttachmentKind, isComposerSendKey, SendKeyToggle, sendKeyLabel, sideCommandFor, sidePromotion,
  useComposerGuard, useComposerImages, useComposerPicker, useComposerSendKey, type ComposedTurn,
} from './studio/ComposerExtras';
import {
  bindQueuedTurn, dispatchingQueues, enqueueTurn, findQueued, migrateQueue, patchQueued, popClosedPane, pushClosedPane, queueBaseline, queueCanSteer, QueuedPromptStrip, queueReleased,
  readClosed, readQueues, removeQueued, restoreDrafts, saveClosedDraft, takeQueueText, useDraftUpdater, usePersistedDrafts, useQueuedTurns, type QueuedTurn,
} from './studio/promptQueue';
import { RightPanelResize } from './studio/RightPanelResize';
import type { SideChatSession } from './studio/SideChatPanel';
import { createDiffDrafts, DiffPanel, DiffStat, type DiffLineComment } from './studio/DiffDrawer';
import { folderPickerBusy, useWorkspaceFolderPicker } from './workspaceFolder';
import { ClaudeProfilePill, countChats, detectWorktree, managedWt, OrcaHerdrSidebar, SessionListPicker, useSessionListView, providerOrder, stripMarkdownPreview, toRows, useUnreadSessions, type ChatRow, type ProviderFilter } from './studio/SessionTree';
import {
  ConversationSearch, isFarFromTop, ScrollTopButton, SIDEBAR_WIDTH_VAR,
  SidebarReopen, SidebarResizeHandle, StatusDot, useSidebarResize, useStoredFlag, useStoredState, WorkspaceLanding,
} from './studio/sessionChrome';

const readingWidth = (wide: boolean) => 'transition-[max-width] duration-200 ease-out motion-reduce:transition-none ' + (wide ? 'max-w-[64rem]' : 'max-w-[48rem]');

import InterruptedRecoveryCard from './studio/InterruptedRecoveryCard';
const SideChatPanel = lazy(() => import('./studio/SideChatPanel'));
const ApprovalCard = lazy(() => import('./studio/ApprovalCard'));
const SwarmBoardModal = lazy(() => import('./studio/SwarmBoardModal'));
const emptySideChat: SideChatSession = { exchanges: [] };
const compactNum = new Intl.NumberFormat('en', { notation: 'compact', maximumFractionDigits: 1 });
const L = (ko: boolean, en: string, kr: string) => (ko ? kr : en);
const sideTitle = (p: ProviderKind, ko: boolean) => (p === 'codex' ? L(ko, 'Side conversation', '사이드 대화') : L(ko, 'Side question', '사이드 질문')) + ` (/${sideCommandFor(p)})`;
const fieldCls = 'w-full rounded-[7px] border border-[var(--border-strong)] bg-[var(--surface-subtle)] px-3 py-2 text-xs text-[var(--ink)] outline-none transition-shadow focus:border-[var(--ink-muted)] focus:ring-2 focus:ring-[var(--ink)]/10';
const headerPill = 'inline-flex shrink-0 items-center gap-1.5 rounded-[5px] border border-[var(--chat-pill-border)] bg-[var(--chat-pill-bg)] px-2 py-0.5 text-[11px] font-medium text-[var(--ink-secondary)]';
const paneTool = 'inline-flex h-7 min-w-7 shrink-0 cursor-pointer items-center justify-center gap-1 rounded-[6px] px-1.5 text-[11.5px] font-medium text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:cursor-default disabled:opacity-40 disabled:hover:bg-transparent aria-pressed:bg-[color-mix(in_srgb,var(--ink)_8%,transparent)] aria-pressed:text-[var(--ink)]';
const barTool = 'cursor-pointer rounded-[6px] p-1 text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:opacity-45';
const warnBox = 'rounded-[8px] border border-[var(--warn-border)] bg-[var(--warn-bg)] px-3 py-2 text-xs text-[var(--warn-ink)]';
const dangerBox = 'rounded-[8px] border border-[var(--danger-border)] bg-[var(--danger-bg)] px-3.5 py-2.5 text-xs text-[var(--danger-ink)]';
const chipBase = 'min-w-0 shrink items-center gap-1 rounded-[4px] border border-[var(--chat-pill-border)] px-1.5 text-[10.5px] leading-[18px] text-[var(--ink-secondary)]';
const metaChip = 'hidden ' + chipBase;

export type SessionsNavigation =
  | { kind: 'new'; cwd?: string; prompt?: string; provider?: ProviderKind; isolate?: boolean }
  | { kind: 'pairing' }
  | { kind: 'thread'; threadId: string }
  | { kind: 'session'; provider: ProviderKind; sessionId: string; resumeId?: string }
  | { kind: 'search'; query: string };
type ApiSessionLaunch = { provider: ProviderKind; accountId: string; seq: number; commandId: string };
type PaneId = 'a' | 'b';
interface FindState { open: boolean; nonce: number; pane: PaneId; key: string | null; }
type CookRank = Pick<BurnRecommendation, 'rank' | 'account_id' | 'provider' | 'label' | 'session_5h_mode'> & { session_remaining?: number | null; weekly_remaining?: number | null };
type LocalCommand = 'fork-writer' | 'side' | 'diff' | 'fork' | 'clear' | 'new' | 'copy' | 'export' | 'worktree' | 'status' | 'compact' | 'review' | 'mcp' | 'skills';
type CreditControls = { apiCreditChoices: { id: string; label: string }[]; apiModelChoices: string[]; apiModelsForAccount: (selector: string) => string[]; apiDefaultModels?: string[]; };
interface LaunchDraft { prompt: string; cwd: string; isolate: boolean; provider: ProviderKind }
interface NewChatSeed { draftKey?: string; provider?: ProviderKind; settings?: ProviderSettings; cwd?: string; prompt?: string; error?: string; fromHandoff?: boolean; isolate?: boolean; }
export const launchDraftKey = (cwd: string | null | undefined, privacy: boolean, handoff: boolean) =>
  privacy || handoff ? undefined : cwd === undefined ? 'default' : 'project:' + (cwd ?? '');
export const newChatPrompt = (seed: string | undefined, saved: string, privacy: boolean) => privacy ? '' : seed ?? saved;

interface SessionsViewProps {
  onAccountSwitch?: () => void;
  poolThreshold?: number;
  presentationMode: boolean;
  onOpenRelay: (source: RelayPreviewRequest) => void;
  apiCreditSummaries?: ApiCreditAccountSummary[]; apiCreditPins?: Partial<Record<ProviderKind, string>>;
  pendingApiSessionLaunch?: ApiSessionLaunch | null; onApiSessionLaunchConsumed?: (seq: number) => void;
  navigation: SessionsNavigation | null; onNavigated: (r: SessionsNavigation) => void; privacyRef: React.RefObject<boolean>;
  onActivateClaude: (a: PublicAccount) => void; onActivateAntigravity: (a: PublicAccount) => void;
  lang: Lang; privacy: boolean; accounts: PublicAccount[]; recommendations: BurnRecommendation[];
  onActivateCodex: (a: PublicAccount) => void; onOpenPairing: () => void; onToast: (msg: string) => void;
}

const fold = (t: string) => t.normalize('NFC').toLowerCase();
const liveIdOf = (k: string | null | undefined) => (k?.startsWith('live:') ? k.slice(5) : null);
const sessionKey = (s: SessionSummary) => `${s.provider}:${s.id}`;
type SessionLink = Extract<SessionsNavigation, { kind: 'session' }>;

/** Notifications refer to the native archive, which can be older than the recent list. */
export async function resolveSessionLink(
  { provider, sessionId, resumeId }: SessionLink, known: ReadonlyMap<string, SessionSummary>,
  load: (provider: ProviderKind, id: string) => Promise<Pick<SessionDetail, 'summary'>> = api.getSessionDetail,
): Promise<SessionSummary | undefined> {
  const id = sessionId.trim();
  if (!id) return;
  const exact = known.get(`${provider}:${id}`);
  if (exact) return exact;
  // Editing a Codex message can change the filename without changing the native ID.
  const sameChat = (s: SessionSummary) => s.provider === provider && !!s.resume_id && (s.resume_id === resumeId || s.resume_id === id);
  const summary = await load(provider, id).then(d => d.summary).catch(() => undefined);
  if (summary?.provider === provider && (summary.id === id || sameChat(summary))) return summary;
  if (summary) return;
  const aliases = [...known.values()].filter(sameChat);
  if (aliases.length === 1) return aliases[0];
}

export function linkedSessionThread(
  target: SessionLink, session: SessionSummary | undefined, threads: readonly HarnessThreadSummary[],
) {
  if (session) return threads.find(t => isThreadOf(t, session));
  // A live thread can outlast its native file. Never guess between forks or providers.
  if (!target.sessionId.trim()) return;
  const ids = new Set([target.sessionId.trim(), target.resumeId?.trim()].filter(Boolean));
  const matches = threads.filter(t => t.provider === target.provider && !t.detached_from_native &&
    (ids.has(t.thread_id) || (!!t.native_resume_id && ids.has(t.native_resume_id))));
  return matches.length === 1 ? matches[0] : undefined;
}

export function destinationPane(
  panes: { primaryKey: string | null; secondaryKey: string | null; splitOpen: boolean; focus: PaneId },
  key: string, links: ReadonlyMap<string, Pick<HarnessThreadSummary, 'thread_id'>>, archiveKey?: string,
): PaneId {
  const id = liveIdOf(key);
  const hit = (k: string | null) => !!k && (k === key || k === archiveKey || (!!id && links.get(k)?.thread_id === id));
  return panes.splitOpen && hit(panes.secondaryKey) ? 'b' : hit(panes.primaryKey) ? 'a' : panes.focus;
}

/** Editing an earlier message in Codex starts a new file, which gives the chat's row a new id. Returns the new key of such a chat. */
export const movedChatKey = (key: string | null, list: readonly Pick<SessionSummary, 'provider' | 'id' | 'resume_id'>[]) => {
  if (!key?.startsWith('codex:')) return undefined;
  const id = key.slice('codex:'.length);
  if (list.some(s => s.provider === 'codex' && s.id === id)) return undefined;
  // The optional suffix identifies the edit, not the chat.
  const stem = id.replace(/_[a-f0-9-]{36}$/i, '');
  const now = list.find(s => s.provider === 'codex' && !!s.resume_id && (stem === s.resume_id || stem.endsWith('-' + s.resume_id)));
  return now && `codex:${now.id}`;
};
export const searchResultCount = (rows: readonly Pick<ChatRow, 'provider'>[], filter: ProviderFilter) => filter === 'all' ? rows.length : rows.filter(r => r.provider === filter).length;
export const sessionCookOrder = (recommendations: readonly CookRank[], socket: readonly CookRank[] | null) => [...(recommendations.length ? recommendations : socket ?? [])].sort((a, b) => a.rank - b.rank);
const baseName = (p?: string | null) => p?.split('/').filter(Boolean).pop() ?? '';
const holds = (r: ChatRow, k: string | null, lid: string | null) => r.key === k || (!!lid && r.thread?.thread_id === lid);
const usesNativeApi = (s?: ProviderSettings) => !!s?.api_credit_account_id && s.provider !== 'claude';
const isActiveThread = (t: HarnessThreadSummary) => (!!t.active_turn_id && t.status !== 'idle' && t.status !== 'error') || t.status === 'running' || t.status === 'needs_approval' || t.status === 'stopping';
// Launch probes can be cold or fail while the existing process still accepts input.
const steerTurnId = (t?: HarnessThreadSummary, c?: ProviderCapabilities) =>
  ((!c?.available || c.supports_steer) && t?.status === 'running' && !waitingApproval(t) ? t.active_turn_id : undefined);
/** The newer of the polled thread summary and the streamed snapshot. */
const freshThread = (listed?: HarnessThreadSummary, snapshot?: StudioSnapshot | null) => (listed && (!snapshot || (listed.epoch === snapshot.epoch && listed.last_seq >= snapshot.seq)) ? listed : snapshot?.thread);
const planSettings = (s: ProviderSettings): ProviderSettings => (s.provider === 'antigravity' ? { ...s, mode: 'plan' } : s.provider === 'claude' ? { ...s, permission_mode: 'plan' } : s);
const errorMessage = (e: unknown) => (e instanceof Error ? e.message : String(e));
class Notice extends Error {}

const ARCHIVES_KEY = 'nocap-sessions-thread-archives';
const readThreadArchives = (): Record<string, string> => {
  try { const p: unknown = JSON.parse(localStorage.getItem(ARCHIVES_KEY) || '{}'); return p && typeof p === 'object' && !Array.isArray(p) ? Object.fromEntries(Object.entries(p).filter((e): e is [string, string] => typeof e[1] === 'string')) : {}; }
  catch { return {}; }
};
const rememberThreadArchive = (tid: string, key: string) => {
  const s = readThreadArchives(); if (s[tid] === key) return; delete s[tid];
  try { localStorage.setItem(ARCHIVES_KEY, JSON.stringify(Object.fromEntries([...Object.entries(s), [tid, key]].slice(-200)))); } catch {}
};
const forgetThreadArchive = (tid: string) => {
  const s = readThreadArchives(); if (!(tid in s)) return; delete s[tid];
  try { localStorage.setItem(ARCHIVES_KEY, JSON.stringify(s)); } catch {}
};

const harnessErrors: Record<string, [string, string]> = {
  antigravity_desktop_only: ['Antigravity desktop chat. Continue in CLI or open app.', 'Antigravity 앱 전용 대화입니다. CLI에서 이어가거나 앱에서 열어 주세요.'],
  workspace_required: ['Select a project folder for API credit session.', 'API 크레딧 세션을 시작하려면 작업 폴더를 선택해 주세요.'],
  cwd_not_found: ['Workspace folder not found.', '프로젝트 폴더를 찾을 수 없습니다.'], not_a_git_repo: ['Choose a Git repo for a worktree.', 'Git 저장소를 선택해 주세요.'],
  git_repo_has_no_commits: ['Create the first commit before starting a worktree.', '먼저 첫 커밋을 만들어 주세요.'],
  worktree_create_failed: ['Could not create worktree.', 'Worktree를 만들 수 없습니다.'], worktree_not_found: ['Worktree not found.', 'Worktree를 찾을 수 없습니다.'],
  not_a_nocap_worktree: ['Only nocap-created worktrees can be removed.', 'nocap에서 만든 Worktree만 삭제할 수 있습니다.'],
  worktree_remove_failed: ['Could not remove worktree.', 'Worktree를 삭제할 수 없습니다.'], git_unavailable: ['Git is unavailable.', 'Git을 사용할 수 없습니다.'],
  switched_session_unavailable: ['Cannot resume this chat after switching accounts. Open a new chat.', '계정 전환 후 이 채팅을 이어갈 수 없습니다. 새 채팅을 열어 주세요.'],
  session_not_linked: ['This chat is already separated from the original session.', '이미 원본 세션과 분리되어 있습니다.'],
  remote_cwd_not_allowed: ['Folder is not an allowed workspace.', '허용되지 않은 작업 폴더입니다.'], session_unavailable: ['Conversation cannot be loaded.', '이 대화를 불러올 수 없습니다.'],
  approval_scope_required: ['This device cannot answer approvals.', '이 기기에는 승인 권한이 없습니다.'], approval_expired: ['Approval expired.', '승인 요청이 만료되었습니다.'],
  approval_not_pending: ['Approval no longer pending.', '이미 처리되었거나 종료된 승인 요청입니다.'], agy_login_required: ['Sign in to Antigravity first.', 'Antigravity 로그인이 필요합니다.'],
  thread_already_open: ['Already open as a live chat.', '이미 라이브로 열려 있는 대화입니다.'], thread_not_found: ['Live chat ended.', '라이브 대화가 종료되었습니다.'],
  thread_initializing: ['Chat is starting. Try again shortly.', '대화를 준비하고 있습니다.'], turn_active: ['Wait for current reply to finish.', '현재 답변이 끝난 뒤 보내 주세요.'],
  turn_in_progress: ['Wait for current reply to finish.', '현재 답변이 끝난 뒤 다시 시도해 주세요.'], turn_mismatch: ['Active turn changed.', '진행 중인 턴이 바뀌었습니다.'],
  native_api_runner_unavailable: ['API runner unavailable. Check desktop setup.', 'API 실행기를 사용할 수 없습니다.'], missing_selector: ['Choose an API credit account.', 'API 크레딧 계정을 선택해 주세요.'],
  native_resume_unsupported_in_api_mode: ['API credit mode cannot resume this CLI session.', 'API 크레딧 모드에서는 이 CLI 세션을 재개할 수 없습니다.'],
  api_credit_mode_desktop_only: ['Open nocap on desktop to use API credits.', 'API 크레딧은 데스크톱에서 사용해 주세요.'],
  claude_api_key_resolver_unconfigured: ['Check desktop API credit setup for Claude key.', '데스크톱 API 크레딧 설정을 확인해 주세요.'],
  claude_api_key_missing: ['The selected Claude account has no API key or is disabled.', '선택한 Claude 계정에 등록된 API 키가 없거나 비활성 상태입니다.'],
  claude_api_no_keys: ['No Claude API key is available in Keychain. Add one in Benefits or API Studio first.', 'Keychain에 등록된 사용 가능한 Claude API 키가 없습니다. 혜택 모달 또는 API 스튜디오에서 먼저 등록해 주세요.'],
  claude_api_key_unreadable: ['Could not read the Claude API key from macOS Keychain. Register the key again.', 'macOS Keychain에서 Claude API 키를 읽지 못했습니다. 키를 다시 등록해 주세요.'],
  'All eligible API credit accounts are in cooldown. Retry later.': ['All eligible API credit accounts are in cooldown. Retry later.', '사용 가능한 모든 API 크레딧 계정이 대기 중입니다. 잠시 후 다시 시도해 주세요.'],
  'No eligible OpenAI Codex API credit account': ['No eligible OpenAI Codex API credit account.', '사용 가능한 OpenAI Codex API 크레딧 계정이 없습니다.'],
  'No eligible Antigravity API credit account': ['No eligible Antigravity API credit account.', '사용 가능한 Antigravity API 크레딧 계정이 없습니다.'],
  'Unable to load the selected API key from Keychain': ['Could not load the selected API key from Keychain.', 'Keychain에서 선택한 API 키를 불러오지 못했습니다.'],
  'Invalid Gemini model ID.': ['Invalid Gemini model ID.', '유효하지 않은 Gemini 모델 ID입니다.'],
  'Could not connect to upstream': ['Could not connect to the provider.', '서비스에 연결하지 못했습니다.'],
  'Upstream request failed before a response was received': ['The request failed before the provider responded.', '서비스에서 응답을 받기 전에 요청이 실패했습니다.'],
  'Upstream stream read failed': ['The connection broke while receiving the answer.', '답변을 받는 중에 연결이 끊겼습니다.'],
  'Upstream closed mid-SSE event': ['The connection closed during the response.', '응답을 받는 중에 연결이 닫혔습니다.'],
  'Upstream stream ended before completion': ['The answer ended early.', '답변이 끝까지 오지 않았습니다.'],
  'Session closed': ['The session closed.', '세션이 종료되었습니다.'],
  'Session closed while receiving upstream output': ['The session closed while receiving the answer.', '답변을 받는 중에 세션이 종료되었습니다.'],
  'Failed to settle stream usage': ['Could not record API usage.', 'API 사용량을 기록하지 못했습니다.'],
  'OpenAI response failed': ['OpenAI response failed', 'OpenAI 응답을 받지 못했습니다'],
  'Gemini stream failed': ['Gemini stream failed', 'Gemini 응답을 받는 중에 오류가 발생했습니다'],
  'OpenAI response incomplete (max_output_tokens)': ['The OpenAI answer reached the output limit.', '출력 길이 제한에 걸려 OpenAI 답변이 중간에 끊겼습니다.'],
  'OpenAI response incomplete (content_filter)': ['The OpenAI safety filter blocked the answer.', 'OpenAI 안전 필터가 답변을 막았습니다.'],
  'OpenAI response incomplete': ['The OpenAI answer ended early.', 'OpenAI 답변이 끝까지 오지 않았습니다.'],
  'Gemini blocked the prompt': ['Gemini blocked the prompt.', 'Gemini가 요청을 차단했습니다.'],
  'Gemini response incomplete (MAX_TOKENS)': ['The Gemini answer reached the output limit.', '출력 길이 제한에 걸려 Gemini 답변이 중간에 끊겼습니다.'],
  'Gemini response blocked (SAFETY)': ['The Gemini safety filter blocked the answer.', 'Gemini 안전 필터가 답변을 막았습니다.'],
  'Gemini stream ended with an unsuccessful finishReason': ['The Gemini answer ended early.', 'Gemini 답변이 끝까지 오지 않았습니다.'],
  native_format_error: ['The API request or response had an invalid format.', 'API 요청 또는 응답 형식이 올바르지 않습니다.'],
  too_many_attachments: ['You can attach up to 8 files per message.', '첨부 파일은 메시지당 최대 8개까지 추가할 수 있습니다.'],
  attachment_too_large: ['File exceeds the 50 MB limit.', '파일 크기가 50MB 제한을 초과했습니다.'],
  attachment_not_allowed: ['This file cannot be attached.', '첨부할 수 없는 파일입니다.'],
  attachment_not_found: ['Attachment expired. Attach the file again.', '첨부 파일이 만료되었습니다. 다시 첨부해 주세요.'],
  unsupported_image_type: ['Unsupported image format. Attach PNG, JPEG, GIF or WebP.', '지원하지 않는 이미지 형식입니다. PNG·JPEG·GIF·WebP를 첨부해 주세요.'],
  attachment_content_mismatch: ['File content does not match its declared type.', '파일 내용이 확장자/형식과 일치하지 않습니다.'],
  // Listed before `attachments_unsupported`: the first code contained in the message wins.
  slash_attachments_unsupported: ['Slash commands cannot include attachments.', '슬래시 명령에는 파일을 첨부할 수 없습니다.'],
  attachments_unsupported: ['This chat does not accept attachments.', '이 대화에서는 파일을 첨부할 수 없습니다.'],
  empty_attachment: ['Empty files cannot be attached.', '빈 파일은 첨부할 수 없습니다.'],
  invalid_base64: ['The file could not be read. Attach it again.', '파일을 읽을 수 없습니다. 다시 첨부해 주세요.'],
  gif_unsupported_for_gemini: ['Gemini does not support GIFs. Attach PNG/JPEG.', 'Gemini는 GIF를 지원하지 않습니다. PNG/JPEG를 첨부해 주세요.'],
  cli_missing: ['CLI is not installed.', 'CLI가 설치되어 있지 않습니다.'], permission_denied: ['Permission denied.', '권한이 없습니다.'],
  local_only: ['Available only on the host Mac.', 'Mac 본체에서만 사용할 수 있습니다.'], restart_required: ['Restart nocap to apply changes.', 'nocap을 다시 시작해 주세요.'],
  subscription_limit: subscriptionLimitMessage,
  monthly_limit: ['Monthly limit reached.', '월간 한도에 도달했습니다.'], rate_limit: ['Rate limited. Try again shortly.', '요청이 너무 많습니다. 잠시 후 다시 시도해 주세요.'],
  request_timeout: ['nocap timed out.', '응답이 지연되고 있습니다.'], rpc_timeout: ['CLI timed out.', 'CLI 응답이 지연되고 있습니다.'], write_timeout: ['CLI write timed out.', 'CLI가 메시지를 제때 받지 못했습니다.'],
  interrupted_by_restart: ['Previous turn stopped when nocap restarted.', 'nocap이 재시작되면서 이전 턴이 중단되었습니다.'],
  transport_closed: ['CLI stream closed before completing the turn.', '턴 완료 전 CLI 스트림 연결이 닫혔습니다.'],
  not_interrupted: ['Session is no longer interrupted.', '이미 복구되었거나 중단 상태가 아닙니다.'],
  side_question_failed: ['Claude could not answer the side question. Try again.', 'Claude가 사이드 질문에 답하지 못했습니다. 다시 시도해 주세요.'],
  side_requires_turn: ['Send a message first, then open a side chat.', '먼저 메시지를 보낸 뒤 사이드 채팅을 열어 주세요.'],
  worktree_dirty: ['Commit or stash the worktree changes first.', 'Worktree의 변경 사항을 먼저 커밋하거나 스태시해 주세요.'],
  base_dirty: ['Commit or stash changes where the destination branch is checked out, then retry.', '병합 대상 브랜치를 체크아웃한 폴더에서 변경 사항을 먼저 커밋하거나 스태시해 주세요.'],
  base_branch_not_checked_out: ['Check out the base branch first.', '기준 브랜치를 먼저 체크아웃해 주세요.'],
  base_branch_unknown: ['Not merged: nocap does not know which branch this work was started from. The branch is still there; merge it yourself with git.', '이 작업이 시작된 브랜치를 알 수 없어 병합하지 않았습니다. 브랜치는 그대로 있으니 Git에서 직접 병합해 주세요.'],
  invalid_base_branch: ['Select a valid destination branch and retry.', '병합 대상 브랜치를 올바르게 선택한 뒤 다시 시도해 주세요.'],
  would_overwrite_ignored: ['Not merged: it would overwrite git-ignored files in your folder. Move or rename them, then retry.', '병합하지 않았습니다. 원본 폴더의 Git 무시 파일을 덮어쓰게 됩니다. 파일을 옮기거나 이름을 바꾼 뒤 다시 시도해 주세요.'],
  merge_signing_failed: ['Not merged: the merge commit could not be signed. Check your GPG setup, or merge in a terminal.', '병합 커밋에 서명하지 못해 병합하지 않았습니다. GPG 설정을 확인하거나 터미널에서 병합해 주세요.'],
  merge_conflict: ['Merge canceled because of conflicts. Nothing was changed.', '충돌이 있어 병합을 취소했습니다. 바뀐 내용은 없습니다.'],
  merge_failed: ['Merge failed. Run git status in the destination folder before retrying.', '병합하지 못했습니다. 다시 시도하기 전에 병합 대상 폴더에서 git status를 실행해 주세요.'],
  merge_abort_failed: ['Git could not abort the merge. Run git status in the destination folder before retrying.', 'Git이 병합을 중단하지 못했습니다. 다시 시도하기 전에 병합 대상 폴더에서 git status를 실행해 주세요.'],
  worktree_busy: ['Finish or stop the running turn in this worktree first.', '이 Worktree에서 실행 중인 턴을 먼저 마치거나 중단해 주세요.'],
  worktree_protected: ['This worktree is still in use.', '아직 사용 중인 Worktree입니다.'],
  version_probe_failed: ['Could not run the CLI. Check its installation.', 'CLI를 실행할 수 없습니다. 설치 상태를 확인해 주세요.'],
  attachment_write_failed: ['Could not save the attachment. Try again.', '첨부 파일을 저장하지 못했습니다. 다시 시도해 주세요.'],
  command_queue_full: ['Too many requests at once. Try again shortly.', '요청이 몰려 있습니다. 잠시 후 다시 시도해 주세요.'],
  codex_system_error: ['Codex reported an internal error.', 'Codex 내부 오류가 발생했습니다.'],
  native_tool_round_limit: ['The reply stopped at the limit of tool steps.', '도구 사용 횟수 한도에 도달해 답변을 멈췄습니다.'],
};
const INTERRUPTED_ERRS = new Set(['interrupted_by_restart', 'transport_closed']);
const isInterruptedError = (raw?: string | null) => !!raw && INTERRUPTED_ERRS.has(raw.trim());
const nativeFormatErrors = new Set([
  'Native stream payload must be a JSON object', 'Invalid native stream request', 'OpenAI include must be an array',
  'Gemini generationConfig must be an object', 'Gemini thinkingConfig must be an object',
  'SSE event exceeds the size limit', 'Invalid UTF-8 in SSE stream', 'Invalid JSON in SSE event',
  'OpenAI stream delta is missing text', 'OpenAI completion is missing output', 'OpenAI stream event is missing its type',
  'Missing OpenAI tool arguments', 'Missing OpenAI tool call_id', 'Missing OpenAI tool name', 'Invalid JSON in OpenAI tool arguments',
  'Missing Gemini function name', 'Invalid Gemini function arguments', 'Gemini returned a malformed function call',
]);
const errCodes = Object.keys(harnessErrors).filter(k => !k.includes(' '));
export const isCodexWriterConflict = writerConflict;
const writerMessage = (ko: boolean) => L(ko, 'Another Codex window has this chat open for writing.', '다른 Codex 창이 이 대화에 연결돼 있습니다.');
export const knownErr = (raw: string, ko: boolean, hidden = false) => {
  const frame = /^(?:(OpenAI Codex|Antigravity) rejected the request \(status (\d+)\)|(OpenAI response failed|Gemini stream failed))(: [\s\S]*)?$/.exec(raw);
  if (frame) {
    if (hidden) return undefined;
    const [, provider, status, failure, reason = ''] = frame;
    const prefix = failure ? harnessErrors[failure][1] : `${provider}에서 요청을 거부했습니다(상태 코드 ${status})`;
    return L(ko, raw, prefix + reason);
  }
  if (isCodexWriterConflict(raw)) return writerMessage(ko);
  if (nativeFormatErrors.has(raw)) return hidden ? undefined : harnessErrors.native_format_error[ko ? 1 : 0];
  if (raw.includes(' ') && Object.hasOwn(harnessErrors, raw)) return hidden ? undefined : harnessErrors[raw][ko ? 1 : 0];
  // What follows a code can contain another one: a conflict in rate_limit.py is not a rate limit.
  const c = errCodes.find(k => raw.startsWith(k)) ?? errCodes.find(k => raw.includes(k));
  if (c) return harnessErrors[c][ko ? 1 : 0];
  // A bare code means nothing to the reader, but it helps in a bug report.
  return /^[a-z0-9]+(_[a-z0-9-]+)+$/.test(raw) ? L(ko, `Request failed (${raw})`, `요청을 처리하지 못했습니다 (${raw})`) : undefined;
};
const errText = (raw: string, ko: boolean) => knownErr(raw, ko) ?? raw;
const failText = (e: unknown, ko: boolean, hidden: boolean) => knownErr(errorMessage(e), ko, hidden) ?? (hidden && !(e instanceof Notice) ? L(ko, 'Request failed', '요청 실패') : errorMessage(e));
const unsupported = (e: unknown) => e instanceof HttpError && (e.status === 405 || e.status === 501 || (e.status === 404 && (e.message === 'HTTP 404' || e.message === 'endpoint not found')));
export function worktreeError(e: unknown, ko: boolean, privacy: boolean) {
  if (unsupported(e)) return L(ko, 'Needs a newer nocap backend.', '최신 nocap 백엔드가 필요합니다.');
  const raw = errorMessage(e), code = raw.split(':', 1)[0];
  const base = !privacy && /^base_branch_not_checked_out: check out (.+) first$/.exec(raw)?.[1];
  if (base) return L(ko, `Check out ${base} first.`, `먼저 ${base} 브랜치를 체크아웃해 주세요.`);
  const files = !privacy && /^(?:merge_conflict|would_overwrite_ignored): (.+); (?:merge aborted|nothing was merged)/.exec(raw)?.[1];
  const message = Object.hasOwn(harnessErrors, code) ? harnessErrors[code][ko ? 1 : 0] : failText(e, ko, privacy);
  return message + (files ? ' · ' + files : '');
}
export function mergedText({ merged_branch: from, base_branch: into, message }: { merged_branch: string; base_branch: string; message?: string }, ko: boolean) {
  if (!ko) return message || `${from} → ${into}`;
  return message?.includes('already contains') ? `${into}에 이미 병합되어 있습니다.` : `${from} → ${into} 병합을 마쳤습니다.`;
}
const toastLine = (t: string) => { const l = t.split('\n').map(p => p.trim()).filter(Boolean).join(' · '); return l.length > 320 ? l.slice(0, 319) + '…' : l; };
const fileNameFor = (t: string) => t.replace(/[^\p{L}\p{N}\-_ ]/gu, '').trim().slice(0, 48).replace(/\s+/g, '-') || 'session';
export function decodeFileUriPath(href: string): string {
  let rawPath = '';
  try {
    const u = new URL(href);
    const host = u.hostname && u.hostname.toLowerCase() !== 'localhost' ? `//${u.hostname}` : '';
    rawPath = host + u.pathname;
  } catch {
    rawPath = href.replace(/^file:(?:\/\/(?:localhost)?)?/i, '').replace(/[?#][\s\S]*$/, '');
  }
  if (/^\/[A-Za-z]:\//.test(rawPath)) rawPath = rawPath.slice(1);
  try {
    return decodeURIComponent(rawPath);
  } catch {
    return rawPath;
  }
}
const WS_ERRS = ['workspace_required', 'cwd_not_found', 'remote_cwd_not_allowed', 'not_a_git_repo', 'git_repo_has_no_commits'];

export const exportStarted = (name: string, ko: boolean) => L(ko, `Started exporting ${name}.md`, `${name}.md 내보내기를 시작했습니다.`);
function downloadMd(name: string, md: string) {
  const url = URL.createObjectURL(new Blob([md], { type: 'text/markdown;charset=utf-8' }));
  const a = Object.assign(document.createElement('a'), { href: url, download: name + '.md' });
  document.body.appendChild(a); a.click(); a.remove(); window.setTimeout(() => URL.revokeObjectURL(url), 5000);
}
export function latestReply(messages: SessionMessage[], ko: boolean) {
  const reply = messages.filter(m => m.role === 'assistant' && m.text.trim()).pop();
  if (!reply) throw new Notice(L(ko, 'No reply to copy yet.', '복사할 답변이 아직 없습니다.'));
  return reply.text;
}
export async function copyLatestReply(messages: Promise<SessionMessage[]>, ko: boolean, clipboard: Pick<Clipboard, 'writeText' | 'write'> = navigator.clipboard, Item = globalThis.ClipboardItem, checkPrivacy?: () => void) {
  return writeClipboard(messages.then(msgs => latestReply(msgs, ko)), ko, clipboard, Item, checkPrivacy);
}
async function writeClipboard(reply: Promise<string>, ko: boolean, clipboard: Pick<Clipboard, 'writeText' | 'write'> = navigator.clipboard, Item = globalThis.ClipboardItem, checkPrivacy?: () => void) {
  if (Item && clipboard?.write) {
    // WebKit needs the write during the user gesture, even if the archive is still loading.
    const data = reply.then(text => { checkPrivacy?.(); return new Blob([text], { type: 'text/plain' }); });
    try { await clipboard.write([new Item({ 'text/plain': data })]); return; }
    catch { await data; } // Preserve transcript errors if the promised data failed.
  }
  const text = await reply;
  checkPrivacy?.();
  try { await clipboard.writeText(text); } catch { throw new Notice(L(ko, 'Copy failed', '복사 실패')); }
}
const formatMd = (title: string, speaker: string, msgs: SessionMessage[], privacy: boolean, meta?: { project?: string | null; model?: string | null; updatedAt?: string }) => [
  `# ${privacy ? `${speaker} Session` : title || speaker}`, '',
  ...(meta ? [`- **Provider**: ${speaker}`, ...(meta.project ? [`- **Project**: \`${privacy ? 'workspace' : meta.project}\``] : []), ...(meta.model ? [`- **Model**: \`${meta.model}\``] : []), ...(meta.updatedAt ? [`- **Updated**: ${new Date(meta.updatedAt).toLocaleString()}`] : []), '', '---', ''] : []),
  ...msgs.flatMap(m => [m.role === 'user' ? '## User' : `## ${speaker}`, ...(meta && m.timestamp ? [`*${new Date(m.timestamp).toLocaleString()}*`] : []), '', privacy ? `[${m.role} message redacted in privacy mode]` : [m.text, ...(m.attachments ?? []).map(attachmentLine)].filter(Boolean).join('\n'), '']),
].join('\n');

const attachmentLine = (a: ChatAttachmentMeta) => `[Attached ${a.kind ?? inferAttachmentKind(a.mime, a.name ?? a.path)}: ${a.path ?? a.name ?? a.id ?? 'file'}]`;
/** Archived messages carry text only; their attachments live on the matching items. */
function withAttachments(messages: SessionMessage[], items?: ChatItem[]): SessionMessage[] {
  if (!items?.some(item => item.kind === 'message' && parseAttachments(item.metadata).length)) return messages;
  // Rich items and plain messages can have different boundaries. Match repeated text in order,
  // without scanning the entire export for every item or shifting it for every standalone file.
  const positions = new Map<string, number[]>(), out: SessionMessage[] = [];
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i], key = m.role + ':' + m.text.trim(), indices = positions.get(key);
    if (indices) indices.push(i); else positions.set(key, [i]);
  }
  let from = 0;
  for (const item of items) {
    if (item.kind !== 'message' || (item.role !== 'user' && item.role !== 'assistant')) continue;
    const attachments = parseAttachments(item.metadata), text = item.text.trim(), indices = positions.get(item.role + ':' + text);
    let at = indices?.pop();
    while (at !== undefined && at < from) at = indices?.pop();
    if (at !== undefined) {
      while (from < at) out.push(messages[from++]);
      const message = messages[from++];
      out.push(attachments.length ? { ...message, attachments } : message);
    } else if (!text && attachments.length) out.push({ role: item.role, text: '', timestamp: item.timestamp, model: null, attachments });
  }
  while (from < messages.length) out.push(messages[from++]);
  return out;
}

type SavedExport = Pick<SessionSummary, 'provider' | 'id' | 'title' | 'provider_name'> & Partial<Pick<SessionSummary, 'project' | 'model' | 'updated_at'>>;
export async function exportSavedChat(action: 'export' | 'download' | 'copy', session: SavedExport, loaded: SessionMessage[], ko: boolean, hidden: () => boolean,
  load: (provider: ProviderKind, id: string, full: boolean) => Promise<Pick<SessionDetail, 'messages' | 'items'>> = api.getSessionDetail,
  download = downloadMd, copy = writeClipboard) {
  const slash = action === 'export', copying = action === 'copy';
  const checkPrivacy = () => { if (slash && hidden()) throw new Notice(L(ko, 'Turn off privacy mode and try again.', '프라이버시 모드를 끈 뒤 다시 시도해 주세요.')); };
  checkPrivacy();
  const result = load(session.provider, session.id, true).then(d => ({ messages: withAttachments(d.messages, d.items), partial: false }),
    () => ({ messages: loaded, partial: true })).then(({ messages, partial }) => {
    checkPrivacy();
    if (!messages.length) throw new Notice(L(ko, 'Nothing to export yet.', '내보낼 대화가 아직 없습니다.'));
    const privacy = hidden(), file = fileNameFor(privacy ? session.provider : session.title), n = messages.length;
    const md = formatMd(session.title, slash ? providerStyle[session.provider].name : session.provider_name, messages, privacy,
      slash ? undefined : { project: session.project, model: session.model, updatedAt: session.updated_at });
    const toast = copying
      ? partial ? L(ko, `Only the last ${n} messages were copied.`, `마지막 ${n}개 메시지만 복사했습니다.`) : L(ko, 'Copied as Markdown.', '대화를 Markdown으로 복사했습니다.')
      : partial ? L(ko, `Only the last ${n} messages were saved.`, `마지막 ${n}개 메시지만 저장했습니다.`) : exportStarted(file, ko);
    return { md, file, toast };
  });
  if (copying) await copy(result.then(r => r.md), ko);
  const { md, file, toast } = await result;
  if (!copying) download(file, md);
  return toast;
}

export function buildProviderCredits(provider: ProviderKind, accounts: PublicAccount[], summaries: ApiCreditAccountSummary[], pins: Partial<Record<ProviderKind, string>>, ko: boolean, privacy: boolean) {
  const byId = new Map(summaries.filter(s => s.provider === provider).map(s => [s.account_id, s]));
  const eligible = accounts.flatMap(account => {
    if (!account.enabled || account.provider !== provider) return [];
    const s = byId.get(account.id), v = account.api_credit_vault;
    const allowance = s?.monthly_allowance_usd ?? account.perks?.monthly_api_credit_usd ?? 0, remaining = s?.remaining_usd ?? Math.max(0, allowance - (v?.spent_usd ?? 0));
    if (!(s?.has_key ?? v?.has_key) || (s?.exhausted ?? v?.exhausted) || s?.over_allowance || (allowance > 0 && remaining <= 0)) return [];
    const days = s?.days_until_expiry ?? -1;
    return [{ account, allowance, remaining, monthly: !!s?.resets_monthly, days: days >= 0 ? days : Infinity, verified: s?.verified_models ?? v?.verified_models ?? [] }];
  });
  const choices = eligible.map(({ account, remaining }) => ({ id: account.id, label: `API · ${maskIdentity(account.label, privacy)} · ${L(ko, `$${remaining.toLocaleString('en-US', { maximumFractionDigits: 2 })} left`, `$${remaining.toLocaleString('ko-KR', { maximumFractionDigits: 2 })} 남음`)}` }));
  const free = eligible.filter(e => e.allowance > 0), pin = free.find(({ account }) => account.id === pins[provider]);
  if (free.length) {
    const label = pin && maskIdentity(pin.account.label, privacy);
    choices.unshift({ id: 'auto', label: label ? L(ko, `API Auto · ${label} first`, `API 자동 · ${label} 우선`) : L(ko, 'API Auto (soonest expiry)', 'API 자동 (만료 임박 순)') });
  }
  // Auto lists every account's models, but the first candidate alone determines the default.
  const first = pin ?? free.sort((a, b) => Number(b.monthly) - Number(a.monthly) || a.days - b.days || b.remaining - a.remaining || a.account.id.localeCompare(b.account.id))[0];
  return { choices, eligible, first };
}

function isValidWorkspace(cwd?: string | null): boolean {
  const p = cwd?.trim(); if (!p || !(p.startsWith('/') || p.startsWith('~/'))) return false;
  const parts = p.split('/').filter(x => x && x !== '.'); if (!parts.length || parts.includes('..')) return false;
  if (parts[0] === '~' || parts[0] === 'root') return parts.length > 1;
  return !['users', 'home'].includes(parts[0].toLowerCase()) || parts.length > 2;
}
const requireApiWorkspace = (s: ProviderSettings | undefined, cwd?: string | null) => { if (usesNativeApi(s) && !isValidWorkspace(cwd)) throw Error('workspace_required'); };
const createSessionThread = (body: CreateHarnessThreadRequest & { command_id: string }) => { requireApiWorkspace(body.settings, body.cwd); return api.createHarnessThread(body); };
const capForSettings = (cap: ProviderCapabilities | undefined, s?: ProviderSettings): ProviderCapabilities | undefined =>
  !s || !usesNativeApi(s) ? cap : {
    provider: s.provider, available: true, surface: s.provider === 'codex' ? 'openai_responses_api' : 'gemini_api',
    supports_streaming: true, supports_interrupt: true, supports_approvals: true, supports_live_settings: true, supports_steer: true,
    slash_commands: [], permission_modes: [], approval_policies: [], sandbox_modes: [], models: cap?.models ?? [], observed_at: cap?.observed_at ?? '',
  };
const sideSettings = (p: ProviderSettings): ProviderSettings | undefined => (p.api_credit_account_id ? p : p.provider === 'antigravity' ? { provider: 'antigravity', model: p.model, effort: p.effort, mode: p.mode ?? 'auto' } : undefined);
export const activeLocalIds = (accounts: Pick<PublicAccount, 'provider' | 'is_active_local' | 'id'>[]) =>
  accounts.length ? JSON.stringify(providerOrder.map(p => accounts.find(a => a.provider === p && a.is_active_local)?.id)) : '';
export function sideContext(session: SideChatSession, provider: ProviderKind, child?: ProviderKind): SideChatSession {
  if ((!child || child === provider) && (!session.provider || session.provider === provider)) return session;
  return { provider, threadId: undefined, exchanges: [], notice: undefined };
}
export function sideTurnSettings(child: ProviderSettings, source: ProviderSettings): ProviderSettings | undefined {
  const account = source.api_credit_account_id ?? undefined;
  if ((child.api_credit_account_id ?? undefined) === account) return;
  const next = account ? apiCreditSettings(child, account) : { ...child };
  if (!account) delete next.api_credit_account_id;
  return { ...next, model: source.model, effort: source.effort };
}
type SidePanel = { key: string; id: string } | null;
export function sidePanelAfter(panel: SidePanel, action: React.SetStateAction<string | null> | { from: string; to: string }): SidePanel {
  if (action && typeof action === 'object') return panel?.key === action.from ? { ...panel, key: action.to } : panel;
  const key = typeof action === 'function' ? action(panel?.key ?? null) : action;
  return key === panel?.key ? panel : key ? { key, id: key } : null;
}
export function sideThreadIdsAfter(ids: ReadonlySet<string>, id: string, openedIn: 'side' | 'pane') {
  if (ids.has(id) === (openedIn === 'side')) return ids;
  const next = new Set(ids);
  if (openedIn === 'side') next.add(id); else next.delete(id);
  return next;
}
// Side chats live as long as the page: App unmounts this view while another one is open, and a running request still reports here.
export function createSideThreadStore() {
  let ids: ReadonlySet<string> = new Set(), panes: (string | null)[] = [];
  const listeners = new Set<() => void>();
  const update = (id: string, where: 'side' | 'pane') => {
    const next = sideThreadIdsAfter(ids, id, where); if (next === ids) return;
    ids = next; listeners.forEach(fn => fn());
  };
  return {
    read: () => ids,
    subscribe(fn: () => void) { listeners.add(fn); return () => { listeners.delete(fn); }; },
    setPanes(...open: (string | null)[]) { panes = open; for (const id of open) if (id) update(id, 'pane'); },
    remember(id: string) { if (!panes.includes(id)) update(id, 'side'); },
  };
}
const sideThreads = createSideThreadStore();
/** Closes a dropped temporary Codex copy, which would otherwise keep its app-server alive. One promoted to a pane stays open. */
const closeTemporarySide = (side?: SideChatSession) => {
  if (side?.temporary && side.threadId && sideThreads.read().has(side.threadId)) void api.closeHarnessThread?.(side.threadId)?.catch(() => {});
};
function createSideStore<T>(value: T) {
  const listeners = new Set<() => void>();
  return {
    read: () => value,
    subscribe(fn: () => void) { listeners.add(fn); return () => { listeners.delete(fn); }; },
    set(update: (prev: T) => T) {
      const next = update(value); if (next === value) return;
      value = next; listeners.forEach(fn => fn());
    },
  };
}
export function createSideSessionStore() {
  const store = createSideStore<Record<string, SideChatSession>>({});
  const patch = (key: string, change: (h: SideChatSession) => Partial<SideChatSession>) => store.set(p => {
    const held = p[key] ?? emptySideChat;
    return { ...p, [key]: { ...held, ...change(held) } };
  });
  return { ...store, patch };
}
const sideSessionStore = createSideSessionStore(), { set: setSideSessions, patch: patchSide } = sideSessionStore;
const sideCommandText = (provider: ProviderKind, argument: string) => `/${sideCommandFor(provider)} ${argument}`;
type ChatDrafts = ReturnType<typeof restoreDrafts> & { sideDrafts: Record<string, string> };
type SideDraftResult = { key: string; provider: ProviderKind; prompt: string; wasPrivate: boolean } | { key: string; sent: string };
export function createSideDraftMemory() {
  let sideDrafts: ChatDrafts['sideDrafts'] = {};
  let apply: ((result: SideDraftResult) => void) | undefined;
  const deferred: SideDraftResult[] = [];
  return {
    restore: (main: ReturnType<typeof restoreDrafts>): ChatDrafts => ({ ...main, sideDrafts }),
    save: (drafts: ChatDrafts['sideDrafts']) => { sideDrafts = drafts; },
    connect(fn: (result: SideDraftResult) => void) {
      apply = fn;
      for (const result of deferred.splice(0)) fn(result);
      return () => { if (apply === fn) apply = undefined; };
    },
    finish(result: SideDraftResult) {
      if (apply) apply(result);
      // A failed question outlives a reload like any draft. Memory keeps one that finds another draft in its place.
      else if ('sent' in result || !saveClosedDraft(result.key, sideCommandText(result.provider, result.prompt), result.wasPrivate)) deferred.push(result);
    },
  };
}
const sideDraftMemory = createSideDraftMemory();
const diffDrafts = createDiffDrafts();
export function applySideDraftResult(state: ChatDrafts, result: SideDraftResult, cli?: ProviderKind): ChatDrafts {
  const { key } = result;
  if ('sent' in result) return state.sideDrafts[key] === result.sent ? { ...state, sideDrafts: { ...state.sideDrafts, [key]: '' } } : state;
  return restoreSideDraft(state, key, cli ?? result.provider, result.prompt, result.wasPrivate);
}
export function restoreSideDraft(state: ChatDrafts, key: string, provider: ProviderKind, argument: string, wasPrivate: boolean): ChatDrafts {
  const privateDrafts = wasPrivate ? { ...state.privateDrafts, [key]: true } : state.privateDrafts;
  if (state.drafts[key]) {
    const held = state.sideDrafts[key];
    return { ...state, privateDrafts, sideDrafts: { ...state.sideDrafts, [key]: held ? held + '\n\n' + argument : argument } };
  }
  return { ...state, privateDrafts, drafts: { ...state.drafts, [key]: sideCommandText(provider, argument) } };
}
export function migrateSideSession(sessions: Record<string, SideChatSession>, from: string, to: string) {
  if (from === to || !sessions[from]) return sessions;
  const next = { ...sessions, [to]: sessions[from] }; delete next[from];
  return next;
}
export function createPendingSideDrafts() {
  const pending = new Set<{ key: string }>(), busy = createSideStore<ReadonlySet<string>>(new Set());
  const publish = () => busy.set(() => new Set(Array.from(pending, entry => entry.key)));
  return {
    keys: busy.read, subscribe: busy.subscribe,
    track(key: string) {
      const entry = { key, finish: () => { if (pending.delete(entry)) publish(); } };
      pending.add(entry); publish(); return entry;
    },
    migrate(from: string, to: string) {
      if (from === to || !busy.read().has(from)) return;
      for (const entry of pending) if (entry.key === from) entry.key = to;
      publish();
    },
  };
}
const pendingSideDrafts = createPendingSideDrafts();
export const appendComposerText = (draft: string, text: string, kind: 'side' | 'diff') => draft.trim() ? draft.trimEnd() + (kind === 'side' ? '\n\n' : '\n') + text : text;
export function archiveTurnRequest(summary: Pick<SessionSummary, 'provider' | 'id' | 'cwd' | 'resume_id'>, settings: ProviderSettings, prompt: string, hasAtt: boolean): CreateHarnessThreadRequest {
  const { provider, id, cwd, resume_id } = summary;
  return { provider, cwd: cwd ?? undefined, settings, initial_prompt: hasAtt ? undefined : prompt,
    ...(usesNativeApi(settings) ? { continue_from: { provider, session_id: id }, wait_for_prompt: hasAtt || undefined } : { resume_id: resume_id ?? undefined }) };
}
export function pickedCliRequest(summary: Pick<SessionSummary, 'provider' | 'id' | 'cwd'>, settings: ProviderSettings, turn: ComposedTurn): CreateHarnessThreadRequest {
  const image = !!settings.api_credit_account_id && turn.attachments?.some(a => (a.kind ?? inferAttachmentKind(a.mime, a.name ?? a.path)) === 'image');
  return { provider: settings.provider, cwd: summary.cwd ?? undefined, settings, continue_from: { provider: summary.provider, session_id: summary.id },
    ...(image ? { wait_for_prompt: true } : { initial_prompt: flattenTurn(turn).trim() }) };
}
export function branchOptions(name: 'clear' | 'new' | 'fork' | 'worktree', source: { provider: ProviderKind; id: string; liveId?: string; settings: ProviderSettings }, staged?: ProviderSettings) {
  const settings = source.liveId ? source.settings : staged?.provider === source.provider ? staged : defaultSettingsFor(source.provider);
  if (name === 'fork') return { settings, fork: true, continue_from: { provider: source.provider, session_id: source.id }, wait_for_prompt: true };
  return { settings, create_worktree: name === 'worktree' || undefined };
}
/** With an empty composer the copy waits for the first message, as a fork does: nocap writes none in the user's name. */
export function cliContinuation(text: string, draft: string): { start: Pick<CreateHarnessThreadRequest, 'initial_prompt' | 'wait_for_prompt'>; sent?: string } {
  const prompt = text.trim();
  return prompt ? { start: { initial_prompt: prompt }, sent: draft } : { start: { wait_for_prompt: true } };
}
function statusLine(s: ProviderSettings, model: string | undefined, u: TurnTokenUsage | undefined, ko: boolean) {
  const unset = L(ko, 'default', '기본값'), win = u?.model_context_window;
  const tok = u && u.total_tokens > 0 ? compactNum.format(u.total_tokens) + ' tok' + (win && win > 0 ? ` (${Math.round(100 * u.total_tokens / win)}%)` : '') : L(ko, 'no token usage yet', '토큰 사용량 없음');
  return [providerStyle[s.provider].short, L(ko, 'model ', '모델 ') + (model || unset), L(ko, 'effort ', '추론 강도 ') + (s.effort || unset), ...(s.provider === 'codex' ? [L(ko, 'speed tier ', '속도 등급 ') + (s.service_tier || unset)] : []), tok].join(' · ');
}
export function migrateDraft(drafts: Record<string, string>, from: string, to: string, sent?: string) {
  const held = drafts[from]; if (!held || from === to) return drafts;
  const next = { ...drafts }; delete next[from];
  if (held !== sent) next[to] = next[to]?.trim() ? next[to] + '\n\n' + held : held;
  return next;
}

const gitCache = new Map<string, { at: number; value: GitStatusInfo | null }>(), gitPending = new Map<string, Promise<GitStatusInfo | null>>();
function useGitStatus(cwd: string | null | undefined, refreshKey?: unknown, menuOpen = false) {
  const [loaded, setLoaded] = useState<{ cwd: string; git: GitStatusInfo | null } | null>(null), prev = useRef({ cwd, refreshKey });
  useEffect(() => {
    // A terminal commit won't change the thread. Recheck this checkout on menu open,
    // independently of the slower orphan scan across all worktrees.
    const force = menuOpen || prev.current.cwd === cwd && prev.current.refreshKey !== refreshKey;
    prev.current = { cwd, refreshKey }; if (!cwd) return;
    if (force) {
      gitCache.delete(cwd);
      if (!menuOpen) setLoaded(null);
    }
    let alive = true; const cached = gitCache.get(cwd);
    const req = !force && cached && Date.now() - cached.at < 10_000 ? Promise.resolve(cached.value)
      : (!force && gitPending.get(cwd)) || (() => {
        const p = api.getGitStatus(cwd).catch(() => null).then(v => {
          if (gitPending.get(cwd) === p) { gitCache.delete(cwd); if (v) gitCache.set(cwd, { at: Date.now(), value: v }); if (gitCache.size > 64) gitCache.delete(gitCache.keys().next().value!); gitPending.delete(cwd); }
          return v;
        });
        gitPending.set(cwd, p); return p;
      })();
    void req.then(git => { if (alive) setLoaded({ cwd, git }); });
    return () => { alive = false; };
  }, [cwd, refreshKey, menuOpen]);
  return cwd && loaded?.cwd === cwd ? loaded.git : undefined;
}

type WtMessage = (ko: boolean, privacy: boolean) => string;
type WtMenu = { list?: ManagedWorktreeInfo[] | null; busy?: boolean; msg?: WtMessage };
const GitBadge = memo(function GitBadge({ cwd, refreshKey, privacy, ko }: { cwd?: string | null; refreshKey?: unknown; privacy: boolean; ko: boolean }) {
  const [menu, setMenu] = useState<WtMenu | null>(null), box = useRef<HTMLSpanElement>(null), open = menu !== null;
  const wt = detectWorktree(cwd), git = useGitStatus(cwd, refreshKey, open && !!wt?.managed);
  useEffect(() => {
    if (!open) return;
    const away = (e: PointerEvent) => { if (!box.current?.contains(e.target as Node)) setMenu(null); };
    document.addEventListener('pointerdown', away); return () => document.removeEventListener('pointerdown', away);
  }, [open]);
  if (!git?.is_git_repo && !wt) return null;
  const iso = !!wt || !!git?.is_worktree, branch = git?.is_git_repo ? git.branch || L(ko, 'detached HEAD', '분리된 HEAD') : wt?.slug, dirty = git?.dirty_files ?? 0;
  const root = git?.repo_root ?? wt?.repoRoot, wtPath = managedWt(cwd ?? null);
  const load = (msg?: WtMessage) => root ? api.listManagedWorktrees(root).then(list => setMenu(m => m && { list, msg }), () => setMenu(m => m && { list: null, msg })) : setMenu(m => m && { list: null, msg });
  const act = (fn: () => Promise<WtMessage>) => {
    setMenu(m => m && { ...m, busy: true, msg: undefined });
    fn().then(msg => { gitCache.clear(); void load(msg); },
      e => setMenu(m => m && { ...m, busy: false, msg: (ko, privacy) => worktreeError(e, ko, privacy) }));
  };
  const orphans = menu?.list?.filter(w => w.orphan).length ?? 0, off = !!menu?.busy || menu?.list === null;
  const item = 'flex w-full cursor-pointer items-center justify-between gap-2 rounded-md px-2 py-1 text-left hover:bg-[var(--surface-hover)] disabled:cursor-default disabled:opacity-45';
  return <span ref={box} className="relative hidden min-w-0 shrink @[440px]:inline-flex" onKeyDown={e => { if (e.key === 'Escape') setMenu(null); }}>
    <button type="button" aria-haspopup="menu" aria-expanded={open} onClick={() => { if (open) setMenu(null); else { setMenu({}); void load(); } }}
      title={(iso ? L(ko, 'Isolated Git worktree', '격리된 Git Worktree') : L(ko, 'Git branch', 'Git 브랜치')) + (privacy ? '' : ' · ' + branch) + (dirty ? L(ko, ` · ${dirty} uncommitted`, ` · 미커밋 ${dirty}개`) : '')}
      className={`${chipBase} inline-flex max-w-44 cursor-pointer hover:bg-[var(--surface-hover)]`}>
      {iso ? <GitBranch size={11} aria-hidden="true" className="shrink-0 text-[var(--ok-ink)]"/> : <GitBranch size={11} aria-hidden="true" className="shrink-0"/>}
      <span className="truncate font-mono-num">{privacy ? (iso ? L(ko, 'worktree', '워크트리') : L(ko, 'branch', '브랜치')) : branch}</span>
      {dirty > 0 && <span className="shrink-0 font-mono-num text-[var(--warn-ink)]">±{dirty}</span>}
    </button>
    {menu && <div role="menu" className="absolute left-0 top-full z-30 mt-1 w-60 rounded-[8px] border border-[var(--border-strong)] bg-[var(--surface)] p-1 text-[11px] text-[var(--ink)] shadow-lg">
      {wtPath && <button type="button" role="menuitem" disabled={off || dirty > 0} className={item} title={dirty > 0 ? L(ko, 'Commit changes first', '먼저 변경 사항을 커밋하세요') : undefined}
        onClick={() => act(async () => { const r = await api.mergeWorktree(wtPath); return (ko, privacy) => privacy ? L(ko, 'Merged into base branch.', '기준 브랜치에 병합했습니다.') : mergedText(r, ko); })}>
        {L(ko, 'Merge worktree into base', 'Worktree를 기준 브랜치에 병합')}<GitFork size={12} aria-hidden="true" className="shrink-0 rotate-180"/>
      </button>}
      <button type="button" role="menuitem" disabled={off || !root || (menu.list !== undefined && orphans === 0)} className={item}
        onClick={() => act(async () => { const r = await api.pruneOrphanWorktrees(root!); return ko => L(ko, `Pruned ${r.removed.length} orphan worktree(s).`, `고아 Worktree ${r.removed.length}개를 정리했습니다.`); })}>
        {L(ko, 'Prune orphan worktrees', '고아 Worktree 정리')}<span className="font-mono-num text-[var(--ink-muted)]">{menu.list === undefined ? '…' : orphans}</span>
      </button>
      {(menu.list === null || menu.msg) && <p role="status" className="px-2 pt-1 text-[10.5px] text-[var(--ink-secondary)]">{menu.msg?.(ko, privacy) ?? L(ko, 'Worktree tools need a newer nocap backend.', 'Worktree 도구는 최신 nocap 백엔드가 필요합니다.')}</p>}
    </div>}
  </span>;
});

export function turnDiff(snap?: Pick<StudioSnapshot, 'items' | 'latest_diff'> & { thread?: Pick<HarnessThreadSummary, 'provider'> } | null, provider = snap?.thread?.provider ?? 'codex') {
  if (!snap) return ''; if (snap.latest_diff) return snap.latest_diff;
  let tid: string | undefined; const parts: string[] = [];
  for (let i = snap.items.length - 1; i >= 0; i--) {
    const it = snap.items[i];
    if ((it.kind !== 'file_change' && it.kind !== 'diff' && it.kind !== 'tool_call') || (tid !== undefined && it.turn_id !== tid)) continue;
    if (!countsAsChange(it, provider)) continue;
    const d = reviewDiff(it); if (!d) continue;
    if (tid === undefined) tid = it.turn_id;
    parts.push(d);
  }
  return parts.length > 1 ? parts.reverse().join('\n') : parts[0] ?? '';
}

async function openNativeWithToast({ provider, prompt, appOverride, resumeId, cwd, ko, privacyRef, onToast }: {
  provider: ProviderKind; prompt?: string; appOverride?: string; resumeId?: string | null; cwd?: string | null; ko: boolean; privacyRef: React.RefObject<boolean>; onToast: (m: string) => void;
}) {
  const res = await api.openNativeApp({ provider, prompt: prompt?.trim() || undefined, app_override: appOverride, resume_id: !appOverride ? resumeId ?? undefined : undefined, cwd: !appOverride ? cwd ?? undefined : undefined, auto_paste: false, auto_send: false });
  const hidden = privacyRef.current;
  if (!res.deep_linked && res.paste_hint) {
    onToast(!hidden ? res.paste_hint : res.copied_prompt ? L(ko, 'Select the conversation in the app and paste the copied prompt.', '앱에서 대화를 선택하고 복사한 프롬프트를 붙여넣으세요.') : L(ko, 'App opened. Select the conversation in the app.', '앱을 열었습니다. 앱에서 대화를 선택하세요.'));
    return !!res.copied_prompt;
  }
  const app = hidden ? providerStyle[provider].short : res.app_opened;
  onToast(provider === 'antigravity' && res.copied_prompt ? L(ko, 'Prompt copied. Select the conversation in Antigravity and paste.', '프롬프트를 복사했습니다. 앱에서 대화를 선택하고 붙여넣으세요.')
    : res.deep_linked ? L(ko, `Opened exact thread in ${app}.`, `${app}의 해당 대화로 바로 이동했습니다.`)
    : provider === 'antigravity' ? L(ko, 'Focused Antigravity app (no external thread deep link yet).', 'Antigravity 앱을 열었습니다. (외부 대화 딥링크 미지원 — 앱에서 대화를 선택해 주세요)')
    : L(ko, `Opened ${app}`, `${app} 앱을 열었습니다.`));
  return !!res.copied_prompt;
}

// The local thread ID may belong to a previous CLI. Open only the native
// Codex session associated with this pane, never an ID parsed from an error.
function useWriterNotice(workspace: Workspace, chrome: PaneChrome, nativeId: string | null | undefined, cwd: string | null | undefined,
  draft: string, active: boolean, lastError?: string | null) {
  const { ko, privacy, privacyRef, onToast } = workspace;
  const [refused, setRefused] = useState<string | null>(null);
  const [dismissed, setDismissed] = useState<string | null>(null);
  const [opening, setOpening] = useState(false);
  const [forking, setForking] = useState(false);
  const fork = async () => {
    if (forking || privacyRef.current) return;
    setForking(true);
    try { await chrome.runCommand('fork-writer'); }
    catch (e) { onToast(failText(e, ko, privacyRef.current)); }
    finally { setForking(false); }
  };
  const persisted = isCodexWriterConflict(lastError) ? lastError ?? null : null;
  useEffect(() => { setRefused(null); setDismissed(null); }, [nativeId, active]);
  const report = (e: unknown) => {
    if (!nativeId || active || workspace.presentationMode || !isCodexWriterConflict(errorMessage(e))) return false;
    setDismissed(null);
    setRefused(nativeId);
    return true;
  };
  const clear = () => { setRefused(null); setDismissed(persisted); };
  const show = nativeId && !active && !workspace.presentationMode && (refused === nativeId || (persisted && persisted !== dismissed));
  const copy = !privacy && !!draft.trim();
  const open = async () => {
    if (!nativeId || opening || privacyRef.current) return;
    setOpening(true);
    try {
      await openNativeWithToast({ provider: 'codex', resumeId: nativeId, cwd, prompt: copy ? draft : undefined, ko, privacyRef, onToast });
    } catch { onToast(L(ko, 'Could not open Codex.', 'Codex를 열지 못했습니다.')); }
    finally { setOpening(false); }
  };
  const notice = show && <div role="alert" className={`mx-auto flex w-full flex-wrap items-center gap-2 ${warnBox}`}>
    <span className="min-w-36 flex-1 leading-relaxed">{writerMessage(ko)}</span>
    {!privacy && <button type="button" disabled={opening || forking} onClick={() => void fork()}
      className="te-key inline-flex min-h-8 cursor-pointer items-center gap-1 rounded-md px-2 text-xs font-semibold disabled:opacity-50">
      <GitFork size={14} aria-hidden="true"/>{forking ? L(ko, 'Forking…', '분기 중…') : L(ko, 'Continue in a fork', '분기해서 계속하기')}
    </button>}
    {!privacy && <button type="button" disabled={opening || forking} onClick={() => void open()}
      className="te-key inline-flex min-h-8 cursor-pointer items-center gap-1 rounded-md px-2 text-xs font-semibold disabled:opacity-50">
      <ArrowUpRight size={14} aria-hidden="true"/>{copy ? L(ko, 'Copy text and open Codex', '텍스트 복사 후 Codex에서 열기') : L(ko, 'Open in Codex', 'Codex에서 열기')}
    </button>}
    <ToolBtn label={L(ko, 'Dismiss', '닫기')} onClick={clear}><X size={14}/></ToolBtn>
  </div>;
  return { report, clear, notice };
}

const ToolBtn = ({ label, title, onClick, disabled, pressed, className = paneTool, children }: { label: string; title?: string; onClick: () => void; disabled?: boolean; pressed?: boolean; className?: string; children: React.ReactNode }) =>
  <button type="button" onClick={onClick} disabled={disabled} aria-pressed={pressed} title={title ?? label} aria-label={label} className={className}>{children}</button>;

interface PaneChrome {
  pane: PaneId; split: boolean; focused: boolean; onFocus: () => void; onToggleSplit: () => void; onClose?: () => void;
  diffOpen: boolean; onToggleDiff: () => void; sideOpen: boolean; toggleSide: () => void;
  runCommand: (name: LocalCommand, argument?: string, loaded?: SessionMessage[]) => Promise<void>; privateDraft: boolean;
  sidebarOpen: boolean; onOpenSidebar: () => void; onRevealSession: () => void; onNewChat: () => void; wide: boolean; toggleWide: () => void;
  find: FindState; openFind: () => void; closeFind: () => void;
}

const quotaError = (message?: string | null) => !!message && /rate[ _-]?limit|quota|hit your limit|(?:usage|session|subscription|monthly|weekly|credit|plan)[ _-]?limit|429\b|too many requests|한도|사용량 제한/i.test(message);

// A rejected turn/start has no transcript entry and may leave the previous turn’s switch marker in place.
const rejectedSends = new Map<string, { scope: string; marked: boolean }>();

function useSendLimit(paneKey: string, settings?: ProviderSettings, thread?: HarnessThreadSummary, marked = false) {
  const [, redraw] = useState(0);
  const key = thread ? 'live:' + thread.thread_id : paneKey;
  const scope = JSON.stringify([settings?.provider, settings?.api_credit_account_id, thread?.active_turn_id, thread?.last_completed_seq]);
  const rejection = rejectedSends.get(key);
  useEffect(() => {
    if (settings && rejection && rejection.scope !== scope && rejectedSends.get(key) === rejection) rejectedSends.delete(key);
  }, [key, settings, rejection, scope]);
  const limited = rejection?.scope === scope;
  const switched = marked && !settings?.api_credit_account_id && !(limited && rejection.marked);
  return [limited, (value: boolean) => {
    if (!rejectedSends.delete(key) && !value) return;
    if (value) rejectedSends.set(key, { scope, marked });
    if (rejectedSends.size > 128) rejectedSends.delete(rejectedSends.keys().next().value!);
    redraw(n => n + 1);
  }, switched] as const;
}

function latestQuotaError(items: ChatItem[]) {
  for (let i = items.length - 1; i >= 0; i--) {
    const it = items[i];
    if (it.kind === 'message' || cliSwitch(it)) return false;
    if (it.kind === 'error') return quotaError(it.title) || quotaError(it.text);
  }
  return false;
}

function SwitchedNotice({ ko }: { ko: boolean }) {
  return <div role="status" className={warnBox + ' mt-2'}>
    {L(ko, 'Account switched. Your next message uses the new account.', '계정을 바꿨습니다. 다음 메시지부터 새 계정을 씁니다.')}
  </div>;
}

function RelayButton({ onClick, ko }: { onClick: () => void; ko: boolean }) {
  return <button type="button" onClick={onClick} title={L(ko, 'Review a handoff to another provider', '다른 제공자로 인계 검토')}
    className="te-key inline-flex h-7 shrink-0 cursor-pointer items-center gap-1 rounded-[6px] px-2 text-[11px] font-semibold">
    <ArrowLeftRight size={13} className="text-[var(--signal)]"/>Relay
  </button>;
}

function SwarmHeaderButton({ swarm, onClick, ko }: { swarm: SwarmSnapshot; onClick: () => void; ko: boolean }) {
  const total = swarm.members.length;
  const working = swarm.members.filter(m => !m.killed && m.state.trim().toLowerCase() === 'working').length;
  const badge = working > 0 ? `${working}/${total}` : String(total);
  const title = working > 0
    ? L(ko, `Open Swarm UI (${working}/${total} working)`, `스웜 보드 열기 (${total}명 중 ${working}명 작업 중)`)
    : L(ko, `Open Swarm UI (${total} members)`, `스웜 보드 열기 (팀원 ${total}명)`);
  return <button type="button" onClick={onClick} title={title} aria-label={title}
    className="te-key inline-flex h-7 shrink-0 cursor-pointer items-center gap-1.5 rounded-[6px] px-2 text-[11px] font-semibold">
    {working > 0 ? <StatusDot status="working" decorative/> : <Bot size={13} className="text-[var(--provider-antigravity)]"/>}
    <span>{L(ko, 'Swarm', '스웜')}</span>
    {total > 0 && <span className="rounded-[4px] bg-[var(--surface-subtle)] px-1 font-mono-num text-[10px] text-[var(--ink-secondary)]">{badge}</span>}
  </button>;
}

function RelayNotice({ onClick, ko, others = [], onSwitch, disabled, stops }: { onClick: () => void; ko: boolean; others?: ProviderKind[]; onSwitch?: (next: ProviderKind) => void; disabled?: boolean; stops?: boolean }) {
  return <div className={warnBox + ' mt-2 flex flex-wrap items-center justify-between gap-2'}>
    {L(ko, 'Usage limit reached. You can also continue with another service.', '사용 한도에 도달했습니다. 다른 서비스로도 대화를 이어갈 수 있습니다.')}
    <span className="flex flex-wrap items-center gap-1.5">
      {onSwitch && others.map(id => <button key={id} type="button" disabled={disabled} onClick={() => onSwitch(id)} className="te-key inline-flex h-7 shrink-0 cursor-pointer items-center gap-1 rounded-[6px] px-2 text-[11px] font-semibold disabled:cursor-default disabled:opacity-45">
        <ProviderMark provider={id} size={13}/>{stops ? L(ko, `Stop and continue with ${providerStyle[id].short}`, `중단하고 ${providerStyle[id].short}로 계속`) : L(ko, `Continue with ${providerStyle[id].short}`, `${providerStyle[id].short}로 계속`)}
      </button>)}
      <RelayButton onClick={onClick} ko={ko}/>
    </span>
  </div>;
}

function PaneHeader({ chrome, ko, privacy, provider, presentationMode, onRelay, swarm, onOpenSwarm, title, cwd, project, gitKey, status, diff, children, nativeApi, onError }: {
  presentationMode?: boolean; onRelay?: () => void; swarm?: SwarmSnapshot | null; onOpenSwarm?: () => void; chrome: PaneChrome; ko: boolean; privacy: boolean; provider?: ProviderKind; title: string; cwd?: string | null; project?: string | null; gitKey?: unknown; status?: React.ReactNode; nativeApi?: boolean; diff?: string; children?: React.ReactNode; onError?: (e: unknown) => void;
}) {
  const folder = project?.trim() || baseName(cwd), sideLbl = provider ? sideTitle(provider, ko) : '';
  const locate = L(ko, 'Show in session list', '세션 목록에서 찾기');
  const titleClass = 'min-w-0 truncate text-[13px] font-semibold tracking-[-0.01em] ' +
    (chrome.split && !chrome.focused ? 'text-[var(--ink-secondary)]' : 'text-[var(--ink)]');
  return <header className="@container relative z-20 flex h-11 shrink-0 items-center gap-2 border-b border-dashed border-[var(--chat-header-border)] bg-[var(--chat-header-bg)] pl-3 pr-1.5">
    {chrome.split && chrome.focused && <span aria-hidden="true" className="pointer-events-none absolute inset-x-0 top-0 h-[2px] bg-[var(--signal)]"/>}
    {chrome.pane === 'a' && !chrome.sidebarOpen && <SidebarReopen ko={ko} onOpen={chrome.onOpenSidebar} onNewChat={chrome.onNewChat}/>}
    <h2 className={titleClass}>
      {provider ? <button type="button" onClick={chrome.onRevealSession}
        aria-label={`${locate} · ${title}`} title={[locate, title, !privacy && cwd].filter(Boolean).join('\n')}
        className="flex h-8 max-w-full cursor-pointer items-center gap-2 rounded-[5px] px-1 text-left transition-colors hover:bg-[var(--surface-hover)] focus-visible:outline-offset-[-2px]">
        <ProviderMark provider={provider} size={16} className="shrink-0 text-[var(--ink)]"/>
        <span className="min-w-0 truncate">{title}</span>
        {folder && <span className={`${metaChip} max-w-40 @[360px]:inline-flex`}><Folder size={11} aria-hidden="true" className="shrink-0"/><span className="truncate">{privacy ? L(ko, 'workspace', '워크스페이스') : folder}</span></span>}
      </button> : title}
    </h2>
    {!presentationMode && <GitBadge cwd={cwd} refreshKey={gitKey} privacy={privacy} ko={ko}/>}
    {status}
    <div className="ml-auto flex shrink-0 items-center gap-0.5 pl-1">
      {swarm?.available && onOpenSwarm && <SwarmHeaderButton swarm={swarm} onClick={onOpenSwarm} ko={ko}/>}
      {onRelay && <RelayButton onClick={onRelay} ko={ko}/>}
      {diff !== undefined && !privacy && <ToolBtn label={L(ko, 'Turn diff', '턴 변경 사항 (Diff)')} pressed={chrome.diffOpen} onClick={chrome.onToggleDiff}><span aria-hidden="true" className="font-mono-num text-[13px] leading-none">±</span><span className="hidden @[540px]:inline">{L(ko, 'Diff', '변경 사항')}</span><span className="hidden @[540px]:inline-flex"><DiffStat diff={diff}/></span></ToolBtn>}
      <ToolBtn label={chrome.split ? L(ko, 'Close split view', '2분할 닫기') : L(ko, 'Split into two panes', '2분할로 보기')} pressed={chrome.split} onClick={chrome.onToggleSplit}><Columns2 size={14} aria-hidden="true"/><span className="hidden @[540px]:inline">{L(ko, 'Split', '2분할')}</span></ToolBtn>
      {provider && !presentationMode && <ControlsPopover header ko={ko}>
        {children}
        {!nativeApi && <>
          <ToolBtn label={sideLbl} title={sideLbl + ' · ⌘⇧B'} pressed={chrome.sideOpen} onClick={chrome.toggleSide}><MessageSquareDashed size={14}/></ToolBtn>
          <ToolBtn label={L(ko, 'Fork', '분기')} onClick={() => void chrome.runCommand('fork').catch(onError)}><GitFork size={14}/></ToolBtn>
        </>}
      </ControlsPopover>}
      {chrome.onClose && <ToolBtn label={chrome.split ? L(ko, 'Close this pane', '이 창 닫기') : L(ko, 'Close chat', '대화 닫기')} onClick={chrome.onClose}><X size={14} aria-hidden="true"/></ToolBtn>}
    </div>
  </header>;
}

const TranscriptTools = ({ chrome, ko }: { chrome: PaneChrome; ko: boolean }) => <>
  <ToolBtn label={L(ko, 'Find in conversation (⌘F)', '대화에서 찾기 (⌘F)')} onClick={chrome.openFind}><Search size={14}/></ToolBtn>
  {!chrome.split && <ToolBtn label={chrome.wide ? L(ko, 'Normal width', '기본 너비로 보기') : L(ko, 'Wide view', '넓게 보기')} pressed={chrome.wide} onClick={chrome.toggleWide}>{chrome.wide ? <Minimize2 size={14}/> : <Maximize2 size={14}/>}</ToolBtn>}
</>;

function usePaneScroll(live: boolean) {
  const viewport = useRef<HTMLDivElement>(null), follow = useRef(true), lastTop = useRef(0), [behind, setBehind] = useState(false), [far, setFar] = useState(false);
  const upFrames = useRef(0), frame = useRef(0), gliding = useRef(false);
  const onScroll = useCallback(() => {
    const el = viewport.current; if (!el?.clientHeight) return; // hidden behind the other pane: its place stays as it was
    const d = el.scrollHeight - el.clientHeight - el.scrollTop;
    follow.current = followsLatest(follow.current, live, d, el.scrollTop, lastTop.current, upFrames.current > 0); lastTop.current = el.scrollTop;
    if (d <= 3) gliding.current = false;
    setBehind(!follow.current && d > LATEST_THRESHOLD); setFar(isFarFromTop(el));
  }, [live]);
  const jumpBottom = useCallback((glide = true) => {
    const el = viewport.current; if (!el) return;
    const smooth = glide && !live; // WebKit ends a glide at the place that was the end when it began, above the lines that came since
    if (glide) upFrames.current = 0;
    if (smooth) el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' }); else { el.scrollTop = el.scrollHeight; lastTop.current = el.scrollTop; }
    gliding.current = smooth; follow.current = true; setBehind(false);
  }, [live]);
  const settle = useCallback(() => {
    const following = follow.current;
    if (!following || upFrames.current > 0) onScroll();
    if (!live && !following) follow.current = false; // in a saved chat a row that was opened or found stays where it is
    if (follow.current && !(upFrames.current > 0)) jumpBottom(false); // now it would end a Page Up before its first step
  }, [live, onScroll, jumpBottom]);
  // The reader goes up: what moves within the next frames is theirs. Frames and not time, because on a busy Mac the move can come long after its wheel event or key.
  const goingUp = useCallback((frames = 45) => {
    const tick = () => { frame.current = --upFrames.current > 0 ? requestAnimationFrame(tick) : 0; if (!frame.current && live && follow.current && !gliding.current) settle(); };
    gliding.current = false; upFrames.current = frames; frame.current ||= requestAnimationFrame(tick);
  }, [live, settle]);
  const input = useMemo(() => ({
    onWheel: (e: React.WheelEvent) => { if (e.deltaY < 0) goingUp(); else if (e.deltaY > 0) upFrames.current = 0; },
    onTouchMove: () => goingUp(),
    onPointerDown: (e: React.PointerEvent) => { if (e.target === e.currentTarget) goingUp(Infinity); }, // the scroll bar, until it is let go
    onPointerMove: (e: React.PointerEvent) => { if (!e.buttons === (upFrames.current === Infinity)) goingUp(); }, // selecting text, or the bar was let go outside
  }), [goingUp]);
  useEffect(() => {
    // With nothing focused these keys scroll the pane that was clicked last.
    const onKey = (e: KeyboardEvent) => { if (scrollsUp(e, e.target instanceof Element && !!e.target.closest('input, textarea, select, [contenteditable]'))) goingUp(); };
    const release = () => { if (upFrames.current === Infinity) goingUp(); };
    const ends = ['pointerup', 'pointercancel', 'blur'];
    for (const name of ends) window.addEventListener(name, release, name !== 'blur');
    window.addEventListener('keydown', onKey, true);
    return () => {
      for (const name of ends) window.removeEventListener(name, release, name !== 'blur');
      window.removeEventListener('keydown', onKey, true); cancelAnimationFrame(frame.current); frame.current = 0;
    };
  }, [goingUp]);
  const jumpTop = useCallback(() => { follow.current = false; viewport.current?.scrollTo({ top: 0, behavior: 'smooth' }); }, []);
  const unfollow = useCallback(() => { follow.current = false; }, []);
  return { viewport, follow, gliding, behind, far, input, onScroll, settle, jumpBottom, jumpTop, unfollow };
}

const PaneViewport = ({ scroll, chrome, ko, directed, className = '', children }: {
  scroll: ReturnType<typeof usePaneScroll>; chrome: PaneChrome; ko: boolean; className?: string; children: React.ReactNode;
  /** The agent's direction stands below. When there is little room it takes it from here, or a long message being written would push it away. */
  directed?: boolean;
}) => {
  const [searching, setSearching] = useState(false), expanded = useRef(false), content = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => { if (!chrome.find.open) { expanded.current = false; setSearching(false); } }, [chrome.find.open]);
  const { follow, viewport, settle } = scroll;
  // The end stays in view when an image arrives, or the composer below grows and leaves the pane less room.
  useLayoutEffect(() => {
    const el = viewport.current, body = content.current; if (!el || !body) return;
    const obs = new ResizeObserver(settle);
    obs.observe(body); obs.observe(el); return () => obs.disconnect();
  }, [viewport, settle]);
  // The first row that ends below `from` of the view stays where it is. The middle for "Show earlier": at the top there can be a prior conversation, which ends above the new rows.
  const keep = useCallback((update: () => void, from = 0.5) => {
    const el = viewport.current;
    if (!el) { update(); return; }
    const gap = el.scrollHeight - el.clientHeight - el.scrollTop;
    // Unclipping a long message below the reader changes the bottom gap too.
    let anchor: HTMLElement | undefined, anchorTop = 0;
    if (!follow.current) {
      const { top, height } = el.getBoundingClientRect(), line = top + height * from;
      for (const row of el.querySelectorAll<HTMLElement>('article, section')) {
        const rect = row.getBoundingClientRect();
        if (rect.bottom > line) { anchor = row; anchorTop = rect.top; break; }
      }
    }
    flushSync(update);
    if (anchor?.isConnected) el.scrollTop += anchor.getBoundingClientRect().top - anchorTop;
    else el.scrollTop = el.scrollHeight - el.clientHeight - gap;
  }, [follow, viewport]);
  const place = useMemo(() => ({ following: () => follow.current, keep }), [follow, keep]);
  const onExpand = (next: boolean) => {
    if (next === expanded.current) return;
    expanded.current = next;
    if (next) keep(() => setSearching(true), 0); else setSearching(false);
  };
  return <div className={'relative flex-1 ' + (directed ? 'min-h-[96px]' : 'min-h-[180px]')}>
    <ReadingPlaceContext.Provider value={place}><ConversationSearchContext.Provider value={chrome.find.open && searching}>
      <div ref={scroll.viewport} {...scroll.input} onScroll={scroll.onScroll} onClickCapture={e => { if (e.target instanceof Element && e.target.closest('button[aria-expanded]:not([aria-haspopup]), summary')) scroll.unfollow(); /* what was opened stays where it is */ }} className="h-full overflow-y-auto px-5 sm:px-8 md:px-10"><div ref={content} className={`mx-auto ${className} ${readingWidth(chrome.wide)}`}>{children}</div></div>
    </ConversationSearchContext.Provider></ReadingPlaceContext.Provider>
    {scroll.behind && <button type="button" onClick={() => scroll.jumpBottom(true)} className="te-key absolute bottom-3 left-1/2 z-10 inline-flex -translate-x-1/2 cursor-pointer items-center gap-1 rounded-[6px] px-3 py-1.5 text-xs font-medium"><ArrowDown size={13}/>{L(ko, 'Latest messages', '최신 메시지')}</button>}
    {scroll.far && <ScrollTopButton ko={ko} onClick={scroll.jumpTop}/>}
    {chrome.find.open && <ConversationSearch scope={scroll.viewport} focusNonce={chrome.find.nonce} onClose={chrome.closeFind} onExpand={onExpand} onReveal={scroll.unfollow} ko={ko}/>}
  </div>;
};

/** What an account has left: `head` is the window that limits it now, `all` is every known window. */
export function quotaOf(a: PublicAccount, ko: boolean, nowMs: number, threshold?: number, model?: string) {
  const windows = a.windows.map(w => isWindowResetElapsed(w, nowMs) && (w.remaining_percent ?? 0) < 99
    ? { ...w, remaining_percent: null } : w);
  const { five, week, pool } = accountQuota({ ...a, windows }, undefined, undefined, threshold, model), wk = L(ko, 'Wk', '주간');
  const useWeek = five.pct == null || (week.pct != null && week.pct < five.pct), m = useWeek ? week : five;
  return {
    head: m.pct == null ? '' : `${pool ? pool + ' · ' : ''}${useWeek ? wk : '5h'} ${pctText(m.pct)}`,
    all: [...(pool ? [pool] : []), ...(five.pct == null ? [] : [`5h ${pctText(five.pct)}`]), ...(week.pct == null ? [] : [`${wk} ${pctText(week.pct)}`])].join(' · '),
    reset: m.pct == null || m.reset == null ? undefined : new Date(m.reset).toISOString(),
  };
}

const ProviderPills = ({ provider, accounts, privacy, ko, onActivate, rate, threshold, model }: { threshold?: number; model?: string; provider: ProviderKind; accounts: PublicAccount[]; privacy: boolean; ko: boolean; onActivate: (a: PublicAccount) => void; rate?: LiveRateLimit }) => (
  <span className="flex flex-wrap items-center gap-1.5 empty:hidden">
    <AccountSwitchPill threshold={threshold} model={model} provider={provider} accounts={accounts} privacy={privacy} ko={ko} onActivate={onActivate}/>
    {rate && <span title={rate.resets_at} className={headerPill + ' max-w-full ' + providerStyle[provider].pill}>{L(ko, 'Rate limit', '사용 제한')} · {[rate.status, rate.window_label, rate.utilization == null ? null : L(ko, `${Math.round(Math.min(1, rate.utilization) * 100)}% used`, `${Math.round(Math.min(1, rate.utilization) * 100)}% 사용`)].filter(v => v != null && v !== '').join(' · ')}</span>}
  </span>
);

function mergeWatchedSession(row: SessionSummary, watched: RemoteSessionTranscript | null): SessionSummary {
  if (!watched || row.provider !== watched.provider || row.id !== watched.id || (row.revision ?? 0) > (watched.revision ?? 0)) return row;
  const status = (watched.status === 'active' && watched.turn_completed ? 'recent' : watched.status) as SessionSummary['status'];
  const updated = watched.updated_at ?? row.updated_at, activity = watched.live_activity ?? null;
  const completed = !!watched.turn_completed;
  if (row.status === status && row.updated_at === updated && (row.live_activity ?? null) === activity &&
      row.turn_completed === completed && row.revision === watched.revision) return row;
  return { ...row, revision: watched.revision, status, updated_at: updated, live_activity: activity, turn_completed: completed };
}

function hasCurrentPlan(items: ChatItem[], activeTurnId?: string) {
  let turn = activeTurnId;
  for (let i = items.length - 1; !turn && i >= 0; i--) turn = items[i].turn_id;
  return items.some(item => item.turn_id === turn && item.kind === 'plan' && item.plan_steps?.length);
}

interface QueueApi {
  add: (key: string, turn: ComposedTurn, plan: boolean) => void;
  sendNow: (id: number) => void;
  /** Keeps a draft masked in privacy mode, like the queued message it came from. */
  maskDraft: (key: string) => void;
}
interface Workspace {
  work: WorkspaceWork;
  poolThreshold?: number;
  presentationMode: boolean;
  agentLabels: Map<string, string>;
  onOpenRelay: SessionsViewProps['onOpenRelay'];
  onOpenSwarm: (sessionId: string) => void;
  voice: ReturnType<typeof useVoice>; ko: boolean; privacy: boolean; onToast: (m: string) => void;
  accounts: PublicAccount[]; capabilities: ProviderCapabilities[]; connected: boolean;
  onActivateCodex: (a: PublicAccount) => void; onActivateClaude: (a: PublicAccount) => void; onActivateAntigravity: (a: PublicAccount) => void;
  refreshStream: () => Promise<void>; rememberThread: (t: HarnessThreadSummary) => void; observedModels: string[];
  creditControlsFor: (s: ProviderSettings) => CreditControls; setArchiveLinks: React.Dispatch<React.SetStateAction<Record<string, HistoryBoundary & { threadId: string }>>>;
  archivedSettingsByKey: Record<string, ProviderSettings>; setArchivedSettingsByKey: React.Dispatch<React.SetStateAction<Record<string, ProviderSettings>>>;
  migrateKey: (from: string, to: string, sent?: string) => void; queue: QueueApi; setDraftFor: (k: string, u: React.SetStateAction<string>, isPrivate?: boolean) => void;
  rememberPrior: (id: string, m: SessionMessage[]) => void; privacyRef: React.RefObject<boolean>; command: ReturnType<typeof useCommandId>; reloadSessions: () => void;
  watchedTranscript: RemoteSessionTranscript | null;
  watchEnded: boolean;
}
const activateFor = (w: Workspace, p: ProviderKind) => ({ codex: w.onActivateCodex, claude: w.onActivateClaude, antigravity: w.onActivateAntigravity })[p];
const CLOSED_FIND: FindState = { open: false, nonce: 0, pane: 'a', key: null };

interface PaneOps {
  revealSession: (pane: PaneId) => void;
  toggleSide: (k: string) => void; runLocal: (p: PaneId, k: string, n: LocalCommand, a?: string, loaded?: SessionMessage[]) => Promise<void>; openNewChat: (p?: ProviderKind, c?: string | null) => void;
  setPrimaryKey: React.Dispatch<React.SetStateAction<string | null>>; setSecondaryKey: React.Dispatch<React.SetStateAction<string | null>>; setSplitOpen: React.Dispatch<React.SetStateAction<boolean>>;
  setFocusedPane: React.Dispatch<React.SetStateAction<PaneId>>; setSideKey: React.Dispatch<React.SetStateAction<string | null>>; setDiffOpen: React.Dispatch<React.SetStateAction<boolean>>; setSidebarOpen: React.Dispatch<React.SetStateAction<boolean>>;
}
function usePaneChrome(
  pane: PaneId, key: string | null, splitOpen: boolean, focus: PaneId, find: FindState, sideKey: string | null, diffOpen: boolean,
  privateDrafts: Record<string, boolean>, sidebarOpen: boolean, wide: boolean, toggleWide: () => void, closeFind: () => void,
  openFind: (p: PaneId) => void, panes: React.RefObject<{ primaryKey: string | null; secondaryKey: string | null; splitOpen: boolean; focus: PaneId }>, opsRef: React.RefObject<PaneOps>,
): PaneChrome {
  const focused = focus === pane, hasClose = pane === 'b' || splitOpen || !!key;
  const paneFind = find.pane === pane ? find : CLOSED_FIND, isSide = !!key && sideKey === key && focused, isDiff = diffOpen && focused, isPriv = !!key && !!privateDrafts[key];
  return useMemo(() => ({
    pane, split: splitOpen, focused, sideOpen: isSide, diffOpen: isDiff, privateDraft: isPriv, sidebarOpen, wide, toggleWide, find: paneFind, closeFind,
    onFocus: () => { if (panes.current.splitOpen) opsRef.current.setFocusedPane(pane); },
    onToggleSplit: () => { const n = panes.current; if (n.splitOpen) pushClosedPane(n.secondaryKey, 'b'); opsRef.current.setFocusedPane(n.splitOpen || n.secondaryKey ? 'a' : 'b'); opsRef.current.setSplitOpen(!n.splitOpen); },
    onClose: hasClose ? () => { const n = panes.current; pushClosedPane(pane === 'a' ? n.primaryKey : n.secondaryKey, pane); if (pane === 'b' || n.splitOpen) { if (pane === 'a') opsRef.current.setPrimaryKey(n.secondaryKey); opsRef.current.setSecondaryKey(null); opsRef.current.setSplitOpen(false); opsRef.current.setFocusedPane('a'); } else opsRef.current.setPrimaryKey(null); } : undefined,
    toggleSide: () => { const k = pane === 'a' ? panes.current.primaryKey : panes.current.secondaryKey; if (k) { opsRef.current.setFocusedPane(pane); opsRef.current.toggleSide(k); } },
    runCommand: async (n, arg, loaded) => { const k = pane === 'a' ? panes.current.primaryKey : panes.current.secondaryKey; if (k) await opsRef.current.runLocal(pane, k, n, arg, loaded); },
    onToggleDiff: () => { const n = panes.current; opsRef.current.setSideKey(null); opsRef.current.setDiffOpen(v => !(v && n.focus === pane)); if (n.splitOpen) opsRef.current.setFocusedPane(pane); },
    onRevealSession: () => opsRef.current.revealSession(pane),
    onOpenSidebar: () => opsRef.current.setSidebarOpen(true), onNewChat: () => opsRef.current.openNewChat(), openFind: () => openFind(pane),
  }), [pane, splitOpen, focused, hasClose, isSide, isDiff, isPriv, sidebarOpen, wide, toggleWide, paneFind, closeFind, openFind, panes, opsRef]);
}

export default function SessionsView({
  lang, privacy: privacyMask, privacyRef, poolThreshold, onAccountSwitch, accounts, recommendations, presentationMode, onOpenRelay, onActivateCodex, onActivateClaude, onActivateAntigravity,
  onOpenPairing, onToast, navigation, onNavigated, apiCreditSummaries = [], apiCreditPins = {},
  pendingApiSessionLaunch, onApiSessionLaunchConsumed,
}: SessionsViewProps) {
  const privacy = privacyMask || presentationMode;
  const ko = lang === 'ko';
  const [sessions, setSessions] = useState<SessionSummary[]>([]), [loading, setLoading] = useState(true), [refreshing, setRefreshing] = useState(false);
  const [sidebarOpen, setSidebarOpen] = useStoredFlag('nocap-sessions-sidebar', true);
  const rootRef = useRef<HTMLDivElement | null>(null), resize = useSidebarResize(rootRef);
  const [showAgents, setShowAgents] = useStoredFlag('nocap-sessions-show-agents', false);
  const [wide, setWide] = useStoredFlag('nocap-sessions-wide', false), toggleWide = useCallback(() => setWide(v => !v), [setWide]);
  const [query, setQuery] = useState(''), deferredQuery = useDeferredValue(query);
  const restoreKey = (raw: string | null) => (raw && raw !== 'live:' ? raw : null);
  const [primaryKey, setPrimaryKey] = useStoredState('nocap-sessions-selected', restoreKey, k => k ?? '');
  const [secondaryKey, setSecondaryKey] = useStoredState('nocap-sessions-split-key', restoreKey, k => k ?? '');
  const restored = useRef({ a: primaryKey, b: secondaryKey });
  const [splitOpen, setSplitOpen] = useStoredFlag('nocap-sessions-split-open', false), [focusedPane, setFocusedPane] = useState<PaneId>('a');
  const [diffOpen, setDiffOpen] = useStoredFlag('nocap-sessions-diff-open', false);
  const paneBKey = secondaryKey === primaryKey ? null : secondaryKey, focus: PaneId = splitOpen ? focusedPane : 'a', focusKey = focus === 'a' ? primaryKey : paneBKey;
  const [sidePanel, setSideKey] = useReducer(sidePanelAfter, null), sideKey = sidePanel?.key ?? null;
  const panes = useRef({ primaryKey, secondaryKey: paneBKey, splitOpen, focus, sidePanel });
  useLayoutEffect(() => { panes.current = { primaryKey, secondaryKey: paneBKey, splitOpen, focus, sidePanel }; });
  const [find, setFind] = useState<FindState>(CLOSED_FIND);
  const openFind = useCallback((p: PaneId) => setFind(f => ({ open: true, nonce: f.nonce + 1, pane: p, key: p === 'a' ? panes.current.primaryKey : panes.current.secondaryKey })), []);
  const closeFind = useCallback(() => setFind(f => (f.open ? { ...f, open: false } : f)), []);
  useLayoutEffect(() => { if (privacy) { setQuery(''); closeFind(); } }, [privacy, closeFind]);
  const liveA = liveIdOf(primaryKey), liveB = splitOpen ? liveIdOf(paneBKey) : null;
  const sideSessions = useSyncExternalStore(sideSessionStore.subscribe, sideSessionStore.read);
  const sideThreadIds = useSyncExternalStore(sideThreads.subscribe, sideThreads.read);
  const sideBusy = useSyncExternalStore(pendingSideDrafts.subscribe, pendingSideDrafts.keys);
  const pendingBranches = useRef(new Set<string>()), command = useCommandId();
  const sideVisible = !presentationMode && !!sideKey && sideKey === focusKey, sideSession = sideVisible ? sideSessions[sideKey] : undefined, sideChatThreadId = sideSession?.threadId;
  const extraThreads = useMemo(() => [...new Set([liveB, sideChatThreadId].filter((id): id is string => !!id && id !== liveA))], [liveA, liveB, sideChatThreadId]);
  const didInitialSelectRef = useRef(false);
  const [pinnedSearchSessions, setPinnedSearchSessions] = useState<Record<string, SessionSummary>>({});
  const [listView, setListView] = useSessionListView();
  const [sidebarFilter, setSidebarFilter] = useStoredState<'all' | ProviderKind>('nocap-sessions-workspace-filter', r => (r === 'antigravity' || r === 'claude' || r === 'codex' ? r : 'all'), String);
  const [scope, setScope] = useStoredState('nocap-sessions-search-scope', readSearchScope, String);
  const [searchNonce, setSearchNonce] = useState(0);
  const normalizedQuery = (query && deferredQuery).normalize('NFC').trim();
  const isDeepQuery = (scope !== 'all' && normalizedQuery.length > 0) || normalizedQuery.length >= 2 || (normalizedQuery.length === 1 && /[\uAC00-\uD7A3\u4E00-\u9FFF\u3040-\u30FF]/.test(normalizedQuery));
  const deepScopeKey = `${scope}\0${normalizedQuery}\0${showAgents ? '1' : '0'}\0${sidebarFilter}\0${searchNonce}`;
  const [deepSearch, setDeepSearch] = useState<{ scopeKey: string; hits: Awaited<ReturnType<typeof api.searchSessions>>['hits']; error: string | null }>({ scopeKey: '', hits: [], error: null });
  useEffect(() => {
    if (presentationMode || privacy || !isDeepQuery) {
      setDeepSearch(prev => (prev.scopeKey || prev.hits.length || prev.error ? { scopeKey: '', hits: [], error: null } : prev));
      return;
    }
    setDeepSearch(prev => ({ scopeKey: deepScopeKey, hits: prev.scopeKey === deepScopeKey ? prev.hits : [], error: null }));
    let cancelled = false;
    const timer = window.setTimeout(() => {
      void api.searchSessions(normalizedQuery, showAgents, 40, sidebarFilter, scope)
        .then(res => { if (!cancelled) setDeepSearch({ scopeKey: deepScopeKey, hits: res.hits, error: null }); })
        .catch(() => { if (!cancelled) setDeepSearch({ scopeKey: deepScopeKey, hits: [], error: 'search_failed' }); });
    }, 220);
    return () => { cancelled = true; window.clearTimeout(timer); };
  }, [normalizedQuery, isDeepQuery, deepScopeKey, presentationMode, privacy, showAgents, sidebarFilter, scope]);
  const activeDeepHits = useMemo(() => (deepSearch.scopeKey === deepScopeKey && !privacy && !presentationMode ? deepSearch.hits : []), [deepSearch, deepScopeKey, privacy, presentationMode]);
  const deepSearchFailed = deepSearch.scopeKey === deepScopeKey && !!deepSearch.error && !privacy && !presentationMode;
  const extraSearchSessions = useMemo<SessionSummary[]>(() => {
    if (!activeDeepHits.length) return [];
    const seen = new Set(sessions.map(sessionKey));
    const out: SessionSummary[] = [];
    for (const h of activeDeepHits) {
      const s = h.session;
      if (!s) continue;
      const k = `${s.provider}:${s.id}`;
      if (seen.has(k)) continue;
      seen.add(k);
      out.push({
        id: s.id, resume_id: s.resume_id, provider: s.provider,
        provider_name: s.provider === 'codex' ? 'OpenAI Codex' : s.provider === 'claude' ? 'Claude' : 'Antigravity',
        title: s.title, project: s.project ?? null, cwd: s.cwd ?? null,
        last_user_message: null, last_assistant_message: s.preview ?? null,
        updated_at: s.updated_at ?? new Date(0).toISOString(),
        status: s.status === 'active' || s.status === 'recent' ? s.status : 'idle',
        message_count: s.message_count ?? 0, revision: s.revision ?? 0, model: s.model ?? null,
        native_app: s.provider === 'codex' ? 'Codex' : s.provider === 'claude' ? 'Claude' : 'Antigravity',
        is_background_worker: false, turn_completed: Boolean(s.turn_completed),
        cli_resumable: s.cli_resumable !== false, live_activity: s.live_activity ?? null,
      });
    }
    return out;
  }, [sessions, activeDeepHits]);
  const knownSessions = useMemo(() => {
    const pinnedList = Object.values(pinnedSearchSessions);
    if (!pinnedList.length && !extraSearchSessions.length) return sessions;
    const seen = new Set(sessions.map(sessionKey));
    const extras: SessionSummary[] = [];
    for (const s of [...extraSearchSessions, ...pinnedList]) {
      const k = sessionKey(s);
      if (seen.has(k)) continue;
      seen.add(k);
      extras.push(s);
    }
    return extras.length ? [...sessions, ...extras] : sessions;
  }, [sessions, extraSearchSessions, pinnedSearchSessions]);
  const sessionByKey = useMemo(() => new Map(knownSessions.map(s => [sessionKey(s), s])), [knownSessions]);
  const sessionByNative = useMemo(() => { const m = new Map<string, SessionSummary>(); for (const s of knownSessions) { if (s.resume_id) m.set(`${s.provider}:${s.resume_id}`, s); m.set(`${s.provider}:${s.id}`, s); } return m; }, [knownSessions]);
  const [{ drafts: draftsByKey, privateDrafts, sideDrafts }, setChatDrafts] = useState(() => sideDraftMemory.restore(restoreDrafts())), queuedTurnsByKey = useQueuedTurns();
  useLayoutEffect(() => { sideDraftMemory.save(sideDrafts); }, [sideDrafts]);
  usePersistedDrafts(draftsByKey, privateDrafts, queuedTurnsByKey, presentationMode);
  /** Moves everything unsent for a chat when its key changes. */
  const migrateKey = useCallback((from: string, to: string, sent?: string) => {
    if (from === to) return;
    pendingSideDrafts.migrate(from, to);
    setSideKey({ from, to }); setSideSessions(p => migrateSideSession(p, from, to));
    setChatDrafts(p => ({ drafts: migrateDraft(p.drafts, from, to, sent), sideDrafts: migrateDraft(p.sideDrafts, from, to),
      privateDrafts: p.privateDrafts[from] ? { ...p.privateDrafts, [to]: true } : p.privateDrafts }));
    diffDrafts.migrate(from, to); migrateQueue(from, to); composerAttachments.migrate(from, to);
    command.migrate(from, to); command.migrate('side:' + from, 'side:' + to); command.migrate('fork:' + from, 'fork:' + to);
  }, [command]);
  /** For a chat that can no longer run its queue: the prompts go back to the composer. */
  const queueToDraft = useCallback((key: string) => {
    const text = takeQueueText(key); if (!text) return;
    setChatDrafts(p => ({ ...p, drafts: { ...p.drafts, [key]: p.drafts[key]?.trim() ? text + '\n\n' + p.drafts[key] : text }, privateDrafts: { ...p.privateDrafts, [key]: true } }));
  }, []);
  const clearMissingThread = useCallback((id: string) => {
    const saved = readThreadArchives()[id], kept = movedChatKey(saved, sessions) ?? saved;
    if (kept) migrateKey('live:' + id, kept);
    queueToDraft(kept ?? 'live:' + id);
    setSideSessions(prev => { const stale = Object.keys(prev).filter(k => prev[k].threadId === id); if (!stale.length) return prev; const n = { ...prev }; for (const k of stale) n[k] = { ...prev[k], threadId: undefined }; return n; });
    const fallback = kept && (!didInitialSelectRef.current || sessionByKey.has(kept)) ? kept : null;
    const fallBack = (k: string | null) => (k === 'live:' + id ? fallback : k);
    setPrimaryKey(fallBack); setSecondaryKey(fallBack);
  }, [sessions, sessionByKey, setPrimaryKey, setSecondaryKey, migrateKey, queueToDraft]);
  const splitHost = useRef<HTMLDivElement>(null), [bothVisible, setBothVisible] = useState(false);
  useLayoutEffect(() => { const el = splitHost.current; if (!el) return; const upd = () => setBothVisible(el.getBoundingClientRect().width >= 640); upd(); const obs = new ResizeObserver(upd); obs.observe(el); return () => obs.disconnect(); }, []);
  const [archiveLinks, setArchiveLinks] = useState<Record<string, HistoryBoundary & { threadId: string }>>({});
  const boundaryByThreadId = useMemo(() => new Map(Object.values(archiveLinks).map(l => [l.threadId, l] as [string, HistoryBoundary])), [archiveLinks]);
  const visibleA = focus === 'a' || bothVisible ? primaryKey : null, visibleB = splitOpen && (focus === 'b' || bothVisible) ? paneBKey : null;
  const isVisible = useCallback((t: HarnessThreadSummary) => t.thread_id === sideChatThreadId || [visibleA, visibleB].some(k => {
    if (!k) return false; if (liveIdOf(k) === t.thread_id) return true;
    const a = sessionByKey.get(k); return !!a && isThreadOf(t, a, archiveLinks[k]?.threadId);
  }), [visibleA, visibleB, sessionByKey, archiveLinks, sideChatThreadId]);
  const watchedArchive = useMemo(() => {
    const k = focusKey && !liveIdOf(focusKey) ? focusKey : primaryKey && !liveIdOf(primaryKey) ? primaryKey : null;
    const s = k ? sessionByKey.get(k) : undefined;
    return s ? { provider: s.provider, sessionId: s.id } : null;
  }, [focusKey, primaryKey, sessionByKey]);
  const stream = useHarnessStream(liveA, extraThreads, clearMissingThread, isVisible, watchedArchive, activeLocalIds(accounts), onAccountSwitch);
  const watchedRef = useRef(stream.watchedTranscript);
  useLayoutEffect(() => {
    const watched = stream.watchedTranscript;
    watchedRef.current = watched;
    if (!watched) return;
    setSessions(prev => {
      const index = prev.findIndex(s => s.provider === watched.provider && s.id === watched.id);
      if (index < 0) return prev;
      const merged = mergeWatchedSession(prev[index], watched);
      if (merged === prev[index]) return prev;
      const next = prev.slice();
      next[index] = merged;
      return next;
    });
  }, [stream.watchedTranscript]);
  const threadById = useMemo(() => new Map(stream.threads.map(t => [t.thread_id, t])), [stream.threads]);
  const cookRanking = useMemo(() => sessionCookOrder(recommendations, stream.cookOrder), [stream.cookOrder, recommendations]);
  const top = cookRanking[0], topAccount = accounts.find(a => a.id === top?.account_id);
  // Newer servers can send "unlimited" before the shared mode union is updated.
  const topMode: string | undefined = top?.session_5h_mode ?? topAccount?.session_5h_mode;
  const showWeekly = topMode === 'weekly_only' || topMode === 'unlimited' || top?.session_remaining == null, rem = showWeekly ? top?.weekly_remaining : top?.session_remaining, pct = rem == null ? '—' : Math.round(rem) + '%';
  const topRemaining = showWeekly ? L(ko, `${pct} weekly`, `주간 ${pct}`) : `5h ${pct}`, quotaHint = topMode === 'unlimited' ? topRemaining + L(ko, ' (no 5h limit)', ' (5h 제한 없음)') : topRemaining;
  const needle = presentationMode ? '' : fold(normalizedQuery), searching = needle.length > 0;
  const [archivedSettingsByKey, setArchivedSettingsByKey] = useState<Record<string, ProviderSettings>>({}), [priorMessagesByThreadId, setPriorMessagesByThreadId] = useState<Record<string, SessionMessage[]>>({});
  const setDraftFor = useDraftUpdater(useCallback((k: string, u: React.SetStateAction<string>, isPrivate?: boolean) => {
    const mask = isPrivate || !privacyRef.current;
    setChatDrafts(p => {
      const cur = p.drafts[k] ?? '', next = typeof u === 'function' ? u(cur) : u; if (next === cur) return p;
      const drafts = { ...p.drafts }; delete drafts[k]; if (next) drafts[k] = next; // most recently edited last: the saved copy keeps the newest
      return { ...p, drafts, ...(next && mask && !p.privateDrafts[k] && { privateDrafts: { ...p.privateDrafts, [k]: true } }) };
    });
  }, [privacyRef]));
  const voice = useVoice({ ko, onError: onToast, onLiveDraft: d => { if (focusKey) setDraftFor(focusKey, d); } });
  const { commitForImmediateSend } = voice;
  useLayoutEffect(() => () => { commitForImmediateSend(); }, [focusKey, privacy, commitForImmediateSend]);
  useEffect(() => { setChatDrafts(p => { const s = Object.keys(p.privateDrafts).filter(k => !p.drafts[k]); if (!s.length) return p; const n = { ...p.privateDrafts }; for (const k of s) delete n[k]; return { ...p, privateDrafts: n }; }); }, [draftsByKey]);
  const rememberPrior = useCallback((id: string, msgs: SessionMessage[]) => { setPriorMessagesByThreadId(p => (p[id]?.length ? p : Object.fromEntries([...Object.entries(p).filter(([k]) => k !== id).slice(-29), [id, msgs]]))); }, []);
  const creditData = useMemo(() => Object.fromEntries(providerOrder.map(p => [p, buildProviderCredits(p, accounts, apiCreditSummaries, apiCreditPins, ko, privacy)])) as Record<ProviderKind, ReturnType<typeof buildProviderCredits>>, [accounts, apiCreditSummaries, apiCreditPins, ko, privacy]);
  const creditControlsFor = useCallback((s: ProviderSettings): CreditControls => {
    const { choices, eligible, first } = creditData[s.provider], modelsFor = (sel?: string) => [...new Set(eligible.filter(({ account, allowance }) => (sel === 'auto' ? allowance > 0 : account.id === sel)).flatMap(e => e.verified))];
    const selected = eligible.find(e => e.account.id === s.api_credit_account_id) ?? first;
    return { apiCreditChoices: choices, apiModelChoices: modelsFor(s.api_credit_account_id), apiModelsForAccount: modelsFor, apiDefaultModels: selected?.verified };
  }, [creditData]);
  useEffect(() => {
    const onReopen = () => { if (!document.querySelector('dialog[open], [role="dialog"][aria-modal="true"]')) shortcuts.current.reopen(); };
    window.addEventListener('nocap:reopen-closed-session', onReopen); // native macOS menu bar
    return () => window.removeEventListener('nocap:reopen-closed-session', onReopen);
  }, []);
  const [newChatSeed, setNewChatSeed] = useState<NewChatSeed | null>(null), lastNewSettings = useRef<ProviderSettings>(defaultSettingsFor('codex'));
  const launchDrafts = useRef(new Map<string, LaunchDraft>());
  const cookProvider = useMemo(() => cookRanking.find(r => stream.capabilities.find(c => c.provider === r.provider)?.available !== false)?.provider, [cookRanking, stream.capabilities]);
  const searchInputRef = useRef<HTMLInputElement | null>(null), shortcuts = useRef({ newChat: (_nav?: Extract<SessionsNavigation, { kind: 'new' }>) => {}, find: () => {}, toggleSide: () => {}, reopen: () => {}, canFind: false, canReopen: false });
  const searchEscape = useSearchEscape(query, () => setQuery(''));
  const focusSearch = useCallback(() => { setSidebarOpen(true); setTimeout(() => { searchInputRef.current?.focus(); searchInputRef.current?.select(); }, 20); }, [setSidebarOpen]);
  useEffect(() => {
    // ⌘K (command palette) and ⌘, belong to App.
    const onKeyDown = (e: KeyboardEvent) => {
      const key = shortcutOf(e), on = shortcuts.current;
      if (!key || e.defaultPrevented || document.querySelector('dialog[open], [role="dialog"][aria-modal="true"]')) return;
      const run = key === 'shift+f' ? focusSearch
        : key === '\\' ? () => setSidebarOpen(v => !v)
          : key === 'shift+o' || key === 'n' ? on.newChat
            : key === 'shift+t' && on.canReopen ? on.reopen
              : key === 'shift+b' && on.canFind ? on.toggleSide
                : key === 'f' && on.canFind ? on.find : null;
      if (!run) return;
      e.preventDefault(); if (!e.repeat) run();
    };
    window.addEventListener('keydown', onKeyDown); return () => window.removeEventListener('keydown', onKeyDown);
  }, [setSidebarOpen, focusSearch]);
  const findKey = find.pane === 'a' ? primaryKey : splitOpen ? paneBKey : null;
  useLayoutEffect(() => { if (find.open && (find.key !== findKey || presentationMode)) closeFind(); }, [find, findKey, closeFind, presentationMode]);
  const sessionsRequest = useRef<{ showAgents: boolean } | null>(null);
  const archives = useRef({ sessionByKey, draftsByKey, sideDrafts, archivedSettingsByKey });
  useLayoutEffect(() => { archives.current = { sessionByKey, draftsByKey, sideDrafts, archivedSettingsByKey }; }, [sessionByKey, draftsByKey, sideDrafts, archivedSettingsByKey]);
  const loadSessions = useCallback(async (showSpinner = false) => {
    if (showSpinner) setRefreshing(true);
    if (sessionsRequest.current?.showAgents === showAgents) return;
    const req = { showAgents }; sessionsRequest.current = req;
    try {
      const limit = 120, all = await api.getSessions(limit, showAgents); if (req !== sessionsRequest.current) return;
      const list = (showAgents ? all : all.filter(s => !s.is_background_worker)).map(s => mergeWatchedSession(s, watchedRef.current));
      setSessions(list);
      const keys = new Set([panes.current.primaryKey, panes.current.secondaryKey]);
      const prev = archives.current;
      // Falling out of the recent list must not unmount a pane. Keep older search results
      // only while a pane (including Reopen Closed Chat) can still refer to them.
      const keep = [...keys, ...readClosed().map(c => c.key)], saved = readThreadArchives();
      const recent = new Set(list.map(sessionKey));
      setPinnedSearchSessions(pins => {
        const next: Record<string, SessionSummary> = {};
        for (const pane of keep) {
          const id = liveIdOf(pane), key = id ? saved[id] : pane;
          if (!key || recent.has(key) || movedChatKey(key, list)) continue;
          const s = pins[key] ?? (all.length >= limit && prev.sessionByKey.get(key));
          if (s && (showAgents || !s.is_background_worker)) next[key] = s;
        }
        return Object.keys(next).length || Object.keys(pins).length ? next : pins;
      });
      // Check closed chats only when a Codex file appears, including the first load.
      if (list.some(s => s.provider === 'codex' && !prev.sessionByKey.has(sessionKey(s)))) {
        for (const state of [prev.draftsByKey, prev.sideDrafts, prev.archivedSettingsByKey, sideSessionStore.read(), readQueues()]) {
          for (const key of Object.keys(state)) if (key.startsWith('codex:')) keys.add(key);
        }
        for (const key of composerAttachments.keys()) if (key.startsWith('codex:')) keys.add(key);
        for (const key of diffDrafts.keys()) if (key.startsWith('codex:')) keys.add(key);
      }
      for (const key of keys) {
        const next = movedChatKey(key, list);
        if (!key || !next) continue;
        migrateKey(key, next);
        setArchivedSettingsByKey(prev => {
          if (!prev[key]) return prev;
          const moved = { ...prev, [next]: prev[next] ?? prev[key] }; delete moved[key]; return moved;
        });
        const replace = (k: string | null) => k === key ? next : k;
        setPrimaryKey(replace); setSecondaryKey(replace);
      }
      if (!didInitialSelectRef.current) {
        didInitialSelectRef.current = true;
        setPrimaryKey(p => (liveIdOf(p) || (p && list.some(s => sessionKey(s) === p)) ? p : (() => { const r = list.find(s => s.status === 'active') ?? list[0]; return r ? sessionKey(r) : null; })()));
        setSecondaryKey(p => (!p || liveIdOf(p) || list.some(s => sessionKey(s) === p) ? p : null));
      }
    } catch (e) { console.error(failText(e, ko, privacyRef.current)); }
    finally { if (req === sessionsRequest.current) { sessionsRequest.current = null; setLoading(false); setRefreshing(false); } }
  }, [showAgents, ko, privacyRef, setPrimaryKey, setSecondaryKey, migrateKey]);
  useEffect(() => {
    void loadSessions(false);
    const id = setInterval(() => { if (!document.hidden) void loadSessions(false); }, 5000), onFocus = () => void loadSessions(false);
    window.addEventListener('focus', onFocus); return () => { clearInterval(id); sessionsRequest.current = null; window.removeEventListener('focus', onFocus); };
  }, [loadSessions]);
  useEffect(() => {
    if (!stream.indexLoaded || !didInitialSelectRef.current) return;
    for (const pane of ['a', 'b'] as const) {
      const key = restored.current[pane]; restored.current[pane] = null; const id = liveIdOf(key); if (!id || threadById.has(id)) continue;
      clearMissingThread(id);
    }
  }, [stream.indexLoaded, threadById, clearMissingThread]);
  const linkedThreads = useMemo(() => {
    const byNat = new Map<string, HarnessThreadSummary>(), map = new Map<string, HarnessThreadSummary>();
    for (const t of stream.threads) {
      if (!t.detached_from_native) byNat.set(`${t.provider}:${t.thread_id}`, t);
      if (t.native_resume_id) byNat.set(`${t.provider}:${t.native_resume_id}`, t);
      for (const c of t.cli_sessions ?? []) if (isActiveCliLink(c)) byNat.set(`${c.provider}:${c.native_resume_id}`, t);
    }
    for (const s of knownSessions) {
      const k = sessionKey(s), lid = archiveLinks[k]?.threadId;
      const t = (lid && threadById.get(lid)) ?? (s.resume_id ? byNat.get(`${s.provider}:${s.resume_id}`) : undefined) ?? byNat.get(`${s.provider}:${s.id}`);
      if (t && isThreadOf(t, s, lid)) map.set(k, t);
    }
    return map;
  }, [knownSessions, archiveLinks, stream.threads, threadById]);
  // Include both panes when wide, only the front pane when narrow, and the visible side chat.
  const viewed = new Set<string>();
  const addViewed = (key: string | null | undefined) => {
    if (!key || presentationMode || newChatSeed) return;
    viewed.add(key);
    const liveId = liveIdOf(key), thread = liveId ? threadById.get(liveId) : linkedThreads.get(key);
    const archive = sessionByKey.get(key);
    if (archive?.resume_id) viewed.add(archive.provider + ':' + archive.resume_id);
    if (thread) {
      viewed.add('live:' + thread.thread_id);
      if (thread.native_resume_id) viewed.add(thread.provider + ':' + thread.native_resume_id);
    }
  };
  addViewed(visibleA); addViewed(visibleB);
  if (sideChatThreadId) addViewed('live:' + sideChatThreadId);
  const viewedKeys = JSON.stringify([...viewed]);
  useLayoutEffect(() => { publishVisibleSessions(JSON.parse(viewedKeys)); }, [viewedKeys]);
  useLayoutEffect(() => () => publishVisibleSessions([]), []);
  useEffect(() => {
    if (!stream.indexLoaded) return;
    setArchiveLinks(prev => {
      let changed = false;
      const next: typeof prev = {};
      for (const [k, link] of Object.entries(prev)) {
        const t = threadById.get(link.threadId), s = sessionByKey.get(k);
        if (t && s && !isThreadOf(t, s, link.threadId)) { changed = true; continue; }
        next[k] = link;
      }
      return changed ? next : prev;
    });
  }, [stream.indexLoaded, threadById, sessionByKey]);
  const openA = liveA ?? (primaryKey && linkedThreads.get(primaryKey)?.thread_id) ?? null;
  const openB = splitOpen ? liveB ?? (paneBKey && linkedThreads.get(paneBKey)?.thread_id) ?? null : null;
  useLayoutEffect(() => { sideThreads.setPanes(openA, openB); return () => sideThreads.setPanes(); }, [openA, openB]);
  const observedModels = useMemo(() => Array.from(new Set(sessions.flatMap(s => { const m = s.provider === 'antigravity' && defaultSettingsFor('antigravity', s.model).model; return m ? [m] : []; }))), [sessions]);
  const tA = liveA ? stream.snapshotsById[liveA]?.thread : undefined, tB = liveB ? stream.snapshotsById[liveB]?.thread : undefined;
  useEffect(() => {
    for (const [lid, prov, nid] of [
      [liveA, tA?.provider, tA?.native_resume_id],
      [liveB, tB?.provider, tB?.native_resume_id],
    ] as [string | null, ProviderKind | undefined, string | undefined][]) {
      if (!lid || !prov || !nid) continue; const a = sessionByNative.get(`${prov}:${nid}`); if (!a) continue;
      const k = sessionKey(a); rememberThreadArchive(lid, k); setArchiveLinks(p => (p[k]?.threadId === lid ? p : { ...p, [k]: { threadId: lid } }));
    }
  }, [liveA, tA?.provider, tA?.native_resume_id, liveB, tB?.provider, tB?.native_resume_id, sessionByNative]);
  const linksRef = useRef(linkedThreads); useLayoutEffect(() => { linksRef.current = linkedThreads; }, [linkedThreads]);
  const place = useCallback((pane: PaneId, key: string, archiveKey?: string, focusPane = true) => {
    const now = panes.current, target = pane === 'a' ? now.primaryKey : now.secondaryKey, other = pane === 'a' ? now.secondaryKey : now.primaryKey;
    const canon = (k: string | null) => (k === archiveKey ? key : (k && linksRef.current.get(k) ? 'live:' + linksRef.current.get(k)!.thread_id : k));
    if (liveIdOf(key)) for (const a of [archiveKey, target, other]) if (a && a !== key && canon(a) === key) migrateKey(a, key);
    if (pane === 'b' && !target && canon(other) === canon(key)) { setPrimaryKey(key); setSecondaryKey(null); setSplitOpen(true); setFocusedPane('b'); return; }
    if (canon(other) === canon(key)) (pane === 'a' ? setSecondaryKey : setPrimaryKey)(canon(target) === canon(key) ? null : target);
    (pane === 'a' ? setPrimaryKey : setSecondaryKey)(key); if (pane === 'b') setSplitOpen(true); if (focusPane) setFocusedPane(pane);
  }, [setPrimaryKey, setSecondaryKey, setSplitOpen, migrateKey]);
  const reopenAfterLoad = useRef(false);
  function reopenClosedSession() {
    if (presentationMode) return;
    // Which closed chats still exist is only known once the list has loaded; asking earlier would drop them all.
    if (loading || !didInitialSelectRef.current) { reopenAfterLoad.current = true; return; }
    const now = panes.current, canon = (k: string) => { const t = linkedThreads.get(k); return t ? 'live:' + t.thread_id : k; };
    const open = new Set([now.primaryKey, now.splitOpen ? now.secondaryKey : null].flatMap(k => (k ? [canon(k)] : [])));
    const hit = popClosedPane(({ key: closed, pane }) => {
      const lid = liveIdOf(closed), key = lid && stream.indexLoaded && !threadById.has(lid) ? readThreadArchives()[lid] : closed;
      if (!key || (!liveIdOf(key) && !sessionByKey.has(key)) || open.has(canon(key))) return null;
      return { pane, key: canon(key), archiveKey: canon(key) === key ? undefined : key };
    });
    if (!hit) { onToast(L(ko, 'No recently closed chats.', '최근에 닫은 대화가 없습니다.')); return; }
    place(!now.primaryKey ? 'a' : hit.pane === 'b' && !now.splitOpen ? 'b' : now.focus, hit.key, hit.archiveKey);
  }
  useEffect(() => {
    if (!reopenAfterLoad.current || loading || !didInitialSelectRef.current) return;
    reopenAfterLoad.current = false; shortcuts.current.reopen();
  }, [loading, sessions]);
  useLayoutEffect(() => {
    if (!primaryKey || !secondaryKey) return;
    if (primaryKey === secondaryKey) { setSecondaryKey(null); return; }
    const a = liveIdOf(primaryKey) || linkedThreads.get(primaryKey)?.thread_id, b = liveIdOf(secondaryKey) || linkedThreads.get(secondaryKey)?.thread_id;
    if (a && a === b) place(focus, 'live:' + a);
  }, [primaryKey, secondaryKey, linkedThreads, place, focus, setSecondaryKey]);
  const deepByThread = useMemo(() => new Map(activeDeepHits.filter(h => h.thread_id).map(h => [h.thread_id!, h])), [activeDeepHits]);
  const deepBySession = useMemo(() => new Map(activeDeepHits.filter(h => h.session_id).map(h => [`${h.provider}:${h.session_id}`, h])), [activeDeepHits]);
  const deepRank = useMemo(() => {
    const m = new Map<string, number>();
    activeDeepHits.forEach((h, idx) => {
      if (h.thread_id && !m.has('live:' + h.thread_id)) m.set('live:' + h.thread_id, idx);
      if (h.session_id && !m.has(`${h.provider}:${h.session_id}`)) m.set(`${h.provider}:${h.session_id}`, idx);
    });
    return m;
  }, [activeDeepHits]);
  const compactNeedle = useMemo(() => needle.replace(/\s+/g, ''), [needle]);
  const matchesLocal = useCallback((fields: (string | null | undefined)[]) => {
    if (!needle) return true;
    const folded = fields.filter((x): x is string => !!x).map(fold);
    if (folded.some(f => f.includes(needle))) return true;
    const terms = needle.split(/\s+/).filter(Boolean);
    if (terms.length > 1 && terms.every(t => folded.some(f => f.includes(t)))) return true;
    if (compactNeedle.length >= 2 && folded.some(f => f.replace(/\s+/g, '').includes(compactNeedle))) return true;
    return false;
  }, [needle, compactNeedle]);
  // A chat that several CLIs took turns on is one row, not one for each CLI's own session.
  const sidebarSessions = useMemo(() => sideThreadIds.size ? sessions.filter(s => !sideThreadIds.has(linkedThreads.get(sessionKey(s))?.thread_id ?? '')) : sessions, [sessions, linkedThreads, sideThreadIds]);
  // Keep a search-only archive visible after clearing search while its pane is open.
  const mergedSessions = useMemo(() => knownSessions.filter(s => {
    const key = sessionKey(s), t = linkedThreads.get(key);
    if (t && (t.cli_sessions?.length || sideThreadIds.has(t.thread_id))) return false;
    return !pinnedSearchSessions[key] || key === primaryKey || (splitOpen && key === paneBKey)
      || extraSearchSessions.includes(s) || sessions.includes(s);
  }), [knownSessions, linkedThreads, sideThreadIds, pinnedSearchSessions, primaryKey, splitOpen, paneBKey, extraSearchSessions, sessions]);
  const filtered = useMemo(() => (!needle ? mergedSessions : mergedSessions.filter(s => deepBySession.has(sessionKey(s)) || matchesLocal(privacy ? [providerStyle[s.provider].short] : localSearchFields(scope, s)))), [mergedSessions, needle, privacy, deepBySession, matchesLocal, scope]);
  const sidebarThreads = useMemo(() => {
    const merged = new Set(filtered.flatMap(s => linkedThreads.get(sessionKey(s))?.thread_id ?? []));
    return stream.threads.filter(t => !merged.has(t.thread_id) && !sideThreadIds.has(t.thread_id) && (!needle || deepByThread.has(t.thread_id) || matchesLocal(privacy ? [providerStyle[t.provider].short] : localSearchFields(scope, t))));
  }, [filtered, linkedThreads, sideThreadIds, stream.threads, needle, privacy, deepByThread, matchesLocal, scope]);
  const deliveryLog = useDeliveryLog();
  const rows = useMemo(() => {
    const base = toRows(filtered, linkedThreads, sidebarThreads, deliveryLog);
    if (!activeDeepHits.length) return base;
    const enriched = base.map(r => {
      const hit = (r.thread ? deepByThread.get(r.thread.thread_id) : undefined) ?? (r.session ? deepBySession.get(sessionKey(r.session)) : undefined);
      return hit?.match_snippet && (hit.match_role === 'user' || hit.match_role === 'assistant') ? { ...r, matchRole: hit.match_role, matchSnippet: hit.match_snippet } : r;
    });
    return enriched.sort((a, b) => {
      const ra = (a.thread ? deepRank.get('live:' + a.thread.thread_id) : undefined) ?? (a.session ? deepRank.get(sessionKey(a.session)) : undefined) ?? Number.MAX_SAFE_INTEGER;
      const rb = (b.thread ? deepRank.get('live:' + b.thread.thread_id) : undefined) ?? (b.session ? deepRank.get(sessionKey(b.session)) : undefined) ?? Number.MAX_SAFE_INTEGER;
      return ra !== rb ? ra - rb : b.time - a.time;
    });
  }, [deliveryLog, filtered, linkedThreads, sidebarThreads, activeDeepHits, deepByThread, deepBySession, deepRank]);
  const found = useMemo(() => searching ? searchResultCount(rows, sidebarFilter) : 0, [searching, rows, sidebarFilter]);
  const aliases = useRef(new Map<string, string>());
  const agentLabels = useMemo(() => {
    const labels = new Map(aliases.current);
    if (!presentationMode) return new Map<string, string>();
    let next = new Set(labels.values()).size + 1;
    for (const row of rows) {
      const key = row.thread ? 'live:' + row.thread.thread_id : row.key;
      const label = labels.get(key) ?? labels.get(row.key) ?? 'AGENT ' + String(next++).padStart(2, '0');
      labels.set(row.key, label);
      labels.set(key, label);
    }
    return labels;
  }, [rows, presentationMode]);
  useLayoutEffect(() => { aliases.current = agentLabels; }, [agentLabels]);
  const isSelectedRow = useCallback((r: ChatRow) => holds(r, primaryKey, openA), [primaryKey, openA]);
  const isSplitRow = useCallback((r: ChatRow) => splitOpen && holds(r, secondaryKey, openB), [splitOpen, secondaryKey, openB]);
  const allTrackedRows = useMemo(() => {
    if (loading) return [] as ChatRow[];
    const merged = new Set(mergedSessions.flatMap(s => linkedThreads.get(sessionKey(s))?.thread_id ?? []));
    const allThreads = stream.threads.filter(t => !merged.has(t.thread_id) && !sideThreadIds.has(t.thread_id));
    return toRows(mergedSessions, linkedThreads, allThreads, deliveryLog);
  }, [deliveryLog, loading, mergedSessions, linkedThreads, stream.threads, sideThreadIds]);
  const visibleRowKeys = useMemo(() => {
    const s = new Set<string>();
    if (primaryKey) s.add(primaryKey);
    if (liveA) { s.add('live:' + liveA); s.add(liveA); }
    if (splitOpen) {
      if (secondaryKey) s.add(secondaryKey);
      if (liveB) { s.add('live:' + liveB); s.add(liveB); }
    }
    for (const r of allTrackedRows) if (isSelectedRow(r) || isSplitRow(r)) s.add(r.key);
    return s;
  }, [primaryKey, liveA, splitOpen, secondaryKey, liveB, allTrackedRows, isSelectedRow, isSplitRow]);
  const { unreadDoneIds: unreadDone, markRowRead, markAllRead } = useUnreadSessions(allTrackedRows, visibleRowKeys, stream.unreadDoneIds, stream.markRead);
  const counts = useMemo(() => countChats(sidebarSessions, linkedThreads, stream.threads.filter(t => !sideThreadIds.has(t.thread_id))), [sidebarSessions, linkedThreads, sideThreadIds, stream.threads]);
  const recentCwds = useMemo(() => { const s = new Set<string>(), d: string[] = []; for (const x of sessions) if (x.cwd && !x.cwd.includes('/scratch-workspaces/') && !s.has(x.cwd)) { s.add(x.cwd); d.push(x.cwd); } return d; }, [sessions]);
  const attentionRows = rows.filter(r => r.attention && (sidebarFilter === 'all' || r.provider === sidebarFilter));
  const nextAttention = attentionRows[(attentionRows.findIndex(focus === 'a' ? isSelectedRow : isSplitRow) + 1) % Math.max(1, attentionRows.length)];
  const rememberLinkedArchive = useCallback((session: SessionSummary, threadId: string) => {
    const k = sessionKey(session);
    setArchiveLinks(p => (p[k]?.threadId === threadId ? p : { ...p, [k]: { threadId } }));
    rememberThreadArchive(threadId, k);
    if (!priorMessagesByThreadId[threadId]) {
      void api.getSessionDetail(session.provider, session.id)
        .then(d => rememberPrior(threadId, withAttachments(d.messages, d.items))).catch(() => {});
    }
  }, [priorMessagesByThreadId, rememberPrior]);
  function openRow(row: ChatRow, pane: PaneId) {
    if (row.attention && row.thread) {
      const threadId = row.thread.thread_id;
      setDeepLinkThread(prev => ({ threadId, nonce: (prev?.nonce ?? 0) + 1 }));
    }
    markRowRead(row);
    if (row.session) {
      const k = sessionKey(row.session);
      if (!sessions.some(s => sessionKey(s) === k)) {
        const snap = row.session;
        setPinnedSearchSessions(p => (p[k] === snap ? p : { ...p, [k]: snap }));
      }
    }
    if (row.session && row.thread) {
      rememberLinkedArchive(row.session, row.thread.thread_id);
      place(pane, 'live:' + row.thread.thread_id, sessionKey(row.session));
    } else place(pane, row.key);
  }
  const openNewChat = useCallback((presetProvider?: ProviderKind, presetCwd?: string | null, handoff?: { prompt?: string; isolate?: boolean }) => {
    if (presentationMode) return;
    const draftKey = launchDraftKey(presetCwd, privacy, !!handoff), draft = draftKey ? launchDrafts.current.get(draftKey) : undefined;
    const provider = presetProvider ?? draft?.provider ?? cookProvider ?? lastNewSettings.current.provider;
    const settings = provider === lastNewSettings.current.provider ? lastNewSettings.current : defaultSettingsFor(provider);
    const hasHandoff = Boolean(handoff?.prompt);
    setNewChatSeed({
      draftKey, provider,
      settings,
      cwd: draft?.cwd ?? (presetCwd !== undefined ? presetCwd ?? '' : privacy ? '' : recentCwds[0] ?? ''),
      prompt: handoff?.prompt,
      isolate: handoff?.isolate ?? draft?.isolate,
      fromHandoff: hasHandoff || undefined,
    });
  }, [cookProvider, privacy, recentCwds, presentationMode]);
  function sourceFor(key: string) {
    const lid = liveIdOf(key), t = lid ? freshThread(threadById.get(lid), stream.snapshotsById[lid]) : linkedThreads.get(key);
    if (t) return { provider: t.provider, id: t.thread_id, liveId: t.thread_id as string | undefined, cwd: t.cwd, title: t.title, settings: t.settings, model: t.model ?? t.settings.model };
    const a = sessionByKey.get(key);
    // Settings staged for another CLI are for the next message only. Unedited archives default to YOLO while leaving model unpinned.
    if (a) { const staged = archivedSettingsByKey[key], s: ProviderSettings = staged?.provider === a.provider ? staged : defaultSettingsFor(a.provider); return { provider: a.provider, id: a.id, liveId: undefined, cwd: a.cwd ?? undefined, title: a.title, settings: s, model: s.model ?? a.model ?? undefined }; }
  }
  type PaneSource = NonNullable<ReturnType<typeof sourceFor>>;
  useLayoutEffect(() => sideDraftMemory.connect(result => {
    const key = result.key, source = sourceFor(key), next = source?.liveId ? source.settings : archivedSettingsByKey[key] ?? source?.settings;
    // API credits have no side command: the question comes back as it was typed, never with one the model would get as text.
    setChatDrafts(p => applySideDraftResult(p, result, usesNativeApi(next) ? undefined : next?.provider));
  }));
  const threadsRef = useRef(stream.threads);
  useLayoutEffect(() => { threadsRef.current = stream.threads; }, [stream.threads]);
  const [deepLinkThread, setDeepLinkThread] = useState<{ threadId: string; nonce: number } | null>(null);
  const [reveal, setReveal] = useState<{ pane: PaneId; key?: string } | null>(null);
  useLayoutEffect(() => { shortcuts.current = { newChat: (nav?: Extract<SessionsNavigation, { kind: 'new' }>) => openNewChat(nav?.provider, nav?.cwd, nav?.prompt ? { prompt: nav.prompt, isolate: nav.isolate } : undefined), find: () => openFind(focus), toggleSide: () => { if (focusKey) toggleSide(focusKey); }, reopen: reopenClosedSession, canReopen: !presentationMode, canFind: !!liveIdOf(focusKey) || (!!focusKey && sessionByKey.has(focusKey)) }; });
  useEffect(() => {
    if (!navigation) return;
    const openTarget = (threadId?: string, session?: SessionSummary) => {
      const archiveKey = session && sessionKey(session);
      const key = threadId ? 'live:' + threadId : archiveKey;
      if (!key) { onToast(L(ko, 'Could not open this session.', '이 세션을 열 수 없습니다.')); return; }
      if (session && archiveKey) {
        if (session.is_background_worker) setShowAgents(true);
        setPinnedSearchSessions(prev => prev[archiveKey] === session ? prev : { ...prev, [archiveKey]: session });
        if (threadId) rememberLinkedArchive(session, threadId);
      }
      const targetPane = destinationPane(panes.current, key, linksRef.current, archiveKey);
      restored.current[targetPane] = null;
      didInitialSelectRef.current = true;
      place(targetPane, key, archiveKey);
      closeFind();
      setQuery('');
      setSidebarOpen(true);
      setReveal({ pane: targetPane, key });
      if (threadId) {
        setDeepLinkThread(prev => ({ threadId, nonce: (prev?.nonce ?? 0) + 1 }));
        void stream.refresh();
      }
    };
    if (navigation.kind === 'new') shortcuts.current.newChat(navigation);
    else {
      setNewChatSeed(null);
      if (navigation.kind === 'search') { if (navigation.query) setQuery(navigation.query); focusSearch(); }
      if (navigation.kind === 'session') {
        // A notification can arrive before the live index. Its writer may
        // still exist even if the native session file has already gone away.
        if (loading || (!stream.indexLoaded && !stream.connectionError)) {
          didInitialSelectRef.current = true;
          return;
        }
        const start = panes.current;
        let cancelled = false;
        void resolveSessionLink(navigation, archives.current.sessionByKey).then(session => {
          if (cancelled) return;
          const now = panes.current;
          // Don't replace a later manual selection while a cold archive is loading.
          if (now.primaryKey === start.primaryKey && now.secondaryKey === start.secondaryKey && now.focus === start.focus) {
            const linked = (session && linksRef.current.get(sessionKey(session))) ?? linkedSessionThread(navigation, session, threadsRef.current);
            openTarget(linked?.thread_id, session);
          }
          onNavigated(navigation);
        });
        return () => { cancelled = true; };
      }
      if (navigation.kind === 'thread') {
        const rawId = navigation.threadId.trim();
        if (rawId) {
          const matched = threadsRef.current.find(t => t.thread_id === rawId) ?? threadsRef.current.find(t => t.native_resume_id === rawId);
          openTarget(matched?.thread_id ?? rawId);
        }
      }
    }
    onNavigated(navigation);
  }, [navigation, onNavigated, place, stream.refresh, stream.indexLoaded, stream.connectionError, focusSearch, closeFind, setSidebarOpen, setShowAgents, rememberLinkedArchive, loading, ko, onToast]);
  const launchCwd = focusKey ? sourceFor(focusKey)?.cwd?.trim() : undefined;
  const waitingForLaunchCwd = !newChatSeed && !!focusKey && !launchCwd && (liveIdOf(focusKey) ? !stream.indexLoaded && !stream.connectionError : loading);
  const handledApiSeq = useRef<number | null>(null), inFlightApi = useRef(false);
  const [apiLaunchBusy, setApiLaunchBusy] = useState(false), [apiLaunchError, setApiLaunchError] = useState<{ request: ApiSessionLaunch; cwd?: string } | null>(null);
  const launchApiSession = useCallback(async (request: ApiSessionLaunch, cwd?: string) => {
    if (inFlightApi.current) return;
    inFlightApi.current = true; handledApiSeq.current = request.seq; setApiLaunchBusy(true); setApiLaunchError(null);
    const submitPane = panes.current.focus, settings = apiCreditSettings({ provider: request.provider }, request.accountId);
    const askDir = (code: string) => setNewChatSeed({ provider: request.provider, settings, cwd: '', error: errText(code, ko), fromHandoff: true });
    try {
      if (usesNativeApi(settings) && !isValidWorkspace(cwd)) { askDir('workspace_required'); return; }
      const thread = await createSessionThread({ provider: request.provider, cwd: cwd || undefined, settings, command_id: request.commandId });
      stream.remember(thread); setNewChatSeed(null); place(submitPane, 'live:' + thread.thread_id, undefined, false);
    } catch (e) {
      const code = WS_ERRS.slice(0, 3).find(c => errorMessage(e).includes(c));
      if (code) askDir(code);
      else {
        // A lost response may hide a successful launch. Only a rejection needs a new command.
        const retry = e instanceof HttpError && e.status < 500 ? { ...request, commandId: globalThis.crypto?.randomUUID?.() ?? `api-retry-${Date.now()}` } : request;
        setApiLaunchError({ request: retry, cwd });
      }
    } finally { inFlightApi.current = false; setApiLaunchBusy(false); onApiSessionLaunchConsumed?.(request.seq); }
  }, [ko, place, stream.remember, onApiSessionLaunchConsumed]);
  useEffect(() => { if (pendingApiSessionLaunch && !waitingForLaunchCwd && !apiLaunchBusy && handledApiSeq.current !== pendingApiSessionLaunch.seq) void launchApiSession(pendingApiSessionLaunch, launchCwd); }, [pendingApiSessionLaunch, launchCwd, waitingForLaunchCwd, apiLaunchBusy, launchApiSession]);
  const reloadSessionsCb = useCallback(() => void loadSessions(false), [loadSessions]);
  const [swarmModalSessionId, setSwarmModalSessionId] = useState<string | null>(null);
  const [swarmBySessionId, setSwarmBySessionId] = useState<Record<string, SwarmSnapshot>>({});
  const openSwarmModal = useCallback((id: string) => setSwarmModalSessionId(id), []);
  const resolveAgySessionId = useCallback((key: string | null | undefined, includeCrossCli = false): string | null => {
    if (!key) return null;
    const lid = liveIdOf(key);
    if (lid) {
      const t = freshThread(threadById.get(lid), stream.snapshotsById[lid]);
      if (t?.provider === 'antigravity') {
        if (t.native_resume_id) return t.native_resume_id;
        if (!t.detached_from_native) {
          const saved = readThreadArchives()[lid];
          if (saved?.startsWith('antigravity:')) {
            const s = sessionByKey.get(saved);
            return s?.id || s?.resume_id || saved.slice('antigravity:'.length) || null;
          }
        }
      }
      if (includeCrossCli && t) {
        const cli = t.cli_sessions?.find(c => c.provider === 'antigravity' && isActiveCliLink(c));
        if (cli?.native_resume_id) return cli.native_resume_id;
        if (!t.detached_from_native) {
          const saved = readThreadArchives()[lid];
          if (saved?.startsWith('antigravity:')) return saved.slice('antigravity:'.length) || null;
        }
      }
      return null;
    }
    const s = sessionByKey.get(key);
    if (s?.provider === 'antigravity') return s.id || s.resume_id || null;
    if (key.startsWith('antigravity:')) return key.slice('antigravity:'.length) || null;
    return null;
  }, [threadById, stream.snapshotsById, sessionByKey]);
  const agyIdA = useMemo(() => resolveAgySessionId(primaryKey), [resolveAgySessionId, primaryKey]);
  const agyIdB = useMemo(() => (splitOpen ? resolveAgySessionId(paneBKey) : null), [resolveAgySessionId, splitOpen, paneBKey]);
  const agyRevFor = useCallback((key: string | null, agyId: string | null) => {
    if (!key || !agyId) return '';
    const lid = liveIdOf(key);
    if (lid) {
      const t = freshThread(threadById.get(lid), stream.snapshotsById[lid]);
      return `${t?.status ?? ''}:${t?.last_completed_seq ?? 0}`;
    }
    const s = sessionByKey.get(key);
    const w = stream.watchedTranscript;
    const wRev = w && w.provider === 'antigravity' && w.id === agyId ? (w.revision ?? 0) : 0;
    return `${s?.updated_at ?? ''}:${s?.revision ?? 0}:${wRev}`;
  }, [threadById, stream.snapshotsById, sessionByKey, stream.watchedTranscript]);
  const agyProbeScope = `${agyIdA ?? ''}|${agyRevFor(primaryKey, agyIdA)}||${agyIdB ?? ''}|${agyRevFor(splitOpen ? paneBKey : null, agyIdB)}`;
  useEffect(() => {
    if (typeof api.getSessionSwarm !== 'function') return;
    const ids = [...new Set([agyIdA, agyIdB].filter((x): x is string => !!x))];
    if (!ids.length) return;
    const ctrl = new AbortController();
    for (const id of ids) {
      void api.getSessionSwarm('antigravity', id, ctrl.signal)
        .then(snap => {
          if (!ctrl.signal.aborted && snap && typeof snap === 'object') {
            setSwarmBySessionId(prev => ({ ...prev, [id]: snap }));
          }
        })
        .catch(() => {});
    }
    return () => ctrl.abort();
  }, [agyIdA, agyIdB, agyProbeScope]);
  const openAntigravityConversation = useCallback((rawId: string) => {
    const id = rawId.trim().replace(/^\/+|\/+$/g, '');
    if (!id) return;
    setSwarmModalSessionId(null);
    setShowAgents(true);
    setSidebarFilter(prev => (prev !== 'all' && prev !== 'antigravity' ? 'all' : prev));
    const archiveKey = `antigravity:${id}`;
    const liveMatch = threadsRef.current.find(t => t.thread_id === id || (t.provider === 'antigravity' && t.native_resume_id === id));
    const linked = linksRef.current.get(archiveKey);
    const targetLiveId = liveMatch?.thread_id ?? linked?.thread_id;
    if (!targetLiveId && !archives.current.sessionByKey.has(archiveKey)) {
      setPinnedSearchSessions(prev => prev[archiveKey] ? prev : {
        ...prev,
        [archiveKey]: {
          id,
          resume_id: id,
          provider: 'antigravity',
          provider_name: 'Antigravity',
          title: id,
          project: null,
          cwd: null,
          last_user_message: null,
          last_assistant_message: null,
          updated_at: new Date().toISOString(),
          status: 'idle',
          message_count: 0,
          model: null,
          native_app: 'Antigravity',
          is_background_worker: true,
          cli_resumable: true,
        },
      });
      if (typeof api.getSessionDetail === 'function') {
        void api.getSessionDetail('antigravity', id)
          .then(d => { if (d?.summary) setPinnedSearchSessions(prev => ({ ...prev, [archiveKey]: d.summary })); })
          .catch(() => {});
      }
    }
    const targetKey = targetLiveId ? `live:${targetLiveId}` : archiveKey;
    const now = panes.current;
    const targetPane: PaneId =
      now.primaryKey === archiveKey || now.primaryKey === targetKey
        ? 'a'
        : now.splitOpen && (now.secondaryKey === archiveKey || now.secondaryKey === targetKey)
          ? 'b'
          : now.focus;
    didInitialSelectRef.current = true;
    place(targetPane, targetKey, targetLiveId ? archiveKey : undefined, true);
  }, [place, setShowAgents, setSidebarFilter]);
  const customLinkRef = useRef({
    ko,
    onToast,
    swarmModalSessionId,
    resolveAgySessionId,
    openAntigravityConversation,
  });
  useLayoutEffect(() => {
    customLinkRef.current = {
      ko,
      onToast,
      swarmModalSessionId,
      resolveAgySessionId,
      openAntigravityConversation,
    };
  });
  useEffect(() => {
    const onCustomLink = (ev: Event) => {
      const detail = (ev as CustomEvent<NocapCustomLinkDetail | undefined>).detail;
      if (!detail || typeof detail !== 'object') return;
      const { ko: isKo, onToast: notify, swarmModalSessionId: openSwarmId, resolveAgySessionId: resolveAgy, openAntigravityConversation: openConv } = customLinkRef.current;
      if (detail.kind === 'swarm') {
        const now = panes.current;
        const candidates = now.focus === 'b'
          ? [now.secondaryKey, now.primaryKey]
          : [now.primaryKey, now.splitOpen ? now.secondaryKey : null];
        const agyId = candidates.map(k => resolveAgy(k, true)).find((x): x is string => !!x) ?? openSwarmId;
        if (agyId) {
          setSwarmModalSessionId(agyId);
        } else {
          notify(L(isKo, 'Open an Antigravity session to view its Swarm UI.', '스웜 보드를 보려면 Antigravity 세션을 먼저 열어 주세요.'));
        }
        return;
      }
      if (detail.kind === 'conversation') {
        openConv(detail.id);
        return;
      }
      if (detail.kind === 'file') {
        const decoded = decodeFileUriPath(detail.href);
        if (!decoded) return;
        if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
          void navigator.clipboard.writeText(decoded).then(
            () => notify(L(isKo, `Copied path: ${decoded}`, `경로 복사됨: ${decoded}`)),
            () => notify(L(isKo, 'Copy failed', '복사 실패')),
          );
        } else {
          notify(L(isKo, `Copied path: ${decoded}`, `경로 복사됨: ${decoded}`));
        }
      }
    };
    window.addEventListener('nocap:custom-link', onCustomLink);
    return () => window.removeEventListener('nocap:custom-link', onCustomLink);
  }, []);
  const queueOps = useRef<Pick<QueueApi, 'add' | 'sendNow'>>({ add: () => {}, sendNow: () => {} });
  const queueApi = useMemo<QueueApi>(() => ({
    add: (key, turn, plan) => queueOps.current.add(key, turn, plan), sendNow: id => queueOps.current.sendNow(id), maskDraft: key => setChatDrafts(p => ({ ...p, privateDrafts: { ...p.privateDrafts, [key]: true } })),
  }), []);
  // Include chats outside the visible project/search filter. A stale offline
  // snapshot must not advertise a conflict after the other task may have ended.
  const work = useMemo<WorkspaceWork>(() => ({
    rows: stream.connected && !presentationMode ? allTrackedRows.filter(activeWork) : [],
    open: (pane, row) => place(pane, row.thread ? 'live:' + row.thread.thread_id : row.key, row.session ? row.key : undefined),
  }), [stream.connected, presentationMode, allTrackedRows, place]);
  const workspace = useMemo<Workspace>(() => ({
    work,
    poolThreshold, presentationMode, agentLabels, onOpenRelay, onOpenSwarm: openSwarmModal,
    voice, ko, privacy, onToast, accounts, onActivateCodex, onActivateClaude, onActivateAntigravity, capabilities: stream.capabilities, connected: stream.connected,
    refreshStream: stream.refresh, rememberThread: stream.remember, observedModels, creditControlsFor, setArchiveLinks, archivedSettingsByKey,
    setArchivedSettingsByKey, migrateKey, queue: queueApi, setDraftFor, rememberPrior, command, privacyRef, reloadSessions: reloadSessionsCb,
    watchedTranscript: stream.watchedTranscript, watchEnded: stream.watchEnded,
  }), [work, poolThreshold, presentationMode, agentLabels, onOpenRelay, openSwarmModal, voice, ko, privacy, onToast, accounts, onActivateCodex, onActivateClaude, onActivateAntigravity, stream.capabilities, stream.connected, stream.refresh, stream.remember, stream.watchedTranscript, stream.watchEnded, observedModels, creditControlsFor, archivedSettingsByKey, migrateKey, queueApi, setDraftFor, rememberPrior, command, privacyRef, reloadSessionsCb]);
  const [archiveDiff, setArchiveDiff] = useState<{ key: string; diff: string } | null>(null);
  const focusLive = liveIdOf(focusKey), focusSnapshot = focusLive ? stream.snapshotsById[focusLive] : undefined;
  const focusTurnDiff = useMemo(() => {
    if (!diffOpen || sideVisible || privacy) return '';
    return focusLive ? turnDiff(focusSnapshot) : archiveDiff?.key === focusKey ? archiveDiff.diff : '';
  }, [diffOpen, sideVisible, privacy, focusLive, focusSnapshot, archiveDiff, focusKey]);
  // Edits made through a shell never reach the turn's items. Once the chat has loaded without any, show the folder's uncommitted changes.
  const [gitDiff, setGitDiff] = useState<{ cwd: string; diff: string; truncated?: boolean } | null>(null);
  const turnDiffEmpty = diffOpen && !sideVisible && !privacy && !focusTurnDiff && (focusLive ? !!focusSnapshot : !!focusKey && archiveDiff?.key === focusKey);
  const gitDiffCwd = turnDiffEmpty && focusKey ? sourceFor(focusKey)?.cwd?.trim() || undefined : undefined;
  const gitDiffKey = focusLive ? `${focusSnapshot?.thread.status}:${focusSnapshot?.thread.last_completed_seq ?? 0}` : focusKey ? sessionByKey.get(focusKey)?.updated_at : undefined;
  useEffect(() => {
    if (!gitDiffCwd) { setGitDiff(null); return; }
    let alive = true;
    void api.getGitDiff?.(gitDiffCwd)?.then(r => { if (alive) setGitDiff({ cwd: gitDiffCwd, diff: r.diff, truncated: r.truncated }); }, () => { if (alive) setGitDiff(null); });
    return () => { alive = false; };
  }, [gitDiffCwd, gitDiffKey]);
  const shownGitDiff = gitDiffCwd && gitDiff?.cwd === gitDiffCwd ? gitDiff : undefined, focusDiff = focusTurnDiff || (shownGitDiff?.diff ?? '');
  const insertIntoComposer = useCallback((text: string, kind: 'side' | 'diff') => {
    if (!focusKey) return;
    commitForImmediateSend();
    setDraftFor(focusKey, p => appendComposerText(p, text, kind));
  }, [focusKey, commitForImmediateSend, setDraftFor]);
  const commentOnLine = useCallback(({ file, line, comment, lineNumber, oldLineNumber, newLineNumber }: DiffLineComment) => {
    const name = file || L(ko, 'changes', '변경');
    const where = !(lineNumber > 0) ? name : newLineNumber ? `${name}:L${newLineNumber}` : oldLineNumber ? `${name} (old L${oldLineNumber})` : name;
    const note = `[Diff review] ${where} (${line.trim().slice(0, 160)}): ${comment}`;
    insertIntoComposer(note, 'diff');
  }, [insertIntoComposer, ko]);
  const retryLater = () => new Notice(L(ko, 'Please try again in a moment.', '잠시 후 다시 시도하세요.'));
  const sideNotStarted = () => new Notice(L(ko, "'/side' is unavailable until the current conversation has started.", '먼저 메시지를 보낸 뒤 /side를 사용해 주세요'));
  const toastErr = useCallback((e: unknown) => onToast(failText(e, ko, privacyRef.current)), [onToast, ko, privacyRef]);
  const threadForKey = (key: string) => { const lid = liveIdOf(key); return lid ? freshThread(threadById.get(lid), stream.snapshotsById[lid]) : linkedThreads.get(key); };
  const capFor = (t: HarnessThreadSummary) => capForSettings(stream.capabilities.find(c => c.provider === t.provider), t.settings);
  const queueBlocked = (t: HarnessThreadSummary) => waitingApproval(t) || !!stream.snapshotsById[t.thread_id]?.pending_approvals?.length;
  async function dispatchQueued(id: number) {
    const hit = findQueued(id), thread = hit && threadForKey(hit.key);
    if (!hit || !thread || queueBlocked(thread) || hit.item.sending || dispatchingQueues.has(thread.thread_id)) return;
    if (hit.item.plan && thread.settings.provider === 'codex') { // queued before the chat moved to Codex: sent as is, it would run for real
      patchQueued(id, { held: true, forced: false });
      onToast(L(ko, 'The queued /plan message is on hold: nocap cannot start plan mode in Codex.', '대기 중인 /plan 메시지를 보류했습니다. nocap에서는 Codex의 계획 모드를 시작할 수 없습니다.')); return;
    }
    dispatchingQueues.add(thread.thread_id); patchQueued(id, { sending: true, awaitingTurn: false });
    try {
      let target = thread;
      if (hit.item.plan && thread.settings.provider !== 'codex') { target = await api.updateHarnessSettings(thread.thread_id, planSettings(thread.settings)); stream.remember(target); }
      const replay: ReplayedTurn = {};
      const started = await sendToThread(command, 'queue:' + id, target, capFor(target), hit.item.turn, ko, undefined, replay);
      const deliveredTo = replay.turn ?? started ?? target.active_turn_id;
      if (!privacyRef.current) recordDelivery(target, hit.item.turn.prompt, 'accepted', stream.snapshotsById[target.thread_id]?.items ?? [], deliveredTo, replay.id);
      removeQueued(id, queueBaseline(thread, deliveredTo)); void stream.refresh();
    } catch (e) {
      // Another device may have started a different turn. Let the user explicitly retarget.
      const busy = /turn_active|turn_in_progress|turn_mismatch/.test(errorMessage(e));
      patchQueued(id, { sending: false, forced: false, held: true });
      if (!busy) {
        const uncertain = command.previous('queue:' + id, ['turn', thread.thread_id, hit.item.turn.prompt, hit.item.turn.attachments]);
        if (!privacyRef.current) recordDelivery(thread, hit.item.turn.prompt, uncertain ? 'uncertain' : 'failed', stream.snapshotsById[thread.thread_id]?.items ?? [], thread.active_turn_id, command.receiptId('queue:' + id, ['turn', thread.thread_id, hit.item.turn.prompt, hit.item.turn.attachments]));
        if (!uncertain || hit.key !== focusKey || privacyRef.current) toastErr(e);
      }
    } finally { dispatchingQueues.delete(thread.thread_id); }
  }
  async function sendQueuedNow(id: number) {
    const hit = findQueued(id); if (!hit || hit.item.sending) return;
    const thread = threadForKey(hit.key);
    if (!thread) {
      if (!stream.indexLoaded) { onToast(retryLater().message); return; }
      if (hit.key === focusKey && voice.listening) commitForImmediateSend();
      queueToDraft(hit.key); onToast(L(ko, 'Live chat ended. Queued messages moved back to the composer.', '라이브 대화가 종료되어 대기 중이던 메시지를 입력창으로 옮겼습니다.')); return;
    }
    if (queueBlocked(thread)) { onToast(L(ko, 'Respond to the pending approval first.', '먼저 승인 요청에 응답해 주세요.')); return; }
    const cap = capFor(thread);
    if (hit.item.awaitingTurn && !thread.active_turn_id && thread.status === 'running') return;
    if (!isActiveThread(thread) || steerTurnId(thread, cap)) { patchQueued(id, { held: false, forced: !isActiveThread(thread) }, true); await dispatchQueued(id); return; } // forced: during a CLI switch it goes out right after
    patchQueued(id, { held: false, forced: true }, true); // goes out as soon as the thread is idle
    if (thread.status === 'stopping' || !thread.active_turn_id || !canInterrupt(cap)) return;
    try { await interruptThread(command, thread, ko); void stream.refresh(); } catch (e) { patchQueued(id, { forced: false }); toastErr(e); }
  }
  useLayoutEffect(() => {
    queueOps.current = {
      add: (key, turn, plan) => {
        const thread = threadForKey(key);
        const awaitingTurn = !plan && !thread?.active_turn_id && (thread?.status === 'running' || thread?.status === 'needs_approval');
        enqueueTurn(key, { turn, plan, awaitingTurn, after: thread ? queueBaseline(thread) : { epoch: '', seq: 0 }, forced: !!thread && !isActiveThread(thread) });
      },
      sendNow: id => void sendQueuedNow(id),
    };
  });
  // Covers every queued chat, so a follow-up still goes out while its pane is closed.
  useEffect(() => {
    if (!stream.connected) return;
    for (const [key, [head]] of Object.entries(queuedTurnsByKey)) {
      const thread = threadForKey(key);
      if (!thread) continue;
      bindQueuedTurn(key, thread);
      if (head.sending || queueBlocked(thread) || findQueued(head.id)?.item !== head) continue;
      const ready = isActiveThread(thread)
        ? queueCanSteer(head, thread) && !!steerTurnId(thread, capFor(thread))
        : queueReleased(head, thread);
      if (ready) void dispatchQueued(head.id);
    }
  }, [queuedTurnsByKey, threadById, linkedThreads, stream.snapshotsById, stream.connected, stream.capabilities]);
  const sideUnavailable = (key: string, s: PaneSource) => {
    const lid = s.liveId; if (s.provider !== 'codex' || !lid || sideContext(sideSessions[key] ?? emptySideChat, s.provider).threadId) return false;
    const snap = stream.snapshotsById[lid];
    return !!snap && !!stream.synchronizedById[lid] && !snap.items.length && !isActiveThread(snap.thread) && !priorMessagesByThreadId[lid]?.length && !boundaryByThreadId.has(lid);
  };
  const toggleSide = (key: string) => { if (!usesNativeApi(sourceFor(key)?.settings)) { setSideKey(c => (c === key ? null : key)); setDiffOpen(false); } };
  async function withSideLock<T>(key: string, fn: (request: { key: string }) => Promise<T>) {
    if (pendingSideDrafts.keys().has(key)) throw retryLater();
    const request = pendingSideDrafts.track(key);
    try { return await fn(request); } finally { request.finish(); }
  }
  const createSeeded = (tag: string, key: string, s: PaneSource, opts: Partial<CreateHarnessThreadRequest>) => {
    const body: CreateHarnessThreadRequest = { provider: s.provider, cwd: s.cwd, settings: s.settings.api_credit_account_id ? s.settings : defaultSettingsFor(s.provider), ...opts };
    return command(tag + ':' + key, [tag, key, body], command_id => createSessionThread({ ...body, command_id }));
  };
  async function sendSide(key: string, prompt: string, fromComposer = false) {
    const source = sourceFor(key); if (!source) throw retryLater(); if (sideUnavailable(key, source)) throw sideNotStarted();
    const saved = sideSessions[key] ?? emptySideChat, { provider, liveId } = source, wasPrivate = !!privateDrafts[key];
    const rememberSide = (dest: string, t: HarnessThreadSummary, temporary: boolean) => {
      const id = t.thread_id; sideThreads.remember(id);
      stream.remember(t); patchSide(dest, () => ({ provider: t.provider, threadId: id, temporary }));
    };
    const sendInto = async (dest: string, t: HarnessThreadSummary, settings?: ProviderSettings) => {
      const scope = 'side:' + dest, intent = ['side', t.thread_id, prompt, source.settings.api_credit_account_id];
      const prior = command.previous(scope, intent);
      if (prior && 'sideSettings' in prior) {
        // The child may already have applied the switch. A different pending switch needs its own command.
        if (!settings || settingsEq(settings, prior.sideSettings)) settings = prior.sideSettings;
        else command.forget(scope);
      }
      requireApiWorkspace(settings ?? t.settings, t.cwd);
      const r = await command(scope, intent, command_id => api.sendHarnessTurn(t.thread_id, { prompt, command_id, ...(settings && { settings }) }), { sideSettings: settings });
      if (!r.ok) throw Error(L(ko, 'Send failed', '전송 실패'));
    };
    const deliver = async (request: { key: string }) => {
      const id = sideContext(saved, provider).threadId;
      let child = id && stream.synchronizedById[id] ? freshThread(threadById.get(id), stream.snapshotsById[id]) : undefined;
      if (id && !child) {
        try { child = (await api.getHarnessThread(id)).thread; }
        catch (e) { if (!(e instanceof HttpError && e.status === 404) && errorMessage(e) !== 'thread_not_found') throw e; patchSide(request.key, () => ({ threadId: undefined })); }
      }
      const session = sideContext(saved, provider, child?.provider);
      if (session !== saved) { patchSide(request.key, () => ({ ...session, temporary: undefined })); closeTemporarySide(saved); }
      if (child && session.threadId) { if (isActiveThread(child)) throw new Notice(L(ko, 'Wait for the side reply.', '사이드 답변을 기다려 주세요.')); await sendInto(request.key, child, sideTurnSettings(child.settings, source.settings)); return; }
      patchSide(request.key, () => ({ provider, asking: prompt }));
      const scope = 'side:' + request.key, settings = sideSettings(source.settings);
      const prior = command.pendingCreate(scope, body => body.provider === provider && body.initial_prompt === prompt &&
        body.settings?.api_credit_account_id === source.settings.api_credit_account_id);
      // Archive settings reset when Sessions reopens. Only live or explicitly staged settings override the last request.
      if (prior && (liveId || archivedSettingsByKey[key]) && !settingsEq(prior.settings, settings)) command.forget(scope);
      else if (prior) {
        const t = await startThread(command, scope, prior);
        rememberSide(request.key, t, false); return;
      }
      if (provider === 'claude' && liveId) {
        try {
          const r = await command(scope, ['btw', liveId, prompt, session.exchanges], id => api.askSideQuestion(liveId, prompt, session.exchanges, id));
          patchSide(request.key, h => ({ notice: r.fallback_notice, exchanges: [...h.exchanges, { question: prompt, response: r.response }] }));
          return;
        }
        catch (e) { if (!unsupported(e) && !(e instanceof HttpError && e.message === 'side_question_unsupported')) throw e; }
      }
      if ((provider === 'codex' || (provider === 'antigravity' && !usesNativeApi(source.settings))) && liveId) {
        const t = (await command(scope, ['side-fork', liveId, prompt], cmd => api.runThreadCommand(liveId, 'side', undefined, cmd)).catch(e => {
          if (!unsupported(e) && !(provider === 'antigravity' && e instanceof HttpError && e.status === 400 && e.message !== 'permission_denied' && e.message !== 'command_id_conflict')) throw e;
        }))?.thread;
        if (t) { rememberSide(request.key, t, true); await sendInto(request.key, t); return; }
      }
      const t = await startThread(command, scope, {
        provider, cwd: source.cwd, initial_prompt: prompt, continue_from: { provider, session_id: source.id }, settings,
      });
      rememberSide(request.key, t, false);
    };
    await withSideLock(key, async request => {
      try { await deliver(request); }
      catch (e) {
        if (!fromComposer) throw e;
        toastErr(e);
        await new Promise<void>(resolve => window.setTimeout(resolve)); // Let submit clear the command even on immediate failure.
        sideDraftMemory.finish({ key: request.key, provider, prompt, wasPrivate });
        return;
      } finally { if (sideSessionStore.read()[request.key]?.asking) patchSide(request.key, () => ({ asking: undefined })); }
      if (!fromComposer) sideDraftMemory.finish({ key: request.key, sent: sideDrafts[key] });
    });
  }
  async function promoteSide(key: string) {
    const source = sourceFor(key); if (!source) return;
    const target = sidePromotion(sideSessions[key], source.provider); if (!target) return;
    let tid = target.threadId;
    if (!tid) {
      tid = await withSideLock(key, async () => { const t = await createSeeded('side-fork', key, source, { initial_prompt: target.question, continue_from: { provider: source.provider, session_id: source.id } }); stream.remember(t); return t.thread_id; });
    }
    const now = panes.current;
    if (now.sidePanel !== sidePanel || (now.focus === 'b' ? now.secondaryKey : now.primaryKey) !== key) return;
    if (now.focus === 'b') setPrimaryKey(key); place('b', 'live:' + tid); setSideKey(null);
  }
  async function transcriptOf(key: string): Promise<SessionMessage[]> {
    const a = sessionByKey.get(key); if (a) { const d = await api.getSessionDetail(a.provider, a.id); return withAttachments(d.messages, d.items); }
    const lid = liveIdOf(key); if (!lid) return [];
    const snap = stream.snapshotsById[lid] ?? await api.getHarnessThread(lid);
    const tl = snap.items.some(it => it.id.startsWith('hist:')) ? { prior: [], items: snap.items } : reconcileHistory(priorMessagesByThreadId[lid] ?? [], snap.items, boundaryByThreadId.get(lid));
    return [...tl.prior, ...tl.items.flatMap((it): SessionMessage[] => {
      if (it.kind !== 'message' || (it.role !== 'user' && it.role !== 'assistant')) return [];
      const atts = parseAttachments(it.metadata);
      if (!it.text && !atts.length) return [];
      return [{ role: it.role, text: it.text, timestamp: it.timestamp, model: null, attachments: atts }];
    })];
  }
  async function runLocal(pane: PaneId, key: string, name: LocalCommand, argument = '', loaded: SessionMessage[] = []) {
    if (name === 'diff') { if (privacyRef.current) throw new Notice(L(ko, 'Turn off privacy mode to view the diff.', 'Diff를 보려면 프라이버시 모드를 꺼 주세요.')); setFocusedPane(pane); setSideKey(null); setDiffOpen(!(diffOpen && focus === pane)); return; }
    const source = sourceFor(key); if (!source) throw retryLater();
    if (name === 'side') {
      if (pendingSideDrafts.keys().has(key)) throw retryLater();
      if (sideUnavailable(key, source)) throw sideNotStarted();
      const h = sideSessions[key];
      if (!argument && source.provider === 'claude' && !h?.threadId && !h?.exchanges.length) throw new Notice(L(ko, 'Usage: /btw <question>', '사용법: /btw <질문>'));
      setFocusedPane(pane); setDiffOpen(false); setSideKey(key);
      if (argument) void sendSide(key, argument, true).catch(toastErr);
      return;
    }
    if (name === 'status') { const shown = source.liveId ? source.settings : archivedSettingsByKey[key] ?? source.settings; onToast(statusLine(shown, shown.provider === source.provider ? source.model : shown.model, source.liveId ? stream.snapshotsById[source.liveId]?.token_usage : undefined, ko)); return; }
    if (name === 'copy' || name === 'export') {
      const checkPrivacy = () => { if (privacy || privacyRef.current) throw new Notice(L(ko, 'Turn off privacy mode and try again.', '프라이버시 모드를 끈 뒤 다시 시도해 주세요.')); };
      checkPrivacy();
      if (name === 'copy') {
        await copyLatestReply(transcriptOf(key), ko, navigator.clipboard, globalThis.ClipboardItem, checkPrivacy);
        onToast(L(ko, 'Copied latest reply.', '마지막 답변을 복사했습니다.')); return;
      }
      const saved = sessionByKey.get(key);
      if (saved) { onToast(await exportSavedChat('export', saved, loaded, ko, () => privacy || privacyRef.current)); return; }
      const msgs = await transcriptOf(key);
      checkPrivacy();
      if (!msgs.length) throw new Notice(L(ko, 'Nothing to export yet.', '내보낼 대화가 아직 없습니다.'));
      const file = fileNameFor(source.title); downloadMd(file, formatMd(source.title, providerStyle[source.provider].name, msgs, false)); onToast(exportStarted(file, ko)); return;
    }
    if (name === 'compact' || name === 'review' || name === 'mcp' || name === 'skills') {
      if (!source.liveId) throw new Notice(L(ko, `/${name} needs a live chat. Send a message first.`, `/${name} 명령은 라이브 대화에서 쓸 수 있습니다.`));
      const id = source.liveId;
      const res = name === 'mcp' || name === 'skills' ? await api.runThreadCommand(id, name, argument || undefined)
        : await command(key, [name, id, argument], cmd => api.runThreadCommand(id, name, argument || undefined, cmd));
      if (!res.ok) throw Error(res.text?.trim() || L(ko, `/${name} failed`, `/${name} 실행 실패`));
      if (res.thread) stream.remember(res.thread); void stream.refresh(); const reply = res.text?.trim();
      onToast(name === 'compact' ? L(ko, 'Compacting conversation…', '대화를 요약해 컨텍스트를 확보하는 중입니다.') : name === 'review' ? L(ko, 'Review started.', '리뷰를 시작했습니다.')
        : !reply ? L(ko, `/${name}: nothing to show.`, `/${name}: 표시할 항목이 없습니다.`) : privacyRef.current ? L(ko, 'Result hidden in privacy mode.', '프라이버시 모드에서는 결과를 숨깁니다.') : toastLine(reply));
      return;
    }
    if (pendingBranches.current.has(key)) throw retryLater();
    if (name === 'worktree' && !source.cwd) throw new Notice(L(ko, 'No folder to cut a worktree from.', 'Worktree를 만들 작업 폴더가 없습니다.'));
    pendingBranches.current.add(key);
    try {
      // Codex and Antigravity ACP can only copy their own session, which is not the whole chat once other CLIs took part.
      const id = source.liveId, liveThread = id ? threadForKey('live:' + id) : undefined, shared = !!id && (!!liveThread?.cli_sessions?.length || !!liveThread?.detached_from_native);
      const native = name === 'fork' && (source.provider === 'codex' || (source.provider === 'antigravity' && !usesNativeApi(source.settings))) && id && !shared
        ? await command('fork:' + key, ['fork', id], cmd => api.runThreadCommand(id, 'fork', undefined, cmd)).catch(e => {
            if (!unsupported(e) && !(source.provider === 'antigravity' && e instanceof HttpError && e.status === 400 && e.message !== 'permission_denied' && e.message !== 'command_id_conflict')) throw e;
          })
        : undefined;
      // A writer conflict must not reacquire the native thread. Start idle from its nocap history.
      const writerFork = name === 'fork-writer';
      const thread = native?.thread ?? await createSeeded('branch', key, source, branchOptions(name === 'fork-writer' ? 'fork' : name, source, archivedSettingsByKey[key]));
      stream.remember(thread); const now = panes.current;
      if ((pane === 'a' ? now.primaryKey : now.secondaryKey) === key && (pane === 'a' || now.splitOpen)) {
        const dest = 'live:' + thread.thread_id;
        if (writerFork) {
          // Only the unsent composer belongs in the fork. Leave queues and side chats alone.
          setChatDrafts(p => ({ ...p, drafts: migrateDraft(p.drafts, key, dest),
            privateDrafts: p.privateDrafts[key] ? { ...p.privateDrafts, [dest]: true } : p.privateDrafts }));
          composerAttachments.migrate(key, dest);
        }
        place(pane, dest, undefined, false);
      }
    } finally { pendingBranches.current.delete(key); }
  }
  // Stable ref-backed pane chrome so streaming in Pane A never re-renders memoized Pane B.
  const listRef = useRef<HTMLDivElement>(null);
  function revealSession(pane: PaneId) {
    const target = allTrackedRows.find(pane === 'a' ? isSelectedRow : isSplitRow);
    setSidebarOpen(true);
    setQuery('');
    if (target && sidebarFilter !== 'all' && sidebarFilter !== target.provider) setSidebarFilter('all');
    setReveal({ pane });
  }
  const revealProvider = reveal?.key ? allTrackedRows.find(reveal.pane === 'a' ? isSelectedRow : isSplitRow)?.provider : undefined;
  const revealKey = reveal?.pane === 'a' ? primaryKey : paneBKey;
  useLayoutEffect(() => {
    if (!reveal || loading) return;
    if (reveal.key) {
      if (reveal.key !== revealKey) { setReveal(null); return; }
      // A cold thread can appear after the session index or a websocket update.
      if (!revealProvider) return;
      if (sidebarFilter !== 'all' && sidebarFilter !== revealProvider) { setSidebarFilter('all'); return; }
    }
    // Wait for the tree to unfold. Scroll only the list, never the transcript or window.
    const frame = requestAnimationFrame(() => {
      setReveal(null);
      const list = listRef.current;
      const row = list?.querySelector<HTMLElement>(`[data-session-pane="${reveal.pane}"]`);
      if (!list || !row) {
        onToast(L(ko, 'This session is not in the list.', '목록에서 이 세션을 찾을 수 없습니다.'));
        return;
      }
      const inbox = list.querySelector<HTMLElement>('[data-session-inbox]');
      const covered = inbox?.offsetHeight ?? 0;
      const rect = row.getBoundingClientRect();
      const top = list.getBoundingClientRect().top;
      const project = row.closest('[data-session-project]')?.getBoundingClientRect();
      // Include the folder heading whenever the heading and row can both fit below the sticky inbox.
      const start = project && rect.bottom - project.top + 12 < list.clientHeight - covered ? project.top : rect.top;
      list.scrollTop += (start + rect.bottom - list.clientHeight - covered) / 2 - top;
      const reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
      row.animate?.([{ boxShadow: 'inset 0 0 0 2px var(--signal)' }, { boxShadow: 'inset 0 0 0 2px transparent' }],
        { duration: 1400, easing: reduced ? 'steps(1, end)' : 'ease-in' });
    });
    return () => cancelAnimationFrame(frame);
  }, [reveal, revealKey, revealProvider, sidebarFilter, setSidebarFilter, loading, ko, onToast]);

  const opsRef = useRef({ revealSession, toggleSide, runLocal, openNewChat, setPrimaryKey, setSecondaryKey, setSplitOpen, setFocusedPane, setSideKey, setDiffOpen, setSidebarOpen });
  useLayoutEffect(() => { opsRef.current = { revealSession, toggleSide, runLocal, openNewChat, setPrimaryKey, setSecondaryKey, setSplitOpen, setFocusedPane, setSideKey, setDiffOpen, setSidebarOpen }; });
  const chromeA = usePaneChrome('a', primaryKey, splitOpen, focus, find, sideKey, diffOpen, privateDrafts, sidebarOpen, wide, toggleWide, closeFind, openFind, panes, opsRef);
  const chromeB = usePaneChrome('b', paneBKey, splitOpen, focus, find, sideKey, diffOpen, privateDrafts, sidebarOpen, wide, toggleWide, closeFind, openFind, panes, opsRef);
  const navigateArchive = useCallback((fromKey: string, liveKey: string) => {
    const now = panes.current, dest = now.primaryKey === fromKey ? 'a' : now.splitOpen && now.secondaryKey === fromKey ? 'b' : null;
    if (dest) place(dest, liveKey, fromKey, false); // the user may be typing in the other pane by now
  }, [place]);
  const newChatInA = useCallback((p?: ProviderKind) => { if (panes.current.splitOpen) setFocusedPane('a'); opsRef.current.openNewChat(p); }, []);
  const newChatInB = useCallback((p?: ProviderKind) => { if (panes.current.splitOpen) setFocusedPane('b'); opsRef.current.openNewChat(p); }, []);
  const sideSource = sideVisible ? sourceFor(sideKey) : undefined, sideThread = sideChatThreadId ? stream.snapshotsById[sideChatThreadId]?.thread : undefined;
  const sideCanStop = sideThread?.active_turn_id && canInterrupt(capFor(sideThread)), sideError = (sideChatThreadId && stream.errorsById[sideChatThreadId]) || stream.connectionError || sideThread?.last_error;
  function renderPane(pane: PaneId) {
    const key = pane === 'a' ? primaryKey : paneBKey, chrome = pane === 'a' ? chromeA : chromeB, lid = liveIdOf(key);
    const paneAgyId = pane === 'a' ? agyIdA : agyIdB;
    const paneSwarm = paneAgyId && swarmBySessionId[paneAgyId]?.available ? swarmBySessionId[paneAgyId] : undefined;
    if (key && lid) {
      return <LivePane key={pane + key} paneKey={key} threadId={lid} workspace={workspace} chrome={chrome} snapshot={stream.snapshotsById[lid] ?? null} synchronized={!!stream.synchronizedById[lid]}
        streamError={stream.errorsById[lid] || stream.connectionError} listedThread={threadById.get(lid)} draft={draftsByKey[key] ?? ''} queued={queuedTurnsByKey[key]} priorMessages={priorMessagesByThreadId[lid]} boundary={boundaryByThreadId.get(lid)}
        deepLinkNonce={deepLinkThread?.threadId === lid ? deepLinkThread.nonce : 0} agySessionId={paneAgyId ?? undefined} swarm={paneSwarm}/>;
    }
    const summary = key ? sessionByKey.get(key) : undefined;
    if (key && summary) {
      const linked = linkedThreads.get(key);
      return <ArchivePane key={pane + key} paneKey={key} summary={summary} linkedThread={linked} accountSwitched={linked && stream.snapshotsById[linked.thread_id]?.account_switched}
        workspace={workspace} chrome={chrome} draft={draftsByKey[key] ?? ''} queued={queuedTurnsByKey[key]} navigate={navigateArchive} onDiff={setArchiveDiff} agySessionId={paneAgyId ?? undefined} swarm={paneSwarm}/>;
    }
    return <EmptyPane key={pane + ':empty'} chrome={chrome} ko={ko} loading={loading} counts={counts} cookProvider={cookProvider} onNewChat={pane === 'a' ? newChatInA : newChatInB}/>;
  }
  function sessionCard(row: ChatRow) {
    const key = row.thread ? 'live:' + row.thread.thread_id : row.key;
    const selected = isSelectedRow(row) || isSplitRow(row);
    const pane = isSelectedRow(row) ? 'a' : isSplitRow(row) ? 'b' : focus;
    const active = row.state === 'running' || row.state === 'streaming' || row.state === 'approval';
    return <div key={key} className={'mb-1 rounded-[7px] border p-1 ' + (selected ? 'border-[var(--border-strong)] bg-[var(--surface)]' : 'border-transparent')}>
      <div className="flex items-center gap-1">
        <button type="button" aria-current={selected || undefined} data-session-pane={selected ? pane : undefined} className="flex min-w-0 flex-1 cursor-pointer items-center gap-2 rounded-[5px] px-1 py-1.5 text-xs hover:bg-[var(--surface-hover)]"
          onClick={() => openRow(row, pane)}>
          <ProviderMark provider={row.provider} size={14}/>
          <span className="truncate">{agentLabels.get(key) ?? (privacy ? providerStyle[row.provider].short : row.title || providerStyle[row.provider].short)}</span>
          {active && <StatusDot decorative status={row.approvals ? 'needs_you' : 'working'}/>}
        </button>
        <ToolBtn label={L(ko, 'Open in split', '분할 창에서 열기')} onClick={() => openRow(row, 'b')}><Columns2 size={12}/></ToolBtn>
      </div>
    </div>;
  }
  const cookPill = 'inline-flex h-[22px] min-w-0 shrink overflow-hidden items-center gap-1 rounded-[4px] border border-[var(--border-strong)] bg-[var(--surface)] px-1.5 text-[10.5px] font-medium text-[var(--ink-secondary)]';
  const canSwitchTop = !presentationMode && topAccount?.has_credentials && !topAccount.is_active_local, activate = { codex: onActivateCodex, claude: onActivateClaude, antigravity: onActivateAntigravity };
  const topLabel = presentationMode && top ? providerStyle[top.provider].short : maskIdentity(top?.label, privacy);
  const cookHint = top ? `${L(ko, 'Cook order', '소진 순서')} #1 · ${topLabel} · ${quotaHint}` : '';
  const cookCode = top ? (top.provider === 'codex' ? 'CDX' : top.provider === 'claude' ? 'CLD' : 'AGY') : '';
  const cookBody = top && <><Flame size={11} aria-hidden="true" className="shrink-0 text-[var(--signal)]"/><strong className="font-mono-num font-bold text-[var(--ink)]">#1</strong><span className="shrink-0 font-mono text-[10px] font-semibold text-[var(--ink)]">{cookCode}</span><span className="truncate font-mono-num text-[10px]">· {topRemaining}</span></>;
  return <div ref={rootRef} data-session-workspace className="relative flex min-h-0 flex-1 w-full overflow-hidden" style={{ backgroundColor: 'var(--surface)', ...resize.hostStyle }}>
    {(apiLaunchError || apiLaunchBusy) && <div role={apiLaunchError ? 'alert' : 'status'} className={`absolute inset-x-3 top-2 z-30 mx-auto flex w-fit items-center gap-3 ${warnBox}`}>
      {apiLaunchError ? <>{L(ko, 'Could not start the API credit chat.', 'API 크레딧 대화를 시작하지 못했습니다.')}
        <button type="button" className="font-semibold underline" onClick={() => void launchApiSession(apiLaunchError.request, apiLaunchError.cwd)}>{L(ko, 'Retry', '다시 시도')}</button>
        <button type="button" aria-label={L(ko, 'Dismiss notification', '알림 닫기')} onClick={() => setApiLaunchError(null)}><X size={14}/></button>
      </> : L(ko, 'Opening API credit chat…', 'API 크레딧 대화 여는 중…')}
    </div>}
    <aside data-session-sidebar aria-label={L(ko, 'Sessions', '통합 세션')} aria-hidden={!sidebarOpen} inert={!sidebarOpen} className={'shrink-0 overflow-hidden motion-reduce:transition-none ' + (resize.dragging ? '' : 'transition-[width] duration-150 ease-out')} style={{ width: sidebarOpen ? `var(${SIDEBAR_WIDTH_VAR})` : 0 }}>
      <div className="flex h-full flex-col border-r border-[var(--border)] bg-[var(--bg)]" style={{ width: `var(${SIDEBAR_WIDTH_VAR})` }}>
        <div className="flex h-11 shrink-0 items-center gap-1 border-b border-dashed border-[var(--border)] px-2">
          <ToolBtn label={L(ko, 'Close sidebar', '사이드바 닫기')} title={L(ko, 'Close sidebar (⌘\\)', '사이드바 닫기 (⌘\\)')} onClick={() => setSidebarOpen(false)} className={barTool}><PanelLeftClose size={16}/></ToolBtn>
          <h2 className="shrink-0 pr-0.5 font-mono text-[11.5px] font-bold uppercase tracking-[0.06em] text-[var(--ink)]">{L(ko, 'Sessions', '세션')}</h2>
          {top && (canSwitchTop ? <button type="button" onClick={() => activate[topAccount.provider](topAccount)} title={cookHint + L(ko, ' — click to switch', ' — 눌러서 전환')} className={cookPill + ' cursor-pointer transition-colors hover:border-[var(--signal)] hover:bg-[var(--surface-hover)]'}>{cookBody}</button> : <span title={cookHint} className={cookPill}>{cookBody}</span>)}
          <div className="ml-auto flex shrink-0 items-center">
            <ToolBtn label={L(ko, 'Show background agents', '에이전트 작업 표시')} pressed={showAgents} onClick={() => setShowAgents(v => !v)} className={barTool + ' aria-pressed:bg-[var(--surface-hover)] aria-pressed:text-[var(--ink)]'}><Bot size={14}/></ToolBtn>
            <ToolBtn label={L(ko, 'Refresh', '새로고침')} disabled={refreshing} onClick={() => { void loadSessions(true); void stream.refresh(true); if (isDeepQuery) setSearchNonce(n => n + 1); }} className={barTool}><RefreshCw size={13} className={refreshing ? 'animate-spin' : ''}/></ToolBtn>
            {!presentationMode && !privacy && <PeerSessions className={barTool} ko={ko}/>}
            <ToolBtn label={L(ko, 'Mobile Pair', '모바일 페어링')} onClick={onOpenPairing} className={barTool}><Smartphone size={13}/></ToolBtn>
          </div>
        </div>
        <div className="@container flex items-center gap-1.5 px-2.5 py-2.5">
          <div className="te-well flex h-[30px] min-w-0 flex-1 items-center gap-1.5 rounded-[6px] px-1.5 transition-shadow focus-within:border-[var(--ink-muted)] focus-within:ring-2 focus-within:ring-[var(--ink)]/10">
            {!presentationMode && <label className="relative flex h-full shrink-0 cursor-pointer items-center gap-0.5 border-r border-[var(--border)] pr-1 text-[11px] font-medium text-[var(--ink-secondary)] hover:text-[var(--ink)] focus-within:text-[var(--signal)]">
              <span aria-hidden="true">{searchScopes[scope][ko ? 0 : 1]}</span><ChevronDown size={11} aria-hidden="true"/>
              <select aria-label={L(ko, 'Search in', '검색 범위')} value={scope}
                onChange={e => { setScope(readSearchScope(e.target.value)); searchInputRef.current?.focus(); }}
                className="absolute inset-0 h-full w-full cursor-pointer opacity-0">
                {Object.entries(searchScopes).map(([value, labels]) => <option value={value} key={value}>{labels[ko ? 0 : 1]}</option>)}
              </select>
            </label>}
            <input ref={searchInputRef} type="text" disabled={presentationMode} value={presentationMode ? '' : query} onChange={e => setQuery(e.target.value)} {...searchEscape}
              aria-label={L(ko, 'Search sessions', '세션 검색')} placeholder={L(ko, 'Search', '검색')} aria-keyshortcuts="Meta+Shift+F" className="min-w-0 flex-1 bg-transparent text-xs text-[var(--ink)] outline-none placeholder:text-[var(--ink-muted)] focus-visible:outline-none"/>
            {searching && (deepSearchFailed
              ? <button type="button" onClick={() => setSearchNonce(n => n + 1)} className="shrink-0 cursor-pointer font-mono-num text-[10.5px] font-semibold text-[var(--signal)] underline">{L(ko, 'Retry', '재시도')}</button>
              : <span aria-live="polite" className="hidden @[235px]:block shrink-0 font-mono-num text-[10.5px] text-[var(--ink-muted)]">{L(ko, String(found), `${found}건`)}</span>)}
            {query && <ToolBtn label={L(ko, 'Clear search', '검색 지우기')} onClick={() => { setQuery(''); searchInputRef.current?.focus(); }} className="-mr-1 shrink-0 cursor-pointer rounded-[4px] p-0.5 text-[var(--ink-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]"><X size={13}/></ToolBtn>}
          </div>
          <button type="button" disabled={presentationMode} onClick={() => openNewChat()} aria-label={L(ko, 'New agent', '새 에이전트')} title={L(ko, 'New agent (⌘N)', '새 에이전트 (⌘N)')} className="te-key-signal inline-flex h-[30px] shrink-0 cursor-pointer items-center gap-1 rounded-[6px] px-2 text-[11.5px] font-semibold"><Plus size={13} strokeWidth={2.5} aria-hidden="true"/><span className="hidden @[340px]:inline">{L(ko, 'New agent', '새 에이전트')}</span></button>
        </div>
        {!presentationMode && nextAttention && <button type="button" onClick={() => openRow(nextAttention, focus)}
          className="mx-3 flex min-h-7 shrink-0 cursor-pointer items-center justify-between rounded-md px-2 text-[11.5px] font-medium text-[var(--warn-ink)] hover:bg-[var(--surface-hover)]">
          <span>{ko ? '확인 필요' : 'Needs you'} · {attentionRows.length}</span><span>{ko ? (attentionRows.length > 1 ? '다음으로' : '바로가기') : (attentionRows.length > 1 ? 'Next' : 'Go to')} ↗</span>
        </button>}
        {!presentationMode && <SessionListPicker ko={ko} view={listView} onChange={setListView}/>}
        <div ref={listRef} key={listView} className="min-h-0 flex-1 overflow-y-auto px-2 pb-3">
          {loading ? <p className="py-10 text-center text-xs text-[var(--ink-muted)]">{L(ko, 'Loading sessions...', '세션 불러오는 중...')}</p> : presentationMode ? rows.map(sessionCard) : (
            <OrcaHerdrSidebar revealRequest={reveal} view={listView} rows={rows} unreadDoneIds={unreadDone} searching={searching} filter={sidebarFilter} onFilterChange={setSidebarFilter} ko={ko} privacy={privacy} isSelected={isSelectedRow} isSplit={isSplitRow}
              onMarkRead={markRowRead} onMarkAllRead={markAllRead}
              onOpen={r => openRow(r, focus)} onOpenSplit={r => openRow(r, 'b')} onOpenNative={s => void openNativeWithToast({ provider: s.provider, resumeId: s.resume_id, cwd: s.cwd, ko, privacyRef, onToast }).catch(toastErr)}
              onNewChat={openNewChat} newChatProvider={cookProvider} onRemoveWorktree={root => {
                if (stream.threads.some(t => isActiveThread(t) && !!t.cwd && (t.cwd === root || t.cwd.startsWith(root + '/')))) { onToast(L(ko, 'Cannot remove a worktree while an agent is running in it.', '실행 중인 에이전트가 있어 Worktree를 삭제할 수 없습니다.')); return; }
                const lbl = privacyRef.current ? L(ko, 'worktree', '워크트리') : baseName(root) || root;
                if (!window.confirm(L(ko, `Remove isolated Git worktree (${lbl})?\nUncommitted changes will be discarded.`, `격리된 Git Worktree(${lbl})를 삭제할까요?\n미커밋 변경 사항도 함께 정리됩니다.`))) return;
                void api.removeWorktree(root).then(() => { gitCache.clear(); void loadSessions(false); onToast(L(ko, `Removed Git worktree (${lbl}).`, `Git Worktree(${lbl})를 정리했습니다.`)); }).catch(toastErr);
              }}/>
          )}
        </div>
      </div>
    </aside>
    {sidebarOpen && <SidebarResizeHandle resize={resize} ko={ko}/>}
    <div ref={splitHost} className="h-full min-h-0 min-w-0 flex-1">
      <main className={'ws-split-grid h-full w-full min-h-0 min-w-0 overflow-hidden' + (splitOpen ? bothVisible ? ' is-split is-wide' : ' is-split' : '')}>
        <div data-pane="a" className={'grid h-full min-h-0 min-w-0 overflow-hidden' + (splitOpen && focus !== 'a' ? ' ws-pane-unfocused' : '')}>{renderPane('a')}</div>
        {splitOpen && bothVisible && <RightPanelResize panel="split" ko={ko}/>}
        {splitOpen && <div data-pane="b" className={'ws-pane-b grid h-full min-h-0 min-w-0 overflow-hidden' + (focus !== 'b' ? ' ws-pane-unfocused' : '')}>{renderPane('b')}</div>}
      </main>
    </div>
    {sideVisible && sideSource && !usesNativeApi(sideSource.settings) && <Suspense fallback={null}>
      <SideChatPanel key={sidePanel?.id} ko={ko} privacy={privacy} mainTitle={sideSource.title} provider={sideSource.provider} session={sideSession ?? emptySideChat}
        draft={sideDrafts[sideKey] ?? ''} setDraft={text => { command.forget('side:' + sideKey); setChatDrafts(p => ({ ...p, sideDrafts: { ...p.sideDrafts, [sideKey]: text } })); }}
        snapshot={sideChatThreadId ? stream.snapshotsById[sideChatThreadId] : undefined} error={sideError ? errText(sideError, ko) : undefined}
        busy={sideBusy.has(sideKey)} ready={stream.connected && (!sideChatThreadId || !!stream.synchronizedById[sideChatThreadId])}
        onSend={p => sendSide(sideKey, p)} onStop={sideThread && sideCanStop ? () => void interruptThread(command, sideThread, ko).catch(toastErr) : undefined}
        onInsert={ans => { if (privacyRef.current) return; insertIntoComposer(ans, 'side'); queueApi.maskDraft(sideKey); rootRef.current?.querySelector<HTMLTextAreaElement>(`[data-pane="${focus}"] textarea[data-composer]`)?.focus(); }}
        onError={toastErr} onClear={() => {
          setSideSessions(p => ({ ...p, [sideKey]: emptySideChat }));
          closeTemporarySide(sideSession);
        }} onClose={() => setSideKey(null)} onPromote={() => void promoteSide(sideKey).catch(toastErr)}/>
    </Suspense>}
    {diffOpen && !sideVisible && !privacy && <div data-provider-skin={focusSnapshot?.thread.provider} className="contents">
      <DiffPanel key={focusKey ?? 'none'} threadKey={focusKey ?? undefined} drafts={diffDrafts} diff={focusDiff} {...{ truncated: !focusTurnDiff && !!shownGitDiff?.truncated }} ko={ko} onClose={() => setDiffOpen(false)} onCommentLine={focusKey ? commentOnLine : undefined}/>
    </div>}
    {!presentationMode && newChatSeed && <NewChatModal work={work} pane={focus} key={newChatSeed.draftKey ?? 'handoff'} seed={newChatSeed} ko={ko} privacy={privacy} capabilities={stream.capabilities} connectionError={stream.connectionError}
      observedModels={observedModels} creditControlsFor={creditControlsFor} cookProvider={cookProvider} recentCwds={recentCwds} command={command}
      initialPrompt={newChatPrompt(newChatSeed.prompt, launchDrafts.current.get(newChatSeed.draftKey ?? '')?.prompt ?? '', privacy)}
      onDraftChange={draft => {
        const key = newChatSeed.draftKey;
        if (privacy || !key) return;
        if (draft.prompt) launchDrafts.current.set(key, draft);
        else launchDrafts.current.delete(key);
      }}
      onClose={saved => { if (saved && !newChatSeed.fromHandoff) lastNewSettings.current = saved; setNewChatSeed(null); }}
      onCreated={(thread, saved) => { if (!newChatSeed.fromHandoff) lastNewSettings.current = saved;
        if (newChatSeed.draftKey) launchDrafts.current.delete(newChatSeed.draftKey);
        stream.remember(thread); const pane = panes.current.focus; typing = { pane, at: [0, 0], created: true }; place(pane, 'live:' + thread.thread_id, undefined, false); setNewChatSeed(null); }} onError={toastErr}/>}
    {swarmModalSessionId && <Suspense fallback={null}>
      <SwarmBoardModal
        sessionId={swarmModalSessionId}
        ko={ko}
        privacy={privacy}
        initialSnapshot={swarmBySessionId[swarmModalSessionId] ?? null}
        onSnapshot={snap => setSwarmBySessionId(prev => ({ ...prev, [swarmModalSessionId]: snap }))}
        onClose={() => setSwarmModalSessionId(null)}
        onOpenConversation={openAntigravityConversation}
        onOpenInNativeApp={!presentationMode ? () => {
          const s = sessionByKey.get(`antigravity:${swarmModalSessionId}`);
          void openNativeWithToast({ provider: 'antigravity', resumeId: s?.resume_id ?? swarmModalSessionId, cwd: s?.cwd, ko, privacyRef, onToast }).catch(toastErr);
        } : undefined}
      />
    </Suspense>}
  </div>;
}

function archiveItems(detail: SessionDetail): ChatItem[] {
  return detail.items?.length ? detail.items : detail.messages.map((m, i) => ({
    kind: 'message', role: m.role, id: 'message:' + i, text: m.text, timestamp: m.timestamp ?? '',
  }));
}

function NewChatModal({ work, pane, seed, initialPrompt, onDraftChange, ko, privacy, capabilities, connectionError, observedModels, creditControlsFor, cookProvider, recentCwds, command, onClose, onCreated, onError }: {
  work: WorkspaceWork; pane: PaneId; seed: NewChatSeed; initialPrompt: string; onDraftChange: (draft: LaunchDraft) => void; ko: boolean; privacy: boolean; capabilities: ProviderCapabilities[]; connectionError: string; observedModels: string[];
  creditControlsFor: (s: ProviderSettings) => CreditControls; cookProvider?: ProviderKind; recentCwds: string[];
  command: ReturnType<typeof useCommandId>; onClose: (s?: ProviderSettings) => void; onCreated: (t: HarnessThreadSummary, s: ProviderSettings) => void; onError: (e: unknown) => void;
}) {
  const guard = useComposerGuard(), [sendKey] = useComposerSendKey(), startKey = sendKeyLabel(sendKey), [settings, setSettings] = useState<ProviderSettings>(() => seed.settings ?? defaultSettingsFor(seed.provider ?? 'codex'));
  const [cwd, setCwd] = useState(seed.cwd ?? ''), [cwdError, setCwdError] = useState(seed.error ?? ''), [prompt, setPrompt] = useState(initialPrompt);
  const promptField = useRef<HTMLTextAreaElement>(null);
  useEffect(() => () => command.forget('new'), [command]);
  useLayoutEffect(() => { const el = promptField.current; if (el?.value) el.setSelectionRange(el.value.length, el.value.length); }, []);
  const [isolate, setIsolate] = useState(Boolean(seed.isolate)), [starting, setStarting] = useState(false), [slowWorktree, setSlowWorktree] = useState(false), [gitCwd, setGitCwd] = useState(() => seed.cwd?.trim() ?? ''), typedCwd = cwd.trim();
  useEffect(() => {
    if (!starting || !isolate) { setSlowWorktree(false); return; }
    const t = window.setTimeout(() => setSlowWorktree(true), 1200);
    return () => clearTimeout(t);
  }, [starting, isolate]);
  const { pickingFolder, pickFolder } = useWorkspaceFolderPicker(!privacy);
  const [gitRevision, setGitRevision] = useState(0);
  const chooseCwd = (dir: string) => {
    setCwd(dir); setGitCwd(dir.trim()); setCwdError(''); setGitRevision(v => v + 1);
  };
  const browseFolder = async () => {
    if (starting || pickingFolder || privacy) return;
    try {
      const res = await pickFolder({
        initialCwd: typedCwd || recentCwds[0],
        prompt: L(ko, 'Choose a project folder', '에이전트를 시작할 프로젝트 폴더를 선택하세요'),
      });
      if (!res.cancelled && res.picked) chooseCwd(res.picked);
    } catch (e) {
      setCwdError(folderPickerBusy(e)
        ? L(ko, 'A folder picker is already open. Finish or cancel it, then try again.', '열려 있는 폴더 선택창에서 선택하거나 취소한 뒤 다시 시도해 주세요.')
        : L(ko, 'Could not open the folder picker. Try again or enter a path.', '폴더 선택창을 열지 못했습니다. 다시 시도하거나 경로를 입력해 주세요.'));
    }
  };
  useEffect(() => { const t = window.setTimeout(() => setGitCwd(typedCwd), 250); return () => clearTimeout(t); }, [typedCwd]);
  const cap = capForSettings(capabilities.find(c => c.provider === settings.provider), settings), git = useGitStatus(gitCwd || null, gitRevision);
  // Keep the project and isolation choice with the unsent prompt, even if recent projects reorder.
  useLayoutEffect(() => {
    onDraftChange({ prompt, cwd, isolate, provider: settings.provider });
  }, [prompt, cwd, isolate, settings.provider, onDraftChange]);
  const canIsolate = !!git?.is_git_repo && git.has_commits !== false && gitCwd === typedCwd, checkingGit = !!typedCwd && (gitCwd !== typedCwd || git === undefined), isoBlocked = isolate && !canIsolate;
  const submitting = useRef(false);
  const submit = async () => {
    if (submitting.current || starting || pickingFolder || !cap?.available || isoBlocked) return;
    submitting.current = true;
    setStarting(true); setCwdError('');
    try {
      const body: CreateHarnessThreadRequest = { provider: settings.provider, cwd: typedCwd || undefined, create_worktree: isolate || undefined, initial_prompt: prompt.trim() || undefined, settings };
      onCreated(await command('new', body, command_id => createSessionThread({ ...body, command_id })), settings);
    } catch (e) { const raw = errorMessage(e); if (WS_ERRS.some(c => raw.includes(c))) setCwdError(errText(raw, ko)); else onError(e); }
    finally { submitting.current = false; setStarting(false); }
  };
  useEscape(true, () => onClose(settings), () => starting);
  return <ModalShell framed labelledBy="new-chat-title" canClose={() => !starting} className="max-w-lg" onClose={() => onClose(settings)}>
    <div className="flex shrink-0 items-center justify-between border-b border-dashed border-[var(--border)] px-5 py-3.5">
      <div>
        <span className="te-label">{L(ko, '02 · LAUNCH AGENT', '02 · 에이전트 시작')}</span>
        <h3 id="new-chat-title" className="mt-0.5 text-sm font-semibold tracking-[-0.01em]">{L(ko, 'New agent', '새 에이전트')}</h3>
        <p className="mt-0.5 text-[11px] text-[var(--ink-muted)]">{L(ko, 'Pick a provider, a project and a model.', '제공자 · 프로젝트 · 모델을 고르면 바로 시작합니다.')}</p>
      </div>
      <CloseButton label={L(ko, 'Close', '닫기')} disabled={starting} onClick={() => onClose(settings)}/>
    </div>
    <form {...guard.formEvents} onSubmit={e => guard.submit(e, () => void submit())} className="min-h-0 space-y-4 overflow-y-auto p-5">
      <div className="grid grid-cols-3 gap-2">{providerOrder.map(id => (
        <button key={id} type="button" aria-pressed={settings.provider === id} style={accentStyle(id)} disabled={starting} onClick={() => setSettings(defaultSettingsFor(id))}
          className="relative flex cursor-pointer items-center justify-center gap-2 rounded-[8px] border border-[var(--border)] py-2.5 text-xs font-medium text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] aria-pressed:border-[var(--accent)] aria-pressed:bg-[color-mix(in_srgb,var(--accent)_8%,transparent)] aria-pressed:font-semibold aria-pressed:text-[var(--ink)]">
          <ProviderMark provider={id} size={15} className="text-[var(--ink)]"/><span>{providerStyle[id].short}</span>
          {cookProvider === id && <span title={L(ko, 'First in cook order', '소진 순서 1순위')} className="absolute -top-2 right-2 inline-flex items-center gap-0.5 rounded-[4px] bg-[var(--signal)] px-1.5 font-mono-num text-[9px] font-bold leading-4 text-[var(--signal-ink)]"><Flame size={9} aria-hidden="true"/>#1</span>}
        </button>
      ))}</div>
      <ProviderControlsBar settings={settings} cap={cap} onChange={setSettings} ko={ko} privacy={privacy} allowModelInput observedModels={observedModels} disabled={starting} billingDisabled={starting} {...creditControlsFor(settings)}/>
      <AvailabilityBanner cap={cap} ko={ko} privacy={privacy} onError={onError}/>
      {!cap && <p role="status" className="text-xs">{connectionError ? L(ko, 'Live connection unavailable. Check that nocap is running.', '라이브 연결을 사용할 수 없습니다.') : L(ko, 'Connecting…', '연결 중…')}</p>}
      <div className="space-y-1.5">
        <label htmlFor="new-chat-cwd" className="flex items-center gap-1.5 text-[11px] font-medium text-[var(--ink-secondary)]"><FolderOpen className="h-3.5 w-3.5"/>{usesNativeApi(settings) ? L(ko, 'Project folder (required)', '프로젝트 폴더 (필수)') : L(ko, 'Project folder (optional)', '프로젝트 폴더 (선택)')}</label>
        <div className="flex items-center gap-1.5">
          <input id="new-chat-cwd" type={privacy ? 'password' : 'text'} autoComplete="off" disabled={starting || pickingFolder} value={cwd} onChange={e => { setCwd(e.target.value); setCwdError(''); }} placeholder="~/Documents/my-project"
            aria-required={usesNativeApi(settings)} aria-invalid={!!cwdError} aria-describedby={cwdError ? 'new-chat-cwd-error' : undefined} className={fieldCls + ' min-w-0 flex-1 font-mono-num aria-invalid:border-[var(--danger-border)]'}/>
          <button type="button" disabled={starting || pickingFolder || privacy} onClick={() => void browseFolder()}
            title={privacy ? L(ko, 'Turn off privacy mode to browse folders.', '프라이버시 모드를 끄면 폴더 탐색기를 열 수 있습니다.') : L(ko, 'Browse…', '폴더 선택…')}
            className="te-key inline-flex shrink-0 cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 py-1.5 text-xs font-semibold disabled:cursor-not-allowed disabled:opacity-45">
            <FolderOpen className="h-3.5 w-3.5 shrink-0" aria-hidden="true"/><span>{pickingFolder ? L(ko, 'Opening…', '열리는 중…') : L(ko, 'Browse…', '폴더 선택…')}</span>
          </button>
        </div>
        {cwdError && <p id="new-chat-cwd-error" role="alert" className="text-[11px] text-[var(--danger-ink)]">{cwdError}</p>}
        {recentCwds.length > 0 && !privacy && <div className="flex flex-wrap gap-1 pt-0.5">{recentCwds.slice(0, 5).map(dir => <button key={dir} type="button" disabled={starting || pickingFolder} aria-pressed={cwd === dir} onClick={() => chooseCwd(dir)} title={dir} className="cursor-pointer rounded-[5px] border border-[var(--border)] px-2 py-0.5 font-mono text-[10.5px] text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] aria-pressed:border-transparent aria-pressed:bg-[var(--btn-primary-bg)] aria-pressed:text-[var(--btn-primary-ink)]">{baseName(dir) || dir}</button>)}</div>}
        {gitCwd === typedCwd && git?.is_git_repo && git.has_commits === false && <p role="status" className="text-[11px] text-[var(--warn-ink)]">{harnessErrors.git_repo_has_no_commits[ko ? 1 : 0]}</p>}
        {gitCwd === typedCwd && typedCwd && git === null && <p role="status" className="flex items-center gap-2 text-[11px] text-[var(--warn-ink)]">
          {L(ko, 'Could not check Git status.', 'Git 상태를 확인하지 못했습니다.')}
          <button type="button" className="underline" disabled={starting || pickingFolder} onClick={() => setGitRevision(v => v + 1)}>{L(ko, 'Retry', '다시 확인')}</button>
        </p>}
        {isoBlocked && !checkingGit && (!typedCwd || (git != null && !git.is_git_repo)) && <p role="status" className="text-[11px] text-[var(--warn-ink)]">{L(ko, 'Choose a Git folder with a commit, or uncheck isolation.', '커밋이 있는 Git 폴더를 선택하거나 격리 옵션을 해제해 주세요.')}</p>}
        {!starting && !pickingFolder && <WorkspaceConflict work={work} pane={pane} ko={ko} privacy={privacy} cwd={typedCwd}
          git={gitCwd === typedCwd ? git : undefined} isolated={isolate} onLeave={() => onClose(settings)}/>}
        {(canIsolate || isolate) && <label className="mt-1 flex cursor-pointer items-start gap-2.5 rounded-[8px] border border-[var(--border)] px-3 py-2.5 hover:bg-[var(--surface-hover)] has-[:checked]:border-[var(--border-strong)] has-[:checked]:bg-[var(--surface-subtle)]">
          <input type="checkbox" checked={isolate} disabled={starting || pickingFolder} onChange={e => setIsolate(e.target.checked)} className="mt-0.5 size-3.5 shrink-0 cursor-pointer accent-[var(--ink)]"/>
          <span className="min-w-0"><span className="flex items-center gap-1.5 text-xs font-medium text-[var(--ink)]"><GitBranch size={12} aria-hidden="true" className="shrink-0 text-[var(--ok-ink)]"/>{L(ko, 'Run isolated in a new Git worktree', '새 Git Worktree로 격리 실행')}</span>
            {canIsolate && git && <span className="mt-1 flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-[10.5px] text-[var(--ink-muted)]"><GitBranch size={11} aria-hidden="true" className="shrink-0"/>{L(ko, 'Base', '기준')} <code className="rounded-[4px] bg-[var(--surface-subtle)] px-1 font-mono-num text-[var(--ink-secondary)]">{privacy ? L(ko, 'branch', '브랜치') : git.branch || L(ko, 'detached HEAD', '분리된 HEAD')}</code>{git.dirty_files > 0 && <span className="text-[var(--warn-ink)]">· {L(ko, `${git.dirty_files} uncommitted stay behind`, `미커밋 ${git.dirty_files}개 원본 유지`)}</span>}{git.worktrees.length > 1 && <span>· {L(ko, `${git.worktrees.length} worktrees`, `worktree ${git.worktrees.length}개`)}</span>}</span>}
          </span>
        </label>}
      </div>
      <div className="space-y-1.5">
        <label htmlFor="new-chat-prompt" className="block text-[11px] font-medium text-[var(--ink-secondary)]">{L(ko, 'First prompt (optional)', '첫 프롬프트 (선택)')}</label>
        <textarea id="new-chat-prompt" ref={promptField} rows={3} data-autofocus disabled={starting} value={prompt} onChange={e => setPrompt(e.target.value)} onKeyDown={e => { if (!guard.blocked() && isComposerSendKey(e, sendKey) && (prompt.trim() || e.metaKey || e.ctrlKey)) { e.preventDefault(); e.currentTarget.form?.requestSubmit(); } }} placeholder={L(ko, 'What would you like to cook?', '어떤 작업을 시작할까요?')} className={fieldCls + ' resize-none leading-relaxed'}/>
      </div>
      {starting && slowWorktree && <p role="status" className="flex items-center gap-2 rounded-[6px] border border-[var(--border)] bg-[var(--surface-subtle)] px-3 py-2 text-[11px] text-[var(--ink-secondary)]">
        <RefreshCw className="h-3.5 w-3.5 shrink-0 animate-spin" aria-hidden="true"/>
        <span>{L(ko, 'Preparing isolated Git worktree… Large repositories with many tracked files can take up to a minute.', '새 Git Worktree를 체크아웃하는 중입니다… 추적 파일이 많은 대용량 저장소는 수십 초가 걸릴 수 있습니다.')}</span>
      </p>}
      <div className="flex items-center justify-end gap-2 border-t border-dashed border-[var(--border)] pt-3">
        <span className="mr-auto font-mono text-[10px] text-[var(--ink-muted)]">{sendKey === 'enter' ? L(ko, '↵ start · ⇧↵ new line · Esc close', '↵ 시작 · ⇧↵ 줄바꿈 · Esc 닫기') : L(ko, `${startKey} start · ↵ new line · Esc close`, `${startKey} 시작 · ↵ 줄바꿈 · Esc 닫기`)}</span>
        <button type="button" disabled={starting} onClick={() => onClose(settings)} className="te-key cursor-pointer rounded-[6px] px-3 py-1.5 text-xs font-medium">{L(ko, 'Cancel', '취소')}</button>
        <button type="submit" disabled={starting || pickingFolder || !cap?.available || isoBlocked} className="te-key-signal cursor-pointer rounded-[6px] px-4 py-1.5 text-xs font-semibold disabled:cursor-default disabled:opacity-40">{starting ? L(ko, 'Starting...', '시작 중...') : isolate && checkingGit ? L(ko, 'Checking Git…', 'Git 확인 중…') : isolate ? L(ko, 'Start in worktree', 'Worktree에서 시작') : L(ko, 'Start agent', '에이전트 시작')}</button>
      </div>
    </form>
  </ModalShell>;
}

const EmptyPane = memo(function EmptyPane({ chrome, ko, loading, counts, cookProvider, onNewChat }: { chrome: PaneChrome; ko: boolean; loading: boolean; counts: Record<ProviderKind, number>; cookProvider?: ProviderKind; onNewChat: (p?: ProviderKind) => void }) {
  return <section onPointerDownCapture={chrome.onFocus} onFocusCapture={chrome.onFocus} className="relative flex min-h-0 min-w-0 flex-col bg-[var(--surface)]">
    <PaneHeader chrome={chrome} ko={ko} privacy={false} title={chrome.pane === 'b' ? L(ko, 'Split pane', '분할 창') : L(ko, 'New chat', '새 대화')}/>
    <div className="min-h-0 flex-1 overflow-y-auto px-5 sm:px-8 md:px-10">
      {loading ? <p className="py-24 text-center font-mono text-xs text-[var(--ink-muted)]">{L(ko, 'Loading sessions...', '세션 불러오는 중...')}</p>
        : chrome.pane === 'b' ? <div className="mx-auto flex min-h-[60vh] max-w-xs flex-col items-center justify-center py-12 text-center">
          <Columns2 size={22} aria-hidden="true" className="text-[var(--ink-muted)]"/>
          <h3 className="mt-4 text-[14px] font-semibold tracking-[-0.01em] text-[var(--ink)]">{L(ko, 'Pick a chat to run alongside', '나란히 볼 대화를 고르세요')}</h3>
          <p className="mt-1.5 text-[12px] leading-relaxed text-[var(--ink-muted)]">{L(ko, 'Click a chat in the sidebar, or ⌥+Click / ◫ from anywhere to open it here.', '사이드바에서 대화를 클릭하거나, 어느 창에서든 ⌥+클릭 · ◫ 로 이 창에 엽니다.')}</p>
          <button type="button" onClick={() => onNewChat()} className="te-key mt-5 inline-flex h-[30px] cursor-pointer items-center gap-1 rounded-[6px] pl-2 pr-2.5 text-[11.5px] font-medium"><Plus size={13} aria-hidden="true"/>{L(ko, 'New agent', '새 에이전트')}</button>
        </div> : <WorkspaceLanding ko={ko} order={providerOrder} counts={counts} cookProvider={cookProvider} onNewChat={onNewChat}/>}
    </div>
  </section>;
});

const ArchivePane = memo(function ArchivePane({ workspace, chrome, paneKey, summary, linkedThread, accountSwitched, draft, queued, navigate, onDiff, agySessionId, swarm }: {
  workspace: Workspace; chrome: PaneChrome; paneKey: string; summary: SessionSummary; linkedThread?: HarnessThreadSummary; accountSwitched?: boolean; draft: string; queued?: QueuedTurn[];
  navigate: (fromKey: string, lk: string, steered?: HarnessThreadSummary) => void;
  onDiff: (value: { key: string; diff: string } | null) => void;
  agySessionId?: string; swarm?: SwarmSnapshot;
}) {
  const { ko, privacy, privacyRef, onToast, accounts, command, capabilities, refreshStream, rememberThread, setDraftFor } = workspace;
  const setDraft = useCallback((u: React.SetStateAction<string>) => setDraftFor(paneKey, u), [setDraftFor, paneKey]);
  const { provider, id: sessionId } = summary;
  const [detail, setDetail] = useState<SessionDetail | null>(null), [loadingDetail, setLoadingDetail] = useState(true), [loadError, setLoadError] = useState(false), [launching, setLaunching] = useState(false), [stopping, setStopping] = useState(false);
  const scroll = usePaneScroll(false), mounted = useRef(true), requested = useRef(0), applied = useRef(0), opened = useRef(false), painted = useRef(false);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  // One send, CLI switch or handoff at a time. The ref also stops a second click that lands before `launching` renders.
  const busyRef = useRef(false);
  const begin = () => { if (busyRef.current) return false; busyRef.current = true; setLaunching(true); return true; };
  const end = () => { busyRef.current = false; if (mounted.current) setLaunching(false); };
  const clearStaged = () => workspace.setArchivedSettingsByKey(p => { if (!(paneKey in p)) return p; const rest = { ...p }; delete rest[paneKey]; return rest; });
  const uneditedSettings = useMemo(() => defaultSettingsFor(provider), [provider]);
  const archivedSettings = workspace.archivedSettingsByKey[paneKey] ?? uneditedSettings, settings = linkedThread?.settings ?? archivedSettings;
  // `provider` is the CLI this session belongs to; `cli` is the one that answers next.
  const cli = settings.provider, baseCap = capabilities.find(c => c.provider === provider), agyChat = provider === 'antigravity' && cli === 'antigravity';
  const cap = capForSettings(capabilities.find(c => c.provider === cli), settings), linkedActive = !!linkedThread && isActiveThread(linkedThread), archiveCanSteer = !!steerTurnId(linkedThread, cap);
  const [sendLimited, setSendLimited, switched] = useSendLimit(paneKey, settings, linkedThread, accountSwitched);
  const writer = useWriterNotice(workspace, chrome, cli === 'codex' && !usesNativeApi(settings)
    ? (linkedThread ? linkedThread.native_resume_id : provider === 'codex' ? summary.resume_id : null) : null,
    summary.cwd, draft, linkedActive, linkedThread ? linkedThread.last_error : detail?.last_run_error);
  const agyDesktopOnly = !usesNativeApi(settings) && agyChat && summary.cli_resumable === false, safeCopy = agyChat && !cap?.available && !archiveCanSteer, canContinueInCli = !archiveCanSteer && agyDesktopOnly && !!cap?.available;
  const loadDetail = useCallback(async (fg: boolean) => {
    if (fg) setLoadingDetail(true);
    const seq = ++requested.current;
    try { const res = await api.getSessionDetail(provider, sessionId); if (!mounted.current || seq < applied.current) return; applied.current = seq; setDetail(res); setLoadError(false); setLoadingDetail(false); }
    catch { if (mounted.current && fg && seq > applied.current) { setLoadError(true); setLoadingDetail(false); } }
  }, [provider, sessionId]);
  useEffect(() => { void loadDetail(!opened.current); opened.current = true; }, [summary.updated_at, loadDetail]);
  const liveTranscript = workspace.watchedTranscript && workspace.watchedTranscript.provider === provider && workspace.watchedTranscript.id === sessionId
    ? workspace.watchedTranscript : null;
  const liveRevision = liveTranscript?.revision ?? 0, detailRevision = detail?.revision ?? 0;
  const preferLive = !!liveTranscript && (!detail || liveRevision > detailRevision ||
    (liveRevision === detailRevision && !workspace.watchEnded));
  const richItems = preferLive ? liveTranscript.items : (detail?.items ?? []);
  const diff = useMemo(() => privacy ? '' : turnDiff({ items: richItems }, provider), [privacy, richItems, provider]);
  const itemsSettled = !!detail || !!liveTranscript || loadError; // until then an empty diff only means "not loaded yet"
  useLayoutEffect(() => {
    if (!chrome.diffOpen || (!diff && !itemsSettled)) return;
    onDiff({ key: paneKey, diff }); return () => onDiff(null);
  }, [chrome.diffOpen, diff, itemsSettled, paneKey, onDiff]);
  const latestPlan = preferLive ? (liveTranscript.latest_plan ?? []) : (detail?.latest_plan ?? []);
  const liveStatus = preferLive ? liveTranscript.status : (detail?.summary.status ?? summary.status);
  const liveTurnCompleted = preferLive ? !!liveTranscript.turn_completed : !!(detail?.summary.turn_completed ?? summary.turn_completed);
  const effectiveActiveRun = preferLive ? !!liveTranscript.active_run : !!detail?.active_run;
  const detailIsLive = (liveStatus === 'active' && !liveTurnCompleted) || effectiveActiveRun;
  const activeTurnId = detailIsLive ? richItems[richItems.length - 1]?.turn_id : undefined;
  const wsActive = !!liveTranscript && workspace.connected && !workspace.watchEnded;
  useEffect(() => {
    const sync = () => { if (!document.hidden && !wsActive) void loadDetail(false); };
    const timer = !wsActive && (detailIsLive || workspace.watchEnded)
      ? window.setInterval(sync, detailIsLive ? 2500 : 6000) : undefined;
    window.addEventListener('focus', sync); return () => { clearInterval(timer); window.removeEventListener('focus', sync); };
  }, [detailIsLive, wsActive, workspace.watchEnded, loadDetail]);
  useEffect(() => {
    if (!detail && !liveTranscript) return;
    const first = !painted.current; painted.current = true;
    if (first || scroll.follow.current) { const f = requestAnimationFrame(() => { if (first || scroll.follow.current) scroll.jumpBottom(false); }); return () => cancelAnimationFrame(f); }
    scroll.onScroll();
  }, [detail, liveTranscript, scroll.jumpBottom, scroll.onScroll, scroll.follow]);
  function enterLive(thread: HarnessThreadSummary, msgs: SessionMessage[], boundary?: HistoryBoundary, steered = false) {
    const tid = thread.thread_id, lk = 'live:' + tid; workspace.rememberPrior(tid, msgs);
    workspace.setArchiveLinks(p => (p[paneKey]?.threadId === tid && p[paneKey].capturedAt ? p : { ...p, [paneKey]: { threadId: tid, ...boundary, capturedAt: thread.updated_at } }));
    rememberThreadArchive(tid, paneKey); workspace.migrateKey(paneKey, lk); rememberThread(thread); clearStaged(); navigate(paneKey, lk, steered ? thread : undefined);
  }
  const continueInCli = async (text: string, s = archivedSettings) => {
    const { start, sent } = cliContinuation(text, draft), body: CreateHarnessThreadRequest = { provider: 'antigravity', cwd: summary.cwd ?? undefined, continue_from: { provider: 'antigravity', session_id: sessionId }, settings: s, ...start };
    const t = await command(paneKey, body, command_id => createSessionThread({ ...body, command_id })), lk = 'live:' + t.thread_id;
    rememberThread(t); rememberThreadArchive(t.thread_id, paneKey); workspace.migrateKey(paneKey, lk, sent); clearStaged(); navigate(paneKey, lk);
  };
  /** The open chat is busy: the message waits there as a draft. */
  const parkDraft = (thread: HarnessThreadSummary, msgs: SessionMessage[]) => {
    // Once the view is gone its draft cannot move, so leave its files with it.
    if (!mounted.current) return false;
    enterLive(thread, msgs);
    onToast(L(ko, 'Turn running. Draft moved to live chat.', '현재 턴이 끝나면 보낼 수 있습니다. 초안은 라이브 대화에 있습니다.')); return false;
  };
  // A new API thread has no native resume ID linking it to the archive. Move the draft,
  // files and retry scope there before sending, even if the reply is lost.
  const sendFirstAttachment = async (started: HarnessThreadSummary, msgs: SessionMessage[], turn: ComposedTurn) => {
    const lk = 'live:' + started.thread_id; enterLive(started, msgs);
    // Once Sessions was closed that moves only the chips. Keep the text with them.
    if (!mounted.current) { setDraftFor(lk, p => p || draft, chrome.privateDraft); setDraft(p => (p === draft ? '' : p)); }
    await sendToThread(command, lk, started, cap, turn, ko, false);
    setDraftFor(lk, p => (p === draft ? '' : p)); return true;
  };
  /** Sends to the CLI picked for a chat that is not open. It opens on its own CLI first, so both keep their session in one chat. */
  const sendToPickedCli = async (turn: ComposedTurn, s: ProviderSettings): Promise<boolean> => {
    if (detailIsLive) throw new Notice(L(ko, 'Wait for the running turn to finish, then send.', '실행 중인 턴이 끝난 뒤 보내 주세요.'));
    const source = detail ?? await api.getSessionDetail(provider, sessionId), msgs = withAttachments(source.messages, source.items);
    const body = pickedCliRequest(summary, s, turn);
    const handoff = async () => {
      const started = await command(paneKey, body, command_id => createSessionThread({ ...body, command_id }), { create: body });
      if (body.wait_for_prompt) return sendFirstAttachment(started, msgs, turn);
      setDraft(p => (p === draft ? '' : p)); enterLive(started, msgs, { firstNewTurn: started.active_turn_id, initialPrompt: body.initial_prompt }); return true;
    };
    // A handoff may have succeeded before the response was lost. Replay its id before trying the original CLI.
    if (command.previous(paneKey, body)) return handoff();
    const findOpen = async () => (await api.getHarnessThreads()).find(x => isThreadOf(x, summary));
    let t = await findOpen();
    if (!t && summary.resume_id && baseCap?.available && !s.api_credit_account_id && !(provider === 'antigravity' && summary.cli_resumable === false)) {
      const inferredModel = defaultSettingsFor(provider, summary.model, baseCap).model;
      const body: CreateHarnessThreadRequest = { provider, cwd: summary.cwd ?? undefined, settings: { ...defaultSettingsFor(provider), ...(inferredModel ? { model: inferredModel } : {}) }, resume_id: summary.resume_id };
      try { t = await command(paneKey, body, command_id => createSessionThread({ ...body, command_id })); }
      catch (e) {
        if (errorMessage(e).includes('thread_already_open')) { t = await findOpen(); if (!t) throw e; }
        else if (!(e instanceof HttpError) || e.status >= 500) throw e; // it may have opened after all: a retry finds it
      } // refused: nothing was opened, so hand the transcript over below
    }
    if (t) {
      if (isActiveThread(t) || (t.pending_approval_count ?? 0) > 0) return parkDraft(t, msgs);
      const tid = t.thread_id;
      workspace.setArchiveLinks(p => ({ ...p, [paneKey]: { threadId: tid } })); rememberThread(t); // a retry goes to this thread
      // Settings changed in the composer are what the user saw when sending, so they win over what this CLI last ran with here.
      const baseline = s.provider === provider ? uneditedSettings : defaultSettingsFor(s.provider);
      const edited = JSON.stringify(s) !== JSON.stringify(baseline), moves = t.provider !== s.provider;
      if (moves) { t = await moveToCli(t, s.provider, ko, edited ? { ...s, api_credit_account_id: undefined } : undefined); rememberThread(t); }
      // API credit billing is turned on by itself, never as part of a switch.
      if (edited && (!moves || s.api_credit_account_id)) { t = await api.updateHarnessSettings(tid, s); rememberThread(t); }
      const firstNewTurn = await sendToThread(command, paneKey, t, cap, turn, ko, true);
      setDraft(p => (p === draft ? '' : p)); enterLive(t, msgs, { firstNewTurn }); return true;
    }
    return handoff();
  };
  const handleOpenApp = async (turn?: ComposedTurn, s = linkedThread?.settings ?? archivedSettings): Promise<boolean> => {
    const trimmed = turn?.prompt.trim() ?? '', hasAtt = !!turn?.attachments?.length, hasTurn = !!trimmed || hasAtt;
    const direct = usesNativeApi(s) || s.provider !== 'antigravity' || (cap?.available === true && summary.cli_resumable !== false);
    if (!begin()) return false;
    try {
      // The Antigravity app is writing this conversation; a second agy on it would compete. Opening the app or copying the prompt stays possible.
      if (hasTurn && !linkedThread && detailIsLive && provider === 'antigravity' && (direct || canContinueInCli)) throw new Notice(L(ko, 'Wait for the running turn to finish, then send.', '실행 중인 턴이 끝난 뒤 보내 주세요.'));
      if (turn && hasTurn && !linkedThread && s.provider !== provider) return await sendToPickedCli(turn, s);
      if (turn && hasTurn && canContinueInCli) { await continueInCli(flattenTurn(turn), s); return true; }
      // The live turn may end while the archive loads. Send first, using the history already on screen.
      if (turn && hasTurn && linkedThread && archiveCanSteer) {
        refuseWhileMoving(linkedThread.thread_id, ko);
        await sendToThread(command, paneKey, linkedThread, cap, turn, ko, true);
        setDraft(p => (p === draft ? '' : p)); enterLive(linkedThread, messages, undefined, true); return true;
      }
      if (turn && hasTurn && direct) {
        const source = detail ?? await api.getSessionDetail(provider, sessionId), msgs = withAttachments(source.messages, source.items); let thread = linkedThread;
        if (!thread) {
          if (!usesNativeApi(s) && !summary.resume_id) throw Error(L(ko, 'No native resume ID.', '원본 대화 ID가 없습니다.'));
          const body = archiveTurnRequest(summary, s, trimmed, hasAtt);
          try {
            thread = await startThread(command, paneKey, body);
            if (!hasAtt) { setDraft(p => (p === draft ? '' : p)); enterLive(thread, msgs, { firstNewTurn: thread.active_turn_id, initialPrompt: trimmed }); return true; }
            if (body.wait_for_prompt) return await sendFirstAttachment(thread, msgs, turn);
            workspace.setArchiveLinks(p => ({ ...p, [paneKey]: { threadId: thread!.thread_id } })); rememberThread(thread);
          } catch (err) {
            if (!(err instanceof Error) || !err.message.includes('thread_already_open')) throw err;
            thread = (await api.getHarnessThreads()).find(t => isThreadOf(t, summary));
            if (!thread || thread.provider !== s.provider || thread.settings.api_credit_account_id !== s.api_credit_account_id) throw err;
            // Already open with its own settings: apply the ones picked here before `enterLive` drops them.
            const baseline = s.provider === provider ? uneditedSettings : defaultSettingsFor(s.provider);
            if (!isActiveThread(thread) && JSON.stringify(s) !== JSON.stringify(baseline)) { refuseWhileMoving(thread.thread_id, ko); thread = await api.updateHarnessSettings(thread.thread_id, s); rememberThread(thread); }
          }
        }
        const steerable = !!steerTurnId(thread, cap);
        if (isActiveThread(thread) && !steerable) return parkDraft(thread, msgs);
        refuseWhileMoving(thread.thread_id, ko);
        const firstNewTurn = await sendToThread(command, paneKey, thread, cap, turn, ko, true);
        setDraft(p => (p === draft ? '' : p)); enterLive(thread, msgs, { firstNewTurn }, steerable); return true;
      }
      const prompt = turn && flattenTurn(turn), copied = await openNativeWithToast({ provider, prompt, resumeId: summary.resume_id, cwd: summary.cwd, ko, privacyRef, onToast });
      if (copied && prompt) setDraft(p => (p === draft ? '' : p)); return copied;
    } catch (e) {
      const raw = errorMessage(e);
      if (quotaError(raw) || (e instanceof HttpError && e.status === 429)) setSendLimited(true);
      if (!mounted.current || !writer.report(e)) onToast(failText(e, ko, privacyRef.current));
      return false;
    } finally { end(); }
  };
  const handleStopRun = async () => {
    if (stopping || workspace.presentationMode) return; setStopping(true);
    try {
      if (linkedActive && linkedThread?.active_turn_id && canInterrupt(cap)) { await interruptThread(command, linkedThread, ko); void refreshStream(); return; }
      await api.stopSessionRun({ provider, session_id: sessionId }); if (!mounted.current) return;
      setDetail(p => (p ? { ...p, active_run: false } : p)); onToast(L(ko, 'Stopped active run.', '실행을 중단했습니다.'));
      window.setTimeout(() => { if (mounted.current) void loadDetail(false); }, 500);
    } catch { onToast(L(ko, 'Failed to stop run', '중단 요청 실패')); } finally { if (mounted.current) setStopping(false); }
  };
  const cliLocked = launching || stopping || workspace.presentationMode || (linkedThread ? linkedActive || (linkedThread.pending_approval_count ?? 0) > 0 : detailIsLive);
  const otherClis = (Object.keys(providerStyle) as ProviderKind[]).filter(id => id !== cli && capabilities.find(c => c.provider === id)?.available);
  const switchCli = (next: ProviderKind) => void (async () => {
    if (next === cli || cliLocked || busyRef.current) return;
    if (!linkedThread) { // Only staged: sending does the switch, so a pick never starts a turn.
      if (next === provider) clearStaged(); else workspace.setArchivedSettingsByKey(p => ({ ...p, [paneKey]: defaultSettingsFor(next) }));
      setSendLimited(false);
      if (next !== provider) onToast(L(ko, `Your next message continues this chat in ${providerStyle[next].short}.`, `다음 메시지부터 ${providerStyle[next].short}에서 이 대화를 이어갑니다.`));
      return;
    }
    if (!begin()) return;
    try { rememberThread(await moveToCli(linkedThread, next, ko)); if (mounted.current) setSendLimited(false); }
    catch (e) { onToast(failText(e, ko, privacyRef.current)); }
    finally { end(); }
  })();
  const quotaNow = useNow(30_000);
  // `profile_label` is the Desktop profile's owner: the lowercased email, or the account id when there is no email.
  const archiveRate = useMemo<LiveRateLimit | undefined>(() => {
    if (cli !== 'claude') return undefined;
    const own = accounts.filter(a => a.enabled && a.provider === 'claude').sort((a, b) => b.burn_score - a.burn_score);
    const key = provider === 'claude' ? summary.profile_label?.trim().toLowerCase() : undefined;
    const owner = key ? own.find(a => a.email?.trim().toLowerCase() === key || a.id.toLowerCase() === key) : undefined;
    if (key && !owner) return undefined; // that account is not connected here: show nothing rather than another one's quota
    const acc = owner ?? own.find(a => a.is_active_local) ?? own[0];
    if (!acc || acc.is_active_local) return undefined; // AccountSwitchPill already shows this one
    const q = quotaOf(acc, ko, quotaNow); if (!q.head) return undefined;
    return { status: (owner ? L(ko, 'Desktop profile ', '데스크톱 프로필 ') : '') + maskIdentity(acc.label, privacy), window_label: L(ko, `${q.head} left`, `${q.head} 남음`), resets_at: q.reset };
  }, [cli, provider, summary.profile_label, accounts, privacy, ko, quotaNow]);
  const activeWriter = isCodexWriterConflict(detail?.last_run_error);
  const detailMessages = useMemo(() => (detail ? withAttachments(detail.messages, detail.items) : []), [detail]);
  const messages = useMemo(() => {
    if (preferLive) {
      const liveMessages = richItems.flatMap((item): SessionMessage[] => {
        if (item.kind !== 'message' || (item.role !== 'user' && item.role !== 'assistant')) return [];
        const attachments = parseAttachments(item.metadata);
        return [{ role: item.role, text: item.text, timestamp: item.timestamp, model: null, ...(attachments.length ? { attachments } : {}) }];
      });
      if (liveMessages.length && (liveRevision > detailRevision || liveMessages.length >= detailMessages.length)) return liveMessages;
    }
    return detailMessages;
  }, [preferLive, richItems, liveRevision, detailRevision, detailMessages]);
  const tapeItems = useMemo(() => richItems.length || !detail ? richItems : archiveItems(detail), [richItems, detail]), directed = detailIsLive && tapeItems.length > 0;
  const relay = () => workspace.onOpenRelay({ source_provider: provider, source_session_id: sessionId });
  const limited = sendLimited || (cli === provider && (quotaError(detail?.last_run_error) || latestQuotaError(tapeItems)));
  const exportMarkdown = (action: 'copy' | 'download') => {
    const session = preferLive ? { ...summary, title: liveTranscript.title, updated_at: liveTranscript.updated_at || summary.updated_at } : summary;
    void exportSavedChat(action, session, messages, ko, () => privacy || privacyRef.current).then(onToast, e => onToast(failText(e, ko, privacyRef.current)));
  };
  return <section data-provider-skin={provider} onPointerDownCapture={chrome.onFocus} onFocusCapture={chrome.onFocus} className="relative flex min-h-0 min-w-0 flex-col overflow-y-auto">
    <PaneHeader onRelay={relay} swarm={swarm} onOpenSwarm={agySessionId && swarm?.available ? () => workspace.onOpenSwarm(agySessionId) : undefined} presentationMode={workspace.presentationMode} chrome={chrome} ko={ko} privacy={privacy} provider={provider} nativeApi={usesNativeApi(settings)} onError={e => onToast(failText(e, ko, privacyRef.current))}
      title={workspace.agentLabels.get(paneKey) ?? (privacy ? providerStyle[provider].name : stripMarkdownPreview(summary.title))} cwd={summary.cwd} project={summary.project} gitKey={summary.updated_at} diff={diff || undefined}
      status={<><ClaudeProfilePill session={summary} privacy={privacy} ko={ko} variant="row"/>
        {linkedThread && <button type="button" aria-label={L(ko, 'View live', '라이브 보기')} disabled={!detail || launching} onClick={() => detail && enterLive(linkedThread, detailMessages)} className={headerPill + ' cursor-pointer hover:bg-[var(--surface-hover)] hover:text-[var(--ink)] disabled:opacity-45 ' + providerStyle[provider].pill}><StatusDot status={isActiveThread(linkedThread) ? 'working' : 'idle'} decorative/><span className="hidden @[461px]:inline">{L(ko, 'View live', '라이브 보기')}</span><ArrowUpRight size={11}/></button>}</>}>
      {!settings.api_credit_account_id && <ProviderPills threshold={workspace.poolThreshold} model={settings.model} provider={cli} accounts={accounts} privacy={privacy} ko={ko} onActivate={activateFor(workspace, cli)} rate={archiveRate}/>}
      <TranscriptTools chrome={chrome} ko={ko}/>
      {!privacy && !workspace.presentationMode && <ChatBotAction key={paneKey} messages={tapeItems.length ? tapeItems : messages}
        provider={cli} cwd={summary.cwd} threadId={linkedThread?.thread_id} ko={ko} accounts={accounts} className={paneTool} onToast={onToast}/>}
      {messages.length > 0 && <>
        <ToolBtn label={L(ko, 'Copy as Markdown', 'Markdown 복사')} onClick={() => exportMarkdown('copy')}><FileText size={14}/></ToolBtn>
        <ToolBtn label={L(ko, 'Download .md', '.md 내보내기')} onClick={() => exportMarkdown('download')}><Download size={14}/></ToolBtn>
      </>}
      <ToolBtn label={L(ko, 'Sync conversation', '새로고침')} onClick={() => { workspace.reloadSessions(); void loadDetail(false); }}><RefreshCw size={13}/></ToolBtn>
      {!settings.api_credit_account_id && <ToolBtn label={provider === 'antigravity' ? L(ko, 'Open Antigravity app', 'Antigravity 앱 열기') : L(ko, `Open in ${summary.provider_name}`, `${summary.provider_name}에서 열기`)} disabled={launching} onClick={() => void handleOpenApp()}><ArrowUpRight size={15}/></ToolBtn>}
    </PaneHeader>
    <PaneViewport scroll={scroll} chrome={chrome} ko={ko} directed={directed} className="py-7 pb-12">
      {loadingDetail && !detail && !liveTranscript ? <div className="py-24 text-center text-xs text-[var(--ink-muted)]">{L(ko, 'Loading conversation...', '대화 불러오는 중...')}</div>
        : loadError && !detail && !liveTranscript ? <div role="alert" className="py-24 text-center text-xs text-[var(--danger-ink)]"><p>{L(ko, 'Could not load this conversation.', '대화를 불러올 수 없습니다.')}</p><button type="button" className={paneTool} onClick={() => void loadDetail(true)}>{L(ko, 'Retry', '다시 시도')}</button></div>
        : !richItems.length && !messages.length ? <div className="py-24 text-center text-xs text-[var(--ink-muted)]">{L(ko, 'No messages found.', '표시할 메시지가 없습니다.')}</div>
        : <div className="space-y-5">
          {!privacy ? <>
            <ChatItemRenderer items={tapeItems} provider={provider} ko={ko} streaming={detailIsLive} activeTurnId={activeTurnId} codexSessionId={provider === 'codex' ? sessionId : undefined}/>
            {latestPlan.length > 0 && !hasCurrentPlan(richItems, activeTurnId) && <PlanCard steps={latestPlan} ko={ko} streaming={detailIsLive}/>}
          </> : <PrivateTranscript ko={ko} items={tapeItems} selected={undefined}/>}
          {effectiveActiveRun && <div className="inline-flex items-center gap-2 rounded-[5px] border border-[var(--chat-pill-border)] bg-[var(--chat-pill-bg)] px-2.5 py-1 text-xs font-medium text-[var(--ink-secondary)]"><StatusDot status="working" decorative/>{L(ko, `Running in ${summary.provider_name}…`, `${summary.provider_name}에서 실행 중…`)}</div>}
          {detail?.last_run_error && !activeWriter && <div className={dangerBox}>
            {privacy ? L(ko, 'Run failed', '실행 실패') : detail.last_run_error}
          </div>}
        </div>}
      {limited && !detailIsLive && !linkedActive && (switched ? <SwitchedNotice ko={ko}/> : <RelayNotice onClick={relay} ko={ko} others={otherClis} onSwitch={switchCli} disabled={cliLocked}/>)}
    </PaneViewport>
    {writer.notice && <div className="px-4 pt-2">{writer.notice}</div>}
    {directed && <LiveDirection items={tapeItems} provider={provider} activeTurnId={activeTurnId} plan={hasCurrentPlan(richItems, activeTurnId) ? latestPlan : undefined} activity={liveTranscript?.live_activity ?? undefined} ko={ko} privacy={privacy} width={readingWidth(chrome.wide)}/>}
    {linkedThread && waitingApproval(linkedThread) && <div className="shrink-0 px-5 pt-2 sm:px-8 md:px-10">
      <button type="button" onClick={() => enterLive(linkedThread, detailMessages)} className={`mx-auto flex w-full cursor-pointer items-center gap-2 py-2.5 text-left text-sm font-semibold hover:brightness-95 ${warnBox} ${readingWidth(chrome.wide)}`}><ShieldAlert size={15} aria-hidden="true" className="shrink-0"/>{L(ko, 'Approval waiting — click to review', '승인 대기 중 — 클릭하여 확인 및 승인')}</button>
    </div>}
    <WorkspaceConflict work={workspace.work} pane={chrome.pane} ko={ko} privacy={privacy} cwd={summary.cwd} thread={linkedThread} archive={summary}/>
    {linkedThread && <ThreadFailoverBanner thread={linkedThread} ko={ko} privacy={privacy}/>}
    <StudioComposer workspace={workspace} chrome={chrome} paneKey={paneKey} archiveMessages={messages} queued={queued} target={linkedThread} gate={approvalGate(linkedThread)} activeTurnId={linkedThread?.active_turn_id ?? null} settings={settings} runningModel={linkedThread?.model ?? (cli === provider ? summary.model : undefined)} cap={cap} allowModelInput={!linkedThread}
      cliPicker={<CliPicker provider={cli} capabilities={linkedThread ? capabilities : capabilities.filter(c => c.provider !== provider) /* its own CLI can always be picked back */} disabled={cliLocked} ko={ko} onSwitch={switchCli}/>}
      billingDisabled={linkedActive || effectiveActiveRun || launching || stopping} cwd={summary.cwd} projectLabel={summary.project} draft={draft} setDraft={setDraft} safeCopy={safeCopy} desktopOnly={agyDesktopOnly} continueDisabled={launching}
      onContinueInCli={canContinueInCli ? () => { if (begin()) void continueInCli(draft).catch(e => onToast(failText(e, ko, privacyRef.current))).finally(end); } : undefined}
      steering={archiveCanSteer} settingsDisabled={launching || (linkedActive && !cap?.supports_live_settings)}
      onSettingsChange={async next => { if (linkedThread) rememberThread(await api.updateHarnessSettings(linkedThread.thread_id, next)); else workspace.setArchivedSettingsByKey(p => ({ ...p, [paneKey]: next })); }}
      canSend={!launching && (archiveCanSteer || !!cap?.available || safeCopy)} active={linkedActive} onSend={async (turn, settings) => {
        const sent = await handleOpenApp(turn, settings);
        if (sent) setSendLimited(false);
        return sent;
      }}
      onStop={effectiveActiveRun || (linkedActive && linkedThread.active_turn_id && (linkedThread.status === 'stopping' || canInterrupt(cap))) ? handleStopRun : undefined} stopDisabled={stopping}/>
  </section>;
});

export function failoverDismissed(k: string, gone: string, read: (key: string) => string | null) {
  if (gone === k) return true;
  try { return read(k) === '1'; } catch { return false; }
}

function ThreadFailoverBanner({ thread, ko, privacy }: { thread: HarnessThreadSummary; ko: boolean; privacy: boolean }) {
  const r = thread.api_credit_route as (NonNullable<HarnessThreadSummary['api_credit_route']> & { failover_count?: number }) | undefined;
  const count = r?.failover_count ?? r?.failovers ?? 0, k = r && count > 0 ? `nocap:failover-dismissed:${thread.thread_id}:${r.turn_id}:${r.account_id}:${count}` : '';
  const [gone, setGone] = useState('');
  if (!r || !k || failoverDismissed(k, gone, key => sessionStorage.getItem(key))) return null;
  const lbl = privacy ? providerStyle[thread.provider].short : r.account_label;
  return <div role="status" className={`mx-4 mt-2 flex items-center justify-between gap-2 ${warnBox}`}>
    {L(ko, `Failed over to next free-credit account (${lbl}) (${count}x).`, `다음 무료 크레딧 계정(${lbl})으로 자동 전환되었습니다 (${count}회).`)}
    <button type="button" aria-label={L(ko, 'Dismiss notification', '알림 닫기')} onClick={() => { setGone(k); try { sessionStorage.setItem(k, '1'); } catch {} }}><X size={14}/></button>
  </div>;
}

export function createDeepLinkJump(frames: Pick<Window, 'requestAnimationFrame' | 'cancelAnimationFrame'> = globalThis) {
  let handled = 0;
  return function run(nonce: number, ready: boolean, jump: () => void) {
    if (!nonce || handled === nonce || !ready) return;
    const frame = frames.requestAnimationFrame(() => { handled = nonce; jump(); });
    return () => frames.cancelAnimationFrame(frame);
  };
}

const LivePane = memo(function LivePane({ paneKey, threadId, workspace, chrome, snapshot, synchronized, streamError, listedThread, draft, queued, priorMessages, boundary, deepLinkNonce = 0, agySessionId, swarm }: {
  paneKey: string; threadId: string; workspace: Workspace; chrome: PaneChrome; snapshot: StudioSnapshot | null; synchronized: boolean; streamError: string;
  listedThread?: HarnessThreadSummary; draft: string; queued?: QueuedTurn[]; priorMessages?: SessionMessage[]; boundary?: HistoryBoundary; deepLinkNonce?: number;
  agySessionId?: string; swarm?: SwarmSnapshot;
}) {
  const { ko, privacy, privacyRef, onToast, accounts, command, connected, capabilities, refreshStream, rememberThread, setDraftFor } = workspace;
  const setDraft = useCallback((u: React.SetStateAction<string>) => setDraftFor(paneKey, u), [setDraftFor, paneKey]);
  const thread = freshThread(listedThread, snapshot);
  const cap = capForSettings(capabilities.find(c => c.provider === thread?.provider), thread?.settings), apiMode = !!thread?.settings.api_credit_account_id;
  const [sendLimited, setSendLimited, switched] = useSendLimit(paneKey, thread?.settings, thread, snapshot?.account_switched);
  const writer = useWriterNotice(workspace, chrome, !apiMode && thread?.provider === 'codex' ? thread.native_resume_id : null,
    thread?.cwd, draft, !!thread && isActiveThread(thread), thread?.last_error);
  const [busy, setBusy] = useState(false), scroll = usePaneScroll(true), pending = useRef(false);
  const [showChecks, setShowChecks] = useState(false);
  const paneRoot = useRef<HTMLElement>(null);
  const recoveryWrapRef = useRef<HTMLDivElement>(null), [runDeepLink] = useState(createDeepLinkJump);
  const [clearedInterrupt, setClearedInterrupt] = useState<{ epoch: string; seq: number } | null>(null);
  const diff = useMemo(() => turnDiff(snapshot), [snapshot]), pendingApprovals = snapshot?.pending_approvals ?? [], oneApproval = pendingApprovals.length === 1 ? 'flex min-h-0 flex-col' : '';
  const inSync = !!(connected && synchronized && snapshot), ready = inSync && !!cap?.available, active = !!thread && isActiveThread(thread), directed = inSync && active;
  const currentSeq = Math.max(thread?.last_seq ?? 0, snapshot?.seq ?? 0);
  useEffect(() => {
    if (active && thread) {
      setClearedInterrupt(prev => (prev?.epoch === thread.epoch && prev.seq >= currentSeq ? prev : { epoch: thread.epoch, seq: currentSeq }));
      if (thread.interrupted_reason) void refreshStream();
    }
  }, [active, thread, currentSeq, refreshStream]);
  const isInterrupted = useMemo(() => {
    if (!thread || active || thread.active_turn_id) return false;
    const errInterrupted = isInterruptedError(thread.last_error);
    const reason = thread.interrupted_reason?.trim();
    if (!reason && !errInterrupted) return false;
    if (clearedInterrupt && clearedInterrupt.epoch === thread.epoch) {
      if (currentSeq <= clearedInterrupt.seq) return false;
      if (!errInterrupted && (thread.last_completed_seq ?? 0) > clearedInterrupt.seq) return false;
    }
    return true;
  }, [thread, active, clearedInterrupt, currentSeq]);
  const clearInterruptedState = useCallback(() => {
    if (thread) {
      setClearedInterrupt({ epoch: thread.epoch, seq: currentSeq });
      rememberThread({
        ...thread,
        interrupted_reason: undefined,
        last_error: isInterruptedError(thread.last_error) ? undefined : thread.last_error,
      });
    }
    void refreshStream();
  }, [thread, currentSeq, rememberThread, refreshStream]);
  const hasSnapshot = !!snapshot, { jumpBottom } = scroll;
  useEffect(() => runDeepLink(deepLinkNonce, hasSnapshot, () => {
    const pane = paneRoot.current;
    const target = pane?.querySelector<HTMLElement>('[data-needs-approval]') ?? pane?.querySelector<HTMLElement>('[data-request-trail] [role=status]')?.closest<HTMLElement>('[data-request-trail]');
    if (target) {
      target.scrollIntoView({ block: 'nearest' });
      target.focus({ preventScroll: true });
      return;
    }
    const cardEl = recoveryWrapRef.current;
    if (cardEl) {
      cardEl.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
      cardEl.querySelector<HTMLButtonElement>('button[data-recovery-resume]:not(:disabled)')?.focus({ preventScroll: true });
    } else {
      const warning = Array.from(pane?.querySelectorAll<HTMLElement>('[role=alert]') ?? []).at(-1);
      if (warning) warning.scrollIntoView({ block: 'nearest' });
      else jumpBottom(false);
    }
  }), [runDeepLink, deepLinkNonce, hasSnapshot, jumpBottom]);
  const timeline = useMemo(() => { const live = snapshot?.items ?? []; return live.some(it => it.id.startsWith('hist:')) ? { prior: [], items: live } : reconcileHistory(priorMessages ?? [], live, boundary); }, [priorMessages, snapshot?.items, boundary]);
  const canSteer = !!steerTurnId(thread, cap), canSend = !busy && (active ? inSync && (canSteer || waitingApproval(thread)) : ready);
  // One approval card gives way to the next: the pane is taller for a moment and the browser moves it up. It ends at its old size, so the observer stays silent.
  useLayoutEffect(() => { if (scroll.follow.current && !scroll.gliding.current) scroll.settle(); });
  async function perform(action: () => Promise<void | false>, refresh = true) {
    if (pending.current) return false;
    pending.current = true; setBusy(true);
    try { if (await action() === false) return false; if (refresh) void refreshStream(); return true; }
    catch (e) { if (!writer.report(e)) onToast(failText(e, ko, privacyRef.current)); return false; }
    finally { pending.current = false; setBusy(false); }
  }
  const relay = () => workspace.onOpenRelay({ source_thread_id: threadId, source_provider: thread?.provider });
  const limited = !active && (sendLimited || quotaError(streamError) || quotaError(thread?.last_error) || latestQuotaError(timeline.items) ||
    /^(blocked|exhausted|rate_limited|limit_reached|quota_exceeded|rejected)$/i.test(snapshot?.rate_limit?.status ?? ''));
  const needsYou = !!thread && (pendingApprovals.length > 0 || waitingApproval(thread));
  const stopsTurn = active && !!thread?.active_turn_id && !workspace.presentationMode && (thread.status === 'stopping' || canInterrupt(cap));
  const switchLocked = workspace.presentationMode || busy || needsYou || !connected || !synchronized || (active && !stopsTurn);
  const otherClis = (Object.keys(providerStyle) as ProviderKind[]).filter(id => id !== thread?.provider && capabilities.find(c => c.provider === id)?.available);
  const switchCli = (next: ProviderKind) => void perform(async () => {
    if (!thread || next === thread.provider) return;
    rememberThread(await moveToCli(thread, next, ko, undefined, active ? () => stopTurn(command, thread, ko) : undefined));
    setSendLimited(false);
  }, false); // The stream brings the rest.
  const detachPast = thread?.cli_sessions?.slice().reverse().find(c => c.provider !== thread.provider && isActiveCliLink(c));
  const detachCurrent = !detachPast && !apiMode && !!thread?.native_resume_id && !thread.detached_from_native;
  const detachLbl = detachPast
    ? L(ko, `Split from ${providerStyle[detachPast.provider].short} session`, `원본 ${providerStyle[detachPast.provider].short} 세션과 분리`)
    : L(ko, 'Detach from native session', '원본 세션과 연결 분리');
  const detachSession = () => void perform(async () => {
    if (!thread) return;
    const res = await api.detachHarnessSession(threadId, detachPast?.provider);
    rememberThread(res.thread);
    if (!detachPast) forgetThreadArchive(threadId);
    workspace.setArchiveLinks(prev => {
      let changed = false;
      const next: typeof prev = {};
      for (const [k, link] of Object.entries(prev)) {
        if (link.threadId === threadId && (!res.detached_provider || k.startsWith(`${res.detached_provider}:`))) { changed = true; continue; }
        next[k] = link;
      }
      return changed ? next : prev;
    });
    workspace.reloadSessions();
    onToast(L(ko, 'Separated from original session. Both chats now appear in the sidebar.', '원본 세션과 분리했습니다. 이제 사이드바에 두 대화가 따로 표시됩니다.'));
  }, false);
  const shareLbl = thread?.remote_shared ? L(ko, 'Visible on paired phones — click to hide', '휴대전화에 공유 중 — 눌러서 숨기기') : L(ko, 'Hidden from paired phones — click to share', '휴대전화에서 숨김 — 눌러서 공유');
  return <section ref={paneRoot} data-provider-skin={thread?.provider} onPointerDownCapture={chrome.onFocus} onFocusCapture={chrome.onFocus} className="relative flex min-h-0 min-w-0 flex-col overflow-y-auto">
    <PaneHeader onRelay={relay} swarm={swarm} onOpenSwarm={agySessionId && swarm?.available ? () => workspace.onOpenSwarm(agySessionId) : undefined} presentationMode={workspace.presentationMode} chrome={chrome} ko={ko} privacy={privacy} provider={thread?.provider} nativeApi={usesNativeApi(thread?.settings)} onError={e => onToast(failText(e, ko, privacyRef.current))}
      title={workspace.agentLabels.get(paneKey) ?? (!thread || privacy ? L(ko, 'Live chat', '라이브 대화') : thread.title || L(ko, 'New chat', '새 대화'))} cwd={thread?.cwd} gitKey={thread && thread.status + (thread.last_completed_seq ?? 0)} diff={thread ? diff : undefined}
      status={thread && <span className={'inline-flex shrink-0 items-center gap-1.5 text-[11px] font-medium ' + (!connected ? 'text-[var(--ink-muted)]' : needsYou || isInterrupted ? 'text-[var(--warn-ink)]' : thread.status === 'error' ? 'text-[var(--danger-ink)]' : 'text-[var(--ink-muted)]')}>
        {connected && (needsYou || isInterrupted || thread.status === 'running' || thread.status === 'stopping') && <StatusDot status={needsYou || isInterrupted ? 'needs_you' : 'working'} decorative/>}
        <span className="hidden @[480px]:inline">{!connected ? L(ko, 'Reconnecting', '재연결 중') : isInterrupted ? L(ko, 'Interrupted', '중단됨') : statusLabel(thread.status, ko)}</span>
      </span>}>
      {thread && <>
        {apiMode ? <span className={headerPill}><KeyRound size={12}/>{L(ko, 'API credits', 'API 크레딧')}</span> : <ProviderPills threshold={workspace.poolThreshold} model={thread.settings.model ?? thread.model} provider={thread.provider} accounts={accounts} privacy={privacy} ko={ko} onActivate={activateFor(workspace, thread.provider)} rate={privacy || switched ? undefined : snapshot?.rate_limit}/>}
        <ToolBtn label={ko ? '완료 조건 확인' : 'Completion checks'} onClick={() => setShowChecks(true)}><ListChecks size={14}/></ToolBtn>
        <button type="button" role="switch" aria-checked={thread.remote_shared} disabled={busy || !connected} title={shareLbl} aria-label={shareLbl} onClick={() => void perform(async () => { rememberThread(await api.setThreadRemoteShared(threadId, !thread.remote_shared)); })} className={paneTool + ' aria-checked:bg-[var(--ok-bg)] aria-checked:text-[var(--ok-ink)]'}>
          <Smartphone size={13} aria-hidden="true"/><span className="font-mono-num text-[10.5px]">{thread.remote_shared ? 'ON' : 'OFF'}</span>
        </button>
        <TranscriptTools chrome={chrome} ko={ko}/>
        {!privacy && !workspace.presentationMode && snapshot && <ChatBotAction key={threadId} messages={snapshot.items} provider={thread.provider}
          cwd={thread.cwd} threadId={threadId} ko={ko} accounts={accounts} className={paneTool} onToast={onToast}/>}
        <SessionSnooze key={thread.epoch} id={threadId} epoch={thread.epoch} ko={ko} notify={onToast} className={paneTool}/>
        {(detachPast || detachCurrent) && <ToolBtn label={detachLbl} disabled={busy || !connected || (!detachPast && active)} onClick={detachSession}><Unlink size={14}/></ToolBtn>}
        {!apiMode && <ToolBtn label={L(ko, 'Open native app', '앱 열기')} onClick={() => void openNativeWithToast({ provider: thread.provider, resumeId: thread.native_resume_id, cwd: thread.cwd, ko, privacyRef, onToast }).catch(e => onToast(privacyRef.current ? L(ko, 'Could not open app.', '앱을 열지 못했습니다.') : String(e)))}><ArrowUpRight size={15}/></ToolBtn>}
      </>}
    </PaneHeader>
    {showChecks && thread && !workspace.presentationMode && <CompletionChecks key={thread.thread_id} thread={thread} ko={ko} close={()=>setShowChecks(false)}/>}
    <PaneViewport scroll={scroll} chrome={chrome} ko={ko} directed={directed && !pendingApprovals.length} className="space-y-5 py-7 pb-12">
      {streamError && <p role="alert" className="text-xs text-[var(--danger-ink)]">{knownErr(streamError, ko, privacy) ?? (privacy ? L(ko, 'Connection error', '연결 오류') : streamError)}</p>}
      {!privacy && thread && timeline.prior.length > 0 && <PriorConversation messages={timeline.prior} provider={timeline.items.map(cliSwitch).find(Boolean)?.from ?? thread.provider} ko={ko}/>}
      {!snapshot ? <p role="status" hidden={!!streamError || (!privacy && !!timeline.prior.length)} className="py-10 text-center text-sm text-[var(--ink-muted)]">{connected ? L(ko, 'Loading conversation…', '대화 불러오는 중…') : L(ko, 'Connecting…', '연결 중…')}</p>
        : <>
          {privacy ? <PrivateTranscript ko={ko} items={timeline.items} selected={undefined}/>
            : <>
              {!timeline.prior.length && !snapshot.items.length && !pendingApprovals.length && !isInterrupted && thread && <div className="py-16 text-center"><ProviderMark provider={thread.provider} size={32} className="mx-auto mb-4 text-[var(--ink)]"/><h3 className="text-[20px] font-semibold tracking-tight">{providerStyle[thread.provider].name}</h3><p className="mt-2 text-xs text-[var(--ink-muted)]">{thread.cwd || L(ko, 'New conversation', '새 대화')}</p></div>}
              <ChatItemRenderer items={timeline.items} provider={snapshot.thread.provider} ko={ko} streaming={active} activeTurnId={thread?.active_turn_id} threadId={snapshot.thread.thread_id}/>
              {!!snapshot.latest_plan.length && !hasCurrentPlan(snapshot.items, active ? thread?.active_turn_id : undefined) && <PlanCard steps={snapshot.latest_plan} ko={ko} streaming={active}/>}
            </>}
          {thread && isInterrupted && (
            <div ref={recoveryWrapRef}>
              <InterruptedRecoveryCard
                thread={thread}
                ko={ko}
                privacy={privacy}
                disabled={!connected || !synchronized || busy || workspace.presentationMode}
                onRecovered={() => clearInterruptedState()}
                onDismissed={() => clearInterruptedState()}
                onToast={onToast}
              />
            </div>
          )}
          {!privacy && thread?.last_error && !isCodexWriterConflict(thread.last_error) && !isInterruptedError(thread.last_error) && !snapshot.items.some(i => i.kind === 'error' && thread.last_error?.includes(i.text)) && <p role="alert" className="text-sm text-[var(--danger-ink)]">{errText(thread.last_error, ko)}</p>}
        </>}
      {limited && (switched ? <SwitchedNotice ko={ko}/>
        : <RelayNotice onClick={relay} ko={ko} others={otherClis} onSwitch={switchCli} disabled={switchLocked} stops={stopsTurn}/>)}
    </PaneViewport>
    {directed && <LiveDirection items={timeline.items} provider={snapshot.thread.provider} activeTurnId={thread.active_turn_id} plan={snapshot.latest_plan} waiting={pendingApprovals[0]?.created_at} stopping={thread.status === 'stopping'} unread={awaitsReading(thread, snapshot.items)} ko={ko} privacy={privacy} width={readingWidth(chrome.wide)}/>}
    {/* A single card shrinks with this box, so its buttons stay in view on a short window. */}
    {pendingApprovals.length > 0 && <div data-needs-approval="" tabIndex={-1} className={'max-h-[38vh] min-h-16 overflow-y-auto overscroll-contain px-5 pt-1 sm:px-8 md:px-10 ' + (oneApproval ? 'flex flex-col' : '')}><div className={`mx-auto w-full space-y-2 ${oneApproval} ${readingWidth(chrome.wide)}`}>
      {pendingApprovals.map((a, i) => <div key={a.approval_id + ':' + a.revision} className={'min-w-0 ' + oneApproval}>
        {privacy ? <p role="status" className={warnBox}>◆ {L(ko, `Approval ${i + 1} · Details hidden`, `승인 ${i + 1} · 세부 정보 숨김`)}{!workspace.presentationMode && L(ko, '. Turn off privacy mode to respond.', '. 프라이버시 모드를 끄면 확인하고 응답할 수 있습니다.')}</p>
          : <Suspense fallback={null}><ApprovalCard approval={a} ko={ko} disabled={!inSync} hotkeys={pendingApprovals.length === 1 && chrome.focused} resolve={async res => {
            const r = await api.resolveHarnessApproval(a.approval_id, res);
            if (!r.ok) throw Error(L(ko, 'Approval failed', '승인 처리 실패'));
            void refreshStream();
          }}/></Suspense>}
      </div>)}
    </div></div>}
    {writer.notice && <div className="px-4 pt-2">{writer.notice}</div>}
    {!workspace.presentationMode && thread && snapshot && <RequestTrail privacy={privacy} key={thread.thread_id + thread.epoch} thread={thread} items={snapshot.items} ko={ko} refresh={refreshStream} forget={command.forgetId}/>}
    {thread && <WorkspaceConflict work={workspace.work} pane={chrome.pane} ko={ko} privacy={privacy} thread={thread}/>}
    {thread && <ThreadFailoverBanner thread={thread} ko={ko} privacy={privacy}/>}
    {thread && <StudioComposer workspace={workspace} chrome={chrome} paneKey={paneKey} queued={queued} target={thread} gate={approvalGate(thread, pendingApprovals)} activeTurnId={thread.active_turn_id ?? null} settings={thread.settings} runningModel={thread.model} cap={cap} billingDisabled={active || busy || !connected || !synchronized}
      cliPicker={<CliPicker provider={thread.provider} capabilities={capabilities} disabled={switchLocked} stopsTurn={stopsTurn && !needsYou} ko={ko} onSwitch={switchCli}/>}
      draft={draft} setDraft={setDraft} cwd={thread.cwd} settingsDisabled={!ready || busy || (active && !cap?.supports_live_settings)} onSettingsChange={async next => { rememberThread(await api.updateHarnessSettings(threadId, next)); }}
      tokenUsage={snapshot?.token_usage} canSend={canSend} active={active} steering={canSteer}
      onSend={async turn => !canSend || needsYou ? false : perform(async () => {
        refuseWhileMoving(threadId, ko);
        try {
          const replay: ReplayedTurn = {};
          const started = await sendToThread(command, paneKey, thread, cap, turn, ko, undefined, replay);
          if (!privacyRef.current) recordDelivery(thread, turn.prompt, 'accepted', snapshot?.items ?? [], replay.turn ?? started ?? thread.active_turn_id, replay.id);
          writer.clear(); setSendLimited(false); scroll.jumpBottom(false);
        } catch (e) {
          const uncertain = command.previous(paneKey, ['turn', thread.thread_id, turn.prompt, turn.attachments]);
          if (!privacyRef.current) recordDelivery(thread, turn.prompt, uncertain ? 'uncertain' : isCodexWriterConflict(errorMessage(e)) ? 'writer' : 'failed', snapshot?.items ?? [], thread.active_turn_id, command.receiptId(paneKey,['turn', thread.thread_id, turn.prompt, turn.attachments]));
          if (uncertain && !privacyRef.current && turn.prompt.trim() && !isSlashCommandText(turn.prompt)) return false as const;
          if (quotaError(errorMessage(e)) || (e instanceof HttpError && e.status === 429)) setSendLimited(true);
          throw e;
        }
        setDraft(p => p === draft ? '' : p);
      })}
      onStop={active && (thread.status === 'stopping' || canInterrupt(cap)) ? () => void perform(() => interruptThread(command, thread, ko)) : undefined} stopDisabled={!inSync || busy || !thread.active_turn_id}/>}
  </section>;
});

function AccountSwitchPill({ provider, accounts, privacy, ko, onActivate, threshold, model }: { threshold?: number; model?: string; provider: ProviderKind; accounts: PublicAccount[]; privacy: boolean; ko: boolean; onActivate: (a: PublicAccount) => void }) {
  const now = useNow(30_000);
  const own = accounts.filter(a => a.provider === provider && a.enabled), cur = own.find(a => a.is_active_local), others = own.filter(a => a !== cur && a.has_credentials);
  if (!cur && !others.length) return null;
  const name = L(ko, `Switch ${providerStyle[provider].short} account`, `${providerStyle[provider].short} 계정 전환`);
  const line = (a: PublicAccount) => [maskIdentity(a.label, privacy), quotaOf(a, ko, now, threshold, model).all].filter(Boolean).join(' · ');
  const head = cur ? quotaOf(cur, ko, now, threshold, model).head : '';
  const tip = [name, ...(cur ? ['✓ ' + line(cur)] : []), ...others.map(line)].join('\n');
  return <label title={tip} className={headerPill + ' relative inline-flex focus-within:ring-2 focus-within:ring-current ' + (others.length ? 'hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]' : '')}>
    <ArrowLeftRight size={12} aria-hidden="true" className="shrink-0 opacity-80"/><span className="max-w-24 truncate">{cur ? maskIdentity(cur.label, privacy) : L(ko, 'Choose account', '계정 선택')}</span>{head && <span className="shrink-0 font-mono-num">{head}</span>}
    {others.length > 0 && <><ChevronDown size={11} aria-hidden="true" className="shrink-0 opacity-60"/>
      <select aria-label={name} value={cur?.id ?? ''} className="absolute inset-0 h-full w-full cursor-pointer opacity-0" onChange={e => { const n = others.find(a => a.id === e.target.value); if (n) onActivate(n); }}>
        {cur ? <option value={cur.id}>{line(cur)} ✓</option> : <option value="" disabled hidden>{name}</option>}
        {others.map(a => <option key={a.id} value={a.id}>{line(a)}</option>)}
      </select></>}
  </label>;
}

const statusLabels: Record<ThreadRunStatus, [string, string]> = { idle: ['Ready', '준비됨'], running: ['Working', '작업 중'], stopping: ['Stopping', '중단 중'], needs_approval: ['Needs approval', '승인 필요'], error: ['Failed', '실패'] };
const statusLabel = (s: ThreadRunStatus, ko: boolean) => statusLabels[s][ko ? 1 : 0];
export const isActiveCliLink = (c: CliSession): boolean => Boolean(c.native_resume_id) && !c.detached;
export function isCliSessionDiverged(
  c: CliSession,
  s: Pick<SessionSummary, 'status' | 'turn_completed' | 'updated_at' | 'message_count'>,
  graceMs = 15_000,
): boolean {
  if (c.detached) return true;
  if (s.status === 'active' && !s.turn_completed) return true;
  if (typeof c.last_seen_message_count === 'number' && s.message_count > c.last_seen_message_count) return true;
  if (c.last_seen_at) {
    const base = Date.parse(c.last_seen_at);
    const disk = Date.parse(s.updated_at);
    if (Number.isFinite(base) && Number.isFinite(disk) && disk - base > graceMs) return true;
  }
  return false;
}
const usedCli = (t: HarnessThreadSummary, provider: ProviderKind) => t.provider === provider || !!t.cli_sessions?.some(c => c.provider === provider);
export const isThreadOf = (t: HarnessThreadSummary, s: SessionSummary, lid?: string) => {
  const ids = [s.resume_id, s.id].filter((id): id is string => !!id);
  if (t.provider === s.provider) {
    if (ids.some(id => t.native_resume_id === id || (!t.detached_from_native && t.thread_id === id))) return true;
    if (lid && t.thread_id === lid && !t.detached_from_native && !t.native_resume_id) return true;
  }
  return !!t.cli_sessions?.some(c => {
    if (c.detached || c.provider !== s.provider) return false;
    if (c.native_resume_id) return ids.includes(c.native_resume_id) && !isCliSessionDiverged(c, s);
    return !!lid && t.thread_id === lid;
  });
};

function startThread(command: ReturnType<typeof useCommandId>, scope: string, body: CreateHarnessThreadRequest) {
  return command(scope, body, command_id => createSessionThread({ ...body, command_id }), { create: body });
}

/** The last message sent into a running Codex turn, by chat. Codex adds it to the chat only when it reads it, so until then nothing there shows it. */
const sentToCodex = new Map<string, { turn: string; after: string }>();
const awaitsReading = (t: HarnessThreadSummary, items: ChatItem[]) => {
  const sent = sentToCodex.get(t.thread_id); return !!sent && sent.turn === t.active_turn_id && !items.some(it => isPrompt(it) && !isLocal(it) && Date.parse(it.timestamp) > Date.parse(sent.after));
};
type ReplayedTurn = { id?: string; turn?: string };
async function sendToThread(command: ReturnType<typeof useCommandId>, scope: string, thread: HarnessThreadSummary, cap: ProviderCapabilities | undefined, turn: ComposedTurn, ko: boolean, allowFallback = thread.provider === 'antigravity', replay?: ReplayedTurn) {
  const onReplay = (id: string, turn?: string) => { if (replay) Object.assign(replay, { id, turn }); };
  if (waitingApproval(thread)) throw new Notice(L(ko, 'Review the pending approval first.', '대기 중인 승인 요청을 먼저 확인해 주세요.'));
  requireApiWorkspace(thread.settings, thread.cwd); const id = thread.thread_id;
  // A lost reply can mean the chat has already opened, started a turn or finished one.
  if (!turn.attachments?.length) {
    const resume = command.pendingCreate(scope, body => body.provider === thread.provider && body.resume_id === (thread.native_resume_id ?? id) &&
      body.initial_prompt === turn.prompt.trim() && body.settings?.api_credit_account_id === thread.settings.api_credit_account_id);
    if (resume) return (await startThread(command, scope, resume)).active_turn_id;
  }
  const intent = ['turn', id, turn.prompt, turn.attachments], prior = command.previous(scope, intent);
  const canDirect = usesNativeApi(thread.settings) || !!turn.attachments?.length || !isInlineCommand(thread.provider, turn.prompt);
  const direct = async (exp: string, after: string) => {
    const steerSend = (flattened: boolean) => {
      const { prompt, attachments } = flattened ? { prompt: flattenTurn(turn), attachments: undefined } : turn;
      return command(scope, intent, command_id => api.steerHarnessTurn(id, { expected_turn_id: exp, prompt, attachments, command_id }), { steer: exp }, onReplay);
    };
    const res = await steerSend(false).catch(err => (!allowFallback || !turn.attachments?.length || errorMessage(err) !== 'attachments_unsupported' ? Promise.reject(err) : steerSend(true)));
    if (!res.ok) throw Error(L(ko, 'Steer failed', '방향 조정 실패'));
    // Most commands never get to Codex: nocap answers them.
    if (thread.provider === 'codex' && !usesNativeApi(thread.settings) && (!!turn.attachments?.length || !isSlashCommandText(turn.prompt))) sentToCodex.set(id, { turn: exp, after });
  };
  if (prior ? 'steer' in prior : isActiveThread(thread) && canDirect) {
    const exp = prior && 'steer' in prior ? prior.steer : steerTurnId(thread, cap);
    if (!exp) throw Error(L(ko, 'Wait for the current turn to finish.', '현재 턴이 끝나면 보낼 수 있습니다.'));
    try {
      await direct(exp, thread.updated_at);
      return;
    } catch (e) {
      // A retry on an idle chat checks the old receipt first. Only a rejected steer can become a fresh send.
      if (!prior || isActiveThread(thread) || !(e instanceof HttpError && e.status === 400 && e.message === 'turn_mismatch')) throw e;
    }
  }
  const send = (flattened: boolean) => {
    const { prompt, attachments } = flattened ? { prompt: flattenTurn(turn), attachments: undefined } : turn;
    return command(scope, intent, command_id => api.sendHarnessTurn(id, { prompt, attachments, command_id }), { flattened }, onReplay);
  };
  let res;
  try {
    res = prior && 'flattened' in prior && prior.flattened ? await send(true)
      : await send(false).catch(err => (!allowFallback || !turn.attachments?.length || errorMessage(err) !== 'attachments_unsupported' ? Promise.reject(err) : send(true)));
  } catch (e) {
    // The server may have started a turn since the last stream update. Only an explicit
    // rejection is safe to redirect. Queued sends and uncertain receipts keep their route.
    if (prior || !canDirect || scope.startsWith('queue:') || isActiveThread(thread)
      || !(e instanceof HttpError && (e.status === 400 || e.status === 409) && e.message === 'turn_active')) throw e;
    const current = (await api.getHarnessThreads()).find(t => t.thread_id === id);
    const exp = steerTurnId(current, cap);
    if (!current || !exp || current.epoch !== thread.epoch || current.provider !== thread.provider
      || current.settings.api_credit_account_id !== thread.settings.api_credit_account_id
      || current.native_resume_id !== thread.native_resume_id || !!current.detached_from_native !== !!thread.detached_from_native) throw e;
    refuseWhileMoving(id, ko);
    await direct(exp, current.updated_at);
    return;
  }
  if (!res.ok) throw Error(L(ko, 'Send failed', '전송 실패')); return res.turn_id ?? undefined;
}
// A cold or failed launch probe resets the flags. The running process still handles interrupts.
const canInterrupt = (cap?: ProviderCapabilities) => !cap?.available || cap.supports_interrupt;
async function interruptThread(command: ReturnType<typeof useCommandId>, t: HarnessThreadSummary, ko: boolean) {
  const res = await command('interrupt:' + t.thread_id, ['interrupt', t.thread_id, t.active_turn_id, t.status === 'stopping'], command_id => api.interruptHarnessTurn(t.thread_id, { turn_id: t.active_turn_id, command_id }));
  if (!res.ok) throw Error(L(ko, 'Interrupt failed', '중단 실패'));
}
/** Stops the running turn and waits for its end: the interrupt is acknowledged before the turn is over. */
async function stopTurn(command: ReturnType<typeof useCommandId>, t: HarnessThreadSummary, ko: boolean) {
  const turn = t.active_turn_id; if (!turn) return;
  if (t.status !== 'stopping') await interruptThread(command, t, ko).catch(e => { if (!/no_active_turn|turn_mismatch/.test(errorMessage(e))) throw e; }); // it ended by itself
  for (const until = Date.now() + 20_000; ; await new Promise(r => setTimeout(r, 250))) {
    const list = await api.getHarnessThreads().catch(() => undefined), now = list?.find(x => x.thread_id === t.thread_id); // a failed poll is tried again
    if (list && !now) throw Error('thread_not_found');
    if (now?.active_turn_id && now.active_turn_id !== turn) throw new Notice(L(ko, 'Another turn started, so the CLI was not switched.', '다른 턴이 시작되어 CLI를 전환하지 않았습니다.'));
    if (now && !now.active_turn_id && !now.pending_approval_count) return;
    if (Date.now() >= until) throw new Notice(L(ko, 'The turn is still stopping. Switch again once it ends.', '턴을 아직 중단하는 중입니다. 끝나면 다시 전환해 주세요.'));
  }
}
/** A pane reopened during a switch still shows the old CLI, but a message sent now would reach the new one. */
function refuseWhileMoving(threadId: string, ko: boolean) {
  if (dispatchingQueues.has(threadId)) throw new Notice(L(ko, 'Please try again in a moment.', '잠시 후 다시 시도하세요.'));
}
/** Hands an open chat to another CLI. One that was here before comes back with the settings it had, unless `settings` says otherwise. */
async function moveToCli(t: HarnessThreadSummary, next: ProviderKind, ko: boolean, settings?: ProviderSettings, stop?: () => Promise<void>) {
  refuseWhileMoving(t.thread_id, ko);
  dispatchingQueues.add(t.thread_id); // no queued turn may start on the old CLI in between
  try { await stop?.(); return await api.switchHarnessCli(t.thread_id, next, settings ?? (usedCli(t, next) ? undefined : defaultSettingsFor(next))); }
  finally {
    dispatchingQueues.delete(t.thread_id);
    // Touching any entry makes SessionsView look at every queue again, so a turn held back here still goes out.
    window.setTimeout(() => { const head = Object.values(readQueues())[0]?.[0]; if (head) patchQueued(head.id, {}); }, 0);
  }
}

const composerCommands: Record<ProviderKind, Record<string, LocalCommand | 'plan'>> = {
  codex: { compact: 'compact', review: 'review', fork: 'fork', mcp: 'mcp', skills: 'skills', status: 'status', diff: 'diff', new: 'new', clear: 'clear', copy: 'copy', export: 'export', worktree: 'worktree' },
  claude: { diff: 'diff', clear: 'clear', reset: 'clear', new: 'clear', fork: 'fork', branch: 'fork', plan: 'plan', copy: 'copy', export: 'export', worktree: 'worktree' },
  antigravity: { diff: 'diff', fork: 'fork', clear: 'clear', new: 'clear', copy: 'copy', export: 'export', status: 'status', worktree: 'worktree', plan: 'plan' },
};
const isInlineCommand = (p: ProviderKind, text: string) => { const n = text.trim().toLowerCase(); return (p === 'claude' && ['/status', '/help', '/skills'].includes(n)) || (p === 'codex' && ['/usage', '/help'].includes(n)); };

function parseDraft(raw: string, provider: ProviderKind, ko: boolean, nativeApi: boolean, hasImages: boolean, hidden: boolean, imgPending: boolean, submitting: boolean, settingsDisabled: boolean, canSend: boolean, active: boolean, steering: boolean, awaitingVoice = false) {
  const text = raw.trim();
  const cmd = (() => {
    if (nativeApi) return undefined;
    const m = /^\/(\S+)(?:\s+([\s\S]*))?$/.exec(text); if (!m) return undefined;
    const [, typed, argument = ''] = m, lower = typed.toLowerCase(), side = sideCommandFor(provider);
    if (lower === side) return { kind: 'local' as const, name: 'side' as LocalCommand, argument };
    if (lower === 'side' || lower === 'btw') return { kind: 'hint' as const, text: L(ko, `In ${providerStyle[provider].short}, use /${side}.`, `${providerStyle[provider].short}에서는 /${side} 명령을 사용하세요`) };
    const name = Object.hasOwn(composerCommands[provider], lower) ? composerCommands[provider][lower] : undefined; if (!name) return undefined;
    if (name === 'plan') return provider === 'antigravity' && argument.startsWith('/') ? undefined : { kind: 'plan' as const, argument };
    if (argument.trim() && name !== 'review' && name !== 'export') return { kind: 'hint' as const, text: L(ko, `/${lower} takes no arguments.`, `/${lower} 명령은 추가 인자 없이 사용하세요.`) };
    return { kind: 'local' as const, name, argument };
  })();
  const plan = cmd?.kind === 'plan' ? cmd : undefined, local = cmd?.kind === 'local' ? cmd : undefined, hint = cmd?.kind === 'hint' ? cmd.text : undefined;
  const needsTurn = !local && !hint && (!plan || !!plan.argument || hasImages), inline = !nativeApi && isInlineCommand(provider, text) && !hasImages;
  const queue = needsTurn && active && !steering && !inline; // a follow-up waits its turn instead of being refused
  const disabled = hidden || imgPending || submitting || (!text && !hasImages && !awaitingVoice) || (!queue && ((!!plan && settingsDisabled) || (needsTurn && !canSend)));
  return { text, plan, local, hint, needsTurn, inline, queue, disabled };
}

export function composerSubmission(local: { name: LocalCommand; argument: string } | undefined, prompt: string, images: Pick<ReturnType<typeof useComposerImages>, 'attachments' | 'sentIds'>) {
  if (local) return { command: local };
  return { turn: composeTurn(prompt, images.attachments), sentChipIds: images.sentIds };
}

export function takeBackQueued(item: Pick<QueuedTurn, 'turn' | 'plan'>, { listening, commit, write }: { listening: boolean; commit: () => void; write: (text: string) => void }) {
  if (listening) commit();
  write((item.plan ? '/plan ' : '') + item.turn.prompt);
}

function VoiceWaveform({ voice }: { voice: Workspace['voice'] }) {
  const bars = useRef<HTMLSpanElement>(null), meter = useRef(voice); useLayoutEffect(() => { meter.current = voice; }, [voice]);
  useEffect(() => {
    const els = Array.from(bars.current!.children) as HTMLElement[], h = els.map(() => 0); let f = 0, prev = performance.now();
    const draw = (now: number) => {
      const dt = Math.min(100, now - prev); prev = now;
      for (let i = h.length - 1; i >= 0; i--) { h[i] += ((i === 0 ? meter.current.level : h[i - 1]) - h[i]) * (1 - Math.exp(-dt / 32)); els[i].style.transform = 'scaleY(' + (0.12 + 0.88 * h[i]) + ')'; }
      f = requestAnimationFrame(draw);
    };
    f = requestAnimationFrame(draw); return () => cancelAnimationFrame(f);
  }, []);
  return <span aria-hidden="true" ref={bars} className="flex h-5 shrink-0 items-center gap-0.5 text-[var(--chat-accent-ink)]">{[0, 1, 2, 3, 4].map(i => <span key={i} className="h-5 w-[3px] rounded-full bg-current" style={{ transform: 'scaleY(0.12)' }}/>)}</span>;
}

/** The pane whose composer had the keyboard when its chat was replaced (/fork, /clear, the first message to a past chat): the next composer there takes over. */
let typing: { pane: PaneId; at: [number, number]; created?: boolean } | undefined;
export const takesOverTyping = (from: typeof typing, pane: PaneId, modalOpen: boolean, active: Element | null, body: Element) =>
  // The new-agent dialog hands the focus back to the button that opened it, so only a text field in use counts there.
  from?.pane === pane && !modalOpen && (!active || active === body || (!!from.created && !active.matches('input, textarea, select')));

const StudioComposer = memo(function StudioComposer({
  workspace, chrome, paneKey, archiveMessages, queued, target, gate, activeTurnId, settings, runningModel, cap, allowModelInput, billingDisabled, draft, setDraft, cwd, projectLabel,
  safeCopy, desktopOnly, onContinueInCli, continueDisabled, settingsDisabled, onSettingsChange, canSend, active, steering, onSend, onStop, stopDisabled, tokenUsage, cliPicker,
}: {
  target?: HarnessThreadSummary; gate?: ApprovalGate;
  workspace: Workspace; chrome: PaneChrome; paneKey: string; archiveMessages?: SessionMessage[]; queued?: QueuedTurn[]; settings: ProviderSettings; runningModel?: string | null; cap?: ProviderCapabilities;
  allowModelInput?: boolean; billingDisabled: boolean; activeTurnId?: string | null; draft: string; setDraft: (v: React.SetStateAction<string>) => void;
  cwd?: string | null; projectLabel?: string | null; safeCopy?: boolean; desktopOnly?: boolean; onContinueInCli?: () => void; continueDisabled?: boolean;
  settingsDisabled: boolean; onSettingsChange: (s: ProviderSettings) => Promise<void>; tokenUsage?: TurnTokenUsage;
  canSend: boolean; active: boolean; steering: boolean; onSend: (t: ComposedTurn, s?: ProviderSettings) => Promise<boolean>; onStop?: () => void; stopDisabled?: boolean;
  cliPicker?: React.ReactNode;
}) {
  const composer = useRef<HTMLFormElement>(null);
  const [width, setWidth] = useState(chrome.split ? 400 : 1000);
  const compact = width <= 800, foldTools = width < 560, foldModel = width < 400, foldVoice = width < 292;
  useLayoutEffect(() => {
    const el = composer.current;
    if (!el) return;
    const measure = () => setWidth(el.clientWidth);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);
  const { voice, observedModels, ko, privacy, onToast: onNotice, privacyRef } = workspace, { pane, focused, wide, runCommand: onCommand, privateDraft } = chrome;
  const onError = useCallback((m: string) => onNotice(failText(m, ko, privacyRef.current)), [onNotice, ko, privacyRef]);
  const creditControls = workspace.creditControlsFor(settings), provider = settings.provider, nativeApi = usesNativeApi(settings), brand = providerStyle[provider];
  const guard = useComposerGuard(), [sendKey] = useComposerSendKey(), field = useRef<HTMLTextAreaElement>(null), sendingRef = useRef(false), queuedInline = useRef<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [review, setReview] = useState<{ gate: ApprovalGate; text: string } | null>(null);
  useEscape(!!review, () => setReview(null), () => sendingRef.current);
  const hiddenDraft = workspace.presentationMode || privacy && (privateDraft || draft.includes('[Diff review]') || /\[Attached (?:image|video|audio|document|file):/.test(draft)), visibleDraft = hiddenDraft ? '' : draft, listening = focused && voice.listening;
  useLayoutEffect(() => { if (focused && hiddenDraft) voice.commitForImmediateSend(); }, [focused, hiddenDraft, voice.commitForImmediateSend]);
  const picker = useComposerPicker(field, visibleDraft, setDraft, provider, cwd, cap, privacy, ko, hiddenDraft || listening || nativeApi);
  // Only an archived chat's composer passes `continueDisabled`; sending from it opens the live chat in its place.
  const images = useComposerImages(paneKey, ko, privacy, onNotice, continueDisabled || (continueDisabled !== undefined && submitting)); // its messages are fixed copy, so privacy mode need not mask them
  // Don't send a pre-existing draft while the Mac is opening its microphone.
  const startingMic = listening && voice.nativeStarting;
  const finishingMic = listening && voice.finishing;
  // A manual Stop still accepts one explicit Send until the local decoder finishes.
  const waitingForSend = finishingMic && (!voice.local || voice.sendPending);
  const taskStopAfter = useRef(0);
  // Local recognition can have speech buffered even before the first preview.
  const parsed = parseDraft(draft, provider, ko, nativeApi, images.hasImages, hiddenDraft, images.pending, submitting || startingMic, settingsDisabled, canSend, active, steering, listening && voice.local);
  const liveSteering = active && steering && !gate, steer = liveSteering && parsed.needsTurn && !parsed.inline;
  const action = gate && parsed.needsTurn ? L(ko, 'Choose how to queue', '예약 방법 선택') : safeCopy && parsed.needsTurn ? L(ko, 'Copy and open app', '복사 후 앱 열기') : steer ? L(ko, 'Send to current task', '진행 중인 작업에 보내기') : parsed.queue ? L(ko, 'Queue', '대기열 추가') : L(ko, 'Send', '전송');
  const placeholder = gate ? L(ko, 'Write a follow-up while approval is pending…', '승인 대기 중 · 다음 작업에 보낼 지시…') : liveSteering ? L(ko, 'Add instructions to the current task…', '진행 중인 작업에 지시 추가…') : active ? L(ko, 'Queue a follow-up…', '다음 메시지를 대기열에 추가…') : safeCopy ? L(ko, 'Draft a message to paste in Antigravity…', 'Antigravity에 붙여넣을 메시지…')
    : provider === 'claude' ? L(ko, 'Reply to Claude...', 'Claude에게 답장하기...') : provider === 'antigravity' ? L(ko, 'Ask Antigravity...', 'Antigravity에게 물어보기...') : L(ko, 'Ask Codex anything', 'Codex에게 무엇이든 물어보세요');
  const folder = privacy ? L(ko, 'Workspace', '작업공간') : projectLabel?.trim() || baseName(cwd) || cwd;
  const btn = 'inline-flex size-9 shrink-0 items-center justify-center transition-colors disabled:opacity-35 ' + brand.send;
  const solid = btn + ' bg-[var(--chat-send-bg)] text-[var(--chat-send-ink)] enabled:hover:bg-[var(--chat-send-hover)]', outlined = btn + ' border border-[var(--border-strong)] text-[var(--ink)] enabled:hover:bg-[var(--surface-hover)]';
  const sending = listening || !onStop || steering || !parsed.disabled, micLbl = liveSteering ? L(ko, 'Dictate a steer', '음성으로 방향 조정') : L(ko, 'Dictate message', '음성 입력');
  const previousButtons = useRef({ listening, sending });
  useLayoutEffect(() => {
    // Both Stop dictation and Queue can give their exact screen position to
    // Stop task. Guard from the actual transition, even after a slow decode.
    const previous = previousButtons.current;
    if ((previous.listening && !listening) || (previous.sending && !sending)) taskStopAfter.current = Date.now() + 450;
    previousButtons.current = { listening, sending };
  }, [listening, sending]);
  useLayoutEffect(() => {
    const el = field.current, from = typing; if (!el) return;
    if (from?.pane === pane) typing = undefined;
    if (from && takesOverTyping(from, pane, isModalOpen(), document.activeElement, document.body)) { el.focus({ preventScroll: true }); el.setSelectionRange(...from.at); }
    return () => { if (document.activeElement === el) typing = { pane, at: [el.selectionStart, el.selectionEnd] }; };
  }, [pane]);
  useComposerHeight(field, visibleDraft, compact ? 112 : 144);
  const changedNotice = L(ko, 'The approval changed. Your draft is saved.', '승인 상태가 바뀌어 초안을 남겼습니다.');
  const approvalChanged = !!review && (!gate || gateKey(review.gate) !== gateKey(gate));
  const stale = !!review && (approvalChanged || review.text !== draft || hiddenDraft);
  useEffect(() => {
    if (stale && !submitting) {
      setReview(null);
      if (approvalChanged) onNotice(changedNotice);
    }
  }, [stale, approvalChanged, submitting, changedNotice, onNotice]);
  type FinalDictation = {
    text: string; paneKey: string; task: string; settings: string;
    approval?: string; attachmentIds: number[];
  };
  // Compare values at Send and at completion. Stream refreshes may replace
  // objects or advance last_seq without changing the task or its settings.
  const voiceTask = () => JSON.stringify([target?.thread_id, target?.epoch, target?.last_completed_seq ?? 0, activeTurnId,
    target?.status, active, steering, !!safeCopy, !!onContinueInCli, cwd]);
  const voiceSettings = () => JSON.stringify(settings, Object.keys(settings).sort());
  async function submit(mode: 'send' | 'queue' | 'keep' | 'decline' = 'send', spoken?: FinalDictation) {
    if (sendingRef.current || stale || startingMic || (waitingForSend && !spoken)) return;
    if (spoken && (!focused || !field.current || spoken.paneKey !== paneKey)) return;
    if (spoken && spoken.approval !== (gate && gateKey(gate))) { onNotice(changedNotice); return; }
    if (spoken && spoken.task !== voiceTask()) {
      onNotice(L(ko, 'The current task changed. Check your draft and send again.', '진행 중인 작업이 바뀌었습니다. 초안을 확인하고 다시 보내 주세요.'));
      return;
    }
    if (spoken && spoken.settings !== voiceSettings()) {
      onNotice(L(ko, 'Execution settings changed. Check your draft and send again.', '실행 설정이 바뀌었습니다. 초안을 확인하고 다시 보내 주세요.'));
      return;
    }
    if (spoken && (images.pending || images.sentIds.length !== spoken.attachmentIds.length || images.sentIds.some((id, i) => id !== spoken.attachmentIds[i]))) {
      onNotice(L(ko, 'Attachments changed. Check your draft and send again.', '첨부 파일이 바뀌었습니다. 초안을 확인하고 다시 보내 주세요.'));
      return;
    }
    const deciding = mode === 'keep' || mode === 'decline';
    if (deciding !== !!review) return;
    // Recheck approval, queue and send rules against the current chat once the last words arrive.
    if (!spoken && listening && voice.local) {
      if (parsed.disabled) return;
      const intent = { paneKey, task: voiceTask(), settings: voiceSettings(), approval: gate && gateKey(gate), attachmentIds: [...images.sentIds] };
      voice.deferSend(text => void submitRef.current(mode, { ...intent, text }));
      return;
    }
    const subDraft = spoken?.text ?? (listening ? voice.commitForImmediateSend() : null) ?? draft;
    const p = parseDraft(subDraft, provider, ko, nativeApi, images.hasImages, hiddenDraft, images.pending, submitting, settingsDisabled, canSend, active, steering);
    if (p.disabled) return;
    picker.dismiss(); if (p.hint) { onNotice(p.hint); return; }
    if (active && p.inline) { if (subDraft !== draft) setDraft(subDraft); queuedInline.current = subDraft; onNotice(L(ko, 'Will run when the turn finishes. Edit draft to cancel.', '현재 턴이 끝나면 명령을 실행합니다. 초안을 수정하면 취소됩니다.')); return; }
    // Only what is staged now belongs to this message; files attached while it is being sent stay for the next one.
    const prompt = !nativeApi && provider === 'antigravity' && p.text.toLowerCase() === '/quota' ? '/usage' : p.text;
    const { command, turn, sentChipIds } = composerSubmission(p.local, p.plan ? p.plan.argument : prompt, images);
    if (gate && turn && p.needsTurn && !review) {
      if (subDraft !== draft) setDraft(subDraft);
      setReview({ gate, text: subDraft }); return;
    }
    if (turn && (review || p.queue || (mode === 'queue' && active && p.needsTurn))) {
      if (review) {
        sendingRef.current = true; setSubmitting(true);
        try {
          if (!await confirmFollowup(review.gate, mode === 'decline', api)) { onNotice(changedNotice); return; }
          // A fast completion can arrive before the HTTP acknowledgement. Anchor
          // the queue to the turn visible when the user made their decision.
          enqueueTurn(paneKey, { turn, plan: !!p.plan, after: queueBaseline(review.gate.thread) });
        } catch (e) {
          onNotice(/approval_not_pending|approval_expired|invalid_approval_decision/.test(errorMessage(e)) ? changedNotice :
            L(ko, 'Could not verify approval. Draft saved, nothing queued.', '승인 상태를 확인하지 못해 예약하지 않고 초안을 남겼습니다.'));
          return;
        } finally {
          setReview(null); sendingRef.current = false; setSubmitting(false); void workspace.refreshStream();
        }
      } else if (mode === 'queue' && target) {
        enqueueTurn(paneKey, { turn, plan: !!p.plan, after: queueBaseline(target) });
      } else workspace.queue.add(paneKey, turn, !!p.plan);
      workspace.command.forget(paneKey);
      images.clearSent(sentChipIds); setDraft(prev => (prev === draft || prev === subDraft ? '' : prev)); return;
    }
    sendingRef.current = true; setSubmitting(true);
    try {
      if (command) await onCommand(command.name, command.argument, archiveMessages);
      else {
        let nextS: ProviderSettings | undefined;
        if (p.plan && settings.provider !== 'codex') { nextS = planSettings(settings); await onSettingsChange(nextS); onNotice(L(ko, 'Switched to plan mode.', '계획 모드로 전환했습니다.')); }
        if ((turn.prompt || turn.attachments) && !await onSend(turn, nextS)) return;
        images.clearSent(sentChipIds);
      }
      setDraft(prev => (prev === draft || prev === subDraft ? '' : prev));
    } catch (e) { if (e instanceof Notice) onNotice(e.message); else onError(errorMessage(e)); }
    finally { sendingRef.current = false; setSubmitting(false); }
  }
  function cancelQueued(id: number) {
    const item = removeQueued(id); if (!item || draft.trim() || images.hasAttachments) return;
    // Nothing else is being written, so hand the message back for editing.
    if (privacy) workspace.queue.maskDraft(paneKey);
    takeBackQueued(item, { listening, commit: voice.commitForImmediateSend, write: setDraft }); workspace.command.migrate('queue:' + id, paneKey);
    images.restage(item.turn.attachments ?? []); field.current?.focus();
  }
  const submitRef = useRef(submit); useLayoutEffect(() => { submitRef.current = submit; });
  useEffect(() => {
    if (queuedInline.current === null) return;
    if (listening || !parsed.inline || draft !== queuedInline.current || hiddenDraft) queuedInline.current = null;
    else if (!active && !parsed.disabled) { queuedInline.current = null; void submitRef.current(); }
  }, [parsed.inline, parsed.disabled, draft, hiddenDraft, active, listening]);
  const changeSettings = async (next: ProviderSettings) => { if (workspace.presentationMode || finishingMic || sendingRef.current) return; sendingRef.current = true; setSubmitting(true); try { await onSettingsChange(next); } catch (e) { onError(errorMessage(e)); } finally { sendingRef.current = false; setSubmitting(false); } };
  const tokTotal = tokenUsage && tokenUsage.total_tokens > 0 ? compactNum.format(tokenUsage.total_tokens) : '';
  const tokPct = tokenUsage?.model_context_window && tokenUsage.model_context_window > 0 ? Math.round(100 * tokenUsage.total_tokens / tokenUsage.model_context_window) + '%' : '';
  const tokDetail = tokenUsage && tokTotal ? [[L(ko, 'Input', '입력'), tokenUsage.input_tokens], [L(ko, 'Output', '출력'), tokenUsage.output_tokens], [L(ko, 'Cached', '캐시'), tokenUsage.cached_input_tokens], [L(ko, 'Reasoning', '추론'), tokenUsage.reasoning_tokens], ...(tokPct ? [[L(ko, 'Context', '컨텍스트'), tokPct + ' (' + tokenUsage.model_context_window?.toLocaleString() + ' tok)']] : [])].map(([n, v]) => n + ' ' + v.toLocaleString()).join(' · ') : '';
  const shortcuts = !workspace.presentationMode && !nativeApi && <ComposerToolbar tools={picker.tools} attach={null}/>;
  const attach = !workspace.presentationMode && images.button;
  const location = !workspace.presentationMode && cwd && <span title={privacy ? undefined : cwd} className={'inline-flex min-w-0 max-w-44 items-center gap-1 px-2 py-1 text-[11.5px] text-[var(--ink-muted)] ' + brand.pill + (provider === 'antigravity' ? ' border border-[var(--chat-pill-border)]' : '')}><FolderOpen size={12} aria-hidden="true" className="shrink-0"/><span className="truncate font-mono-num">{folder}</span></span>;
  const sendKeyTool = !workspace.presentationMode && <SendKeyToggle ko={ko}/>;
  const voiceTools = !workspace.presentationMode && !listening && (
    <ToolBtn label={micLbl} title={!voice.sttSupported ? L(ko, 'Dictation unavailable.', '음성 입력 미지원') : micLbl} disabled={!voice.sttSupported || hiddenDraft || submitting} onClick={() => {
      // A queued /help must never turn into Send while the first spoken words are still buffered.
      queuedInline.current = null;
      voice.startListening(draft);
      field.current?.focus();
    }} className={paneTool + ' size-9 rounded-[7px]'}><Mic size={16}/></ToolBtn>
  );
  const usageInfo = !workspace.presentationMode && (cap?.cli_version || tokTotal) && <div className="flex flex-wrap items-center justify-center gap-x-2 px-2 text-[10.5px] text-[var(--ink-muted)]">
      {cap?.cli_version && <span className="font-mono-num">{provider === 'antigravity' ? 'agy' : provider} {cap.cli_version}</span>}
      {tokTotal && <span title={tokDetail} aria-label={tokTotal + ' tok · ' + tokDetail} className="rounded-[4px] border border-[var(--border)] px-1.5 py-0.5 font-mono tabular-nums">{tokTotal} tok{tokPct && ' · ' + tokPct}</span>}
    </div>;
  const controls = (secondary: React.ReactNode) => <ControlsPopover ko={ko}>
    {secondary}
    {compact && !workspace.presentationMode && <div className="flex w-full flex-wrap items-center gap-1 border-t border-[var(--border)] pt-1.5">
      {foldTools && shortcuts}{foldVoice && voiceTools}{sendKeyTool}{location}{usageInfo}
    </div>}
  </ControlsPopover>;
  const controlsLocked = workspace.presentationMode || submitting || finishingMic;
  const providerBar = <ProviderControlsBar renderSecondary={foldModel ? undefined : controls} settings={settings} runningModel={runningModel} cap={cap} allowModelInput={allowModelInput} observedModels={observedModels} billingDisabled={controlsLocked || billingDisabled} {...creditControls} ko={ko} privacy={privacy} disabled={controlsLocked || settingsDisabled} onChange={next => void changeSettings(next)}/>;
  const queueHint = L(ko, 'Option+Enter queues the next message', '⌥Enter로 다음 작업 예약');
  const reviewTitle = L(ko, 'An approval is pending', '승인 요청이 대기 중입니다');
  return <div className="studio-composer shrink-0">
    {review && !stale && <ModalShell label={reviewTitle} canClose={() => !sendingRef.current} onClose={() => setReview(null)} className="max-w-md overflow-y-auto p-5">
      <h3 className="flex items-center gap-2 font-semibold"><ShieldAlert size={17}/>{reviewTitle}</h3>
      {!privacy && <p className="mt-2 truncate text-sm text-[var(--ink-secondary)]">{review.gate.thread.title}</p>}
      <p className="mt-2 text-sm">{L(ko, 'Your follow-up will be sent after the current task completes successfully.', '현재 작업이 정상적으로 끝나면 추가 지시를 보냅니다.')}</p>
      <div className="mt-4 flex flex-wrap items-center justify-end gap-2 text-sm">
        <button type="button" data-autofocus disabled={submitting} className="mr-auto rounded-md px-2 py-2 hover:bg-[var(--surface-hover)]" onClick={() => setReview(null)}>{L(ko, 'Cancel', '취소')}</button>
        {!privacy && declineChoice(review.gate) && <button type="button" disabled={submitting} className="te-key rounded-md px-3 py-2 text-[var(--danger-ink)]" onClick={() => void submit('decline')}>{L(ko, 'Decline and queue', '거절하고 예약')}</button>}
        <button type="button" disabled={submitting} className="te-key-signal rounded-md px-3 py-2 font-medium" onClick={() => void submit('keep')}>{L(ko, 'Keep pending and queue', '승인 유지하고 예약')}</button>
      </div>
    </ModalShell>}
    <form ref={composer} {...guard.formEvents} {...(!hiddenDraft && images.events)} onSubmit={e => guard.submit(e, () => void submit())} style={{ boxShadow: 'var(--chat-composer-shadow)' }}
      className={'relative mx-auto ' + readingWidth(wide) + ' border border-[var(--chat-composer-border)] bg-[var(--chat-composer-bg)] px-3 pb-2.5 pt-3 transition-colors focus-within:border-[var(--chat-composer-focus)] ' + brand.composer}>
      {onContinueInCli ? <div role="status" className="mb-2 flex flex-wrap items-center gap-x-3 gap-y-1 rounded-[7px] border border-[var(--chat-pill-border)] bg-[var(--chat-pill-bg)] px-3 py-1.5 text-[11.5px] text-[var(--ink-secondary)]">
        <span>{L(ko, 'Antigravity desktop chat · Sending continues in CLI with context', 'Antigravity 앱 대화 · 메시지를 보내면 맥락을 담아 CLI로 이어갑니다')}</span>
        <button type="button" disabled={continueDisabled || hiddenDraft || images.pending || submitting || startingMic || waitingForSend} onClick={() => { if (parsed.text || images.hasImages || (listening && voice.local)) void submit(); else onContinueInCli(); }} className="ml-auto inline-flex cursor-pointer items-center gap-1 font-medium text-[var(--chat-accent-ink)] hover:underline disabled:cursor-default disabled:opacity-45">{L(ko, 'Continue in CLI', 'CLI에서 이어가기')} <ArrowUpRight size={12}/></button>
      </div> : <div className="mb-2 empty:hidden"><AvailabilityBanner cap={liveSteering ? undefined : cap} ko={ko} privacy={privacy} onError={onError} safeCopy={safeCopy} desktopOnly={desktopOnly}/></div>}
      {!!queued?.length && <QueuedPromptStrip items={queued} active={active} steering={liveSteering} ko={ko} privacy={privacy} readOnly={workspace.presentationMode} approvalPending={!!gate} onSendNow={workspace.queue.sendNow} onCancel={cancelQueued}/>}
      {!workspace.presentationMode && images.previews}
      {listening && <div className="mb-2 flex min-w-0 items-center gap-2 rounded-[6px] border border-[var(--chat-pill-border)] bg-[var(--chat-pill-bg)] py-1 pl-3 pr-1.5 text-xs text-[var(--ink-secondary)]">
        <VoiceWaveform voice={voice}/><span role="status">
          {voice.local && 'KoASR · '}{voice.starting ? L(ko, 'Starting mic…', '마이크 준비 중…') : voice.sendPending ? L(ko, 'Finishing · Send pending', '인식 마무리 중 · 전송 대기') : voice.finishing ? L(ko, 'Finishing…', '인식 마무리 중…') : L(ko, 'Listening…', '듣고 있어요…')}
        </span>
        <button type="button" className={paneTool + ' ml-auto'} onClick={() => { voice.cancelListening(); field.current?.focus(); }}>{L(ko, 'Cancel', '취소')}</button>
      </div>}
      <textarea ref={field} data-composer rows={1} value={visibleDraft} readOnly={hiddenDraft} aria-label={L(ko, 'Message', '메시지')} {...picker.aria}
        placeholder={workspace.presentationMode ? L(ko, 'DEMO MODE', '데모 모드') : hiddenDraft ? L(ko, 'Turn off privacy mode to edit this draft.', '프라이버시 모드를 꺼 주세요.') : placeholder}
        className="block max-h-36 min-h-9 w-full resize-none bg-transparent px-1.5 py-1 text-[15px] leading-relaxed text-[var(--ink)] outline-none placeholder:text-[var(--ink-muted)]"
        onChange={e => { workspace.command.forget(paneKey); workspace.command.forget('fork:' + paneKey); if (listening) voice.commitForImmediateSend(); picker.onEdit(e.currentTarget); }} onSelect={e => picker.onSelect(e.currentTarget)} onBlur={picker.dismiss}
        onKeyDown={e => {
          if (guard.blocked() || picker.onKeyDown(e)) return;
          if (active && isQueueKey(e)) { e.preventDefault(); if (!e.repeat) void submit('queue'); return; }
          if (isComposerSendKey(e, sendKey)) { e.preventDefault(); if (!e.repeat) e.currentTarget.form?.requestSubmit(); }
        }}/>
      {!workspace.presentationMode && picker.popup}
      <div className="mt-1.5 flex items-center gap-2" data-composer-bar="">
        <div className="flex min-w-0 flex-1 items-center gap-1">
          <div className="flex shrink-0 items-center gap-0.5 empty:hidden [&>button]:size-8">{!foldTools && shortcuts}{attach}</div>
          {cliPicker}
          {foldModel ? controls(providerBar) : providerBar}
          {!compact && location}
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          {!compact && sendKeyTool}
          {!foldVoice && voiceTools}
          {listening ? <ToolBtn key="dictation" label={L(ko, 'Stop dictation', '음성 입력 중지')} title={L(ko, 'Stop dictation and keep draft', '음성 입력 중지 · 초안 유지')} disabled={finishingMic}
            className={btn + ' border border-current/20 bg-[var(--danger-bg)] text-[var(--danger-ink)] enabled:hover:border-current'}
            onClick={() => {
              voice.finishListening();
              field.current?.focus();
            }}>{finishingMic ? <LoaderCircle size={16} className="motion-safe:animate-spin"/> : <Square size={13} fill="currentColor"/>}</ToolBtn>
            : onStop && <ToolBtn key="task" label={L(ko, 'Stop', '중단')} title={L(ko, 'Stop current task', '진행 중인 작업 중단')} disabled={stopDisabled || workspace.presentationMode}
              onClick={() => { if (Date.now() >= taskStopAfter.current) onStop(); }} className={sending ? outlined : solid}><Square size={12} fill="currentColor"/></ToolBtn>}
          {sending && <button type="submit" title={liveSteering ? action + ' · ' + queueHint : action} aria-label={action} disabled={parsed.disabled || waitingForSend} className={solid}>{safeCopy && parsed.needsTurn ? <Copy size={15}/> : steer ? <ArrowUpRight size={18}/> : parsed.queue ? <ListPlus size={17}/> : <ArrowUp size={18} strokeWidth={2.25}/>}</button>}
        </div>
      </div>
    </form>
    {!compact && usageInfo && <div className="mt-1.5">{usageInfo}</div>}
  </div>;
});
