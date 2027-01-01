export type ProviderKind = 'antigravity' | 'codex' | 'claude';
export type Session5hMode = 'weekly_only' | 'capped' | 'unknown';
export type AccountSource = 'local_auto' | 'o_auth' | 'manual';
export type MenuBarMode = 'overall' | 'providers' | 'cook_first' | 'urgent_reset';
export type AnalyticsRange = '30d' | '90d' | '365d' | 'all';
export type CountryCode = 'KR' | 'US' | 'JP' | 'UK' | 'DE' | 'CA' | 'AU' | 'OTHER';
export type PerkAvailability = 'available' | 'caveat' | 'unavailable_in_region';
export type PerkClaimCadence = 'automatic' | 'one_time_auto_renew' | 'monthly_manual';
export type BurnDeadlineKind = 'banked_expiry' | 'banked_and_weekly' | 'subscription_end' | 'credit_expiry' | 'weekly_reset';
export type JsonValue = null | boolean | number | string | JsonValue[] | { [key: string]: JsonValue };
export type ThreadRunStatus = 'idle' | 'running' | 'stopping' | 'needs_approval' | 'error';
export type ChatRole = 'user' | 'assistant' | 'system' | 'tool';
export type ChatItemKind = 'message' | 'reasoning' | 'command' | 'file_change' | 'tool_call' | 'plan' | 'subagent' | 'diff' | 'artifact' | 'error';
export type ApprovalKind = 'command_execution' | 'file_change' | 'permissions' | 'tool_use' | 'user_input' | 'mcp_elicitation';
export type HarnessSurface = 'codex_app_server' | 'claude_stream_json' | 'agy_stream_json' | 'agy_acp' | 'openai_responses_api' | 'gemini_api' | 'native_focus_only';

