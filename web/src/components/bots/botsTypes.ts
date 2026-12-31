import type { Lang } from '../../i18n';
import type { ProviderKind } from '../../types';

export type BotPermissionMode = 'read_only' | 'worktree_write';

export type BotScheduleKind =
  | { kind: 'cron'; expr: string }
  | { kind: 'interval'; every_mins: number }
  | { kind: 'manual_only' };

export interface ActiveHours {
  start_hour: number;
  end_hour: number;
}

export interface BotSchedule {
  schedule: BotScheduleKind;
  active_hours?: ActiveHours | null;
  timezone: string;
  catch_up_missed: boolean;
}

export type QuotaTriggerMode =
  | { kind: 'schedule_only' }
  | { kind: 'idle_5h' }
  | { kind: 'expiring_banked_reset'; within_hours: number }
  | { kind: 'expiring_api_credit'; within_days: number; min_remaining_usd: number };

export interface QuotaGatePolicy {
  max_quota_age_secs: number;
  min_surplus_pct: number;
  safety_margin_pct: number;
  require_5h_headroom_pct: number;
  trigger: QuotaTriggerMode;
  max_runs_per_day: number;
  max_daily_spend_usd?: number | null;
  allow_manual_accounts: boolean;
}

export type BotStatus = 'idle' | 'running' | 'paused' | 'blocked_by_gate' | 'needs_you' | 'error';
export type BotRunOutcome = 'success' | 'needs_you' | 'skipped_by_gate' | 'failed' | 'timed_out' | 'cancelled';
export type BotRunTrigger = 'scheduled' | 'catch_up' | 'manual' | 'dry_run';
export type NeedsYouStatus = 'pending' | 'resolved' | 'dismissed' | 'expired';

export type GateDenyReason =
  | 'quota_depleted_or_banked_trap'
  | 'below_protected_capacity'
  | 'stale_quota'
  | 'unknown_quota'
  | 'session_5h_headroom_low'
  | 'trigger_condition_unmet'
  | 'outside_active_hours'
  | 'daily_run_cap_reached'
  | 'daily_spend_cap_reached'
  | 'already_running'
  | 'in_backoff'
  | 'bot_disabled'
  | 'no_matching_accounts';

export interface BotSpec {
  id: string;
  name: string;
  description?: string | null;
  template_id?: string | null;
  enabled: boolean;
  provider?: ProviderKind | null;
  account_id?: string | null;
  model?: string | null;
  cwd: string;
  prompt: string;
  permission_mode: BotPermissionMode;
  schedule: BotSchedule;
  gate: QuotaGatePolicy;
  timeout_secs: number;
  max_output_bytes: number;
  notify_on_success: boolean;
  notify_on_needs_you: boolean;
  created_at: string;
  updated_at: string;
}

export interface BotView {
  spec: BotSpec;
  status: BotStatus;
  next_run_at: string | null;
  last_run_at: string | null;
  last_outcome: BotRunOutcome | null;
  last_error?: string | null;
  runs_today: number;
  spend_today_usd: number;
  consecutive_failures: number;
  backoff_until: string | null;
  pending_needs_you_count: number;
  last_gate_denial?: GateDenyReason | null;
  /** Set while the bot is queued until a quota reset. Older payloads nest it under `runtime`. */
  deferred_until?: string | null;
  deferred_reason?: string | null;
  runtime?: { deferred_until?: string | null; deferred_reason?: string | null } | null;
}

/** When a bot is waiting for a quota reset, the time it is queued for. A bot that is already running is not queued. */
export function botDeferredUntil(bot: Pick<BotView, 'status' | 'deferred_until' | 'runtime'>): string | null {
  return bot.status === 'running' ? null : bot.deferred_until ?? bot.runtime?.deferred_until ?? null;
}

export interface BotsListResponse {
  bots: BotView[];
  active_run_count: number;
  pending_needs_you_count: number;
}

export interface GateCandidateEval {
  account_id: string;
  label: string;
  provider: ProviderKind;
  remaining_pct: number | null;
  protected_pct: number;
  safety_margin_pct: number;
  surplus_pct: number | null;
  session_5h_remaining_pct: number | null;
  quota_age_secs: number | null;
  admitted: boolean;
  deny_reason?: GateDenyReason | null;
  detail: string;
}

export interface GateDecision {
  admitted: boolean;
  deny_reason?: GateDenyReason | null;
  selected_account_id?: string | null;
  selected_account_label?: string | null;
  selected_provider?: ProviderKind | null;
  next_scheduled_runs?: string[];
  candidates: GateCandidateEval[];
  evaluated_at: string;
}

