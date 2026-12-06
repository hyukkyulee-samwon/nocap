export type ProviderKind = 'antigravity' | 'codex' | 'claude';
export type AccountSource = 'local_auto' | 'oauth' | 'manual';

export interface BankedResetCredit {
  id: string;
  label: string;
  expires_at: string | null;
  source: string;
  grant_id?: string | null;
  usable_now?: boolean | null;
  use_requires_limit?: boolean | null;
}

export interface QuotaWindow {
  id: string;
  label: string;
  remaining_percent: number | null;
  used_percent: number | null;
  window_seconds: number | null;
  resets_at: string | null;
  extra_note: string | null;
}

export interface BillingInfo {
  renewal_day: number | null;
  next_renewal_date: string | null;
  monthly_cost: number | null;
  currency: string | null;
  plan_name: string | null;
  custom_weekly_tokens?: number | null;
  auto_renew: boolean;
  renewal_source?: 'api' | 'api_anchor' | 'play_store' | 'manual' | null;
}

export interface DailyTokenBucket {
  date: string;
  tokens: number;
}

export interface BurnPace {
  avg_daily_tokens: number;
  required_daily_tokens: number;
  projected_waste_tokens: number;
  projected_days_to_empty: number | null;
  status: 'under_burning' | 'on_track' | 'over_burning' | string;
  daily_history: DailyTokenBucket[];
}

export interface NotificationSettings {
  enabled: boolean;
  banked_expiry_24h: boolean;
  renewal_d3: boolean;
  codex_reset_signal: boolean;
  priority_change: boolean;
  service_outage: boolean;
  session_recovery: boolean;
  session_done?: boolean;
  reset_countdown_enabled: boolean;
  reset_countdown_minutes: number[];
  unused_quota_warning: boolean;
}

export interface AutoStart5hSettings {
  enabled: boolean;
  active_start_hour: number;
  active_end_hour: number;
  claude: boolean;
  antigravity: boolean;
  codex: boolean;
}

export interface TelegramStatus {
  enabled: boolean;
  connected: boolean;
  pairing: boolean;
  bot_username: string | null;
  deep_link: string | null;
  chat_label: string | null;
  chat_id_masked: string | null;
  notify_alerts: boolean;
  notify_sessions: boolean;
  allow_remote_commands: boolean;
  last_error: string | null;
}

export interface TimelineEvent {
  id: string;
  kind: 'banked_expiry' | 'weekly_reset' | 'renewal' | 'promo_expiry' | string;
  at: string;
  days_from_now: number;
  provider: ProviderKind | null;
  account_id: string | null;
  account_label: string;
  title: string;
  detail: string;
  urgent: boolean;
}

export interface TokenEstimate {
  tier_label: string;
  effective_monthly_usd: number;
  price_inferred: boolean;
  weekly_capacity_tokens: number;
  remaining_weekly_tokens: number | null;
  banked_reset_tokens: number;
  total_available_tokens: number | null;
  remaining_weekly_value_usd: number | null;
  banked_reset_value_usd: number;
  total_available_value_usd: number | null;
  expiring_banked_7d_count: number;
  expiring_banked_7d_tokens: number;
  expiring_banked_7d_value_usd: number;
  daily_burn_target_usd: number | null;
  actual_7d_tokens: number | null;
  estimation_source: 'calibrated' | 'custom' | 'tier_baseline' | string;
  burn_pace: BurnPace | null;
}

export interface PublicAccount {
  id: string;
  provider: ProviderKind;
  provider_name: string;
  source: AccountSource;
  label: string;
  email: string | null;
  plan: string | null;
  native_app_note: string;
  preferred_browser?: string | null;
  task_tags: string[];
  billing: BillingInfo;
  next_renewal_iso: string | null;
  renewal_days_left: number | null;
  banked_resets: BankedResetCredit[];
  earliest_banked_expiry_hours: number | null;
  windows: QuotaWindow[];
  extra_credits_balance: number | null;
  token_estimate: TokenEstimate;
  last_synced_at: string | null;
  last_error: string | null;
  has_credentials: boolean;
  is_active_local?: boolean;
  enabled: boolean;
  burn_score: number;
  burn_reasons: string[];
}