export interface BankedResetCredit {
  id: string; label: string; expires_at: string | null; source: string; grant_id?: string | null;
  usable_now?: boolean | null; use_requires_limit?: boolean | null; effective_expires_at?: string | null;
  cutoff_by_subscription?: boolean | null; survival_policy?: 'forfeited_on_cancel' | 'survives_on_resubscribe' | 'locked_on_cancel' | string | null; clears?: string[];
}
export interface QuotaWindow {
  id: string; label: string; remaining_percent: number | null; used_percent: number | null;
  window_seconds: number | null; resets_at: string | null; extra_note: string | null;
}
export interface BillingSyncPayload {
  status?: string; account_id?: string; next_renewal_date?: string; renewal_day?: number; auto_renew?: boolean; plan_title?: string | null;
}
export interface BillingInfo {
  renewal_day: number | null; next_renewal_date: string | null; monthly_cost: number | null; currency: string | null;
  plan_name: string | null; custom_weekly_tokens?: number | null; auto_renew: boolean; manual_auto_renew?: boolean;
  renewal_source?: 'api' | 'api_anchor' | 'play_store' | 'claude_web' | 'manual' | null;
  extra_credits_is_prepaid?: boolean; manual_promo_credits_usd?: number | null; manual_promo_credits_expires_at?: string | null; country?: string | null;
}
export interface DailyTokenBucket { date: string; tokens: number; }
export interface BurnPace {
  avg_daily_tokens: number; required_daily_tokens: number; projected_waste_tokens: number;
  projected_days_to_empty: number | null; status: 'under_burning' | 'on_track' | 'over_burning' | string; daily_history: DailyTokenBucket[];
}
export interface NotificationSettings {
  enabled: boolean; banked_expiry_24h: boolean; renewal_d3: boolean; codex_reset_signal: boolean; priority_change: boolean;
  service_outage: boolean; session_recovery: boolean; session_done?: boolean; reset_countdown_enabled: boolean;
  reset_countdown_minutes: number[]; unused_quota_warning: boolean; perk_credit_expiry?: boolean;
}
export type NotificationCategory = 'quota' | 'session' | 'system';
export interface NotificationSessionTarget {
  provider: ProviderKind; session_id: string; resume_id?: string | null; cwd?: string | null;
  bundle_id?: string | null; deep_link_url?: string | null; claude_profile_dir?: string | null;
}
export interface NotificationHistoryItem {
  id: string; title: string; body: string; action: string; category: NotificationCategory;
  created_at: string; read: boolean; session_target?: NotificationSessionTarget | null;
}
export interface NotificationCategoryCounts { quota: number; session: number; system: number; }
export interface NotificationHistoryResponse {
  items: NotificationHistoryItem[]; total: number; unread_count: number; category_counts: NotificationCategoryCounts;
}
export interface NotificationHistoryMutationResponse {
  ok: boolean; deleted: number; total: number; unread_count: number; category_counts: NotificationCategoryCounts;
}
export interface AutoStart5hSettings { enabled: boolean; active_start_hour: number; active_end_hour: number; claude: boolean; antigravity: boolean; codex: boolean; }
export interface AutoRedeemBankedSettings { enabled: boolean; lead_minutes: number; claude: boolean; codex: boolean; }
export interface AutoFailoverSettings { enabled: boolean; codex: boolean; claude: boolean; antigravity: boolean; threshold_percent: number; }
// Older servers switch at a fixed 1% and omit the threshold, even on PATCH.
export type AutoFailoverResponse = Omit<AutoFailoverSettings, 'threshold_percent'> & { threshold_percent?: number };
export interface AccountSwitchAuditRecord {
  timestamp: string;
  provider: ProviderKind;
  from_account_id?: string | null;
  from_label?: string | null;
  to_account_id?: string | null;
  to_label?: string | null;
  outcome: string;
  reason?: string | null;
  verified?: boolean | null;
}
export interface AutoFailoverStatusSummary {
  enabled_providers: ProviderKind[];
  last_event_at?: string | null;
  last_outcome?: string | null;
  last_reason?: string | null;
  last_provider?: ProviderKind | null;
  last_from_label?: string | null;
  last_to_label?: string | null;
  last_verified?: boolean | null;
  recent_events?: AccountSwitchAuditRecord[];
}
export interface AutoRedeemStatusSummary {
  armed_count: number; keep_awake_active: boolean; next_credit_label?: string | null; next_account_label?: string | null;
  next_provider?: ProviderKind | null; next_expires_at?: string | null; next_trigger_at?: string | null; next_usable_now?: boolean | null;
  next_has_usage?: boolean | null; next_skip_reason?: string | null; last_attempt_at?: string | null;
  last_attempt_outcome?: string | null; last_attempt_error?: string | null;
  last_attempt_provider?: ProviderKind | null; last_attempt_account_label?: string | null;
  last_attempt_credit_label?: string | null; last_attempt_detail?: string | null;
}
export interface TelegramStatus {
  enabled: boolean; connected: boolean; pairing: boolean; pairing_expired: boolean; bot_username: string | null; deep_link: string | null;
  chat_label: string | null; chat_id_masked: string | null; notify_alerts: boolean; notify_sessions: boolean;
  allow_remote_commands: boolean; last_error: string | null;
}
export interface TimelineEvent {
  id: string;
  kind: 'banked_expiry' | 'weekly_reset' | 'final_cycle' | 'renewal' | 'subscription_end' | 'credit_expiry' | 'perk_credit_expiry' | 'global_reset' | 'promo_expiry' | string;
  at: string; days_from_now: number; provider: ProviderKind | null; account_id: string | null; account_label: string;
  title: string; detail: string; urgent: boolean; nominal_at?: string | null; value_usd?: number | null; tokens?: number | null; remaining_percent?: number | null;
  policy_tag?: 'forfeit_on_cancel' | 'survives_on_resubscribe' | 'credits_locked' | 'prepaid_at_risk' | 'auto_renew' | string | null; policy_note?: string | null;
}
export interface BurnPlan {
  deadline_at: string | null; deadline_kind?: BurnDeadlineKind | string | null; must_burn_usd: number; must_burn_tokens: number;
  firm_usd: number; conditional_usd: number; banked_included: number; pressure_usd_per_day: number;
}
export interface TokenEstimate {
  tier_label: string; effective_monthly_usd: number; price_inferred: boolean; weekly_capacity_tokens: number;
  remaining_weekly_tokens: number | null; banked_reset_tokens: number; total_available_tokens: number | null;
  remaining_weekly_value_usd: number | null; banked_reset_value_usd: number; total_available_value_usd: number | null;
  expiring_banked_7d_count: number; expiring_banked_7d_tokens: number; expiring_banked_7d_value_usd: number;
  daily_burn_target_usd: number | null; actual_7d_tokens: number | null;
  estimation_source: 'calibrated' | 'peer_calibrated' | 'custom' | 'tier_baseline' | string; burn_pace: BurnPace | null; burn_plan?: BurnPlan | null;
}
export interface SubscriptionPerk {
  id: string; category: 'api_credits' | 'storage' | 'media' | 'compute' | 'ecosystem' | 'productivity' | string;
  title: string; summary: string; availability: PerkAvailability | string; availability_note?: string | null;
  claim_cadence: PerkClaimCadence | string; requires_claim: boolean; claimed: boolean; resets_monthly: boolean;
  family_shareable: boolean; setup_note?: string | null; action_url?: string | null; action_label?: string | null; estimated_monthly_usd?: number | null;
}
export interface AccountPerksSummary {
  tier_key: string; tier_ambiguous: boolean; tier_hint?: string | null; effective_country: CountryCode | string;
  country_source: 'account' | 'currency' | 'global' | 'timezone' | 'fallback' | string; catalog_updated: string;
  available_count: number; caveat_count: number; unavailable_count: number; unclaimed_action_count: number;
  monthly_api_credit_usd: number; expiring_monthly_credit_usd: number; items: SubscriptionPerk[];
}
export interface ApiCreditVaultMeta {
  has_key: boolean; key_hint?: string | null; verified_at?: string | null; last_error?: string | null; cycle_key?: string | null;
  spent_usd: number; request_count: number; input_tokens: number; output_tokens: number;
  exhausted_cycle_key?: string | null; exhausted?: boolean; verified_models?: string[];
}
export interface ApiCreditBalanceSyncPayload {
  status?: 'matched' | 'email_mismatch' | 'not_found' | 'cancelled' | 'error' | string;
  account_id?: string; remaining_usd?: number; total_usd?: number | null; spent_usd?: number | null; expected_email?: string; detected_email?: string;
}
export interface ApiCreditAccountSummary {
  account_id: string; provider: ProviderKind; has_key: boolean; has_admin_key?: boolean; is_active_api_credit: boolean;
  monthly_allowance_usd: number; spent_usd: number; remaining_usd: number;
  balance_source?: 'web_console' | 'admin_api' | 'local_estimate' | string; live_synced_at?: string | null;
  resets_monthly: boolean; next_expiry_iso?: string | null; days_until_expiry?: number | null;
  exhausted: boolean; over_allowance: boolean; verified_models?: string[];
}
export interface ApiCreditPoolAccount {
  account_id: string; provider: ProviderKind; provider_name: string; label: string; email?: string | null; tier_label: string;
  preferred_browser?: string | null; keys_url: string; balance_url?: string; admin_keys_url?: string | null;
  is_active_api_credit?: boolean; monthly_allowance_usd: number; resets_monthly: boolean; next_expiry_iso?: string | null;
  days_until_expiry?: number | null; claimed: boolean; has_key: boolean; key_hint?: string | null; has_admin_key?: boolean;
  admin_key_hint?: string | null; verified_at?: string | null; last_error?: string | null; cycle_key: string;
  spent_usd: number; remaining_usd: number; balance_source?: 'web_console' | 'admin_api' | 'local_estimate' | string;
  live_synced_at?: string | null; live_sync_error?: string | null; request_count: number; input_tokens: number;
  output_tokens: number; exhausted: boolean; over_allowance?: boolean; verified_models: string[]; cook_rank?: number | null;
}
export interface RecentApiCall {
  id: string; at: string; source: string; provider: ProviderKind; account_id: string; account_label: string; model: string;
  input_tokens: number; output_tokens: number; est_cost_usd: number; latency_ms: number; status: number; failovers: number;
}
export interface ApiCreditsStatusResponse {
  proxy_openai_base_url: string; proxy_anthropic_base_url: string; proxy_token: string; total_monthly_allowance_usd: number;
  total_ready_allowance_usd: number; total_spent_usd: number; total_remaining_ready_usd: number; ready_key_count: number;
  accounts: ApiCreditPoolAccount[]; recent_calls: RecentApiCall[]; active_api_accounts?: Partial<Record<ProviderKind, string>>;
}
export interface StudioMessage { role: 'user' | 'assistant'; content: string; }
export interface StudioTarget { provider?: ProviderKind; account_id?: string; model?: string; }
export interface StudioCitation { title: string; url: string; }
export interface StudioRunRequest {
  mode?: 'chat' | 'compare' | 'image'; provider?: ProviderKind; account_id?: string; model?: string; system?: string;
  messages: StudioMessage[]; web_search?: boolean; max_tokens?: number;
  image_size?: '1024x1024' | '1536x1024' | '1024x1536' | 'auto'; image_quality?: 'low' | 'medium' | 'high' | 'auto'; targets?: StudioTarget[];
}
export interface StudioResultItem {
  notice?: 'max_tokens' | 'refusal' | 'blocked' | 'incomplete';
  provider: ProviderKind; account_id: string; account_label: string; model: string; text: string; images: string[];
  citations: StudioCitation[]; input_tokens: number; output_tokens: number; est_cost_usd: number; latency_ms: number; failovers: number; error?: string;
}
export interface StudioRunResponse { ok: boolean; mode: 'chat' | 'compare' | 'image'; results: StudioResultItem[]; status: ApiCreditsStatusResponse; }
export interface PublicAccount {
  session_5h_mode?: Session5hMode; id: string; provider: ProviderKind; provider_name: string; source: AccountSource;
  label: string; email: string | null; external_account_id?: string | null; plan: string | null; native_app_note: string;
  preferred_browser?: string | null; task_tags: string[]; billing: BillingInfo; next_renewal_iso: string | null;
  renewal_days_left: number | null; banked_resets: BankedResetCredit[]; earliest_banked_expiry_hours: number | null;
  windows: QuotaWindow[]; extra_credits_balance: number | null; token_estimate: TokenEstimate; perks?: AccountPerksSummary;
  api_credit_vault?: ApiCreditVaultMeta | null; last_synced_at: string | null; last_error: string | null;
  has_credentials: boolean; is_active_local?: boolean; is_active_api_credit?: boolean; enabled: boolean; burn_score: number; burn_reasons: string[];
}
export interface InstalledBrowser { id: string; name: string; installed: boolean; }
export interface ProbeResetResp {
  ok: boolean; label: string; http_status: number; rate_limited: boolean; header_used_percent: number | null;
  before_remaining: number | null; after_remaining: number | null; before_credits: number | null; after_credits: number | null;
  credits_delta: number | null; reset_detected: boolean; message: string; dashboard: DashboardResponse;
}
export interface PromoEvent {
  id: string; provider: ProviderKind | null; title: string; description: string; event_type: string;
  starts_at: string | null; expires_at: string | null; url: string | null; active: boolean;
}
export interface CodexResetForecast {
  updated_at: string | null; prob_24h: number | null; prob_48h: number | null; last_reset_at: string | null;
  age_days: number | null; recent_median_days: number | null; accelerating: boolean | null; state: string | null;
  time_window_label: string | null; context_summary: string | null; official_signal: string | null;
}
export interface NewsFeedItem {
  id: string; source: string; provider: ProviderKind | null; author: string; title: string; text: string;
  url: string | null; published_at: string | null; kind: string; is_reset_signal: boolean;
}
export interface UpcomingGlobalReset {
  id: string; provider: ProviderKind; author: string; summary: string; url: string | null;
  target_at: string | null; end_at: string | null; announced_at: string | null; confidence: number; signal_type: string;
}
export interface NewsSnapshot {
  fetched_at: string | null; codex_forecast: CodexResetForecast | null; feed_items: NewsFeedItem[];
  upcoming_resets?: UpcomingGlobalReset[]; fetch_error: string | null;
}
export interface BurnRecommendation {
  session_5h_mode?: Session5hMode; rank: number; account_id: string; provider: ProviderKind; provider_name: string;
  label: string; email: string | null; tier_label: string; native_app_note: string; task_tags: string[]; score: number;
  urgency: 'critical' | 'high' | 'medium' | 'low'; headline: string; action_tip: string; reasons: string[];
  session_remaining: number | null; weekly_remaining: number | null; remaining_weekly_tokens: number | null;
  total_available_tokens: number | null; remaining_weekly_value_usd: number | null; total_available_value_usd: number | null;
  banked_count: number; earliest_banked_expiry_hours: number | null; renewal_days_left: number | null;
  auto_renew?: boolean; subscription_cutoff_risk?: boolean; surviving_banked_count?: number;
  protected_pct?: number; eligible_remaining_pct?: number | null; policy_note?: string | null;
}
export interface ProtectedCapacityPolicy {
  provider: ProviderKind;
  protected_pct: number;
  protected_until?: string | null;
  note?: string | null;
}
export interface RelaySection {
  id: string;
  title: string;
  kind: 'objective' | 'plan' | 'diff' | 'checks' | 'excerpts' | string;
  content: string;
  included: boolean;
  redacted_count?: number;
}
export interface RelayPreview {
  source_provider: ProviderKind;
  source_label: string;
  source_thread_id?: string | null;
  source_session_id?: string | null;
  cwd?: string | null;
  git_branch?: string | null;
  git_revision?: string | null;
  changed_files: string[];
  recommended_target: ProviderKind;
  target_candidates: ProviderKind[];
  reason: string;
  sections: RelaySection[];
  suggested_prompt: string;
  total_redactions: number;
  preserve_remote_shared: boolean;
  preview_id?: string | null;
}
export interface RelayExecuteRequest {
  source_thread_id?: string | null;
  source_provider?: ProviderKind | null;
  source_session_id?: string | null;
  target_provider: ProviderKind;
  cwd?: string | null;
  included_section_ids: string[];
  custom_prompt?: string | null;
  create_worktree?: boolean;
  preserve_remote_shared?: boolean | null;
  preview_id?: string | null;
}
export interface RelayExecuteReply {
  ok: boolean;
  thread_id?: string | null;
  target_provider: ProviderKind;
  message?: string | null;
}
export interface DashboardSummary {
  total_accounts: number; total_banked_resets: number; expiring_banked_resets_72h: number; expiring_banked_resets_7d: number;
  upcoming_renewals_7d: number; ending_subscriptions_7d?: number; ending_subscriptions_14d?: number;
  total_remaining_tokens: number; total_banked_tokens: number; total_available_tokens: number;
  total_remaining_weekly_value_usd: number; total_available_value_usd: number; monthly_cost_krw: number; monthly_cost_usd: number;
}
export interface ServiceStatusItem {
  provider: ProviderKind; name: string; indicator: 'none' | 'minor' | 'major' | 'critical' | 'unknown' | string;
  description: string; url: string; updated_at: string;
}
export interface AccountEfficiencyRow {
  account_id: string; label: string; email: string | null; provider: ProviderKind; provider_name: string; tier_label: string;
  monthly_subscription_usd: number; period_subscription_usd: number; utilization_pct: number | null; utilized_usd: number;
  idle_usd: number; status: 'over_utilized' | 'well_used' | 'moderate' | 'under_used' | 'measuring' | string;
  tracked_days: number; active_days: number; full_burn_weeks: number; is_estimated: boolean; total_burned_pct: number; expected_pct: number;
}
export interface ProviderSpendRow {
  provider: ProviderKind; provider_name: string; tokens: number; local_tokens?: number; api_usd: number;
  monthly_subscription_usd: number; period_subscription_usd?: number; roi_multiplier: number | null; net_savings_usd: number;
  cost_per_session_usd?: number | null; utilization_pct?: number | null; utilized_usd?: number; idle_usd?: number;
  active_days?: number; status?: string; sessions: number; remote_tokens: number; remote_api_usd: number; fast_tokens?: number;
}
export interface ProjectSpendRow { project: string; provider: ProviderKind; tokens: number; api_usd: number; sessions: number; }
export interface ModelSpendRow { model: string; provider: ProviderKind; speed_tier?: string | null; tokens: number; api_usd: number; }
export interface DailySpendBucket { date: string; tokens: number; api_usd: number; }
export interface ChartSpendBucket { key: string; label: string; tokens: number; api_usd: number; granularity: 'day' | 'week' | 'month' | string; }
export interface UsageAnalytics {
  generated_at: string; range?: AnalyticsRange | string; period_days: number; billed_months?: number; total_tokens_30d: number;
  api_equivalent_usd_30d: number; monthly_subscription_usd: number; period_subscription_usd?: number; roi_multiplier: number | null;
  net_savings_usd: number; total_sessions_30d: number; remote_tokens_30d: number; remote_api_usd_30d: number;
  fast_tokens?: number; fast_api_usd?: number; archive_days?: number; archive_since?: string | null; by_provider: ProviderSpendRow[];
  overall_utilization_pct?: number | null; total_utilized_usd?: number; total_idle_usd?: number; by_account?: AccountEfficiencyRow[];
  top_projects: ProjectSpendRow[]; top_models: ModelSpendRow[]; daily_14d: DailySpendBucket[]; chart_buckets?: ChartSpendBucket[];
}
export interface DashboardResponse {
  account_store_unavailable?: boolean;
  generated_at: string; summary: DashboardSummary; recommendations: BurnRecommendation[]; timeline: TimelineEvent[];
  accounts: PublicAccount[]; news: NewsSnapshot; promo_events: PromoEvent[]; notifications: NotificationSettings;
  auto_start_5h?: AutoStart5hSettings; auto_redeem_banked?: AutoRedeemBankedSettings; auto_failover?: AutoFailoverResponse; keep_awake_for_banked_redeem?: boolean;
  auto_redeem_status?: AutoRedeemStatusSummary | null;
  auto_failover_status?: AutoFailoverStatusSummary | null;
  auto_failover_codex?: boolean; menu_bar_mode: MenuBarMode; sync_interval_mins: number; service_status: ServiceStatusItem[];
  default_country?: CountryCode | string | null; resolved_default_country?: CountryCode | string;
  active_api_accounts?: Partial<Record<ProviderKind, string>>; api_credit_summaries?: ApiCreditAccountSummary[];
  unread_notifications_count?: number;
  protected_capacity?: ProtectedCapacityPolicy[];
  bots_active_runs?: number;
  bots_pending_needs_you?: number;
}
export interface OAuthSessionView {
  id: string; provider: ProviderKind; workflow: 'browser_callback' | 'manual_code'; auth_url: string;
  status: 'waiting' | 'completed' | 'failed'; account_id: string | null; error: string | null;
}
export interface SessionSummary {
  id: string; resume_id: string | null; provider: ProviderKind; provider_name: string; profile_label?: string | null;
  title: string; project: string | null; cwd: string | null; last_user_message: string | null; last_assistant_message: string | null;
  updated_at: string; revision?: number; status: 'active' | 'recent' | 'idle'; live_activity?: string | null; turn_completed?: boolean;
  message_count: number; model: string | null; native_app: string; is_background_worker?: boolean; cli_resumable?: boolean;
}
export interface SessionMessage { role: 'user' | 'assistant'; text: string; timestamp: string | null; model: string | null; attachments?: ChatAttachmentMeta[]; }
export interface SessionDetail {
  summary: SessionSummary; messages: SessionMessage[]; items?: ChatItem[]; latest_plan?: PlanStep[];
  revision?: number; active_run: boolean; last_run_error: string | null;
}
export interface RemoteSessionTranscript {
  id: string; provider: ProviderKind; title: string; cwd?: string | null; project?: string | null;
  cli_resumable: boolean; status: 'active' | 'recent' | 'idle' | string; turn_completed?: boolean; active_run?: boolean;
  live_activity?: string | null; updated_at?: string | null; revision?: number;
  latest_plan?: PlanStep[]; items: ChatItem[];
}
/** `session_delta` frame: the client keeps `items[drop_prefix .. drop_prefix + keep_len]` of its baseline and appends `items`. */
export interface RemoteSessionDelta {
  id: string;
  provider: ProviderKind;
  title: string;
  cwd?: string | null;
  project?: string | null;
  cli_resumable?: boolean;
  status?: 'active' | 'recent' | 'idle' | string;
  turn_completed?: boolean;
  active_run?: boolean;
  live_activity?: string | null;
  updated_at?: string | null;
  revision?: number;
  latest_plan?: PlanStep[];
  base_revision?: number;
  base_item_count: number;
  drop_prefix: number;
  keep_len: number;
  items: ChatItem[];
}
export type SessionDelta = RemoteSessionDelta;
export interface OpenNativeAppResp {
  ok: boolean; app_opened: string; target_pid?: number | null; deep_linked?: boolean;
  copied_prompt: boolean; auto_pasted: boolean; auto_sent: boolean; paste_hint: string | null;
}
export interface SetupStatus {
  is_macos: boolean; accessibility_granted: boolean; accounts_count: number; cli_installed: boolean; cli_path: string | null;
  skills_installed: string[]; notifications_enabled: boolean; launch_at_login: boolean; ready_count: number; total_steps: number;
}
export interface UpdateStatus {
  current_version: string; current_commit: string; latest_version: string | null; latest_commit: string | null;
  update_available: boolean; update_kind: 'release' | 'commit' | null; release_notes: string | null; release_url: string | null;
  download_url: string | null; install_mode: 'app_bundle' | 'git_repo' | 'binary'; can_self_update: boolean;
  repo_dir: string | null; prefs: { auto_check: boolean; auto_install_releases: boolean };
  updating: boolean; progress: string | null; last_error: string | null; checked_at: string | null;
}

