import type {
  AttachmentRef,
  AttachmentUploadResponse,
  SideExchange,
  SideQuestionResponse,
  SlashCommandInfo,
  ThreadCommandResponse,
  WorkspaceFileEntry,
  ApprovalResolution,
  CreateHarnessThreadRequest,
  GitStatusInfo,
  HarnessThreadSummary,
  ProviderCapabilities,
  ProviderSettings,
  RemoteDeviceInfo,
  RemotePairingInvite,
  RemoteStatus,
  LocalIsolationReport,
  ThreadSnapshot,
  WsClientMsg,
  AutoRedeemBankedSettings,
  AutoStart5hSettings,
  BankedResetCredit,
  BillingInfo,
  DashboardResponse,
  InstalledBrowser,
  MenuBarMode,
  NewsSnapshot,
  NotificationSettings,
  OAuthSessionView,
  OpenNativeAppResp,
  ProbeResetResp,
  PromoEvent,
  ProviderKind,
  ServiceStatusItem,
  SessionDetail,
  SessionSummary,
  SetupStatus,
  TelegramStatus,
  UpdateStatus,
  UsageAnalytics,
  AccountPerksSummary,
  ApiCreditsStatusResponse,
  StudioRunRequest,
  StudioRunResponse,
} from './types';
import type { Lang } from './i18n';

interface ActivateAccountResponse {
  ok: boolean;
  activated_label: string;
  daemon_restarted: boolean;
  daemon_note?: string | null;
  dashboard: DashboardResponse;
}

export class HttpError extends Error {
  constructor(readonly status: number, message: string) { super(message); }
}

/** How long a call may hang before it is given up on, so no dialog stays locked behind it. */
const REQUEST_TIMEOUT_MS = 30_000;
/** For calls that wait on a person (a Keychain prompt) or on several upstream services. */
const SLOW_REQUEST_TIMEOUT_MS = 180_000;

async function request<T>(path: string, init?: RequestInit, timeoutMs = REQUEST_TIMEOUT_MS): Promise<T> {
  // A manual controller: `AbortSignal.timeout` is missing from older WebKit.
  const controller = new AbortController();
  let timedOut = false;
  const timer = setTimeout(() => { timedOut = true; controller.abort(); }, timeoutMs);
  const outer = init?.signal;
  const forward = () => controller.abort();
  if (outer?.aborted) controller.abort();
  else outer?.addEventListener('abort', forward, { once: true });
  try {
    const res = await fetch(path, {
      ...init,
      headers: { 'Content-Type': 'application/json', ...(init?.headers || {}) },
      signal: controller.signal,
    });
    if (!res.ok) {
      let msg = `HTTP ${res.status}`;
      try {
        const body = await res.json();
        if (body?.error) msg = body.error;
      } catch {
        // ignore
      }
      throw new HttpError(res.status, msg);
    }
    const text = await res.text();
    return text ? (JSON.parse(text) as T) : (undefined as T);
  } catch (e) {
    // The daemon may still have acted on it: a 5xx keeps the command id for an idempotent retry.
    if (timedOut) throw new HttpError(504, 'request_timeout');
    throw e;
  } finally {
    clearTimeout(timer);
    outer?.removeEventListener('abort', forward);
  }
}

type CommandBody<Op extends WsClientMsg['op']> =
  Omit<Extract<WsClientMsg, { op: Op }>, 'op' | 'thread_id' | 'command_id'> & { command_id?: string };
const slow = SLOW_REQUEST_TIMEOUT_MS;

const threadPath = (id: string) => `/api/harness/threads/${encodeURIComponent(id)}`;
const post = (body?: unknown): RequestInit => ({ method: 'POST', body: JSON.stringify(body) });

