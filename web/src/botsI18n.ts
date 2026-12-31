import type { Lang } from './i18n';
import type {
  BotPermissionMode,
  BotRunOutcome,
  BotRunTrigger,
  BotStatus,
  BotView,
  GateDecision,
  GateDenyReason,
  NeedsYouStatus,
} from './components/bots/botsTypes';

/** Curried bilingual picker for Bots UI: `const t = botsTr(lang); t('한국어', 'English')`. */
const TR_KO = <T,>(ko: T, _en: T): T => ko;
const TR_EN = <T,>(_ko: T, en: T): T => en;
export const botsTr = (lang: Lang) => (lang === 'ko' ? TR_KO : TR_EN);

const PAIRS = {
  deckTag: ['FIELD INSTRUMENT // QUOTA-GATED BOTS', 'FIELD INSTRUMENT // QUOTA-GATED BOTS'],
  deckTitle: ['봇 관리', 'Manage bots'],
  deckSubtitle: [
    '보호 용량과 안전 마진을 통과한 잉여 쿼터로만 격리 실행되며, 변경 사항은 Needs You 승인 전까지 본 브랜치를 건드리지 않습니다.',
    'Runs strictly on surplus quota above Protected Capacity & safety margins in isolated CLI processes without polluting active sessions.',
  ],
  zeroInjectionBadge: ['ZERO-INJECTION CLI', 'ZERO-INJECTION CLI'],
  zeroInjectionHint: [
    '숨겨진 시스템 프롬프트나 스킬 주입 없이 로컬 CLI 설정 그대로 새 격리 프로세스로만 실행됩니다.',
    'Invokes native CLI directly with zero hidden system-prompt or skill injection and zero session pollution.',
  ],
  demoReadOnlyBanner: [
    '데모 모드에서는 읽기 전용입니다. 드라이런 시뮬레이션과 실행 기록 열람만 허용됩니다.',
    'Read-only in Demo mode. Dry-run simulation and run history inspection remain available.',
  ],

  tabBots: ['내 봇', 'My bots'],
  tabNeedsYou: ['승인 대기함', 'Needs You'],

  metricArmed: ['활성', 'Enabled'],
  metricRunning: ['실행 중', 'RUNNING'],
  metricGated: ['실행 보류', 'On hold'],
  metricNeedsYou: ['결정 대기', 'NEEDS YOU'],

  btnFromTemplate: ['템플릿', 'Templates'],
  btnRefresh: ['새로고침', 'Refresh'],
  btnDryRun: ['드라이런', 'Dry-Run'],
  btnRunNow: ['즉시 실행', 'Run'],
  btnRuns: ['실행 기록', 'Runs'],
  btnEdit: ['설정', 'Settings'],
  btnPause: ['일시정지', 'Pause'],
  btnEnable: ['활성화', 'Enable'],
  btnDelete: ['삭제', 'Delete'],
  btnCancel: ['취소', 'Cancel'],
  btnSaveCreate: ['봇 생성', 'Create Bot'],
  btnSaveUpdate: ['변경 저장', 'Save Changes'],
  btnSimulate: ['게이트 시뮬레이션', 'Simulate Gate'],
  btnClose: ['닫기', 'Close'],
  btnCopy: ['복사', 'Copy'],
  btnCopied: ['복사됨', 'Copied'],

  filterAll: ['전체', 'All'],
  filterAuto: ['자동 라우팅', 'Auto-Gate'],
  filterPending: ['대기 중', 'Pending'],
  filterHistory: ['전체 기록', 'All History'],

  emptyFleetTitle: ['등록된 봇이 없습니다', 'No bots yet'],
  emptyFleetBody: [
    '대화 중에 “이 작업을 nocap 봇에 추가해줘”라고 요청해 보세요. 등록한 봇의 실행 시간과 프롬프트를 여기서 관리할 수 있습니다.',
    'Ask your agent to add a task to nocap Bots. Manage schedules and prompts here.',
  ],
  emptyNeedsYouTitle: ['대기 중인 결정 항목이 없습니다', 'No items waiting on you'],
  emptyNeedsYouBody: [
    '워크트리 변경 병합이나 검토가 필요한 봇 실행 결과가 발생하면 이곳에 표시됩니다.',
    'Worktree diffs and actionable bot findings requiring your decision will appear here.',
  ],
  emptyRunsTitle: ['아직 실행 기록이 없습니다', 'No run records yet'],
  emptyRunsBody: [
    '스케줄 실행 또는 수동 즉시 실행 후 비밀정보가 마스킹된 출력과 Diff가 이곳에 기록됩니다.',
    'Redacted stdout/stderr and unified git diffs will be recorded here once this bot runs.',
  ],

  permReadOnly: ['읽기 전용', 'READ-ONLY'],
  permWorktree: ['격리 워크트리', 'WORKTREE'],
  permReadOnlyDesc: [
    '기본값 · 저장소를 수정하지 않는 읽기 전용 샌드박스/플랜 모드로만 실행합니다.',
    'Default · Executes strictly in non-mutating read-only / plan mode.',
  ],
  permWorktreeWarnTitle: ['격리 Git 워크트리 쓰기 모드 주의', 'Isolated Git Worktree Write Mode'],
  permWorktreeWarnBody: [
    '별도 임시 Git 워크트리에서만 파일 수정을 허용합니다. 변경이 없으면 자동으로 정리하고, 변경이 있으면 본 브랜치에 자동 병합하지 않고 Needs You 승인 카드를 생성합니다. 24시간 안에 병합하지 않으면 변경 사항이 삭제됩니다.',
    'Edits happen strictly inside a disposable git worktree. Clean runs auto-prune. Runs with changes or commits create a Needs You review card and never auto-merge into your working tree. Changes that are not merged within 24 hours are deleted.',
  ],
  permWorktreeConfirmLabel: [
    '격리 Git 워크트리에서 에이전트가 자율적으로 파일을 수정·실행할 수 있음을 이해했으며 승인합니다.',
    'I understand and confirm autonomous file edits inside an isolated git worktree.',
  ],
  permWorktreeConfirmRequired: [
    '격리 워크트리 쓰기 모드를 사용하려면 주의 사항 확인 체크박스에 동의해 주세요.',
    'Please confirm the isolated worktree write mode acknowledgment before saving.',
  ],

  labelNextRun: ['다음 실행', 'NEXT RUN'],
  labelLastRun: ['최근 실행', 'LAST RUN'],
  labelRunsToday: ['오늘 실행', 'RUNS TODAY'],
  labelSpendToday: ['오늘 크레딧', 'CREDIT TODAY'],
  labelApiEquivToday: ['API 환산 (구독)', 'API EQUIV.'],
  labelManualOnly: ['수동 전용', 'Manual only'],
  labelNeverRun: ['기록 없음', 'Never'],
  labelBackoffUntil: ['백오프 대기', 'Backoff until'],
  labelAutoProvider: ['쿼터에 따라 자동 선택', 'Auto by quota'],

  simTitle: ['실시간 쿼터 게이트 시뮬레이터', 'Live Quota Gate Simulator'],
  simSubtitle: [
    '현재 계정 쿼터·보호 용량·5h 여유분을 기준으로 통과 여부와 선택 계정을 즉시 검증합니다.',
    'Evaluates live account telemetry against Protected Capacity, safety margin, and 5h headroom.',
  ],
  simAdmitted: ['게이트 통과 (실행 가능)', 'GATE ADMITTED'],
  simDenied: ['게이트 차단 (보류)', 'BLOCKED BY GATE'],
  simSelectedAccount: ['선택 계정', 'Selected Account'],
  simNextSchedules: ['예정 스케줄', 'Upcoming Runs'],
  simCandidates: ['후보 계정 평가', 'Candidate Account Evaluations'],
  simNoCandidates: ['조건과 일치하는 후보 계정이 없습니다.', 'No matching candidate accounts found.'],
  simColRem: ['잔여', 'REM'],
  simColFloor: ['보호+마진', 'FLOOR'],
  simColSurplus: ['잉여', 'SURPLUS'],
  simCol5h: ['5H 창', '5H'],
  simColAge: ['동기화', 'AGE'],
  simCandidatePass: ['통과', 'PASS'],
  simCandidateDeny: ['차단', 'DENY'],

  editorNewTitle: ['새 쿼터 게이트 봇 구성', 'Configure Quota-Gated Bot'],
  editorEditTitle: ['봇 설정', 'Bot settings'],
  fieldName: ['봇 이름', 'Bot Name'],
  fieldDescription: ['설명 (선택)', 'Description (optional)'],
  fieldCwd: ['프로젝트 폴더 (작업 디렉터리)', 'Project Folder (Workspace)'],
  fieldCwdHint: [
    '봇(CLI)이 코드를 읽거나 격리 Git 워크트리를 만들 로컬 프로젝트 폴더입니다. [폴더 선택…] 또는 아래 감지된 프로젝트를 클릭해 바로 지정하세요.',
    'Local project folder where the isolated CLI reads code or branches a Git worktree. Click Browse… or pick a detected project below.',
  ],
  btnPickFolder: ['폴더 선택…', 'Browse…'],
  btnPickingFolder: ['열리는 중…', 'Opening…'],
  recentProjectsLabel: ['감지된 로컬 프로젝트', 'Detected Projects'],
  moreProjectsPlaceholder: ['다른 프로젝트 선택…', 'More projects…'],
  fieldProvider: ['대상 서비스 라우팅', 'Provider Routing'],
  fieldAccount: ['계정 고정 (선택)', 'Pin Account (optional)'],
  fieldAccountAny: ['게이트 최적 잉여 계정 자동 선택', 'Auto-select highest surplus account'],
  fieldModel: ['모델 오버라이드 (선택)', 'Model Override (optional)'],
  fieldPermission: ['권한 · 격리 수준', 'Permission & Isolation'],
  fieldPrompt: ['실행 프롬프트', 'Prompt'],

  schedSection: ['스케줄 & 활성 시간대', 'Schedule & Active Hours'],
  schedCron: ['요일과 시각', 'Day and time'],
  schedInterval: ['반복 간격', 'Interval'],
  schedManual: ['수동 전용', 'Manual Only'],
  fieldCronExpr: ['크론 표현식 (분 시 일 월 요일)', 'Cron Expression (min hour dom mon dow)'],
  fieldIntervalMins: ['실행 간격 (분)', 'Interval (minutes)'],
  fieldTimezone: ['타임존', 'Timezone'],
  fieldActiveHours: ['활성 시간대 제한', 'Restrict Active Hours'],
  fieldStartHour: ['시작 시각', 'Start Hour'],
  fieldEndHour: ['종료 시각', 'End Hour'],
  fieldCatchUp: ['맥 슬립 복귀 시 누락 실행 최대 1회 보충', '1-shot catch-up after Mac sleep/restart'],

  gateSection: ['쿼터 게이트 정책 (Cook-Order 함정 방어)', 'Quota Gate Policy (Cook-Order Trap Safe)'],
  fieldMinSurplus: ['최소 잉여 쿼터 (%)', 'Min Surplus Above Floor (%)'],
  fieldSafetyMargin: ['안전 마진 (%)', 'Safety Margin (%)'],
  field5hHeadroom: ['5h 창 최소 여유 (%)', 'Required 5h Headroom (%)'],
  fieldMaxQuotaAge: ['최대 쿼터 허용 경과 (분)', 'Max Quota Sync Age (mins)'],
  fieldMaxRunsDay: ['일일 최대 실행 횟수 (1–96)', 'Daily Run Cap (1–96)'],
  fieldMaxSpendDay: [
    '일일 API 환산·크레딧 상한 USD (선택 · 실행 시작 전에 확인)',
    'Daily API-Equiv / Credit Cap USD (optional · checked before a run starts)',
  ],
  fieldTriggerMode: ['게이트 트리거 조건', 'Quota Trigger Condition'],
  triggerScheduleOnly: ['스케줄 단독 (잉여 충분 시)', 'Schedule Only (surplus required)'],
  triggerIdle5h: ['유휴 100% 5h 타이머 감지 시', 'Idle 100% 5h Window Available'],
  triggerBankedReset: ['만료 임박 Banked Reset 보유 시', 'Expiring Banked Reset (+ surplus > 0%)'],
  triggerApiCredit: ['만료 임박 월간 API 크레딧 보유 시', 'Expiring Monthly API Credit'],
  fieldWithinHours: ['만료 임박 기준 (시간)', 'Expiring Within (hours)'],
  fieldWithinDays: ['만료 임박 기준 (일)', 'Expiring Within (days)'],
  fieldMinRemainingUsd: ['최소 잔여 크레딧 ($)', 'Min Remaining Credit ($)'],
  fieldAllowManual: ['수동 입력 계정 허용', 'Allow manual quota accounts'],
  fieldTimeoutSecs: ['실행 제한 시간 (초, 15–1800)', 'Timeout (secs, 15–1800)'],
  fieldNotifySuccess: ['성공 완료 시 알림', 'Notify on successful run'],
  fieldNotifyNeedsYou: ['Needs You 발생 시 즉시 알림', 'Notify on Needs You decision'],

  tplModalTitle: ['검증된 봇 템플릿 선택', 'Choose a Verified Bot Template'],
  tplModalSubtitle: [
    '선택 즉시 스케줄·게이트 정책·프롬프트가 편집기에 채워지며 저장 전 자유롭게 수정할 수 있습니다.',
    'Seeds the bot editor with a battle-tested prompt, schedule, and quota gate policy.',
  ],
  tplUseBtn: ['이 템플릿으로 구성', 'Configure Template'],

  runsTitle: ['실행 기록 & 마스킹 로그', 'Run History & Redacted Output'],
  runsTabOutput: ['표준 출력 (마스킹됨)', 'Redacted Output'],
  runsTabDiff: ['통합 Git Diff', 'Unified Diff'],
  runsRedactedBadge: ['비밀정보 마스킹 적용', 'Secrets Redacted'],
  runsVaultClean: ['볼트 마스킹 검증됨', 'Vault Redaction Active'],
  runsExitCode: ['종료 코드', 'EXIT'],
  runsDuration: ['소요 시간', 'DURATION'],
  runsBranch: ['워크트리 브랜치', 'BRANCH'],
  runsOpenNeedsYou: ['결정 대기 항목 열기', 'Open Needs You Decision'],
  runsNoOutput: ['기록된 표준 출력이 없습니다.', 'No output captured for this run.'],
  runsNoDiff: ['기록된 Git 변경 Diff가 없습니다.', 'No git diff recorded for this run.'],

  nyNotePlaceholder: ['선택 메모 (병합/폐기 사유 등)...', 'Optional note for audit trail...'],
  nyExpiresIn: ['만료까지', 'Expires in'],
  nyChangesDeletedIn: ['변경 사항 자동 삭제까지', 'Changes deleted in'],
  nyExpired: ['만료됨', 'Expired'],
  nyResolvedAs: ['처리 결과', 'Resolution'],
  nyDiffPreview: ['변경 Diff 미리보기 (마스킹됨)', 'Redacted Diff Preview'],
  privacyHiddenSummary: [
    '프라이버시 모드가 켜져 있어 실행 요약·브랜치·Git 변경 Diff를 숨깁니다.',
    'Run summary, branch, and git diff are hidden while privacy mask is active.',
  ],
  privacyHiddenRuns: [
    '프라이버시 모드가 켜져 있어 실행 출력과 Git 변경 Diff를 숨깁니다.',
    'Run output and git diff are hidden while privacy mask is active.',
  ],
  privacyMergeBlockedHint: [
    '프라이버시 모드에서는 Diff 미리보기가 숨겨져 무검토 병합이 차단됩니다. 프라이버시 마스크를 끄고 변경 내용을 검토한 뒤 병합하세요.',
    'Merge is disabled while Privacy mode hides the diff preview to prevent blind merges. Turn off Privacy mode to inspect changes first.',
  ],
  runConflictAlreadyRunning: [
    '이미 실행 중입니다.',
    'Bot run is already in progress.',
  ],
  runConflictConcurrencyLimited: [
    '최대 동시 실행 수 한도에 도달했습니다. 진행 중인 실행이 끝난 뒤 다시 시도하세요.',
    'Maximum concurrent bot runs reached. Try again once an active run finishes.',
  ],

  confirmDeleteTitle: ['쿼터 게이트 봇 삭제', 'Delete Quota-Gated Bot'],
  confirmDeleteBody: [
    '봇과 예약을 삭제합니다. 실행 기록과 아직 병합하지 않은 워크트리 변경 사항도 함께 삭제되며 되돌릴 수 없습니다.',
    'This deletes the bot and its schedule, along with its run history and any worktree changes you have not merged. It cannot be undone.',
  ],
  deleteWhileRunning: [
    '실행 중에는 삭제할 수 없습니다. 실행이 끝난 뒤 다시 시도하세요.',
    'You can’t delete a bot while it is running. Try again once the run ends.',
  ],
  otherAccountSignedIn: [
    '일치하는 계정은 있지만 로컬 CLI가 다른 계정으로 로그인되어 있습니다.',
    'A matching account exists, but your local CLI is signed in to a different one.',
  ],
  confirmPauseTitle: ['봇을 일시정지할까요?', 'Pause this bot?'],
} satisfies Record<string, [string, string]>;