export interface InstalledBrowser {
  id: string;
  name: string;
  installed: boolean;
}

export interface ProbeResetResp {
  ok: boolean;
  label: string;
  http_status: number;
  rate_limited: boolean;
  header_used_percent: number | null;
  before_remaining: number | null;
  after_remaining: number | null;
  before_credits: number | null;
  after_credits: number | null;
  credits_delta: number | null;
  reset_detected: boolean;
  message: string;
  dashboard: DashboardResponse;
}

export interface PromoEvent {
  id: string;
  provider: ProviderKind | null;
  title: string;
  description: string;
  event_type: string;
  starts_at: string | null;
  expires_at: string | null;
  url: string | null;
  active: boolean;
}

export interface CodexResetForecast {
  updated_at: string | null;
  prob_24h: number | null;
  prob_48h: number | null;
  last_reset_at: string | null;
  age_days: number | null;
  recent_median_days: number | null;
  accelerating: boolean | null;
  state: string | null;
  time_window_label: string | null;
  context_summary: string | null;
  official_signal: string | null;
}

export interface NewsFeedItem {
  id: string;
  source: string;
  provider: ProviderKind | null;
  author: string;
  title: string;
  text: string;
  url: string | null;
  published_at: string | null;
  kind: string;
  is_reset_signal: boolean;
}

export interface UpcomingGlobalReset {
  id: string;
  provider: ProviderKind;
  author: string;
  summary: string;
  url: string | null;
  target_at: string | null;
  end_at: string | null;
  announced_at: string | null;
  confidence: number;
  signal_type: string;
}

export interface NewsSnapshot {
  fetched_at: string | null;
  codex_forecast: CodexResetForecast | null;
  feed_items: NewsFeedItem[];
  upcoming_resets?: UpcomingGlobalReset[];
  fetch_error: string | null;
}

export interface BurnRecommendation {
  rank: number;
  account_id: string;
  provider: ProviderKind;
  provider_name: string;
  label: string;
  email: string | null;
  tier_label: string;
  native_app_note: string;
  task_tags: string[];
  score: number;
  urgency: 'critical' | 'high' | 'medium' | 'low';
  headline: string;
  action_tip: string;
  reasons: string[];
  session_remaining: number | null;
  weekly_remaining: number | null;
  remaining_weekly_tokens: number | null;
  total_available_tokens: number | null;
  remaining_weekly_value_usd: number | null;
  total_available_value_usd: number | null;
  banked_count: number;
  earliest_banked_expiry_hours: number | null;
  renewal_days_left: number | null;
}

export interface DashboardSummary {
  total_accounts: number;
  total_banked_resets: number;
  expiring_banked_resets_72h: number;
  expiring_banked_resets_7d: number;
  upcoming_renewals_7d: number;
  total_remaining_tokens: number;
  total_banked_tokens: number;
  total_available_tokens: number;
  total_remaining_weekly_value_usd: number;
  total_available_value_usd: number;
  monthly_cost_krw: number;
  monthly_cost_usd: number;
}

export type MenuBarMode = 'overall' | 'providers' | 'cook_first' | 'urgent_reset';

export interface ServiceStatusItem {
  provider: ProviderKind;
  name: string;
  indicator: 'none' | 'minor' | 'major' | 'critical' | 'unknown' | string;
  description: string;
  url: string;
  updated_at: string;
}

export type AnalyticsRange = '30d' | '90d' | '365d' | 'all';

export interface AccountEfficiencyRow {
  account_id: string;
  label: string;
  email: string | null;
  provider: ProviderKind;
  provider_name: string;
  tier_label: string;
  monthly_subscription_usd: number;
  period_subscription_usd: number;
  utilization_pct: number | null;
  utilized_usd: number;
  idle_usd: number;
  status: 'over_utilized' | 'well_used' | 'moderate' | 'under_used' | 'measuring' | string;
  tracked_days: number;
  active_days: number;
  full_burn_weeks: number;
  is_estimated: boolean;
  total_burned_pct: number;
  expected_pct: number;
}