// Wire format of crates/chat-protocol
export interface CodexSettings { model?: string; effort?: string; service_tier?: string; approval_policy?: string; sandbox_mode?: string; api_credit_account_id?: string; }
export interface ClaudeSettings { model?: string; effort?: string; permission_mode?: string; allowed_tools?: string[]; api_credit_account_id?: string; }
export interface AntigravitySettings { model?: string; effort?: string; mode?: string; api_credit_account_id?: string; }
export type ProviderSettings = ({ provider: 'codex' } & CodexSettings) | ({ provider: 'claude' } & ClaudeSettings) | ({ provider: 'antigravity' } & AntigravitySettings);
export interface ServiceTierOption { id: string; name: string; description?: string; }
export interface ModelOption { id: string; display_name: string; description?: string; default_effort?: string; supported_efforts: string[]; service_tiers: ServiceTierOption[]; is_default: boolean; }
export interface ProviderCapabilities {
  models_stale?: boolean;
  provider: ProviderKind; available: boolean; surface: HarnessSurface; cli_version?: string; unavailable_reason?: string;
  install_hint?: string; supports_streaming: boolean; supports_steer: boolean; supports_interrupt: boolean;
  supports_approvals: boolean; supports_live_settings: boolean; models: ModelOption[]; permission_modes: string[];
  approval_policies: string[]; sandbox_modes: string[]; slash_commands: string[]; slash_command_entries?: SlashCommandInfo[]; observed_at: string;
}
export interface SlashCommandInfo {
  name: string; description: string; source: 'builtin' | 'skill' | 'project' | 'user' | 'synced';
  trigger: '/' | '$'; argument_hint?: string; aliases?: string[]; execution?: 'local' | 'rpc' | 'passthrough' | 'side';
}
export type AttachmentKind = 'image' | 'audio' | 'video' | 'document' | 'file';
/** Reference sent with a turn (`send_turn.attachments`). Backwards-compatible with the image-only shape. */
export interface AttachmentRef { path: string; mime?: string; id?: string; name?: string; size?: number; kind?: AttachmentKind; }
/** Shape of `ChatItem.metadata.attachments[]` — shared contract across backend, macOS, Android and web. */
export interface ChatAttachmentMeta { id?: string; path?: string; name?: string; mime?: string; size?: number; kind?: AttachmentKind; }
export interface SideExchange { question: string; response: string; }
export interface SideQuestionResponse { response: string; synthetic?: boolean; fallback_notice?: string; }
export interface ThreadCommandResponse { ok: boolean; kind: string; thread?: HarnessThreadSummary; text?: string; }
export interface WorkspaceFileEntry { path: string; is_dir: boolean; }
export interface AttachmentUploadResponse { id?: string; path: string; name: string; mime?: string; size: number; kind?: AttachmentKind; }
export interface ApiCreditRouteInfo { turn_id: string; account_id: string; account_label: string; failovers: number; }
/** The session one CLI keeps in a chat that several CLIs take turns on. */
export interface CliSession {
  provider: ProviderKind; native_resume_id?: string; settings: ProviderSettings; model?: string; seen_item_id?: string;
  last_seen_at?: string; last_seen_message_count?: number; detached?: boolean;
}
export interface HarnessThreadSummary {
  thread_id: string; native_resume_id?: string; provider: ProviderKind; title: string; cwd?: string; checkout_root?: string; status: ThreadRunStatus;
  active_turn_id?: string; settings: ProviderSettings; pending_approval_count: number; epoch: string; last_seq: number;
  last_completed_seq?: number; last_completed_turn_id?: string | null; updated_at: string; model?: string; last_error?: string; remote_shared: boolean; api_credit_route?: ApiCreditRouteInfo;
  parent_thread_id?: string | null;
  interrupted_reason?: 'interrupted_by_restart' | 'transport_closed' | string | null;
  native_synced_at?: string;
  native_synced_message_count?: number;
  detached_from_native?: boolean;
  cli_sessions?: CliSession[];
}
export interface DetachHarnessSessionResponse {
  thread: HarnessThreadSummary;
  detached_provider?: ProviderKind;
  detached_session_id?: string;
}
export interface PlanStep { step: string; status: string; }
export interface ChatItem {
  id: string; turn_id?: string; role: ChatRole; kind: ChatItemKind; text: string; title?: string; status?: string;
  tool_name?: string; command?: string; cwd?: string; diff?: string; parent_tool_use_id?: string; plan_steps?: PlanStep[];
  metadata?: JsonValue; timestamp: string;
}
export interface TurnTokenUsage {
  input_tokens: number; cached_input_tokens: number; output_tokens: number; reasoning_tokens: number;
  total_tokens: number; model_context_window?: number; total_cost_usd?: number;
}
export interface LiveRateLimit { status: string; window_label?: string; utilization?: number; resets_at?: string; }
export interface ApprovalOption { id: string; label: string; style: string; }
export interface UserInputOption { label: string; description?: string; }
export interface UserInputQuestion { id: string; header: string; question: string; is_secret: boolean; multi_select?: boolean; options: UserInputOption[]; }
export interface ApprovalRequest {
  approval_id: string; thread_id: string; turn_id?: string; item_id?: string; provider: ProviderKind; kind: ApprovalKind;
  title: string; description?: string; command?: string; cwd?: string; diff?: string; tool_name?: string; tool_input?: JsonValue;
  questions?: UserInputQuestion[]; options: ApprovalOption[]; suppress_always_allow_rule?: boolean; revision: number; created_at: string;
}
export interface ApprovalResolution { decision: string; answers?: Record<string, string[]>; updated_input?: JsonValue; revision?: number; }
export type HarnessEventPayload =
  | { kind: 'thread_updated'; thread: HarnessThreadSummary } | { kind: 'turn_started'; turn_id: string; model?: string }
  | { kind: 'turn_completed'; turn_id: string; status: string; error?: string } | { kind: 'item_upserted'; item: ChatItem }
  | { kind: 'text_delta'; item_id: string; delta: string } | { kind: 'reasoning_delta'; item_id: string; delta: string }
  | { kind: 'command_output_delta'; item_id: string; delta: string } | { kind: 'plan_updated'; explanation?: string; steps: PlanStep[] }
  | { kind: 'diff_updated'; diff: string } | { kind: 'token_usage_updated'; usage: TurnTokenUsage }
  | { kind: 'rate_limit_updated'; rate_limit: LiveRateLimit } | { kind: 'approval_opened'; approval: ApprovalRequest }
  | { kind: 'approval_resolved'; approval_id: string; decision: string } | { kind: 'error'; code: string; message: string };
