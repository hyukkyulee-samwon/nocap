import type { SessionSearchScope } from './sessionSearch';
import { normalizeUpdateStatus } from './buildVersion';
import type {
  AccountPerksSummary, ApiCreditsStatusResponse, ApprovalResolution, AttachmentRef, AttachmentUploadResponse,
  AutoFailoverResponse, AutoFailoverSettings, AutoRedeemBankedSettings, AutoStart5hSettings, BankedResetCredit, BillingInfo, CreateHarnessThreadRequest,
  DashboardResponse, DiscoveredWorkspace, GitStatusInfo, HarnessThreadSummary, InstalledBrowser, LocalIsolationReport, ManagedWorktreeInfo, MenuBarMode,
  NewsSnapshot, NotificationCategory, NotificationHistoryMutationResponse, NotificationHistoryResponse, NotificationSettings, OAuthSessionView, OpenNativeAppResp, PickFolderResponse, ProbeResetResp, PromoEvent,
  ProtectedCapacityPolicy, ProviderCapabilities, ProviderKind, ProviderSettings, RelayExecuteReply, RelayExecuteRequest, RelayPreview, RemoteDeviceInfo, RemotePairingInvite, RemoteStatus,
  ServiceStatusItem, SessionDetail, SessionSummary, SetupStatus, SideExchange, SideQuestionResponse,
  SlashCommandInfo, StudioRunRequest, StudioRunResponse, SwarmSnapshot, TelegramStatus, ThreadCommandResponse,
  ThreadRecoverReply, ThreadRecoverReq, ThreadRecoveryReply, ThreadSnapshot,
  UpdateStatus, UsageAnalytics, WorkspaceCwdCheck, WorkspaceFileEntry, WorktreeMergeOutcome, WsClientMsg,
  RecapRange, RecapResponse, VaultExportResult, VaultSearchResponse, VaultSessionRecord, VaultStatusResponse, VaultSyncResult,
} from './types';
import type { Lang } from './i18n';

type ActivateResp = { ok: boolean; activated_label: string; daemon_restarted: boolean; daemon_note?: string | null; dashboard: DashboardResponse };
type CreditResp = { ok: boolean; status: ApiCreditsStatusResponse; dashboard: DashboardResponse };
type PrefsResp = { ok: boolean; menu_bar_mode: MenuBarMode; sync_interval_mins: number; auto_failover?: AutoFailoverResponse; auto_failover_codex: boolean };
type CommandBody<Op extends WsClientMsg['op']> = Omit<Extract<WsClientMsg, { op: Op }>, 'op' | 'thread_id' | 'command_id'> & { command_id?: string };

export class HttpError extends Error {
  constructor(readonly status: number, message: string) { super(message); }
}

const TIMEOUT = 30_000;
const SLOW = 180_000;
const etagCache = new Map<string, { etag: string; data: unknown }>();
const inflightGet = new Map<string, { run: Promise<unknown>; ctrl: AbortController }>();
let capabilityAccounts: string | undefined;
const dashboardPath = (lang: Lang) => `/api/dashboard?lang=${lang}`;

export function invalidateDashboard() {
  for (const lang of ['en', 'ko'] as const) {
    const path = dashboardPath(lang);
    inflightGet.get(path)?.ctrl.abort();
    inflightGet.delete(path);
    etagCache.delete(path);
  }
  // Let older reports finish so a pending range change doesn't treat invalidation as a failure.
  for (const path of inflightGet.keys()) if (path.startsWith('/api/analytics?')) inflightGet.delete(path);
  inflightGet.delete('/api/api-credits/status');
}

export function affectsDashboard(path: string) {
  return /^\/api\/(accounts|discover|refresh|api-credits|news|promos|prefs|settings|policies|notifications|auto-start-5h|auto-redeem-banked|auto-failover|oauth\/sessions\/[^/]+\/code)(?:[/?]|$)/.test(path);
}