export type BotsTextTable = { readonly [K in keyof typeof PAIRS]: string };

const buildTable = (idx: 0 | 1): BotsTextTable =>
  Object.fromEntries(Object.entries(PAIRS).map(([k, v]) => [k, v[idx]])) as BotsTextTable;

export const BOTS_TEXT: { readonly ko: BotsTextTable; readonly en: BotsTextTable } = {
  ko: buildTable(0),
  en: buildTable(1),
};

export function botPauseWarnings(bot: Pick<BotView, 'pending_needs_you_count' | 'status'>, lang: Lang): string[] {
  const t = botsTr(lang);
  const warnings: string[] = [];
  if (bot.pending_needs_you_count > 0) warnings.push(t(
    `결정을 기다리는 항목 ${bot.pending_needs_you_count}건이 만료되어 여기서 병합하거나 폐기할 수 없게 됩니다. 변경 사항은 워크트리에 남습니다.`,
    `${bot.pending_needs_you_count} item(s) waiting for your decision will expire, so you can no longer merge or discard them here. The changes stay in their worktrees.`,
  ));
  if (bot.status === 'running') warnings.push(t(
    '현재 실행은 끝까지 진행되지만 결과가 결정 대기함에 올라오지 않습니다. 실행 기록에서 확인하세요.',
    'The current run will finish, but its result will not reach Needs You. Check it in Runs.',
  ));
  return warnings;
}