export interface DryRunResponse extends GateDecision {
  next_scheduled_runs: string[];
}

export interface BotRunRecord {
  id: string;
  bot_id: string;
  bot_name: string;
  trigger: BotRunTrigger;
  outcome: BotRunOutcome;
  provider?: ProviderKind | null;
  account_id?: string | null;
  account_label?: string | null;
  model?: string | null;
  started_at: string;
  finished_at?: string | null;
  duration_ms?: number | null;
  exit_code?: number | null;
  summary: string;
  output_redacted: string;
  diff_redacted?: string | null;
  worktree_path?: string | null;
  worktree_branch?: string | null;
  redactions_applied: number;
  est_cost_usd?: number | null;
  needs_you_id?: string | null;
  gate_decision?: GateDecision | null;
}

export interface BotRunsResponse {
  bot_id?: string;
  runs: BotRunRecord[];
  total?: number;
}

export interface NeedsYouAction {
  id: string;
  label_en: string;
  label_ko: string;
  style: 'primary' | 'secondary' | 'danger';
}

export interface NeedsYouItem {
  id: string;
  bot_id: string;
  bot_name: string;
  run_id: string;
  provider: ProviderKind;
  status: NeedsYouStatus;
  title: string;
  summary: string;
  diff_preview?: string | null;
  worktree_branch?: string | null;
  worktree_path?: string | null;
  suggested_actions: NeedsYouAction[];
  created_at: string;
  expires_at?: string | null;
  resolved_at?: string | null;
  resolved_action?: string | null;
  note?: string | null;
}

export interface NeedsYouListResponse {
  items: NeedsYouItem[];
  pending_count: number;
}

export interface RespondNeedsYouRequest {
  action_id: string;
  note?: string | null;
}

export interface RespondNeedsYouResponse {
  ok: boolean;
  item: NeedsYouItem;
  message?: string | null;
}

export interface BotTemplate {
  id: string;
  name_en: string;
  name_ko: string;
  summary_en: string;
  summary_ko: string;
  default_permission: BotPermissionMode;
  default_schedule: BotSchedule;
  default_gate: QuotaGatePolicy;
  default_timeout_secs?: number;
  prompt_en: string;
  prompt_ko: string;
}

export interface CreateBotRequest {
  name: string;
  description?: string | null;
  template_id?: string | null;
  enabled?: boolean;
  provider?: ProviderKind | null;
  account_id?: string | null;
  model?: string | null;
  cwd: string;
  prompt: string;
  permission_mode?: BotPermissionMode;
  schedule?: BotSchedule;
  gate?: QuotaGatePolicy;
  timeout_secs?: number;
  max_output_bytes?: number;
  notify_on_success?: boolean;
  notify_on_needs_you?: boolean;
}

export type UpdateBotRequest = Partial<CreateBotRequest>;

export interface RunNowRequest {
  bypass_schedule?: boolean;
  bypass_gate?: boolean;
}

export interface RunBotResponse {
  ok: boolean;
  status?: 'started' | 'denied' | 'already_running' | 'concurrency_limited';
  run_id?: string | null;
  active_run_id?: string | null;
  record?: BotRunRecord | null;
  gate?: GateDecision | null;
  message?: string | null;
}

export interface BotsNavigation {
  tab: 'bots' | 'needs_you';
  targetId?: string | null;
  seq: number;
}

export function defaultBotSchedule(): BotSchedule {
  return {
    schedule: { kind: 'interval', every_mins: 180 },
    active_hours: { start_hour: 9, end_hour: 22 },
    timezone: 'local',
    catch_up_missed: true,
  };
}

export function defaultQuotaGatePolicy(): QuotaGatePolicy {
  return {
    max_quota_age_secs: 900,
    min_surplus_pct: 15,
    safety_margin_pct: 10,
    require_5h_headroom_pct: 10,
    trigger: { kind: 'schedule_only' },
    max_runs_per_day: 6,
    max_daily_spend_usd: null,
    allow_manual_accounts: false,
  };
}

/** Even the last path component may identify a project or a run. */
export function maskBotPath(path: string | null | undefined, privacy: boolean, presentationMode = false): string {
  if (!path) return '—';
  if (presentationMode) return '~/workspace/project';
  return privacy ? 'workspace' : path;
}

export function maskBotName(name: string, index: number, presentationMode: boolean): string {
  if (!presentationMode) return name;
  return `BOT ${String(index + 1).padStart(2, '0')}`;
}