export interface HarnessEvent {
  v: number; epoch: string; seq: number; thread_id: string; provider: ProviderKind;
  turn_id?: string; item_id?: string; timestamp: string; payload: HarnessEventPayload;
}
export interface ThreadSnapshot {
  thread: HarnessThreadSummary; items: ChatItem[]; pending_approvals: ApprovalRequest[]; latest_diff?: string;
  latest_plan: PlanStep[]; token_usage?: TurnTokenUsage; rate_limit?: LiveRateLimit; account_switched?: boolean; epoch: string; seq: number;
}
export type InterruptedReason = 'interrupted_by_restart' | 'transport_closed' | string;
export interface ThreadRecoveryWorkspace {
  git_branch?: string | null;
  git_revision?: string | null;
  git_status_short?: string[];
  git_diff_stat?: string | null;
  dirty_files?: number;
}
export interface ThreadRecoveryContext {
  thread_id: string;
  provider: ProviderKind;
  reason: InterruptedReason;
  interrupted_at: string;
  last_prompt_preview?: string | null;
  last_turn_id?: string | null;
  native_resume_id?: string | null;
  cwd?: string | null;
  workspace?: ThreadRecoveryWorkspace | null;
  suggested_resume_prompt: string;
  stale_approvals_cleared?: boolean;
  can_resume_native?: boolean;
}
export type ThreadRecoveryReply = ThreadRecoveryContext;
export interface ThreadRecoverReq {
  prompt?: string | null;
  command_id: string;
}
export interface ThreadRecoverReply {
  ok: boolean;
  thread_id: string;
  turn_id?: string | null;
  message?: string | null;
}
export interface CookOrderProjection {
  session_5h_mode?: Session5hMode; rank: number; account_id: string; provider: ProviderKind; label: string; tier_label: string;
  urgency: string; session_remaining?: number; weekly_remaining?: number; headline: string; is_active_local: boolean;
}
export interface RemoteDeviceInfo {
  device_id: string; name: string; created_at: string; last_seen_at?: string; connected?: boolean; allow_write: boolean; allow_approvals: boolean;
}
export interface RemoteStatus {
  pairings?: Record<string, string | null>;
  enabled: boolean; port: number; bind_address: string; listening: boolean; tailscale_ip?: string; tailscale_dns?: string;
  alternate_endpoints?: string[]; desired_enabled?: boolean;
  suggested_endpoint?: string; tunnel_mode?: 'none' | 'cloudflare' | 'tailscale_serve'; tunnel_url?: string;
  cloudflared_installed?: boolean; tailscale_https_enabled?: boolean; devices: RemoteDeviceInfo[]; last_error?: string;
}
export interface LocalIsolationReport {
  claude: { cli_locked: boolean; desktop_configs_locked: boolean; unlocked_config_count: number; bridged_session_count: number; active_remote_pids: number[]; desktop_app_running: boolean; needs_desktop_restart: boolean };
  codex: { active_remote_pids: number[]; app_local_executor_pids: number[]; remote_projects_count: number; cloud_env_registered: boolean };
  antigravity: { active_remote_pids: number[] }; any_cloud_bridge_active: boolean;
}
export interface RemotePairingInvite { invite_id: string; endpoint: string; code: string; pair_uri: string; expires_at: string; }
export interface SubscribeTarget { thread_id: string; epoch?: string; after_seq: number; }
export interface ContinueFrom { provider: ProviderKind; session_id: string; }
export interface GitWorktreeInfo { path: string; worktree_root?: string | null; branch?: string | null; is_nocap_managed: boolean; }
export interface ManagedWorktreeInfo { path: string; branch: string; dirty_files: number; orphan: boolean; thread_id?: string | null; }
export interface WorktreeMergeOutcome { merged_branch: string; base_branch: string; message: string; }
export interface GitStatusInfo {
  is_git_repo: boolean; repo_root?: string | null; branch?: string | null; is_worktree: boolean;
  dirty_files: number; dirty_files_known?: boolean; has_commits?: boolean; worktrees: GitWorktreeInfo[];
}
export interface DiscoveredWorkspace {
  cwd: string;
  display_path: string;
  name: string;
  is_git_repo: boolean;
  branch?: string | null;
  sources: string[];
}
export interface WorkspaceCwdCheck {
  valid_for_bot: boolean;
  canonical_cwd?: string | null;
  display_path?: string | null;
  error_code?: 'empty' | 'not_absolute' | 'not_found' | 'not_directory' | 'tcc_top_level' | 'forbidden' | string | null;
  is_git_repo: boolean;
  has_commits?: boolean | null;
  branch?: string | null;
}
export interface PickFolderResponse {
  picked: string | null;
  cancelled: boolean;
}
export interface CreateHarnessThreadRequest {
  provider: ProviderKind; cwd?: string; resume_id?: string; continue_from?: ContinueFrom;
  create_worktree?: boolean; settings?: ProviderSettings; initial_prompt?: string; wait_for_prompt?: boolean; fork?: boolean;
}
export type WsClientMsg =
  | { op: 'subscribe'; targets: SubscribeTarget[] } | { op: 'unsubscribe'; thread_ids: string[] }
  | { op: 'watch_session'; provider: ProviderKind; session_id: string; supports_delta?: boolean } | { op: 'unwatch_session'; provider: ProviderKind; session_id: string }
  | ({ op: 'create_thread'; command_id: string } & CreateHarnessThreadRequest) | { op: 'close_thread'; command_id: string; thread_id: string }
  | { op: 'send_turn'; command_id: string; thread_id: string; prompt: string; settings?: ProviderSettings; attachments?: AttachmentRef[] }
  | { op: 'steer_turn'; command_id: string; thread_id: string; expected_turn_id: string; prompt: string; attachments?: AttachmentRef[] }
  | { op: 'interrupt_turn'; command_id: string; thread_id: string; turn_id?: string }
  | { op: 'resolve_approval'; command_id: string; approval_id: string; resolution: ApprovalResolution }
  | { op: 'update_settings'; command_id: string; thread_id: string; settings: ProviderSettings } | { op: 'ping'; ts: number };