export const api = {
  getHarnessCapabilities: () => request<ProviderCapabilities[]>('/api/harness/capabilities'),
  getHarnessCommands: (provider: ProviderKind, cwd?: string) => {
    const query = new URLSearchParams({ provider });
    if (cwd) query.set('cwd', cwd);
    return request<SlashCommandInfo[]>('/api/harness/commands?' + query);
  },
  getHarnessFiles: (cwd: string, q: string) =>
    request<WorkspaceFileEntry[]>('/api/harness/files?' + new URLSearchParams({ cwd, q })),
  uploadAttachment: (body: { name: string; mime: string; data_base64: string }) =>
    request<AttachmentUploadResponse>('/api/harness/attachments', post(body)),
  getHarnessThreads: () => request<HarnessThreadSummary[]>('/api/harness/threads'),
  // `continue_from` starts a fresh CLI thread seeded with a desktop session's context.
  createHarnessThread: (body: CreateHarnessThreadRequest & { command_id?: string }) =>
    request<HarnessThreadSummary>('/api/harness/threads', post(body)),
  getHarnessThread: (id: string) => request<ThreadSnapshot>(threadPath(id)),
  // `attachments` reach Codex as `localImage` items and Claude as base64 `image` blocks.
  sendHarnessTurn: (id: string, body: CommandBody<'send_turn'> & { attachments?: AttachmentRef[] }) =>
    request<{ ok: boolean; thread_id: string; turn_id?: string | null }>(`${threadPath(id)}/turns`, post(body)),
  /** Claude's `/btw`: answered beside the main turn, which keeps running. `history` is the earlier side exchanges. */
  askSideQuestion: (threadId: string, question: string, history: SideExchange[] = []) =>
    request<SideQuestionResponse>(`${threadPath(threadId)}/side-question`, post({ question, history }), slow),
  /** A provider's own thread command, e.g. Codex `compact`, `review`, `fork`, `side`, `mcp`, `skills`. */
  runThreadCommand: (threadId: string, command: string, argument?: string) =>
    request<ThreadCommandResponse>(`${threadPath(threadId)}/command`, post({ command, argument }), slow),
  steerHarnessTurn: (id: string, body: CommandBody<'steer_turn'>) =>
    request<{ ok: boolean }>(`${threadPath(id)}/steer`, post(body)),
  interruptHarnessTurn: (id: string, body: CommandBody<'interrupt_turn'>) =>
    request<{ ok: boolean }>(`${threadPath(id)}/interrupt`, post(body)),
  updateHarnessSettings: (id: string, settings: ProviderSettings) =>
    request<HarnessThreadSummary>(`${threadPath(id)}/settings`, { method: 'PATCH', body: JSON.stringify({ settings }) }),
  setThreadRemoteShared: (threadId: string, shared: boolean) =>
    request<HarnessThreadSummary>(`${threadPath(threadId)}/share`, { method: 'PATCH', body: JSON.stringify({ remote_shared: shared }) }),
  resolveHarnessApproval: (id: string, resolution: ApprovalResolution) =>
    request<{ ok: boolean }>(`/api/harness/approvals/${encodeURIComponent(id)}`, post(resolution)),
  getGitStatus: (cwd: string) =>
    request<GitStatusInfo>(`/api/harness/git-status?cwd=${encodeURIComponent(cwd)}`),
  removeWorktree: (path: string) =>
    request<{ ok: boolean }>('/api/harness/worktrees', { method: 'DELETE', body: JSON.stringify({ path }) }),
  getRemoteStatus: () => request<RemoteStatus>('/api/remote/status'),
  getLocalIsolation: () => request<LocalIsolationReport>('/api/remote/isolation'),
  runLocalIsolationAction: (provider: 'claude' | 'codex' | 'antigravity') =>
    request<LocalIsolationReport>('/api/remote/isolation/action', post({ provider }), slow),
  ensureRemote: () => request<RemoteStatus>('/api/remote/ensure', post(), slow),
  enableRemote: (body: { bind_addr?: string; port?: number; tunnel?: RemoteStatus['tunnel_mode'] }) => request<RemoteStatus>('/api/remote/enable', post(body), slow),
  disableRemote: () => request<RemoteStatus>('/api/remote/disable', post(), slow),
  createRemotePairing: (body: { endpoint?: string; ttl_secs?: number; allow_write?: boolean; allow_approvals?: boolean }) =>
    request<RemotePairingInvite>('/api/remote/pairings', post(body), slow),
  revokeRemoteDevice: (id: string) =>
    request<{ ok: boolean; status: RemoteStatus }>(`/api/remote/devices/${encodeURIComponent(id)}`, { method: 'DELETE' }),
  updateRemoteDevicePermissions: (deviceId: string, body: { allow_write?: boolean; allow_approvals?: boolean }) =>
    request<RemoteDeviceInfo>(`/api/remote/devices/${encodeURIComponent(deviceId)}`, { method: 'PATCH', body: JSON.stringify(body) }),
  getDashboard: (lang: 'en' | 'ko' = 'en') => request<DashboardResponse>(`/api/dashboard?lang=${lang}`),
  refreshAll: (lang: 'en' | 'ko' = 'en') =>
    request<DashboardResponse>(`/api/refresh?lang=${lang}`, { method: 'POST' }, slow),
  refreshOne: (id: string, lang: 'en' | 'ko' = 'en') =>
    request<DashboardResponse>(`/api/accounts/${encodeURIComponent(id)}/refresh?lang=${lang}`, {
      method: 'POST',
    }, slow),
  discoverLocal: (includeKeychain = true, lang: 'en' | 'ko' = 'en') =>
    request<{ added: number; updated: number; dashboard: DashboardResponse }>(
      `/api/discover?lang=${lang}`,
      {
        method: 'POST',
        body: JSON.stringify({ include_keychain: includeKeychain, lang }),
      },
      slow,
    ),
  createManualAccount: (payload: {
    provider: ProviderKind;
    label: string;
    email?: string;
    plan?: string;
    native_app_note?: string;
    billing: BillingInfo;
    session_remaining?: number | null;
    session_resets_at?: string | null;
    weekly_remaining?: number | null;
    weekly_resets_at?: string | null;
    manual_banked_resets: BankedResetCredit[];
  }) => request<{ id: string }>('/api/accounts', { method: 'POST', body: JSON.stringify(payload) }),
  patchAccount: (
    id: string,
    payload: {
      label?: string;
      plan?: string;
      native_app_note?: string;
      preferred_browser?: string;
      task_tags?: string[];
      enabled?: boolean;
      billing?: BillingInfo;
      auto_renew?: boolean;
      manual_banked_resets?: BankedResetCredit[];
      session_remaining?: number | null;
      session_resets_at?: string | null;
      weekly_remaining?: number | null;
      weekly_resets_at?: string | null;
    },
  ) =>
    request<void>(`/api/accounts/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      body: JSON.stringify(payload),
    }),
  deleteAccount: (id: string) =>
    request<void>(`/api/accounts/${encodeURIComponent(id)}`, { method: 'DELETE' }),
  refreshNews: () => request<NewsSnapshot>('/api/news/refresh', { method: 'POST' }, slow),
  addPromo: (payload: {
    provider: ProviderKind | null;
    title: string;
    description: string;
    event_type: string;
    expires_at?: string | null;
    url?: string | null;
  }) => request<PromoEvent>('/api/promos', { method: 'POST', body: JSON.stringify(payload) }),
  deletePromo: (id: string) =>
    request<void>(`/api/promos/${encodeURIComponent(id)}`, { method: 'DELETE' }),
  startOAuth: (provider: ProviderKind, label?: string) =>
    request<OAuthSessionView>('/api/oauth/start', {
      method: 'POST',
      body: JSON.stringify({ provider, label: label?.trim() || null }),
    }),
  pollOAuth: (id: string) =>
    request<OAuthSessionView>(`/api/oauth/sessions/${encodeURIComponent(id)}`),
  submitOAuthCode: (id: string, code: string) =>
    request<{ account_id: string; label: string }>(
      `/api/oauth/sessions/${encodeURIComponent(id)}/code`,
      {
        method: 'POST',
        body: JSON.stringify({ code }),
      },
      slow,
    ),
  openOAuthInBrowser: (id: string, browser: string) =>
    request<{ ok: boolean; browser?: string }>(`/api/oauth/sessions/${encodeURIComponent(id)}/open`, {
      method: 'POST',
      body: JSON.stringify({ browser }),
    }),
  getBrowsers: () => request<InstalledBrowser[]>('/api/browsers'),
  openAccountUsage: (id: string, browser?: string) =>
    request<{ ok: boolean; url: string; browser: string; label: string }>(
      `/api/accounts/${encodeURIComponent(id)}/open-usage`,
      {
        method: 'POST',
        body: JSON.stringify({ browser: browser ?? null }),
      },
    ),
  probeAccountReset: (id: string, lang: 'en' | 'ko' = 'en') =>
    request<ProbeResetResp>(
      `/api/accounts/${encodeURIComponent(id)}/probe-reset?lang=${lang}`,
      { method: 'POST' },
      slow,
    ),
  updateNotifications: (settings: NotificationSettings) =>
    request<NotificationSettings>('/api/notifications', {
      method: 'PATCH',
      body: JSON.stringify(settings),
    }),
  updateAutoStart5h: (settings: AutoStart5hSettings) =>
    request<AutoStart5hSettings>('/api/auto-start-5h', {
      method: 'PATCH',
      body: JSON.stringify(settings),
    }),
  updateAutoRedeemBanked: (settings: AutoRedeemBankedSettings) =>
    request<AutoRedeemBankedSettings>('/api/auto-redeem-banked', {
      method: 'PATCH',
      body: JSON.stringify(settings),
    }),
  start5hWindow: (accountId: string, windowId: string | undefined, lang: 'en' | 'ko' = 'en') =>
    request<{
      ok: boolean;
      via: string;
      window_label: string;
      dashboard: DashboardResponse;
    }>(`/api/accounts/${encodeURIComponent(accountId)}/start-5h?lang=${lang}`, {
      method: 'POST',
      body: JSON.stringify({ window_id: windowId ?? null }),
    }, slow),
  testNotification: () => request<{ ok: boolean }>('/api/notifications/test', { method: 'POST' }),
  getSessions: (limit = 120, includeAgents = false) =>
    request<SessionSummary[]>(`/api/sessions?limit=${limit}&include_agents=${includeAgents ? 'true' : 'false'}`),
  getSessionDetail: (provider: ProviderKind, id: string) =>
    request<SessionDetail>(`/api/sessions/${encodeURIComponent(provider)}/${encodeURIComponent(id)}`),
  openNativeApp: (payload: {
    provider: ProviderKind;
    prompt?: string;
    app_override?: string;
    resume_id?: string | null;
    cwd?: string | null;
    auto_paste?: boolean;
    auto_send?: boolean;
  }) =>
    request<OpenNativeAppResp>('/api/sessions/open', {
      method: 'POST',
      body: JSON.stringify(payload),
    }, slow),
  stopSessionRun: (payload: { provider: ProviderKind; session_id: string }) =>
    request<{ ok: boolean; stopped: boolean }>('/api/sessions/stop', {
      method: 'POST',
      body: JSON.stringify(payload),
    }),
  getSetupStatus: () => request<SetupStatus>('/api/setup/status'),
  getServiceStatus: () => request<ServiceStatusItem[]>('/api/status'),
  openMacSettings: (pane: 'accessibility' | 'notifications') =>
    request<{ ok: boolean }>('/api/setup/open-settings', {
      method: 'POST',
      body: JSON.stringify({ pane }),
    }),
  installCliAndSkills: () =>
    request<{ ok: boolean; cli_path: string; skills_installed: string[]; status: SetupStatus }>(
      '/api/setup/install-cli',
      { method: 'POST' },
      slow,
    ),
  setLaunchAtLogin: (enabled: boolean) =>
    request<{ ok: boolean; launch_at_login: boolean; status: SetupStatus }>('/api/setup/autostart', {
      method: 'POST',
      body: JSON.stringify({ enabled }),
    }),
  getUpdateStatus: () => request<UpdateStatus>('/api/update/status'),
  checkUpdates: (force = false) =>
    request<UpdateStatus>(`/api/update/check${force ? '?force=1' : ''}`, undefined, slow),
  applyUpdate: () => request<UpdateStatus>('/api/update/apply', { method: 'POST' }, slow),
  setUpdatePrefs: (prefs: { auto_check?: boolean; auto_install_releases?: boolean }) =>
    request<UpdateStatus>('/api/update/prefs', {
      method: 'PATCH',
      body: JSON.stringify(prefs),
    }),
  activateCodexAccount: (id: string, lang: 'en' | 'ko' = 'en') =>
    request<ActivateAccountResponse>(
      `/api/accounts/${encodeURIComponent(id)}/activate-codex?lang=${lang}`,
      { method: 'POST' },
      slow,
    ),
  activateClaudeAccount: (id: string, lang: 'en' | 'ko' = 'en') =>
    request<ActivateAccountResponse>(
      `/api/accounts/${encodeURIComponent(id)}/activate-claude?lang=${lang}`,
      { method: 'POST' },
      slow,
    ),
  openClaudeApp: (id: string) =>
    request<{
      ok: boolean;
      label: string;
      already_running: boolean;
      first_launch: boolean;
      profile_dir: string;
    }>(`/api/accounts/${encodeURIComponent(id)}/open-claude-app`, post(), slow),
  activateAntigravityAccount: (id: string, lang: 'en' | 'ko' = 'en') =>
    request<ActivateAccountResponse>(
      `/api/accounts/${encodeURIComponent(id)}/activate-antigravity?lang=${lang}`,
      { method: 'POST' },
      slow,
    ),
  useBankedReset: (accountId: string, creditId: string, lang: 'en' | 'ko' = 'en') =>
    request<{ ok: boolean; outcome: string; dashboard: DashboardResponse }>(
      `/api/accounts/${encodeURIComponent(accountId)}/banked-resets/${encodeURIComponent(creditId)}/use?lang=${lang}`,
      { method: 'POST' },
      slow,
    ),
  /** `null` clears the override so the daemon falls back to its inferred country. */
  updateRegion: (default_country: string | null, lang: Lang = 'en') =>
    request<{
      ok: boolean;
      default_country: string | null;
      resolved_default_country: string;
      dashboard: DashboardResponse;
    }>(`/api/settings/region?lang=${lang}`, {
      method: 'PATCH',
      body: JSON.stringify({ default_country }),
    }),
  getPerks: (country?: string, lang: Lang = 'en') => {
    const query = new URLSearchParams({ lang });
    if (country) query.set('country', country);
    return request<{
      default_country: string | null;
      resolved_default_country: string;
      accounts: { account_id: string; perks: AccountPerksSummary }[];
    }>('/api/perks?' + query);
  },
  setPerkClaimed: (accountId: string, perkId: string, claimed: boolean, lang: Lang = 'en') =>
    request<{ ok: boolean; perk_id: string; claimed: boolean; dashboard: DashboardResponse }>(
      `/api/accounts/${encodeURIComponent(accountId)}/perks/${encodeURIComponent(perkId)}/claim?lang=${lang}`,
      post({ claimed }),
    ),
  openPerkAction: (
    accountId: string,
    perkId: string,
    target?: 'claim' | 'keys' | 'balance' | 'playground',
    browser?: string,
  ) => {
    const body: Record<string, string> = {};
    if (target) body.target = target;
    if (browser) body.browser = browser;
    return request<{ ok: boolean; url: string; browser: string }>(
      `/api/accounts/${encodeURIComponent(accountId)}/perks/${encodeURIComponent(perkId)}/open`,
      post(body),
    );
  },
  getApiCreditsStatus: () => request<ApiCreditsStatusResponse>('/api/api-credits/status'),
  discoverLocalApiKeys: (lang: Lang = 'en') =>
    request<{
      ok: boolean;
      imported: number;
      scanned_candidates: number;
      skipped_ambiguous: number;
      status: ApiCreditsStatusResponse;
      dashboard: DashboardResponse;
    }>(`/api/api-credits/discover-keys?lang=${lang}`, post({}), slow),
  openAccountApiKeysPage: (accountId: string, browser?: string) => {
    const body: Record<string, string> = {};
    if (browser) body.browser = browser;
    return request<{
      ok: boolean;
      browser: string;
      url: string;
    }>(`/api/accounts/${encodeURIComponent(accountId)}/api-key/open-keys`, post(body));
  },
  setApiCreditPin: (accountId: string, pinned: boolean, lang: Lang = 'en') =>
    request<{
      ok: boolean;
      provider?: ProviderKind;
      account_id?: string;
      dashboard: DashboardResponse;
    }>(
      `/api/accounts/${encodeURIComponent(accountId)}/activate-api-credits?lang=${lang}`,
      pinned ? post({}) : { method: 'DELETE' },
    ),
  saveAccountApiKey: (accountId: string, api_key: string, verify = true, lang: Lang = 'en') =>
    request<{
      ok: boolean;
      key_hint: string;
      verified_models: string[];
      status: ApiCreditsStatusResponse;
      dashboard: DashboardResponse;
    }>(
      `/api/accounts/${encodeURIComponent(accountId)}/api-key?lang=${lang}`,
      post({ api_key, verify }),
      slow,
    ),
  deleteAccountApiKey: (accountId: string, lang: Lang = 'en') =>
    request<{ ok: boolean; status: ApiCreditsStatusResponse; dashboard: DashboardResponse }>(
      `/api/accounts/${encodeURIComponent(accountId)}/api-key?lang=${lang}`,
      { method: 'DELETE' },
      slow,
    ),
  testAccountApiKey: (accountId: string, lang: Lang = 'en') =>
    request<{
      ok: boolean;
      verified_at: string;
      verified_models: string[];
      status: ApiCreditsStatusResponse;
      dashboard: DashboardResponse;
    }>(`/api/accounts/${encodeURIComponent(accountId)}/api-key/test?lang=${lang}`, { method: 'POST' }, slow),
  resetAccountApiKeyExhausted: (accountId: string, lang: Lang = 'en') =>
    request<{ ok: boolean; status: ApiCreditsStatusResponse; dashboard: DashboardResponse }>(
      `/api/accounts/${encodeURIComponent(accountId)}/api-key/reset-exhausted?lang=${lang}`,
      { method: 'POST' },
      slow,
    ),
  saveAccountAdminApiKey: (accountId: string, admin_key: string, lang: Lang = 'en') =>
    request<{
      ok: boolean;
      admin_key_hint: string;
      live_spent_usd: number;
      status: ApiCreditsStatusResponse;
      dashboard: DashboardResponse;
    }>(
      `/api/accounts/${encodeURIComponent(accountId)}/admin-api-key?lang=${lang}`,
      post({ admin_key }),
      slow,
    ),
  deleteAccountAdminApiKey: (accountId: string, lang: Lang = 'en') =>
    request<{ ok: boolean; status: ApiCreditsStatusResponse; dashboard: DashboardResponse }>(
      `/api/accounts/${encodeURIComponent(accountId)}/admin-api-key?lang=${lang}`,
      { method: 'DELETE' },
      slow,
    ),
  syncAccountApiCredits: (accountId: string, lang: Lang = 'en') =>
    request<{
      ok: boolean;
      live_spent_usd: number;
      status: ApiCreditsStatusResponse;
      dashboard: DashboardResponse;
    }>(`/api/accounts/${encodeURIComponent(accountId)}/api-credits/sync?lang=${lang}`, { method: 'POST' }, slow),
  syncAllApiCredits: (lang: Lang = 'en') =>
    request<{
      ok: boolean;
      synced: number;
      errors: number;
      status: ApiCreditsStatusResponse;
      dashboard: DashboardResponse;
    }>(`/api/api-credits/sync?lang=${lang}`, { method: 'POST' }, slow),
  runApiStudio: (payload: StudioRunRequest, signal?: AbortSignal) =>
    request<StudioRunResponse>('/api/api-credits/run', { ...post(payload), signal }, slow),
  getAnalytics: (range: '30d' | '90d' | '365d' | 'all' = '30d') =>
    request<UsageAnalytics>(`/api/analytics?range=${encodeURIComponent(range)}`, undefined, slow),
  exportAnalyticsFile: (range: '30d' | '90d' | '365d' | 'all', format: 'csv' | 'json') =>
    request<{ ok: boolean; path: string; filename: string }>(
      `/api/analytics/export?range=${encodeURIComponent(range)}&format=${format}`,
      { method: 'POST' },
      slow,
    ),
  setMenuBarMode: (menu_bar_mode: MenuBarMode) =>
    request<{ ok: boolean; menu_bar_mode: MenuBarMode; sync_interval_mins: number }>('/api/prefs', {
      method: 'PATCH',
      body: JSON.stringify({ menu_bar_mode }),
    }),
  setSyncIntervalMins: (sync_interval_mins: number) =>
    request<{ ok: boolean; menu_bar_mode: MenuBarMode; sync_interval_mins: number; auto_failover_codex?: boolean }>('/api/prefs', {
      method: 'PATCH',
      body: JSON.stringify({ sync_interval_mins }),
    }),
  setAutoFailoverCodex: (auto_failover_codex: boolean) =>
    request<{ ok: boolean; menu_bar_mode: MenuBarMode; sync_interval_mins: number; auto_failover_codex: boolean }>('/api/prefs', {
      method: 'PATCH',
      body: JSON.stringify({ auto_failover_codex }),
    }),
  getTelegramStatus: () => request<TelegramStatus>('/api/telegram/status'),
  pairTelegram: (bot_token: string, chat_id?: number | null) =>
    request<TelegramStatus>('/api/telegram/pair', {
      method: 'POST',
      body: JSON.stringify({ bot_token, chat_id: chat_id ?? null }),
    }, slow),
  updateTelegramSettings: (patch: {
    enabled?: boolean;
    notify_alerts?: boolean;
    notify_sessions?: boolean;
    allow_remote_commands?: boolean;
    chat_id?: number;
  }) =>
    request<TelegramStatus>('/api/telegram/settings', {
      method: 'PATCH',
      body: JSON.stringify(patch),
    }),
  testTelegram: () => request<{ ok: boolean }>('/api/telegram/test', { method: 'POST' }, slow),
  disconnectTelegram: () => request<TelegramStatus>('/api/telegram', { method: 'DELETE' }),
};