const clockOptions = [
  ['*', '매일', 'Daily'], ['1-5', '평일', 'Weekdays'], ['0,6', '주말', 'Weekends'],
  ['1', '월요일', 'Monday'], ['2', '화요일', 'Tuesday'], ['3', '수요일', 'Wednesday'],
  ['4', '목요일', 'Thursday'], ['5', '금요일', 'Friday'], ['6', '토요일', 'Saturday'], ['0', '일요일', 'Sunday'],
];

export function simpleBotClock(expr: string) {
  const m = /^(\d{1,2})\s+(\d{1,2})\s+\*\s+\*\s+(\S+)$/.exec(expr.trim());
  if (!m || +m[1] > 59 || +m[2] > 23) return null;
  const day = m[3], option = clockOptions.find(o => o[0] === day);
  if (!option) return null;
  return { day, minute: +m[1], hour: +m[2], time: m[2].padStart(2, '0') + ':' + m[1].padStart(2, '0'), option, options: clockOptions };
}

export function botIntervalSlots(minutes: number, hours: BotSchedule['active_hours']) {
  const span = hours ? (hours.end_hour - hours.start_hour + 24) % 24 : 24;
  return minutes >= 5 ? Math.ceil((span || 24) * 60 / minutes) : 0;
}

export function formatScheduleSummary(schedule: BotSchedule, lang: Lang): string {
  const ko = lang === 'ko';
  const s = schedule.schedule;
  let core: string;
  if (s.kind === 'cron') {
    const clock = simpleBotClock(s.expr);
    core = clock ? `${clock.option[ko ? 1 : 2]} ${clock.time}` : `CRON ${s.expr}`;
  } else if (s.kind === 'interval') {
    const mins = s.every_mins;
    core = mins % 60 === 0 && mins >= 60
      ? (ko ? `${mins / 60}시간마다` : `Every ${mins / 60}h`)
      : (ko ? `${mins}분마다` : `Every ${mins}m`);
  } else {
    core = ko ? '수동 전용' : 'Manual only';
  }
  if (schedule.active_hours) {
    const st = String(schedule.active_hours.start_hour).padStart(2, '0');
    const en = String(schedule.active_hours.end_hour).padStart(2, '0');
    return `${core} · ${st}:00–${en}:00`;
  }
  return core;
}

export function formatDurationMs(ms?: number | null): string {
  if (ms == null || !Number.isFinite(ms) || ms < 0) return '—';
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const secs = ms / 1000;
  if (secs < 60) return `${secs.toFixed(1)}s`;
  const m = Math.floor(secs / 60);
  const s = Math.round(secs % 60);
  return `${m}m ${s}s`;
}

export function formatAgeSecs(secs: number | null | undefined, lang: Lang): string {
  if (secs == null || !Number.isFinite(secs) || secs < 0) return '—';
  if (secs < 60) return `${Math.round(secs)}s`;
  const mins = Math.floor(secs / 60);
  if (mins < 60) return `${mins}m`;
  const hrs = Math.floor(mins / 60);
  return lang === 'ko' ? `${hrs}시간` : `${hrs}h`;
}