const STATUS_LABELS: Record<BotStatus, [string, string]> = {
  idle: ['대기 중', 'Ready'],
  running: ['실행 중', 'RUNNING'],
  paused: ['일시정지', 'PAUSED'],
  blocked_by_gate: ['실행 보류', 'On hold'],
  needs_you: ['결정 대기', 'NEEDS YOU'],
  error: ['오류', 'ERROR'],
};

export function botStatusLabel(status: BotStatus, lang: Lang): string {
  const pair = STATUS_LABELS[status] ?? [status, status];
  return pair[lang === 'ko' ? 0 : 1];
}

const OUTCOME_LABELS: Record<BotRunOutcome, [string, string]> = {
  success: ['성공', 'SUCCESS'],
  needs_you: ['결정 대기', 'NEEDS YOU'],
  skipped_by_gate: ['게이트 건너뜀', 'GATE SKIP'],
  failed: ['실패', 'FAILED'],
  timed_out: ['시간 초과', 'TIMED OUT'],
  cancelled: ['취소됨', 'CANCELLED'],
};

export function botOutcomeLabel(outcome: BotRunOutcome, lang: Lang): string {
  const pair = OUTCOME_LABELS[outcome] ?? [outcome, outcome];
  return pair[lang === 'ko' ? 0 : 1];
}

