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