export interface MobileAlert {
  stream_id: string; seq: number; id: string; created_at_ms: number; category: 'session_done' | 'approval_needed' | 'quota_reset';
  provider?: ProviderKind; title: string; body: string;
  target: { kind: 'thread'; thread_id: string; thread_epoch?: string; approval_id?: string } | { kind: 'inbox' } | { kind: 'quotas' };
}
export type WsServerMsg =
  | { op: 'hello'; v: number; epoch: string; capabilities: ProviderCapabilities[]; cook_order: CookOrderProjection[]; threads: HarnessThreadSummary[] }
  | { op: 'snapshot'; snapshot: ThreadSnapshot } | { op: 'session_snapshot'; transcript: RemoteSessionTranscript } | { op: 'session_delta'; delta: RemoteSessionDelta } | { op: 'event'; event: HarnessEvent }
  | { op: 'history_expired'; thread_id: string; epoch: string; earliest_seq: number }
  | { op: 'command_ack'; command_id: string; ok: boolean; error?: string; thread_id?: string; turn_id?: string }
  | { op: 'cook_order_updated'; cook_order: CookOrderProjection[] } | { op: 'threads_changed' } | { op: 'mobile_alert'; alert: MobileAlert }
  | { op: 'pong'; ts: number } | { op: 'error'; code: string; message: string; thread_id?: string };