const TRIGGER_LABELS: Record<BotRunTrigger, [string, string]> = {
  scheduled: ['정기 스케줄', 'Scheduled'],
  catch_up: ['슬립 보충(1회)', 'Catch-Up'],
  manual: ['수동 실행', 'Manual'],
  dry_run: ['드라이런', 'Dry-Run'],
};

export function botTriggerLabel(trigger: BotRunTrigger, lang: Lang): string {
  const pair = TRIGGER_LABELS[trigger] ?? [trigger, trigger];
  return pair[lang === 'ko' ? 0 : 1];
}

const NEEDS_YOU_STATUS_LABELS: Record<NeedsYouStatus, [string, string]> = {
  pending: ['결정 대기', 'PENDING'],
  resolved: ['승인·처리됨', 'RESOLVED'],
  dismissed: ['닫힘', 'DISMISSED'],
  expired: ['만료됨', 'EXPIRED'],
};

export function needsYouStatusLabel(status: NeedsYouStatus, lang: Lang): string {
  const pair = NEEDS_YOU_STATUS_LABELS[status] ?? [status, status];
  return pair[lang === 'ko' ? 0 : 1];
}

export function botPermissionLabel(mode: BotPermissionMode, lang: Lang = 'en'): string {
  const txt = BOTS_TEXT[lang];
  return mode === 'worktree_write' ? txt.permWorktree : txt.permReadOnly;
}