/** Built-in fallback definitions for the 5 canonical templates so TemplatePickerModal renders with zero latency. */
export const FALLBACK_BOT_TEMPLATES: readonly BotTemplate[] = [
  {
    id: 'test_build_health',
    name_en: 'Test & Build Health Watch',
    name_ko: '테스트 · 빌드 상태 점검',
    summary_en: 'Runs fast non-mutating typechecks/tests on surplus quota and flags regressions.',
    summary_ko: '잉여 쿼터로 빠른 타입체크·테스트를 실행하고 회귀 실패만 요약합니다.',
    default_permission: 'read_only',
    default_schedule: { schedule: { kind: 'interval', every_mins: 180 }, active_hours: { start_hour: 9, end_hour: 22 }, timezone: 'local', catch_up_missed: true },
    default_gate: defaultQuotaGatePolicy(),
    default_timeout_secs: 900,
    prompt_en: 'Inspect test and build health in this repository without modifying any files. Run fast read-only checks (such as cargo check / tsc --noEmit / unit tests) and report a concise summary of any failures or warnings with exact file:line locations.',
    prompt_ko: '파일을 전혀 수정하지 말고 현재 저장소의 빌드 및 테스트 상태를 점검하세요. 빠른 읽기 전용 검증(cargo check, tsc --noEmit, 단위 테스트 등)을 실행하고 실패나 경고가 있으면 정확한 file:line 위치와 함께 간결하게 요약하세요.',
  },
  {
    id: 'git_diff_pr_summary',
    name_en: 'Git Diff & Risk Digest',
    name_ko: 'Git 변경 사항 · 리스크 요약',
    summary_en: 'Reviews uncommitted or recent branch changes for subtle bugs, edge cases, and missing tests.',
    summary_ko: '최근 브랜치 변경분과 미커밋 Diff에서 잠재 버그·엣지 케이스·누락 테스트를 검토합니다.',
    default_permission: 'read_only',
    default_schedule: { schedule: { kind: 'cron', expr: '0 18 * * 1-5' }, active_hours: { start_hour: 9, end_hour: 21 }, timezone: 'local', catch_up_missed: true },
    default_gate: defaultQuotaGatePolicy(),
    default_timeout_secs: 600,
    prompt_en: 'Review the recent git commits and working tree diff in read-only mode. Summarize high-risk behavioral changes, potential regressions, security/privacy concerns, and missing test coverage with exact file:line references.',
    prompt_ko: '읽기 전용 모드로 최근 Git 커밋과 작업 트리 Diff를 리뷰하세요. 동작 변화 위험도가 높은 부분, 잠재 회귀 버그, 보안·프라이버시 이슈, 누락된 테스트를 정확한 file:line 근거와 함께 요약하세요.',
  },
  {
    id: 'docs_drift_check',
    name_en: 'Docs & Contract Drift Check',
    name_ko: '문서 · 코드 괴리 감지',
    summary_en: 'Compares README/AGENTS/API docs against actual source exports and CLI flags.',
    summary_ko: 'README·AGENTS·API 문서와 실제 코드 시그니처·CLI 플래그 간의 불일치를 탐지합니다.',
    default_permission: 'read_only',
    default_schedule: { schedule: { kind: 'cron', expr: '0 10 * * 1,4' }, active_hours: { start_hour: 9, end_hour: 20 }, timezone: 'local', catch_up_missed: true },
    default_gate: defaultQuotaGatePolicy(),
    default_timeout_secs: 600,
    prompt_en: 'Compare documentation files (README.md, AGENTS.md, DESIGN.md, docs/) against the actual codebase routes, CLI flags, and public types in read-only mode. List concrete documentation drift items with file:line citations.',
    prompt_ko: '읽기 전용 모드로 문서(README.md, AGENTS.md, DESIGN.md 등)와 실제 코드의 라우트·CLI 플래그·타입 정의를 대조하세요. 실제 동작과 어긋난 문서 항목을 정확한 file:line과 함께 나열하세요.',
  },
  {
    id: 'dependency_security_audit',
    name_en: 'Dependency & Secret Hygiene Audit',
    name_ko: '의존성 · 보안 위생 감사',
    summary_en: 'Scans lockfiles, unsafe patterns, and accidental credential exposure strictly in read-only mode.',
    summary_ko: '잠금 파일 취약점, 위험한 권한 패턴, 하드코딩된 비밀정보 노출 여부를 읽기 전용으로 감사합니다.',
    default_permission: 'read_only',
    default_schedule: { schedule: { kind: 'cron', expr: '30 9 * * 1' }, active_hours: { start_hour: 9, end_hour: 20 }, timezone: 'local', catch_up_missed: true },
    default_gate: { ...defaultQuotaGatePolicy(), min_surplus_pct: 20 },
    default_timeout_secs: 900,
    prompt_en: 'Perform a read-only security and dependency hygiene audit of this repository. Check dependency manifests/lockfiles, file permission handling, command execution boundaries, and potential secret leaks. Report actionable findings ordered by severity.',
    prompt_ko: '저장소의 의존성 및 보안 위생 상태를 읽기 전용으로 감사하세요. 매니페스트/잠금 파일, 파일 권한 처리, 명령 실행 경계, 비밀정보 노출 위험을 점검하고 심각도 순으로 조치 항목을 보고하세요.',
  },
  {
    id: 'custom_readonly_watch',
    name_en: 'Custom Surplus Watch',
    name_ko: '커스텀 잉여 쿼터 워치',
    summary_en: 'Blank read-only hardware preset ready for your own recurring inspection or worktree task.',
    summary_ko: '원하는 점검 명령이나 워크트리 작업을 자유롭게 작성할 수 있는 기본 프리셋입니다.',
    default_permission: 'read_only',
    default_schedule: { schedule: { kind: 'manual_only' }, active_hours: null, timezone: 'local', catch_up_missed: false },
    default_gate: defaultQuotaGatePolicy(),
    default_timeout_secs: 600,
    prompt_en: 'Inspect the repository in read-only mode and provide a concise actionable report.',
    prompt_ko: '읽기 전용 모드로 저장소를 점검하고 핵심 조치 사항을 간결하게 요약하세요.',
  },
];