export type RecapRange = 'year' | '30d' | '90d' | '365d' | 'all';

export interface RecapPayload {
  v: number;
  scope: string;
  year?: number;
  range: string;
  from: string;
  to: string;
  days: number;
  sessions: number;
  messages: number;
  tokens: number;
  out_tokens: number;
  tools: number;
  longest: number;
  avg_len: number;
  hours: number[];
  weekdays: number[];
  streak: number;
  /** [provider_id, tokens, sessions, messages, tools, anger] */
  providers: [string, number, number, number, number, number][];
  /** [label, claude_tokens, codex_tokens, antigravity_tokens] */
  timeline?: [string, number, number, number][];
  /** [clean_model_name, tokens] */
  models: [string, number][];
  sub_usd?: number;
  api_usd?: number;
  accounts?: number;
  tasks: [string, number][];
  anger: number;
  angry_msgs: number;
  anger_words: [string, number][];
  anger_day?: string;
  most_scolded?: string;
  thanks: number;
  say?: string;
  words: [string, number][];
  shortest?: string;
  quote?: string;
}

export interface RecapFilesScanned {
  claude: number;
  codex: number;
  codex_archived: number;
  antigravity: number;
  antigravity_cli: number;
  total: number;
}

export interface RecapMeta {
  files_scanned: RecapFilesScanned;
  scan_ms: number;
  default_share_base_url: string;
  encoded: string;
  share_url: string;
  local_viewer_url: string;
  generated_at: string;
}