export function formatTruncatedLines(count: number, lang: Lang): string {
  return lang === 'ko' ? `… +${count}줄` : `… +${count} lines`;
}

const NEEDS_YOU_ACTION_LABELS: Record<string, [string, string]> = {
  merge_worktree: ['워크트리 병합됨', 'Merged Worktree'],
  discard_worktree: ['워크트리 폐기됨', 'Discarded Worktree'],
  acknowledge: ['확인 완료', 'Acknowledged'],
  dismiss: ['닫힘', 'Dismissed'],
  snooze_4h: ['4시간 보류', 'Snoozed 4h'],
  expired: ['만료됨', 'Expired'],
};

export function needsYouActionLabel(
  item: {
    resolved_action?: string | null;
    status: NeedsYouStatus;
    suggested_actions?: readonly { id: string; label_ko: string; label_en: string }[];
  },
  lang: Lang,
): string {
  const ko = lang === 'ko';
  const raw = item.resolved_action?.trim();
  if (raw) {
    const matched = item.suggested_actions?.find(a => a.id === raw);
    if (matched) {
      const label = ko ? matched.label_ko || matched.label_en : matched.label_en || matched.label_ko;
      if (label.trim()) return label;
    }
    const known = NEEDS_YOU_ACTION_LABELS[raw];
    if (known) return known[ko ? 0 : 1];
    if (raw in NEEDS_YOU_STATUS_LABELS) {
      return NEEDS_YOU_STATUS_LABELS[raw as NeedsYouStatus][ko ? 0 : 1];
    }
    return raw.replaceAll('_', ' ');
  }
  return needsYouStatusLabel(item.status, lang);
}