async function request<T>(path: string, init?: RequestInit, timeoutMs = TIMEOUT): Promise<T> {
  const isGet = !init?.method || init.method === 'GET';
  if (isGet && !init?.signal) {
    const active = inflightGet.get(path);
    if (active) return active.run as Promise<T>;
  }
  const ctrl = new AbortController();
  const run = (async (): Promise<T> => {
    let timedOut = false;
    const timer = setTimeout(() => { timedOut = true; ctrl.abort(); }, timeoutMs);
    const outer = init?.signal;
    const fwd = () => ctrl.abort();
    if (outer?.aborted) ctrl.abort(); else outer?.addEventListener('abort', fwd, { once: true });
    try {
      const cached = isGet ? etagCache.get(path) : undefined;
      const headers: Record<string, string> = { ...(init?.body !== undefined ? { 'Content-Type': 'application/json' } : {}), ...(cached ? { 'If-None-Match': cached.etag } : {}), ...(init?.headers as Record<string, string> | undefined) };
      const res = await fetch(path, { ...init, headers, signal: ctrl.signal });
      ctrl.signal.throwIfAborted();
      if (res.status === 304 && cached) return cached.data as T;
      if (!res.ok) {
        let msg = `HTTP ${res.status}`;
        try { const b = await res.json(); if (b?.error) msg = b.error; } catch { /* ignore */ }
        throw new HttpError(res.status, msg);
      }
      const text = await res.text();
      ctrl.signal.throwIfAborted();
      if (!isGet && affectsDashboard(path)) invalidateDashboard();
      // A poll started before QR creation cannot tell whether the new invite is still valid.
      if (!isGet && path === '/api/remote/pairings') {
        inflightGet.delete('/api/remote/status');
        inflightGet.delete('/api/remote/status?refresh=1');
      }
      const data = text ? (JSON.parse(text) as T) : (undefined as T);
      const etag = isGet ? res.headers.get('etag') : null;
      if (etag) {
        if (!etagCache.delete(path) && etagCache.size >= 64) etagCache.delete(etagCache.keys().next().value!);
        etagCache.set(path, { etag, data });
      }
      return data;
    } catch (e) {
      if (timedOut) throw new HttpError(504, 'request_timeout');
      throw e;
    } finally { clearTimeout(timer); outer?.removeEventListener('abort', fwd); }
  })();
  if (isGet && !init?.signal) {
    inflightGet.set(path, { run, ctrl });
    return run.finally(() => { if (inflightGet.get(path)?.run === run) inflightGet.delete(path); });
  }
  return run;
}

const enc = encodeURIComponent;
const tp = (id: string) => `/api/harness/threads/${enc(id)}`;
const ap = (id: string, sub = '') => `/api/accounts/${enc(id)}${sub}`;
const send = (method: 'POST' | 'PATCH' | 'DELETE', body?: unknown): RequestInit => body === undefined ? { method } : { method, body: JSON.stringify(body) };
const post = (b?: unknown) => send('POST', b);
const patch = (b: unknown) => send('PATCH', b);
const del = (b?: unknown) => send('DELETE', b);

/** URL to view / stream / download an uploaded attachment (`GET /api/harness/attachments/{id}`, Range-capable). */
export const attachmentUrl = (id: string) => '/api/harness/attachments/' + enc(id);

/** Streams the raw file body (no base64 bloat) to `POST /api/harness/attachments`; mirrors `request()`'s HttpError convention. */
async function uploadAttachmentFile(file: File): Promise<AttachmentUploadResponse> {
  const mime = file.type || 'application/octet-stream';
  const res = await fetch('/api/harness/attachments', {
    method: 'POST',
    headers: { 'Content-Type': mime, 'X-Attachment-Name': enc(file.name || 'file'), 'X-Attachment-Mime': mime },
    body: file,
  });
  if (!res.ok) {
    let msg = `HTTP ${res.status}`;
    try { const b = await res.json(); if (b?.error) msg = b.error; } catch { /* ignore */ }
    throw new HttpError(res.status, msg);
  }
  return (await res.json()) as AttachmentUploadResponse;
}

export interface RelayPreviewRequest {
  source_thread_id?: string;
  source_provider?: ProviderKind;
  source_session_id?: string;
  target_provider?: ProviderKind;
}