export interface ProviderSpendRow {
  provider: ProviderKind;
  provider_name: string;
  tokens: number;
  local_tokens?: number;
  api_usd: number;
  monthly_subscription_usd: number;
  period_subscription_usd?: number;
  roi_multiplier: number | null;
  net_savings_usd: number;
  cost_per_session_usd?: number | null;
  utilization_pct?: number | null;
  utilized_usd?: number;
  idle_usd?: number;
  active_days?: number;
  status?: string;
  sessions: number;
  remote_tokens: number;
  remote_api_usd: number;
  fast_tokens?: number;
}

export interface ProjectSpendRow {
  project: string;
  provider: ProviderKind;
  tokens: number;
  api_usd: number;
  sessions: number;
}

export interface ModelSpendRow {
  model: string;
  provider: ProviderKind;
  speed_tier?: string | null;
  tokens: number;
  api_usd: number;
}

export interface DailySpendBucket {
  date: string;
  tokens: number;
  api_usd: number;
}

export interface ChartSpendBucket {
  key: string;
  label: string;
  tokens: number;
  api_usd: number;
  granularity: 'day' | 'week' | 'month' | string;
}

export interface UsageAnalytics {
  generated_at: string;
  range?: AnalyticsRange | string;
  period_days: number;
  billed_months?: number;
  total_tokens_30d: number;
  api_equivalent_usd_30d: number;
  monthly_subscription_usd: number;
  period_subscription_usd?: number;
  roi_multiplier: number | null;
  net_savings_usd: number;
  total_sessions_30d: number;
  remote_tokens_30d: number;
  remote_api_usd_30d: number;
  fast_tokens?: number;
  fast_api_usd?: number;
  archive_days?: number;
  archive_since?: string | null;
  by_provider: ProviderSpendRow[];
  overall_utilization_pct?: number | null;
  total_utilized_usd?: number;
  total_idle_usd?: number;
  by_account?: AccountEfficiencyRow[];
  top_projects: ProjectSpendRow[];
  top_models: ModelSpendRow[];
  daily_14d: DailySpendBucket[];
  chart_buckets?: ChartSpendBucket[];
}

export interface DashboardResponse {
  generated_at: string;
  summary: DashboardSummary;
  recommendations: BurnRecommendation[];
  timeline: TimelineEvent[];
  accounts: PublicAccount[];
  news: NewsSnapshot;
  promo_events: PromoEvent[];
  notifications: NotificationSettings;
  auto_start_5h?: AutoStart5hSettings;
  auto_failover_codex?: boolean;
  menu_bar_mode: MenuBarMode;
  sync_interval_mins: number;
  service_status: ServiceStatusItem[];
}

export interface OAuthSessionView {
  id: string;
  provider: ProviderKind;
  workflow: 'browser_callback' | 'manual_code';
  auth_url: string;
  status: 'waiting' | 'completed' | 'failed';
  account_id: string | null;
  error: string | null;
}

export interface SessionSummary {
  id: string;
  resume_id: string | null;
  provider: ProviderKind;
  provider_name: string;
  profile_label?: string | null;
  title: string;
  project: string | null;
  cwd: string | null;
  last_user_message: string | null;
  last_assistant_message: string | null;
  updated_at: string;
  status: 'active' | 'recent' | 'idle';
  message_count: number;
  model: string | null;
  native_app: string;
  /** A background agent run rather than a conversation the user held. */
  is_background_worker?: boolean;
  /** False for Antigravity Desktop-only conversations that cannot be resumed directly by agy CLI. */
  cli_resumable?: boolean;
}

export interface SessionMessage {
  role: 'user' | 'assistant';
  text: string;
  timestamp: string | null;
  model: string | null;
}

export interface SessionDetail {
  summary: SessionSummary;
  messages: SessionMessage[];
  active_run: boolean;
  last_run_error: string | null;
}

export interface SendSessionPromptResp {
  ok: boolean;
  mode: 'native_cli' | 'native_cli_queued' | 'native_app';
  target: string;
  auto_sent: boolean;
  hint: string | null;
}

export interface OpenNativeAppResp {
  ok: boolean;
  app_opened: string;
  target_pid?: number | null;
  deep_linked?: boolean;
  copied_prompt: boolean;
  auto_pasted: boolean;
  auto_sent: boolean;
  paste_hint: string | null;
}