/** Canonical 13 GateDenyReason short labels & detailed explanations (incl. Cook-Order trap). */
const GATE_DENY_META: Record<string, { ko: [string, string]; en: [string, string] }> = {
  quota_depleted_or_banked_trap: {
    ko: [
      '쿼터 고갈 · 리셋권 함정 차단',
      '실제 잔여 쿼터가 1% 이하입니다. 만료 임박 Banked Reset이 있어도 자동 봇이 리셋 전 마지막 한도나 과금을 건드리지 않도록 차단했습니다.',
    ],
    en: [
      'Quota Depleted / Banked-Reset Trap Blocked',
      'Remaining quota is <= 1%. Even if an expiring Banked Reset boosts Cook Order, bots never run on depleted accounts.',
    ],
  },
  below_protected_capacity: {
    ko: [
      '보호 용량 + 안전 마진 미달',
      '보호 용량과 안전 마진을 제외한 잉여 쿼터가 요구 최소 잉여율에 미치지 못합니다.',
    ],
    en: [
      'Below Protected Capacity + Margin',
      'Surplus quota above Protected Capacity and safety margin is below the required minimum surplus threshold.',
    ],
  },
  stale_quota: {
    ko: [
      '쿼터 정보 오래됨',
      '저장된 쿼터 정보가 허용 시간보다 오래되었습니다. 실제 실행 시에는 먼저 쿼터를 새로고침한 뒤 다시 확인합니다.',
    ],
    en: [
      'Stale Quota Data',
      'Saved quota data is older than the allowed age. A real run refreshes quota first, then checks again.',
    ],
  },
  unknown_quota: {
    ko: [
      '쿼터 잔량 미확인 / 동기화 오류',
      '계정에 동기화 오류가 있거나 모델 풀의 정확한 잔여 쿼터(%)를 확인할 수 없습니다.',
    ],
    en: [
      'Unknown Quota / Sync Error',
      'Account has a sync error or unknown remaining percentage for the requested model pool.',
    ],
  },
  session_5h_headroom_low: {
    ko: [
      '5시간 세션 창 여유 부족',
      '5h 롤링 한도 적용 계정의 현재 5시간 창 잔여량이 요구 여유분 + 안전 마진보다 낮습니다.',
    ],
    en: [
      '5h Session Headroom Too Low',
      'Primary 5-hour rolling window remaining % is below required 5h headroom plus safety margin.',
    ],
  },
  trigger_condition_unmet: {
    ko: [
      '특수 쿼터 트리거 조건 미충족',
      '설정된 트리거 조건(유휴 100% 5h 창, 만료 임박 리셋권 또는 만료 임박 월간 API 크레딧)이 현재 충족되지 않았습니다.',
    ],
    en: [
      'Trigger Condition Unmet',
      'Configured trigger (idle 100% 5h window, expiring Banked Reset, or expiring API credit) is not active right now.',
    ],
  },
  outside_active_hours: {
    ko: [
      '활성 시간대 외 대기',
      '현재 시각이 예약 실행 활성 시간대 밖입니다. ([즉시 실행] 버튼으로는 지금 바로 실행할 수 있습니다.)',
    ],
    en: [
      'Outside Active Hours',
      'Current time falls outside scheduled active hours. (You can still run immediately with [Run].)',
    ],
  },
  daily_run_cap_reached: {
    ko: [
      '일일 자동 실행 횟수 도달',
      '오늘 예약 실행 횟수가 일일 상한(max_runs_per_day)에 도달해 내일까지 자동 실행을 멈춥니다. ([즉시 실행]은 가능합니다.)',
    ],
    en: [
      'Daily Scheduled Cap Reached',
      'Scheduled runs reached max_runs_per_day until tomorrow. ([Run] can still execute manually.)',
    ],
  },
  daily_spend_cap_reached: {
    ko: [
      '일일 비용 상한 도달',
      '오늘 누적 추정 비용이 일일 비용 한도(max_daily_spend_usd)에 도달했습니다.',
    ],
    en: [
      'Daily Spend Cap Reached',
      'Estimated spend today has reached max_daily_spend_usd.',
    ],
  },
  already_running: {
    ko: [
      '이미 실행 중',
      '동일 봇의 이전 실행이 아직 진행 중이므로 중복 실행을 방지했습니다.',
    ],
    en: [
      'Already Running',
      'An active run for this bot is currently in flight; overlapping runs are prevented.',
    ],
  },
  in_backoff: {
    ko: [
      '연속 오류 백오프 대기 중',
      '직전 실행 실패로 인해 지수 백오프 쿨다운이 끝날 때까지 잠시 대기합니다.',
    ],
    en: [
      'In Failure Backoff',
      'Cooling down after consecutive run failures before retrying.',
    ],
  },
  bot_disabled: {
    ko: [
      '봇 일시정지 상태',
      '봇이 일시정지(비활성화) 상태입니다. 활성화 후 스케줄이 재개됩니다.',
    ],
    en: [
      'Bot Paused',
      'Bot is currently paused. Enable it to resume scheduled evaluations.',
    ],
  },
  no_matching_accounts: {
    ko: [
      '일치하는 활성 계정 없음',
      '선택한 서비스·고정 계정 조건을 만족하는 활성 계정이 없습니다 (수동 계정은 기본적으로 제외됨).',
    ],
    en: [
      'No Matching Accounts',
      'No enabled account matches the provider/account filter (manual accounts are excluded unless opted in).',
    ],
  },
};

function lookupGateDeny(reason: GateDenyReason | string | null | undefined) {
  if (!reason) return null;
  const key = reason === 'session5h_headroom_low' ? 'session_5h_headroom_low' : reason;
  return GATE_DENY_META[key] ?? null;
}

export function gateResultLabel(result: Pick<GateDecision, 'admitted' | 'deny_reason'>, lang: Lang): string {
  if (result.admitted) return BOTS_TEXT[lang].simAdmitted;
  return result.deny_reason === 'stale_quota'
    ? botsTr(lang)('실행 전 쿼터 재확인', 'QUOTA RECHECK BEFORE RUN') : BOTS_TEXT[lang].simDenied;
}

export function gateDenyLabel(reason: GateDenyReason | string | null | undefined, lang: Lang): string {
  if (!reason) return '';
  const hit = lookupGateDeny(reason);
  if (!hit) return reason.replaceAll('_', ' ');
  return lang === 'ko' ? hit.ko[0] : hit.en[0];
}

export function gateDenyDetail(reason: GateDenyReason | string | null | undefined, lang: Lang): string {
  if (!reason) return '';
  const hit = lookupGateDeny(reason);
  if (!hit) return reason;
  return lang === 'ko' ? hit.ko[1] : hit.en[1];
}