export interface RecapResponse {
  payload: RecapPayload;
  meta: RecapMeta;
}

export interface VaultTurn {
  role: 'user' | 'assistant' | string;
  ts: string;
  text: string;
  model?: string | null;
  tools?: string[];
}

export interface VaultSessionRecord {
  v: number;
  session_key: string;
  provider: string;
  month: string;
  started_at: string;
  ended_at: string;
  project?: string | null;
  models: string[];
  user_turns: number;
  assistant_turns: number;
  tool_calls: number;
  turns: VaultTurn[];
}

export interface VaultSessionMeta {
  session_key: string;
  provider: string;
  month: string;
  started_at: string;
  ended_at: string;
  project?: string | null;
  models: string[];
  user_turns: number;
  assistant_turns: number;
  tool_calls: number;
  raw_bytes: number;
  clean_bytes: number;
  first_prompt: string;
  source_deleted: boolean;
  source_paths: string[];
}

export interface VaultProviderStats {
  provider: string;
  sessions: number;
  user_turns: number;
  assistant_turns: number;
  raw_bytes: number;
  clean_bytes: number;
  preserved_after_deletion: number;
}

export interface VaultMonthShardInfo {
  month: string;
  sessions: number;
  user_turns: number;
  assistant_turns: number;
  compressed_bytes: number;
  clean_bytes: number;
}