export interface SetupStatus {
  is_macos: boolean;
  accessibility_granted: boolean;
  accounts_count: number;
  cli_installed: boolean;
  cli_path: string | null;
  skills_installed: string[];
  notifications_enabled: boolean;
  launch_at_login: boolean;
  ready_count: number;
  total_steps: number;
}

export interface UpdateStatus {
  current_version: string;
  current_commit: string;
  latest_version: string | null;
  latest_commit: string | null;
  update_available: boolean;
  update_kind: 'release' | 'commit' | null;
  release_notes: string | null;
  release_url: string | null;
  download_url: string | null;
  install_mode: 'app_bundle' | 'git_repo' | 'binary';
  can_self_update: boolean;
  repo_dir: string | null;
  prefs: {
    auto_check: boolean;
    auto_install_releases: boolean;
  };
  updating: boolean;
  progress: string | null;
  last_error: string | null;
  checked_at: string | null;
}


// Wire format of crates/chat-protocol (serde omits absent optional fields).

export type JsonValue = null | boolean | number | string | JsonValue[] | { [key: string]: JsonValue };

export type HarnessSurface = 'codex_app_server' | 'claude_stream_json' | 'agy_stream_json' | 'agy_acp' | 'native_focus_only';

export interface CodexSettings {
  model?: string;
  effort?: string;
  service_tier?: string;
  approval_policy?: string;
  sandbox_mode?: string;
}

export interface ClaudeSettings {
  model?: string;
  effort?: string;
  permission_mode?: string;
  allowed_tools?: string[];
}

export interface AntigravitySettings {
  model?: string;
  effort?: string;
  mode?: string;
}

export type ProviderSettings =
  | ({ provider: 'codex' } & CodexSettings)
  | ({ provider: 'claude' } & ClaudeSettings)
  | ({ provider: 'antigravity' } & AntigravitySettings);

export interface ServiceTierOption {
  id: string;
  name: string;
  description?: string;
}

export interface ModelOption {
  id: string;
  display_name: string;
  description?: string;
  default_effort?: string;
  supported_efforts: string[];
  service_tiers: ServiceTierOption[];
  is_default: boolean;
}

export interface ProviderCapabilities {
  provider: ProviderKind;
  available: boolean;
  surface: HarnessSurface;
  cli_version?: string;
  unavailable_reason?: string;
  install_hint?: string;
  supports_streaming: boolean;
  supports_steer: boolean;
  supports_interrupt: boolean;
  supports_approvals: boolean;
  supports_live_settings: boolean;
  models: ModelOption[];
  permission_modes: string[];
  approval_policies: string[];
  sandbox_modes: string[];
  slash_commands: string[];
  slash_command_entries?: SlashCommandInfo[];
  observed_at: string;
}

export type ThreadRunStatus = 'idle' | 'running' | 'stopping' | 'needs_approval' | 'error';

export interface SlashCommandInfo {
  name: string;
  description: string;
  source: 'builtin' | 'skill' | 'project' | 'user' | 'synced';
  trigger: '/' | '$';
  argument_hint?: string;
  aliases?: string[];
  execution?: 'local' | 'rpc' | 'passthrough' | 'side';
}

export interface AttachmentRef {
  path: string;
  mime?: string;
}

export interface SideExchange {
  question: string;
  response: string;
}

export interface SideQuestionResponse {
  response: string;
  synthetic?: boolean;
  fallback_notice?: string;
}

export interface ThreadCommandResponse {
  ok: boolean;
  kind: string;
  thread?: HarnessThreadSummary;
  text?: string;
}

export interface WorkspaceFileEntry {
  path: string;
  is_dir: boolean;
}

export interface AttachmentUploadResponse {
  path: string;
  name: string;
  size: number;
}

export interface HarnessThreadSummary {
  thread_id: string;
  /** The provider's own conversation ID, where it differs from the daemon's `thread_id`. */
  native_resume_id?: string;
  provider: ProviderKind;
  title: string;
  cwd?: string;
  status: ThreadRunStatus;
  active_turn_id?: string;
  settings: ProviderSettings;
  pending_approval_count: number;
  epoch: string;
  last_seq: number;
  last_completed_seq?: number;
  updated_at: string;
  model?: string;
  last_error?: string;
  remote_shared: boolean;
}