export const api = {
  updateProtectedCapacity: (policies: ProtectedCapacityPolicy[]) =>
    request<{ ok: boolean; protected_capacity: ProtectedCapacityPolicy[] }>('/api/policies/protected-capacity', post({ policies })),
  previewRelayHandoff: (req: RelayPreviewRequest) => request<RelayPreview>('/api/relay/preview', post(req)),
  executeRelayHandoff: (req: RelayExecuteRequest) => request<RelayExecuteReply>('/api/relay/execute', post(req), SLOW),

  getHarnessCapabilities: (accounts?: string) => {
    // Concurrent probes can share a GET only while the same accounts are active.
    const path = '/api/harness/capabilities';
    if (accounts !== capabilityAccounts) inflightGet.delete(path);
    capabilityAccounts = accounts;
    return request<ProviderCapabilities[]>(path, undefined, SLOW);
  },
  getHarnessCommands: (provider: ProviderKind, cwd?: string) => request<SlashCommandInfo[]>(`/api/harness/commands?${new URLSearchParams(cwd ? { provider, cwd } : { provider })}`),
  getHarnessFiles: (cwd: string, q: string) => request<WorkspaceFileEntry[]>(`/api/harness/files?${new URLSearchParams({ cwd, q })}`),
  uploadAttachment: (body: { name: string; mime: string; data_base64: string }) => request<AttachmentUploadResponse>('/api/harness/attachments', post(body)),
  uploadAttachmentFile,
  attachmentUrl,
  getHarnessThreads: () => request<HarnessThreadSummary[]>('/api/harness/threads'),
  createHarnessThread: (body: CreateHarnessThreadRequest & { command_id?: string }) => request<HarnessThreadSummary>('/api/harness/threads', post(body), SLOW),
  turnReceipt: (id: string, cmd: string) => request<{status:'accepted'|'unconfirmed'|'rejected'|'unknown'; turn_id?:string}>(tp(id) + '/receipts/' + enc(cmd)),
  threadChecks: (id: string) => request<{ ready:boolean; seq:number; epoch:string; checks:Record<string, {status:string; count:number}> }>(tp(id) + '/checks'),
  sessionSnooze: (id: string, change?: { epoch: string; minutes: number; expected_until_ms: number }) =>
    request<{ until_ms: number }>(tp(id) + '/snooze', change ? post(change) : undefined),
  getHarnessThread: (id: string, signal?: AbortSignal) => request<ThreadSnapshot>(tp(id), signal ? { signal } : undefined),
  closeHarnessThread: (id: string) => request<{ ok: boolean }>(tp(id), del()),
  getThreadRecovery: (id: string, signal?: AbortSignal) =>
    request<ThreadRecoveryReply>(`${tp(id)}/recovery`, signal ? { signal } : undefined),
  recoverThread: (id: string, body: ThreadRecoverReq) => {
    etagCache.delete(`${tp(id)}/recovery`);
    return request<ThreadRecoverReply>(`${tp(id)}/recover`, post(body));
  },
  dismissThreadRecovery: (id: string) => {
    etagCache.delete(`${tp(id)}/recovery`);
    return request<{ ok: boolean; thread: HarnessThreadSummary }>(`${tp(id)}/recovery/dismiss`, post({}));
  },
  sendHarnessTurn: (id: string, body: CommandBody<'send_turn'> & { attachments?: AttachmentRef[] }) => request<{ ok: boolean; thread_id: string; turn_id?: string | null }>(`${tp(id)}/turns`, post(body)),
  askSideQuestion: (threadId: string, question: string, history: SideExchange[] = [], command_id?: string) => request<SideQuestionResponse>(`${tp(threadId)}/side-question`, post({ question, history, command_id }), SLOW),
  runThreadCommand: (threadId: string, command: string, argument?: string, command_id?: string) => request<ThreadCommandResponse>(`${tp(threadId)}/command`, post({ command, argument, command_id }), SLOW),
  steerHarnessTurn: (id: string, body: CommandBody<'steer_turn'> & { attachments?: AttachmentRef[] }) => request<{ ok: boolean }>(`${tp(id)}/steer`, post(body)),
  interruptHarnessTurn: (id: string, body: CommandBody<'interrupt_turn'>) => request<{ ok: boolean }>(`${tp(id)}/interrupt`, post(body)),
  updateHarnessSettings: (id: string, settings: ProviderSettings) => request<HarnessThreadSummary>(`${tp(id)}/settings`, patch({ settings })),
  switchHarnessCli: (id: string, provider: ProviderKind, settings?: ProviderSettings) => request<HarnessThreadSummary>(`${tp(id)}/switch`, post({ provider, settings }), SLOW),
  detachHarnessSession: (id: string, provider?: ProviderKind, command_id?: string) => request<import('./types').DetachHarnessSessionResponse>(`${tp(id)}/detach`, post({ provider, command_id }), SLOW),
  setThreadRemoteShared: (threadId: string, shared: boolean) => request<HarnessThreadSummary>(`${tp(threadId)}/share`, patch({ remote_shared: shared })),
  resolveHarnessApproval: (id: string, resolution: ApprovalResolution) => request<{ ok: boolean }>(`/api/harness/approvals/${enc(id)}`, post(resolution)),
  getGitStatus: (cwd: string) => request<GitStatusInfo>(`/api/harness/git-status?cwd=${enc(cwd)}`),
  getGitDiff: (cwd: string) => request<{ diff: string; truncated?: boolean }>(`/api/harness/git-diff?cwd=${enc(cwd)}`),
  getHarnessWorkspaces: () => request<DiscoveredWorkspace[]>('/api/harness/workspaces'),
  checkHarnessCwd: (cwd: string, signal?: AbortSignal) => request<WorkspaceCwdCheck>(`/api/harness/cwd-check?cwd=${enc(cwd)}`, signal ? { signal } : undefined),
  pickHarnessFolder: (body?: { initial_cwd?: string; prompt?: string }, signal?: AbortSignal) => request<PickFolderResponse>('/api/harness/pick-folder', { ...post(body ?? {}), signal }, SLOW),
  removeWorktree: (path: string) => request<{ ok: boolean }>('/api/harness/worktrees', del({ path }), SLOW),
  listManagedWorktrees: (cwd: string) => request<ManagedWorktreeInfo[]>(`/api/harness/worktrees?cwd=${enc(cwd)}`, undefined, SLOW),
  mergeWorktree: (path: string, base_branch?: string) => request<WorktreeMergeOutcome>('/api/harness/worktrees/merge', post({ path, base_branch }), SLOW),
  pruneOrphanWorktrees: (cwd: string) => request<{ removed: string[] }>('/api/harness/worktrees/prune', post({ cwd }), SLOW),

  getRemoteStatus: (refresh?: boolean) => request<RemoteStatus>(refresh ? '/api/remote/status?refresh=1' : '/api/remote/status'),
  getLocalIsolation: () => request<LocalIsolationReport>('/api/remote/isolation'),
  runLocalIsolationAction: (provider: ProviderKind) => request<LocalIsolationReport>('/api/remote/isolation/action', post({ provider }), SLOW),
  ensureRemote: () => request<RemoteStatus>('/api/remote/ensure', post(), SLOW),
  enableRemote: (body: { bind_addr?: string; port?: number; tunnel?: RemoteStatus['tunnel_mode'] }) => request<RemoteStatus>('/api/remote/enable', post(body), SLOW),
  disableRemote: () => request<RemoteStatus>('/api/remote/disable', post(), SLOW),
  createRemotePairing: (body: { endpoint?: string; ttl_secs?: number; allow_write?: boolean; allow_approvals?: boolean }) => request<RemotePairingInvite>('/api/remote/pairings', post(body), SLOW),
  revokeRemoteDevice: (id: string) => request<{ ok: boolean; status: RemoteStatus }>(`/api/remote/devices/${enc(id)}`, del()),
  updateRemoteDevicePermissions: (deviceId: string, body: { allow_write?: boolean; allow_approvals?: boolean }) => request<RemoteDeviceInfo>(`/api/remote/devices/${enc(deviceId)}`, patch(body)),

  getDashboard: (lang: Lang = 'en') => request<DashboardResponse>(dashboardPath(lang)),
  refreshAll: (lang: Lang = 'en') => request<DashboardResponse>(`/api/refresh?lang=${lang}`, post(), SLOW),
  refreshOne: (id: string, lang: Lang = 'en') => request<DashboardResponse>(ap(id, `/refresh?lang=${lang}`), post(), SLOW),
  discoverLocal: (includeKeychain = true, lang: Lang = 'en') => request<{ added: number; updated: number; dashboard: DashboardResponse }>(`/api/discover?lang=${lang}`, post({ include_keychain: includeKeychain, lang }), SLOW),
  createManualAccount: (payload: { provider: ProviderKind; label: string; email?: string; plan?: string; native_app_note?: string; billing: BillingInfo; session_remaining?: number | null; session_resets_at?: string | null; weekly_remaining?: number | null; weekly_resets_at?: string | null; manual_banked_resets: BankedResetCredit[] }) => request<{ id: string }>('/api/accounts', post(payload)),
  patchAccount: (id: string, payload: { label?: string; plan?: string; native_app_note?: string; preferred_browser?: string; task_tags?: string[]; enabled?: boolean; billing?: Partial<Omit<BillingInfo, 'auto_renew' | 'manual_auto_renew' | 'renewal_source'>>; auto_renew?: boolean; reset_renewal?: boolean; manual_banked_resets?: BankedResetCredit[]; session_remaining?: number | null; session_resets_at?: string | null; weekly_remaining?: number | null; weekly_resets_at?: string | null }) => request<void>(ap(id), patch(payload)),
  deleteAccount: (id: string) => request<void>(ap(id), del()),

  refreshNews: () => request<NewsSnapshot>('/api/news/refresh', post(), SLOW),
  addPromo: (payload: { provider: ProviderKind | null; title: string; description: string; event_type: string; expires_at?: string | null; url?: string | null }) => request<PromoEvent>('/api/promos', post(payload)),
  deletePromo: (id: string) => request<void>(`/api/promos/${enc(id)}`, del()),

  startOAuth: (provider: ProviderKind, label?: string, lang?: Lang) => request<OAuthSessionView>('/api/oauth/start', post({ provider, label: label?.trim() || null, lang })),
  pollOAuth: async (id: string) => {
    const session = await request<OAuthSessionView>(`/api/oauth/sessions/${enc(id)}`);
    if (session.status === 'completed') invalidateDashboard();
    return session;
  },
  submitOAuthCode: (id: string, code: string) => request<{ account_id: string; label: string }>(`/api/oauth/sessions/${enc(id)}/code`, post({ code }), SLOW),
  openOAuthInBrowser: (id: string, browser: string) => request<{ ok: boolean; browser?: string }>(`/api/oauth/sessions/${enc(id)}/open`, post({ browser })),
  getBrowsers: () => request<InstalledBrowser[]>('/api/browsers'),
  openAccountUsage: (id: string, browser?: string) => request<{ ok: boolean; url: string; browser: string; label: string }>(ap(id, '/open-usage'), post({ browser: browser ?? null })),
  probeAccountReset: (id: string, lang: Lang = 'en') => request<ProbeResetResp>(ap(id, `/probe-reset?lang=${lang}`), post(), SLOW),

  updateNotifications: (settings: NotificationSettings) => request<NotificationSettings>('/api/notifications', patch(settings)),
  updateAutoStart5h: (settings: AutoStart5hSettings) => request<AutoStart5hSettings>('/api/auto-start-5h', patch(settings)),
  updateAutoRedeemBanked: (settings: AutoRedeemBankedSettings) => request<AutoRedeemBankedSettings>('/api/auto-redeem-banked', patch(settings)),
  updateAutoFailover: (settings: Partial<AutoFailoverSettings>) => request<AutoFailoverResponse>('/api/auto-failover', patch(settings)),
  start5hWindow: (accountId: string, windowId: string | undefined, lang: Lang = 'en') => request<{ ok: boolean; via: string; window_label: string; dashboard: DashboardResponse }>(ap(accountId, `/start-5h?lang=${lang}`), post({ window_id: windowId ?? null }), SLOW),
  testNotification: () => request<{ ok: boolean }>('/api/notifications/test', post()),
  getNotificationHistory: (category?: NotificationCategory | 'all', limit = 500, signal?: AbortSignal) => {
    const params = new URLSearchParams({ limit: String(limit) });
    if (category && category !== 'all') params.set('category', category);
    return request<NotificationHistoryResponse>(
      `/api/notifications/history?${params.toString()}`,
      signal ? { signal } : undefined,
    );
  },
  markNotificationsRead: (payload: { id?: string; all?: boolean }) =>
    request<{ ok: boolean; updated: number; unread_count: number }>('/api/notifications/history/read', post(payload)),
  deleteNotificationHistoryItem: (id: string) =>
    request<NotificationHistoryMutationResponse>(`/api/notifications/history/${enc(id)}`, del()),
  deleteNotificationHistoryBatch: (ids: string[]) =>
    request<NotificationHistoryMutationResponse>('/api/notifications/history/delete-batch', post({ ids })),
  clearNotificationHistory: (category?: NotificationCategory | 'all') =>
    request<NotificationHistoryMutationResponse>(
      `/api/notifications/history${category && category !== 'all' ? `?category=${enc(category)}` : ''}`,
      del(),
    ),

  getSessions: (limit = 120, includeAgents = false) => request<SessionSummary[]>(`/api/sessions?limit=${limit}&include_agents=${includeAgents}`),
  searchSessions: (q: string, includeAgents = false, limit = 40, provider?: ProviderKind | 'all', scope: SessionSearchScope = 'all') =>
    request<{ query: string; truncated: boolean; hits: Array<{
      kind: 'thread' | 'session';
      provider: ProviderKind;
      thread_id?: string | null;
      session_id?: string | null;
      title: string;
      cwd?: string | null;
      project?: string | null;
      updated_at?: string | null;
      match_role: string;
      match_snippet: string;
      match_count: number;
      session?: {
        id: string; provider: ProviderKind; title: string; cwd?: string | null; project?: string | null;
        model?: string | null; updated_at?: string | null; resume_id: string; cli_resumable?: boolean;
        message_count?: number; preview?: string | null; status?: string; turn_completed?: boolean;
        live_activity?: string | null; revision?: number;
      } | null;
    }> }>(`/api/sessions/search?q=${enc(q)}&scope=${scope}&limit=${limit}&include_agents=${includeAgents}${provider && provider !== 'all' ? `&provider=${enc(provider)}` : ''}`),
  getSessionDetail: (provider: ProviderKind, id: string, full = false) => request<SessionDetail>(`/api/sessions/${enc(provider)}/${enc(id)}${full ? '?full=1' : ''}`),
  getSessionSwarm: (provider: ProviderKind, id: string, signal?: AbortSignal) => request<SwarmSnapshot>(`/api/sessions/${enc(provider)}/${enc(id)}/swarm`, signal ? { signal } : undefined),
  openNativeApp: (payload: { provider: ProviderKind; prompt?: string; app_override?: string; resume_id?: string | null; cwd?: string | null; auto_paste?: boolean; auto_send?: boolean }) => request<OpenNativeAppResp>('/api/sessions/open', post(payload), SLOW),
  stopSessionRun: (payload: { provider: ProviderKind; session_id: string }) => request<{ ok: boolean; stopped: boolean }>('/api/sessions/stop', post(payload)),

  getSetupStatus: () => request<SetupStatus>('/api/setup/status'),
  getServiceStatus: () => request<ServiceStatusItem[]>('/api/status'),
  openMacSettings: (pane: 'accessibility' | 'notifications') => request<{ ok: boolean }>('/api/setup/open-settings', post({ pane })),
  installCliAndSkills: () => request<{ ok: boolean; cli_path: string; skills_installed: string[]; status: SetupStatus }>('/api/setup/install-cli', post(), SLOW),
  setLaunchAtLogin: (enabled: boolean) => request<{ ok: boolean; launch_at_login: boolean; status: SetupStatus }>('/api/setup/autostart', post({ enabled })),
  getUpdateStatus: () => request<UpdateStatus>('/api/update/status').then(normalizeUpdateStatus),
  checkUpdates: (force = false) => request<UpdateStatus>(`/api/update/check${force ? '?force=1' : ''}`, undefined, SLOW).then(normalizeUpdateStatus),
  applyUpdate: () => request<UpdateStatus>('/api/update/apply', post(), SLOW).then(normalizeUpdateStatus),
  setUpdatePrefs: (prefs: { auto_check?: boolean; auto_install_releases?: boolean }) => request<UpdateStatus>(`/api/update/prefs?lang=${globalThis.document?.documentElement.lang === 'ko' ? 'ko' : 'en'}`, patch(prefs)).then(normalizeUpdateStatus),

  activateCodexAccount: (id: string, lang: Lang = 'en', suggestion = false) => request<ActivateResp>(ap(id, `/activate-codex?lang=${lang}${suggestion ? '&suggestion=true' : ''}`), post(), SLOW),
  activateClaudeAccount: (id: string, lang: Lang = 'en', suggestion = false) => request<ActivateResp>(ap(id, `/activate-claude?lang=${lang}${suggestion ? '&suggestion=true' : ''}`), post(), SLOW),
  openClaudeApp: (id: string) => request<{ ok: boolean; label: string; already_running: boolean; first_launch: boolean; profile_dir: string }>(ap(id, '/open-claude-app'), post(), SLOW),
  activateAntigravityAccount: (id: string, lang: Lang = 'en', suggestion = false) => request<ActivateResp>(ap(id, `/activate-antigravity?lang=${lang}${suggestion ? '&suggestion=true' : ''}`), post(), SLOW),
  useBankedReset: (accountId: string, creditId: string, lang: Lang = 'en') => request<{ ok: boolean; outcome: string; dashboard: DashboardResponse }>(ap(accountId, `/banked-resets/${enc(creditId)}/use?lang=${lang}`), post(), SLOW),

  updateRegion: (default_country: string | null, lang: Lang = 'en') => request<{ ok: boolean; default_country: string | null; resolved_default_country: string; dashboard: DashboardResponse }>(`/api/settings/region?lang=${lang}`, patch({ default_country })),
  getPerks: (country?: string, lang: Lang = 'en') => request<{ default_country: string | null; resolved_default_country: string; accounts: { account_id: string; perks: AccountPerksSummary }[] }>(`/api/perks?${new URLSearchParams(country ? { lang, country } : { lang })}`),
  setPerkClaimed: (accountId: string, perkId: string, claimed: boolean, lang: Lang = 'en') => request<{ ok: boolean; perk_id: string; claimed: boolean; dashboard: DashboardResponse }>(ap(accountId, `/perks/${enc(perkId)}/claim?lang=${lang}`), post({ claimed })),
  openPerkAction: (accountId: string, perkId: string, target?: 'claim' | 'keys' | 'balance' | 'playground', browser?: string) => request<{ ok: boolean; url: string; browser: string }>(ap(accountId, `/perks/${enc(perkId)}/open`), post({ ...(target ? { target } : {}), ...(browser ? { browser } : {}) })),

  getApiCreditsStatus: () => request<ApiCreditsStatusResponse>('/api/api-credits/status'),
  discoverLocalApiKeys: (lang: Lang = 'en') => request<CreditResp & { imported: number; scanned_candidates: number; skipped_ambiguous: number }>(`/api/api-credits/discover-keys?lang=${lang}`, post({}), SLOW),
  openAccountApiKeysPage: (accountId: string, browser?: string) => request<{ ok: boolean; browser: string; url: string }>(ap(accountId, '/api-key/open-keys'), post(browser ? { browser } : {})),
  setApiCreditPin: (accountId: string, pinned: boolean, lang: Lang = 'en') => request<{ ok: boolean; provider?: ProviderKind; account_id?: string; dashboard: DashboardResponse }>(ap(accountId, `/activate-api-credits?lang=${lang}`), pinned ? post({}) : del()),
  saveAccountApiKey: (accountId: string, api_key: string, verify = true, lang: Lang = 'en') => request<CreditResp & { key_hint: string; verified_models: string[] }>(ap(accountId, `/api-key?lang=${lang}`), post({ api_key, verify }), SLOW),
  deleteAccountApiKey: (accountId: string, lang: Lang = 'en') => request<CreditResp>(ap(accountId, `/api-key?lang=${lang}`), del(), SLOW),
  testAccountApiKey: (accountId: string, lang: Lang = 'en') => request<CreditResp & { verified_at: string; verified_models: string[] }>(ap(accountId, `/api-key/test?lang=${lang}`), post(), SLOW),
  resetAccountApiKeyExhausted: (accountId: string, lang: Lang = 'en') => request<CreditResp>(ap(accountId, `/api-key/reset-exhausted?lang=${lang}`), post(), SLOW),
  saveAccountAdminApiKey: (accountId: string, admin_key: string, lang: Lang = 'en') => request<CreditResp & { admin_key_hint: string; live_spent_usd: number }>(ap(accountId, `/admin-api-key?lang=${lang}`), post({ admin_key }), SLOW),
  deleteAccountAdminApiKey: (accountId: string, lang: Lang = 'en') => request<CreditResp>(ap(accountId, `/admin-api-key?lang=${lang}`), del(), SLOW),
  syncAccountApiCredits: (accountId: string, lang: Lang = 'en') => request<CreditResp & { live_spent_usd: number }>(ap(accountId, `/api-credits/sync?lang=${lang}`), post(), SLOW),
  syncAllApiCredits: (lang: Lang = 'en') => request<CreditResp & { synced: number; errors: number }>(`/api/api-credits/sync?lang=${lang}`, post(), SLOW),
  runApiStudio: (payload: StudioRunRequest, signal?: AbortSignal, lang: Lang = 'en') => request<StudioRunResponse>(`/api/api-credits/run?lang=${lang}`, { ...post(payload), signal }, SLOW),

  getAnalytics: (range: '30d' | '90d' | '365d' | 'all' = '30d') => request<UsageAnalytics>(`/api/analytics?range=${enc(range)}`, undefined, SLOW),
  exportAnalyticsFile: (range: '30d' | '90d' | '365d' | 'all', format: 'csv' | 'json') => request<{ ok: boolean; path: string; filename: string }>(`/api/analytics/export?range=${enc(range)}&format=${format}`, post(), SLOW),

  getRecap: (range: RecapRange = 'year') => request<RecapResponse>(`/api/recap?range=${enc(range)}`, undefined, SLOW),
  saveRecapImages: (body: { folder?: string; reveal?: boolean; images: { name: string; data_url: string }[] }) =>
    request<{ ok: boolean; folder: string; path: string; saved_count: number; files: string[] }>('/api/recap/save-images', post(body), SLOW),

  getVaultStatus: () => request<VaultStatusResponse>('/api/vault/status'),
  syncVault: (force = false) => request<VaultSyncResult>('/api/vault/sync', post({ force }), SLOW),
  updateVaultSettings: async (body: { auto_sync?: boolean; redact_secrets?: boolean; sync_interval_mins?: number }) => {
    const status = await request<VaultStatusResponse>('/api/vault/settings', patch(body));
    if (body.redact_secrets !== undefined) {
      // Search, session and recent-prompt reads all use the setting from when they started.
      for (const path of inflightGet.keys()) if (path.startsWith('/api/vault/')) inflightGet.delete(path);
    }
    return status;
  },
  searchVault: (q: string, provider?: string, limit = 30) => {
    const params = new URLSearchParams({ q, limit: String(limit) });
    if (provider && provider !== 'all') params.set('provider', provider);
    return request<VaultSearchResponse>(`/api/vault/search?${params.toString()}`, undefined, SLOW);
  },
  getVaultSession: (key: string) => request<VaultSessionRecord>(`/api/vault/session?key=${enc(key)}`),
  exportVault: (format: 'sft_jsonl' | 'archive_jsonl', reveal_in_finder = true) =>
    request<VaultExportResult>('/api/vault/export', post({ format, reveal_in_finder }), SLOW),
  openVaultFolder: () => request<{ ok: boolean; path: string }>('/api/vault/open-folder', post({})),

  setMenuBarMode: (menu_bar_mode: MenuBarMode) => request<PrefsResp>('/api/prefs', patch({ menu_bar_mode })),
  setSyncIntervalMins: (sync_interval_mins: number) => request<PrefsResp>('/api/prefs', patch({ sync_interval_mins })),
  setAutoFailoverCodex: (auto_failover_codex: boolean) => request<PrefsResp>('/api/prefs', patch({ auto_failover_codex })),

  getTelegramStatus: () => request<TelegramStatus>('/api/telegram/status'),
  pairTelegram: (bot_token: string, chat_id?: number | null) => request<TelegramStatus>('/api/telegram/pair', post({ bot_token, chat_id: chat_id ?? null }), SLOW),
  updateTelegramSettings: (body: { enabled?: boolean; notify_alerts?: boolean; notify_sessions?: boolean; allow_remote_commands?: boolean; chat_id?: number }) => request<TelegramStatus>('/api/telegram/settings', patch(body)),
  testTelegram: () => request<{ ok: boolean }>('/api/telegram/test', post(), SLOW),
  disconnectTelegram: () => request<TelegramStatus>('/api/telegram', del()),
};