export interface VaultStatusResponse {
  vault_dir: string;
  auto_sync: boolean;
  sync_interval_mins: number;
  redact_secrets: boolean;
  last_sync_at: string | null;
  last_sync_ms: number;
  total_sessions: number;
  total_user_turns: number;
  total_assistant_turns: number;
  total_turns: number;
  total_tool_calls: number;
  preserved_after_deletion: number;
  total_redactions: number;
  raw_source_bytes: number;
  clean_uncompressed_bytes: number;
  compressed_disk_bytes: number;
  compression_ratio: number;
  since: string | null;
  until: string | null;
  providers: VaultProviderStats[];
  months: VaultMonthShardInfo[];
  recent_sessions: VaultSessionMeta[];
}

export interface VaultSyncResult {
  scanned_files: number;
  parsed_files: number;
  skipped_unchanged: number;
  new_sessions: number;
  updated_sessions: number;
  months_written: number;
  redactions_applied: number;
  sync_ms: number;
  status: VaultStatusResponse;
}

export interface VaultSearchHit {
  session_key: string;
  provider: string;
  month: string;
  started_at: string;
  ended_at: string;
  project?: string | null;
  models: string[];
  source_deleted: boolean;
  role: string;
  turn_ts: string;
  snippet: string;
  user_turns: number;
  assistant_turns: number;
}

export interface VaultSearchResponse {
  query: string;
  total_hits: number;
  searched_months: number;
  search_ms: number;
  hits: VaultSearchHit[];
}

export interface VaultExportResult {
  format: string;
  file_path: string;
  sessions_exported: number;
  turns_exported: number;
  file_bytes: number;
  export_ms: number;
}

export interface SwarmGoalView { title: string; line: string }
export interface SwarmThreadGroupView { id: string; title: string; goal: string; tasks: string[] }
export interface SwarmPlanView { goal?: SwarmGoalView | null; tasks: Record<string, string>; threads: SwarmThreadGroupView[] }
export interface SwarmMemberView {
  name: string;
  conversation_id?: string | null;
  role: string;
  model?: string | null;
  workspace_mode?: string | null;
  state: 'working' | 'waiting' | 'stopped' | 'killed' | string;
  killed: boolean;
  last_read_seq: number;
  wait_since?: number | null;
  last_post_seq?: number | null;
  last_post_time?: string | null;
  task?: string | null;
}
export interface SwarmBoardPostView {
  seq: number;
  agent: string;
  text: string;
  time?: string | null;
  kind?: string | null;
  mentions: string[];
}
export interface SwarmScreenshotView {
  seq: number;
  agent: string;
  time?: string | null;
  caption: string;
  url: string;
}
export interface SwarmSnapshot {
  available: boolean;
  swarm_id?: string | null;
  title?: string | null;
  backend?: string | null;
  created_at?: string | null;
  head: number;
  plan?: SwarmPlanView | null;
  members: SwarmMemberView[];
  board: SwarmBoardPostView[];
  screenshots: SwarmScreenshotView[];
}