export type ChatRole = 'user' | 'assistant' | 'system' | 'tool';

export type ChatItemKind = 'message' | 'reasoning' | 'command' | 'file_change' | 'tool_call' | 'plan' | 'subagent' | 'diff' | 'artifact' | 'error';

export interface PlanStep {
  step: string;
  status: string;
}

export interface ChatItem {
  id: string;
  turn_id?: string;
  role: ChatRole;
  kind: ChatItemKind;
  text: string;
  title?: string;
  status?: string;
  tool_name?: string;
  command?: string;
  cwd?: string;
  diff?: string;
  parent_tool_use_id?: string;
  plan_steps?: PlanStep[];
  metadata?: JsonValue;
  timestamp: string;
}

export interface TurnTokenUsage {
  input_tokens: number;
  cached_input_tokens: number;
  output_tokens: number;
  reasoning_tokens: number;
  total_tokens: number;
  model_context_window?: number;
  total_cost_usd?: number;
}

export interface LiveRateLimit {
  status: string;
  window_label?: string;
  utilization?: number;
  resets_at?: string;
}

export type ApprovalKind = 'command_execution' | 'file_change' | 'permissions' | 'tool_use' | 'user_input' | 'mcp_elicitation';

export interface ApprovalOption {
  id: string;
  label: string;
  style: string;
}

export interface UserInputOption {
  label: string;
  description?: string;
}

export interface UserInputQuestion {
  id: string;
  header: string;
  question: string;
  is_secret: boolean;
  multi_select?: boolean;
  options: UserInputOption[];
}

export type ApprovalQuestion = UserInputQuestion;

export interface ApprovalRequest {
  approval_id: string;
  thread_id: string;
  turn_id?: string;
  item_id?: string;
  provider: ProviderKind;
  kind: ApprovalKind;
  title: string;
  description?: string;
  command?: string;
  cwd?: string;
  diff?: string;
  tool_name?: string;
  tool_input?: JsonValue;
  questions?: UserInputQuestion[];
  options: ApprovalOption[];
  suppress_always_allow_rule?: boolean;
  revision: number;
  created_at: string;
}

export interface ApprovalResolution {
  decision: string;
  answers?: Record<string, string[]>;
  updated_input?: JsonValue;
  revision?: number;
}

export type HarnessEventPayload =
  | { kind: 'thread_updated'; thread: HarnessThreadSummary; }
  | { kind: 'turn_started'; turn_id: string; model?: string; }
  | { kind: 'turn_completed'; turn_id: string; status: string; error?: string; }
  | { kind: 'item_upserted'; item: ChatItem; }
  | { kind: 'text_delta'; item_id: string; delta: string; }
  | { kind: 'reasoning_delta'; item_id: string; delta: string; }
  | { kind: 'command_output_delta'; item_id: string; delta: string; }
  | { kind: 'plan_updated'; explanation?: string; steps: PlanStep[]; }
  | { kind: 'diff_updated'; diff: string; }
  | { kind: 'token_usage_updated'; usage: TurnTokenUsage; }
  | { kind: 'rate_limit_updated'; rate_limit: LiveRateLimit; }
  | { kind: 'approval_opened'; approval: ApprovalRequest; }
  | { kind: 'approval_resolved'; approval_id: string; decision: string; }
  | { kind: 'error'; code: string; message: string; };

export interface HarnessEvent {
  v: number;
  epoch: string;
  seq: number;
  thread_id: string;
  provider: ProviderKind;
  turn_id?: string;
  item_id?: string;
  timestamp: string;
  payload: HarnessEventPayload;
}

export interface ThreadSnapshot {
  thread: HarnessThreadSummary;
  items: ChatItem[];
  pending_approvals: ApprovalRequest[];
  latest_diff?: string;
  latest_plan: PlanStep[];
  token_usage?: TurnTokenUsage;
  rate_limit?: LiveRateLimit;
  epoch: string;
  seq: number;
}

export interface CookOrderProjection {
  rank: number;
  account_id: string;
  provider: ProviderKind;
  label: string;
  tier_label: string;
  urgency: string;
  session_remaining?: number;
  weekly_remaining?: number;
  headline: string;
  is_active_local: boolean;
}

export interface RemoteDeviceInfo {
  device_id: string;
  name: string;
  created_at: string;
  last_seen_at?: string;
  allow_write: boolean;
  allow_approvals: boolean;
}

export interface RemoteStatus {
  enabled: boolean;
  port: number;
  bind_address: string;
  listening: boolean;
  tailscale_ip?: string;
  tailscale_dns?: string;
  suggested_endpoint?: string;
  tunnel_mode?: 'none' | 'cloudflare' | 'tailscale_serve';
  tunnel_url?: string;
  cloudflared_installed?: boolean;
  devices: RemoteDeviceInfo[];
  last_error?: string;
}

export interface LocalIsolationReport {
  claude: {
    cli_locked: boolean;
    desktop_configs_locked: boolean;
    unlocked_config_count: number;
    bridged_session_count: number;
    active_remote_pids: number[];
    desktop_app_running: boolean;
    needs_desktop_restart: boolean;
  };
  codex: {
    active_remote_pids: number[];
    remote_projects_count: number;
    cloud_env_registered: boolean;
  };
  antigravity: {
    active_remote_pids: number[];
  };
  any_cloud_bridge_active: boolean;
}

export interface RemotePairingInvite {
  invite_id: string;
  endpoint: string;
  code: string;
  pair_uri: string;
  expires_at: string;
}

export interface SubscribeTarget {
  thread_id: string;
  epoch?: string;
  after_seq: number;
}

/** A desktop session whose recent turns seed a fresh CLI thread. */
export interface ContinueFrom {
  provider: ProviderKind;
  session_id: string;
}

export interface GitWorktreeInfo {
  path: string;
  worktree_root?: string | null;
  branch?: string | null;
  is_nocap_managed: boolean;
}

export interface GitStatusInfo {
  is_git_repo: boolean;
  repo_root?: string | null;
  branch?: string | null;
  is_worktree: boolean;
  dirty_files: number;
  dirty_files_known?: boolean;
  has_commits?: boolean;
  worktrees: GitWorktreeInfo[];
}

export interface CreateHarnessThreadRequest {
  provider: ProviderKind;
  cwd?: string;
  /** Resume the provider's own conversation in place. */
  resume_id?: string;
  /** Start a new CLI conversation that carries this session's context. Takes the place of `resume_id`. */
  continue_from?: ContinueFrom;
  /** Isolate this agent in a dedicated Git worktree under `<repo>/.nocap-worktrees/`. */
  create_worktree?: boolean;
  settings?: ProviderSettings;
  initial_prompt?: string;
}

export type WsClientMsg =
  | { op: 'subscribe'; targets: SubscribeTarget[]; }
  | { op: 'unsubscribe'; thread_ids: string[]; }
  | ({ op: 'create_thread'; command_id: string; } & CreateHarnessThreadRequest)
  | { op: 'close_thread'; command_id: string; thread_id: string; }
  | { op: 'send_turn'; command_id: string; thread_id: string; prompt: string; settings?: ProviderSettings; }
  | { op: 'steer_turn'; command_id: string; thread_id: string; expected_turn_id: string; prompt: string; }
  | { op: 'interrupt_turn'; command_id: string; thread_id: string; turn_id?: string; }
  | { op: 'resolve_approval'; command_id: string; approval_id: string; resolution: ApprovalResolution; }
  | { op: 'update_settings'; command_id: string; thread_id: string; settings: ProviderSettings; }
  | { op: 'ping'; ts: number; };

export type WsServerMsg =
  | { op: 'hello'; v: number; epoch: string; capabilities: ProviderCapabilities[]; cook_order: CookOrderProjection[]; threads: HarnessThreadSummary[]; }
  | { op: 'snapshot'; snapshot: ThreadSnapshot; }
  | { op: 'event'; event: HarnessEvent; }
  | { op: 'history_expired'; thread_id: string; epoch: string; earliest_seq: number; }
  | { op: 'command_ack'; command_id: string; ok: boolean; error?: string; thread_id?: string; turn_id?: string; }
  | { op: 'cook_order_updated'; cook_order: CookOrderProjection[]; }
  | { op: 'pong'; ts: number; }
  | { op: 'error'; code: string; message: string; thread_id?: string; };
