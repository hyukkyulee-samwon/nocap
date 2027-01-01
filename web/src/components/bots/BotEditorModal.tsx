import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  AlertTriangle,
  Bot,
  CheckCircle2,
  Clock,
  Folder,
  FolderGit2,
  FolderOpen,
  Gauge,
  GitBranch,
  Loader2,
  RefreshCw,
  Shield,
  ShieldAlert,
} from 'lucide-react';
import { api } from '../../api';
import { useWorkspaceFolderPicker } from '../workspaceFolder';
import type { Lang } from '../../i18n';
import type { DiscoveredWorkspace, ProviderKind, PublicAccount, WorkspaceCwdCheck } from '../../types';
import { Countdown, formatShortDate, maskIdentity, providerMeta } from '../../utils';
import {
  botPauseWarnings,
  BOTS_TEXT,
  botsTr,
  gateDenyDetail,
  gateDenyLabel,
  gateResultLabel,
} from '../../botsI18n';
import { HardwareLed, LedMeter, SegmentedControl, ToneChip } from '../InstrumentPrimitives';
import {
  CloseButton,
  Field,
  Input,
  INPUT_CLS,
  inputStyle,
  modalBody,
  modalHeader,
  ModalShell,
  Notice,
  safeNum,
  useEscape,
} from '../modalShared';
import { botsApi } from './botsApi';
import {
  defaultBotSchedule,
  defaultQuotaGatePolicy,
  formatAgeSecs,
  simpleBotClock,
  botIntervalSlots,
  maskBotPath,
  type BotPermissionMode,
  type BotScheduleKind,
  type BotTemplate,
  type BotView,
  type CreateBotRequest,
  type DryRunResponse,
  type QuotaGatePolicy,
  type QuotaTriggerMode,
  type UpdateBotRequest,
} from './botsTypes';

export interface BotEditorSeed {
  mode: 'create' | 'edit';
  bot?: BotView;
  template?: BotTemplate;
  defaultCwd?: string;
  fromChat?: boolean;
  /** Undo keeps the original chat defaults separate from the user's restored edits. */
  chatDefaults?: BotDraftForm;
  /** Values prefilled from chat or restored by Undo. */
  draft?: Partial<BotDraftForm>;
}

/** Every raw form control value, exactly as typed. */
export interface BotDraftForm {
  name: string;
  description: string;
  templateId: string | null;
  enabled: boolean;
  providerRoute: ProviderRoute;
  accountId: string;
  model: string;
  cwd: string;
  prompt: string;
  permissionMode: BotPermissionMode;
  worktreeWriteConfirmed: boolean;
  schedTab: SchedTab;
  cronExpr: string;
  everyMins: string;
  useActiveHours: boolean;
  startHour: number;
  endHour: number;
  timezone: string;
  catchUpMissed: boolean;
  minSurplus: string;
  safetyMargin: string;
  headroom5h: string;
  maxAgeMins: string;
  maxRunsPerDay: string;
  maxDailySpend: string;
  triggerTab: TriggerTab;
  withinHours: string;
  withinDays: string;
  minRemUsd: string;
  allowManual: boolean;
  timeoutSecs: string;
  notifySuccess: boolean;
  notifyNeedsYou: boolean;
}

export interface BotDraftSnapshot {
  seed: BotEditorSeed;
  name: string;
  description: string;
  cwd: string;
  prompt: string;
  /** The remaining controls, so Undo restores the whole form and not just the text fields. */
  form?: BotDraftForm;
  baseline?: BotDraftForm;
}

export interface BotEditorModalProps {
  open: boolean;
  seed: BotEditorSeed | null;
  liveBot?: BotView;
  lang: Lang;
  privacy: boolean;
  presentationMode: boolean;
  accounts: PublicAccount[];
  workspaces?: readonly DiscoveredWorkspace[];
  onClose: () => void;
  onSaveCreate: (req: CreateBotRequest) => Promise<void>;
  onSaveUpdate: (id: string, req: UpdateBotRequest) => Promise<void>;
  onToast: (message: string) => void;
  /** Allow Undo after a discard or navigation away from Bots. */
  onDiscardDraft?: (snapshot: BotDraftSnapshot) => void;
}

export function matchesWorkspacePath(typedCwd: string, ws: Pick<DiscoveredWorkspace, 'cwd' | 'display_path'>): boolean {
  const norm = (s: string) => (s.trim().length > 1 ? s.trim().replace(/\/+$/, '') : s.trim());
  const cur = norm(typedCwd);
  return Boolean(cur) && (cur === norm(ws.cwd) || cur === norm(ws.display_path));
}

export interface BotCwdDiagnostic {
  tone: 'ok' | 'warn' | 'danger';
  text: string;
  branch?: string | null;
  displayPath?: string | null;
  blocking: boolean;
}

export function botCwdDiagnostic(
  rawCwd: string,
  check: WorkspaceCwdCheck | null,
  permissionMode: BotPermissionMode,
  lang: Lang,
): BotCwdDiagnostic | null {
  const t = botsTr(lang);
  if (!rawCwd.trim() || !check) return null;
  if (!check.valid_for_bot) {
    let text: string;
    switch (check.error_code) {
      case 'tcc_top_level':
        text = t(
          'macOS 최상위 개인 폴더(~/Documents, ~/Desktop, ~/Downloads 등) 자체는 지정할 수 없습니다. 그 안의 프로젝트 하위 폴더를 선택해 주세요.',
          'Top-level personal folders (~/Documents, ~/Desktop, ~/Downloads, etc.) cannot be used directly. Pick a project folder inside it.',
        );
        break;
      case 'not_found':
        text = t(
          '존재하지 않는 폴더 경로입니다. [폴더 선택…] 또는 감지된 프로젝트에서 선택해 주세요.',
          'Folder does not exist. Click Browse… or choose a detected project.',
        );
        break;
      case 'not_directory':
        text = t('파일이 아닌 폴더를 선택해 주세요.', 'Please choose a folder, not a file.');
        break;
      case 'not_absolute':
        text = t(
          "'/' 또는 '~/'로 시작하는 경로를 입력하거나 [폴더 선택…]을 눌러 주세요.",
          "Enter a path starting with '/' or '~/', or click Browse….",
        );
        break;
      default:
        text = t(
          '보안 보호 폴더(nocap 데이터·인증키·~/Library)는 작업 폴더로 지정할 수 없습니다.',
          'Protected system or credential folders cannot be used as a bot workspace.',
        );
        break;
    }
    return { tone: 'danger', text, blocking: true };
  }

  if (permissionMode === 'worktree_write') {
    if (!check.is_git_repo) {
      return {
        tone: 'warn',
        text: t(
          '이 폴더는 Git 저장소가 아닙니다. 격리 워크트리 모드는 Git 프로젝트 폴더가 필요하므로 Git 저장소를 선택하거나 권한을 [읽기 전용]으로 바꿔 주세요.',
          'Not a Git repository. Worktree mode requires a Git project folder—pick a Git repository or switch Permission to Read-Only.',
        ),
        displayPath: check.display_path,
        blocking: true,
      };
    }
    if (check.has_commits === false) {
      return {
        tone: 'warn',
        text: t(
          '아직 첫 커밋이 없는 Git 저장소입니다. 커밋이 있는 저장소를 선택하거나 [읽기 전용] 모드를 사용해 주세요.',
          'Git repository has no commits yet. Add an initial commit for Worktree mode, or switch to Read-Only.',
        ),
        displayPath: check.display_path,
        blocking: true,
      };
    }
  }

  if (check.is_git_repo) {
    return {
      tone: 'ok',
      text: t('Git 저장소 확인됨', 'Git repository ready'),
      branch: check.branch ?? null,
      displayPath: check.display_path,
      blocking: false,
    };
  }
  return {
    tone: 'ok',
    text: t('폴더 확인됨 · 일반 폴더 (읽기 전용 가능)', 'Folder verified · non-Git folder (Read-Only ready)'),
    displayPath: check.display_path,
    blocking: false,
  };
}

type ProviderRoute = 'auto' | ProviderKind;
type SchedTab = 'cron' | 'interval' | 'manual_only';
type TriggerTab = 'schedule_only' | 'idle_5h' | 'expiring_banked_reset' | 'expiring_api_credit';

const CRON_PRESETS: readonly { labelKo: string; labelEn: string; expr: string }[] = [
  { labelKo: '매시간 정각', labelEn: 'Hourly', expr: '0 * * * *' },
  { labelKo: '3시간마다', labelEn: 'Every 3h', expr: '0 */3 * * *' },
  { labelKo: '평일 09:00', labelEn: 'Weekdays 09:00', expr: '0 9 * * 1-5' },
  { labelKo: '매일 21:00', labelEn: 'Daily 21:00', expr: '0 21 * * *' },
];

const INTERVAL_PRESETS = [15, 30, 60, 180, 360] as const;
const TZ_PRESETS = ['local', 'utc', 'Asia/Seoul', 'America/Los_Angeles', 'America/New_York', 'Europe/London'] as const;
const HOURS = Array.from({ length: 24 }, (_, h) => h);

function normalizeTriggerTab(trigger: QuotaTriggerMode | { kind: string }): TriggerTab {
  if (trigger.kind === 'idle5h' || trigger.kind === 'idle_5h') return 'idle_5h';
  if (trigger.kind === 'expiring_banked_reset' || trigger.kind === 'expiring_api_credit') return trigger.kind;
  return 'schedule_only';
}

/** Form values for a seed. Branches a bot does not use get their defaults, never values left over from the previous bot. */
export function formFromSeed(seed: BotEditorSeed, ko: boolean): BotDraftForm {
  const s = seed.mode === 'edit' ? seed.bot?.spec : undefined;
  const tpl = s ? undefined : seed.template;
  const sched = s?.schedule ?? tpl?.default_schedule ?? defaultBotSchedule();
  const g = s?.gate ?? tpl?.default_gate ?? defaultQuotaGatePolicy();
  const sk = sched.schedule;
  const permissionMode = s?.permission_mode ?? tpl?.default_permission ?? 'read_only';
  const defaults: BotDraftForm = {
    name: s ? s.name : tpl ? (ko ? tpl.name_ko : tpl.name_en) : '',
    description: s ? (s.description ?? '') : tpl ? (ko ? tpl.summary_ko : tpl.summary_en) : '',
    templateId: (s ? s.template_id : tpl?.id) ?? null,
    enabled: s?.enabled ?? true,
    providerRoute: s?.provider ?? 'auto',
    accountId: s?.account_id ?? '',
    model: s?.model ?? '',
    cwd: s ? s.cwd : (seed.defaultCwd ?? ''),
    prompt: s ? s.prompt : tpl ? (ko ? tpl.prompt_ko : tpl.prompt_en) : '',
    permissionMode,
    worktreeWriteConfirmed: Boolean(s) && permissionMode === 'worktree_write',
    schedTab: sk.kind,
    cronExpr: sk.kind === 'cron' ? sk.expr : '0 9 * * 1-5',
    everyMins: sk.kind === 'interval' ? String(sk.every_mins) : '180',
    useActiveHours: Boolean(sched.active_hours),
    startHour: sched.active_hours?.start_hour ?? 9,
    endHour: sched.active_hours?.end_hour ?? 22,
    timezone: sched.timezone || 'local',
    catchUpMissed: sched.catch_up_missed,
    minSurplus: String(g.min_surplus_pct),
    safetyMargin: String(g.safety_margin_pct),
    headroom5h: String(g.require_5h_headroom_pct),
    maxAgeMins: String(Math.max(1, Math.round(g.max_quota_age_secs / 60))),
    maxRunsPerDay: String(g.max_runs_per_day),
    maxDailySpend: g.max_daily_spend_usd != null ? String(g.max_daily_spend_usd) : '',
    triggerTab: normalizeTriggerTab(g.trigger),
    withinHours: g.trigger.kind === 'expiring_banked_reset' ? String(g.trigger.within_hours) : '24',
    withinDays: g.trigger.kind === 'expiring_api_credit' ? String(g.trigger.within_days) : '7',
    minRemUsd: g.trigger.kind === 'expiring_api_credit' ? String(g.trigger.min_remaining_usd) : '5',
    allowManual: g.allow_manual_accounts,
    timeoutSecs: String(s?.timeout_secs ?? tpl?.default_timeout_secs ?? 300),
    notifySuccess: s?.notify_on_success ?? false,
    notifyNeedsYou: s?.notify_on_needs_you ?? true,
  };
  // A new chat automation opens with prefilled fields. Only later edits need a discard prompt.
  if (seed.mode === 'create' && seed.fromChat) return seed.chatDefaults ?? { ...defaults, ...seed.draft };
  return defaults;
}

function formsDiffer(a: BotDraftForm, b: BotDraftForm): boolean {
  const norm = (v: unknown) => (typeof v === 'string' ? v.trim() : v);
  return (Object.keys(b) as (keyof BotDraftForm)[]).some(k => norm(a[k]) !== norm(b[k]));
}

export function botDraftSnapshot(seed: BotEditorSeed | null, form: BotDraftForm, baseline: BotDraftForm | null, saving: boolean): BotDraftSnapshot | null {
  if (!seed || saving || !baseline || !formsDiffer(form, baseline)) return null;
  const { draft: _restored, ...origin } = seed;
  const { name, description, cwd, prompt } = form;
  return { seed: origin, name, description, cwd, prompt, form, baseline };
}

export function canRestoreBotDraft(mode: BotEditorSeed['mode'], fleetLoaded: boolean, runsOpen = false) {
  return !runsOpen && (mode === 'create' || fleetLoaded);
}

export function restoreBotDraft(snapshot: BotDraftSnapshot, fleet: readonly BotView[]): BotEditorSeed {
  const { seed, form, name, description, cwd, prompt } = snapshot;
  const draft: Partial<BotDraftForm> = form ? { ...form } : { name, description, cwd, prompt };
  const bot = seed.mode === 'edit' && seed.bot && fleet.find(b => b.spec.id === seed.bot?.spec.id);
  if (seed.mode === 'create' && seed.fromChat) return { ...seed, draft, chatDefaults: snapshot.baseline };
  if (!bot) return { ...seed, draft };
  const before = snapshot.baseline ?? formFromSeed(seed, false);
  for (const key of Object.keys(draft) as (keyof BotDraftForm)[]) {
    if (draft[key] === before[key]) delete draft[key];
  }
  return { ...seed, bot, draft };
}

export function botEnabledPatch(saved: boolean, enabled: boolean | undefined) {
  return enabled === saved ? {} : { enabled };
}

// Another window can change a bot or reconnect its pinned account during an edit.
// PATCH only controls the user changed. The server replaces schedule and gate as units.
function botEditPatch(base: BotDraftForm, form: BotDraftForm, payload: CreateBotRequest): UpdateBotRequest {
  const changed = (...fields: (keyof BotDraftForm)[]) => fields.some(key => form[key] !== base[key]);
  const patch: UpdateBotRequest = botEnabledPatch(base.enabled, payload.enabled);
  if (changed('name')) patch.name = payload.name;
  if (changed('description')) patch.description = payload.description ?? null;
  if (changed('providerRoute')) patch.provider = payload.provider ?? null;
  if (changed('accountId')) patch.account_id = payload.account_id ?? null;
  if (changed('model')) patch.model = payload.model ?? null;
  if (changed('cwd')) patch.cwd = payload.cwd;
  if (changed('prompt')) patch.prompt = payload.prompt;
  if (changed('permissionMode')) patch.permission_mode = payload.permission_mode;
  if (changed('schedTab', 'cronExpr', 'everyMins', 'useActiveHours', 'startHour', 'endHour', 'timezone', 'catchUpMissed')) patch.schedule = payload.schedule;
  if (changed('minSurplus', 'safetyMargin', 'headroom5h', 'maxAgeMins', 'maxRunsPerDay', 'maxDailySpend',
    'triggerTab', 'withinHours', 'withinDays', 'minRemUsd', 'allowManual')) patch.gate = payload.gate;
  if (changed('timeoutSecs')) patch.timeout_secs = payload.timeout_secs;
  if (changed('notifySuccess')) patch.notify_on_success = payload.notify_on_success;
  if (changed('notifyNeedsYou')) patch.notify_on_needs_you = payload.notify_on_needs_you;
  return patch;
}

export async function offerBotUndo(snapshot: BotDraftSnapshot | null, save: Promise<void> | null,
  onDiscardDraft: BotEditorModalProps['onDiscardDraft'], onFailure: (err: unknown) => void) {
  if (save) {
    try { await save; return; }
    catch (err) { onFailure(err); }
  }
  if (snapshot) onDiscardDraft?.(snapshot);
}

export function dryRunDraftRequest(req: CreateBotRequest, seed: BotEditorSeed | null): CreateBotRequest & { bot_id?: string } {
  return seed?.mode === 'edit' && seed.bot ? { ...req, bot_id: seed.bot.spec.id } : req;
}

export function editorPauseTarget(seed: BotEditorSeed, liveBot: BotView | undefined, enabled: boolean) {
  const bot = liveBot ?? seed.bot;
  return !enabled && seed.mode === 'edit' && seed.bot?.spec.enabled && bot?.spec.enabled ? bot : null;
}

export function BotPauseDialog({ bot, lang, onClose, onConfirm }: {
  bot: BotView; lang: Lang; onClose: () => void; onConfirm: () => void;
}) {
  const txt = BOTS_TEXT[lang];
  useEscape(true, onClose);
  return (
    <ModalShell framed labelledBy="bot-pause-confirm-title" onClose={onClose} className="max-w-md p-5">
      <h3 id="bot-pause-confirm-title" className="text-sm font-bold tracking-tight">{txt.confirmPauseTitle}</h3>
      <div className="mt-2 space-y-1.5 text-xs leading-relaxed text-[var(--ink-secondary)]">
        <p><strong className="text-[var(--ink)]">{bot.spec.name}</strong></p>
        {botPauseWarnings(bot, lang).map(warning => <p key={warning}>{warning}</p>)}
      </div>
      <div className="mt-5 flex items-center justify-end gap-2">
        <button type="button" onClick={onClose} className="te-key cursor-pointer rounded-[6px] px-3 py-1.5 text-xs font-semibold text-[var(--ink-secondary)]">
          {txt.btnCancel}
        </button>
        <button type="button" onClick={onConfirm} className="te-key-primary cursor-pointer rounded-[6px] px-3.5 py-1.5 text-xs font-bold">
          {txt.btnPause}
        </button>
      </div>
    </ModalShell>
  );
}

export function BotEditorModal({
  open,
  seed,
  liveBot,
  lang,
  privacy,
  presentationMode,
  accounts,
  workspaces: propWorkspaces,
  onClose,
  onSaveCreate,
  onSaveUpdate,
  onToast,
  onDiscardDraft,
}: BotEditorModalProps) {
  const txt = BOTS_TEXT[lang];
  const t = botsTr(lang);
  const ko = lang === 'ko';

  const [saving, setSaving] = useState(false);
  const pendingSave = useRef<Promise<void> | null>(null);
  const [formError, setFormError] = useState<string | null>(null);

  // Core fields
  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const [templateId, setTemplateId] = useState<string | null>(null);
  const [enabled, setEnabled] = useState(true);
  const [providerRoute, setProviderRoute] = useState<ProviderRoute>('auto');
  const [accountId, setAccountId] = useState('');
  const [model, setModel] = useState('');
  const [cwd, setCwd] = useState('');
  const [cwdFocused, setCwdFocused] = useState(false);
  const { pickingFolder, pickFolder } = useWorkspaceFolderPicker(open && !privacy && !presentationMode ? seed : null);
  const [fetchedWorkspaces, setFetchedWorkspaces] = useState<readonly DiscoveredWorkspace[]>([]);
  const [cwdCheckState, setCwdCheckState] = useState<{ query: string; check: WorkspaceCwdCheck } | null>(null);
  const [prompt, setPrompt] = useState('');
  const [editingText, setEditingText] = useState<'description' | 'prompt' | null>(null);
  const maskDescription = privacy && !!description && editingText !== 'description';
  const maskPrompt = privacy && !!prompt && editingText !== 'prompt';
  const [permissionMode, setPermissionMode] = useState<BotPermissionMode>('read_only');
  const [worktreeWriteConfirmed, setWorktreeWriteConfirmed] = useState(false);

  // Schedule fields
  const [schedTab, setSchedTab] = useState<SchedTab>('interval');
  const [cronExpr, setCronExpr] = useState('0 9 * * 1-5');
  const [everyMins, setEveryMins] = useState('180');
  const [useActiveHours, setUseActiveHours] = useState(true);
  const [startHour, setStartHour] = useState(9);
  const [endHour, setEndHour] = useState(22);
  const [timezone, setTimezone] = useState('local');
  const [catchUpMissed, setCatchUpMissed] = useState(true);

  // Quota Gate fields
  const [minSurplus, setMinSurplus] = useState('15');
  const [safetyMargin, setSafetyMargin] = useState('10');
  const [headroom5h, setHeadroom5h] = useState('10');
  const [maxAgeMins, setMaxAgeMins] = useState('15');
  const [maxRunsPerDay, setMaxRunsPerDay] = useState('6');
  const [maxDailySpend, setMaxDailySpend] = useState('');
  const [triggerTab, setTriggerTab] = useState<TriggerTab>('schedule_only');
  const [withinHours, setWithinHours] = useState('24');
  const [withinDays, setWithinDays] = useState('7');
  const [minRemUsd, setMinRemUsd] = useState('5');
  const [allowManual, setAllowManual] = useState(false);

  // Execution & notifications
  const [timeoutSecs, setTimeoutSecs] = useState('300');
  const [notifySuccess, setNotifySuccess] = useState(false);
  const [notifyNeedsYou, setNotifyNeedsYou] = useState(true);

  // Live Quota Gate Simulator state
  const [simLoading, setSimLoading] = useState(false);
  const [simResult, setSimResult] = useState<DryRunResponse | null>(null);
  const [simError, setSimError] = useState<string | null>(null);
  const simAbortRef = useRef<AbortController | null>(null);
  const koRef = useRef(ko);
  koRef.current = ko;

  // Unsaved-edit guard: the form as hydrated, and whether the discard question is on screen.
  const baselineRef = useRef<BotDraftForm | null>(null);
  const [confirmDiscard, setConfirmDiscard] = useState(false);
  const [confirmPause, setConfirmPause] = useState(false);

  // Hydrate form whenever `open` + `seed` changes (excluding `ko` so language switches never wipe user edits)
  useEffect(() => {
    if (!open || !seed) { baselineRef.current = null; return; }
    pendingSave.current = null;
    simAbortRef.current?.abort();
    setSimLoading(false);
    setSimResult(null);
    setSimError(null);
    setFormError(null);
    setCwdFocused(false);
    setCwdCheckState(null);
    setEditingText(null);
    setConfirmDiscard(false);
    setConfirmPause(false);

    const baseline = formFromSeed(seed, koRef.current);
    baselineRef.current = baseline;
    const f: BotDraftForm = { ...baseline, ...seed.draft };

    setName(f.name);
    setDescription(f.description);
    setTemplateId(f.templateId);
    setEnabled(f.enabled);
    setProviderRoute(f.providerRoute);
    setAccountId(f.accountId);
    setModel(f.model);
    setCwd(f.cwd);
    setPrompt(f.prompt);
    setPermissionMode(f.permissionMode);
    setWorktreeWriteConfirmed(f.worktreeWriteConfirmed);

    setSchedTab(f.schedTab);
    setCronExpr(f.cronExpr);
    setEveryMins(f.everyMins);
    setUseActiveHours(f.useActiveHours);
    setStartHour(f.startHour);
    setEndHour(f.endHour);
    setTimezone(f.timezone);
    setCatchUpMissed(f.catchUpMissed);

    setMinSurplus(f.minSurplus);
    setSafetyMargin(f.safetyMargin);
    setHeadroom5h(f.headroom5h);
    setMaxAgeMins(f.maxAgeMins);
    setMaxRunsPerDay(f.maxRunsPerDay);
    setMaxDailySpend(f.maxDailySpend);
    setTriggerTab(f.triggerTab);
    setWithinHours(f.withinHours);
    setWithinDays(f.withinDays);
    setMinRemUsd(f.minRemUsd);
    setAllowManual(f.allowManual);

    setTimeoutSecs(f.timeoutSecs);
    setNotifySuccess(f.notifySuccess);
    setNotifyNeedsYou(f.notifyNeedsYou);
  }, [open, seed]);

  const saveError = (err: unknown) => !privacy && err instanceof Error && err.message
    ? err.message : t('봇 설정을 저장하지 못했습니다.', 'Could not save bot configuration.');
  const offerUndo = () => {
    const snapshot = botDraftSnapshot(seed, currentForm(), baselineRef.current, false);
    void offerBotUndo(snapshot, pendingSave.current, onDiscardDraft, err => onToast(saveError(err)));
  };
  // Both discard and native navigation unmount the editor.
  const onLeave = useRef<(() => void) | null>(null);
  useLayoutEffect(() => { onLeave.current = open && baselineRef.current ? offerUndo : null; });
  useLayoutEffect(() => () => onLeave.current?.(), []);

  const discardDraft = () => {
    if (saving || !seed) return;
    onClose();
  };

  /** Unsaved edits ask first; only a second Esc answers for the user. */
  const requestClose = (viaEscape = false) => {
    if (saving) return;
    const baseline = baselineRef.current;
    if (!baseline || !formsDiffer(currentForm(), baseline)) onClose();
    else if (confirmDiscard && viaEscape) discardDraft();
    else setConfirmDiscard(true);
  };

  function currentForm(): BotDraftForm {
    return {
      name, description, templateId, enabled, providerRoute, accountId, model, cwd, prompt, permissionMode, worktreeWriteConfirmed,
      schedTab, cronExpr, everyMins, useActiveHours, startHour, endHour, timezone, catchUpMissed,
      minSurplus, safetyMargin, headroom5h, maxAgeMins, maxRunsPerDay, maxDailySpend, triggerTab, withinHours, withinDays, minRemUsd, allowManual,
      timeoutSecs, notifySuccess, notifyNeedsYou,
    };
  }

  useEscape(open, () => requestClose(true), () => saving);

  const matchingAccounts = useMemo(
    () => accounts.filter(a => providerRoute === 'auto' || a.provider === providerRoute),
    [accounts, providerRoute],
  );

  const draftRequest = useMemo<CreateBotRequest>(() => {
    let scheduleKind: BotScheduleKind;
    if (schedTab === 'cron') {
      scheduleKind = { kind: 'cron', expr: cronExpr.trim() || '0 * * * *' };
    } else if (schedTab === 'interval') {
      const mins = Math.max(5, Math.round(safeNum(everyMins, 5) ?? 180));
      scheduleKind = { kind: 'interval', every_mins: mins };
    } else {
      scheduleKind = { kind: 'manual_only' };
    }

    let trigger: QuotaTriggerMode;
    if (triggerTab === 'idle_5h') {
      trigger = { kind: 'idle_5h' };
    } else if (triggerTab === 'expiring_banked_reset') {
      trigger = {
        kind: 'expiring_banked_reset',
        within_hours: Math.max(1, Math.round(safeNum(withinHours, 1) ?? 24)),
      };
    } else if (triggerTab === 'expiring_api_credit') {
      trigger = {
        kind: 'expiring_api_credit',
        within_days: Math.max(1, Math.round(safeNum(withinDays, 1) ?? 7)),
        min_remaining_usd: Math.max(0, safeNum(minRemUsd, 0) ?? 5),
      };
    } else {
      trigger = { kind: 'schedule_only' };
    }

    const gate: QuotaGatePolicy = {
      max_quota_age_secs: Math.max(60, Math.round((safeNum(maxAgeMins, 1) ?? 15) * 60)),
      min_surplus_pct: Math.min(100, safeNum(minSurplus, 0) ?? 15),
      safety_margin_pct: Math.min(100, safeNum(safetyMargin, 0) ?? 10),
      require_5h_headroom_pct: Math.min(100, safeNum(headroom5h, 0) ?? 10),
      trigger,
      max_runs_per_day: Math.min(96, Math.max(1, Math.round(safeNum(maxRunsPerDay, 1) ?? 6))),
      max_daily_spend_usd: safeNum(maxDailySpend, 0),
      allow_manual_accounts: allowManual,
    };

    const resolvedProvider = providerRoute === 'auto' ? null : providerRoute;
    const clampedTimeout = Math.min(1800, Math.max(15, Math.round(safeNum(timeoutSecs, 15) ?? 300)));

    return {
      name: name.trim() || 'Draft Bot',
      description: description.trim() || null,
      template_id: templateId,
      enabled,
      provider: resolvedProvider,
      account_id: accountId || null,
      model: model.trim() || null,
      cwd: cwd.trim() || '.',
      prompt: prompt.trim() || 'Inspect repository health.',
      permission_mode: permissionMode,
      schedule: {
        schedule: scheduleKind,
        active_hours: useActiveHours ? { start_hour: startHour, end_hour: endHour } : null,
        timezone: timezone.trim() || 'local',
        catch_up_missed: catchUpMissed,
      },
      gate,
      timeout_secs: clampedTimeout,
      notify_on_success: notifySuccess,
      notify_on_needs_you: notifyNeedsYou,
    };
  }, [
    accountId,
    allowManual,
    catchUpMissed,
    cronExpr,
    cwd,
    description,
    enabled,
    endHour,
    everyMins,
    headroom5h,
    maxAgeMins,
    maxDailySpend,
    maxRunsPerDay,
    minRemUsd,
    minSurplus,
    model,
    name,
    notifyNeedsYou,
    notifySuccess,
    permissionMode,
    prompt,
    providerRoute,
    safetyMargin,
    schedTab,
    startHour,
    templateId,
    timeoutSecs,
    timezone,
    triggerTab,
    useActiveHours,
    withinDays,
    withinHours,
  ]);

  // Resuming to edit answers the discard question with "keep editing".
  useEffect(() => { setConfirmDiscard(false); }, [draftRequest, worktreeWriteConfirmed]);

  const runSimulation = useCallback(
    async (req: CreateBotRequest) => {
      simAbortRef.current?.abort();
      const ctrl = new AbortController();
      simAbortRef.current = ctrl;
      setSimLoading(true);
      setSimError(null);
      try {
        const res = await botsApi.dryRunDraft(dryRunDraftRequest(req, seed), ctrl.signal);
        if (!ctrl.signal.aborted) setSimResult(res);
      } catch (e) {
        if (ctrl.signal.aborted) return;
        setSimResult(null);
        const fallback = t('드라이런 시뮬레이터에 연결하지 못했습니다.', 'Could not reach dry-run simulator.');
        setSimError(!privacy && e instanceof Error && e.message ? e.message : fallback);
      } finally {
        if (simAbortRef.current === ctrl) setSimLoading(false);
      }
    },
    [privacy, seed, t],
  );

  // Debounced 250ms live Quota Gate simulation
  useEffect(() => {
    if (!open) return;
    // The chat excerpt stays in the editor until the user explicitly checks or saves it.
    if (seed?.fromChat) {
      simAbortRef.current?.abort();
      setSimLoading(false);
      setSimResult(null);
      setSimError(null);
      return;
    }
    const timer = window.setTimeout(() => {
      void runSimulation(draftRequest);
    }, 250);
    return () => {
      window.clearTimeout(timer);
    };
  }, [open, draftRequest, runSimulation, seed]);

  useEffect(() => () => simAbortRef.current?.abort(), []);

  // Load discovered local workspaces when modal opens if parent hasn't supplied them yet
  const hasPropWorkspaces = Boolean(propWorkspaces && propWorkspaces.length > 0);
  useEffect(() => {
    if (!open || privacy || presentationMode || hasPropWorkspaces) return;
    let alive = true;
    api
      .getHarnessWorkspaces()
      .then(list => {
        if (alive) setFetchedWorkspaces(list);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [open, privacy, presentationMode, hasPropWorkspaces]);

  const trimmedCwd = cwd.trim();
  // Live debounced folder & Git repository validation
  useEffect(() => {
    if (!open || !trimmedCwd) {
      setCwdCheckState(null);
      return;
    }
    const ctrl = new AbortController();
    const timer = window.setTimeout(() => {
      api
        .checkHarnessCwd(trimmedCwd, ctrl.signal)
        .then(check => {
          if (!ctrl.signal.aborted) setCwdCheckState({ query: trimmedCwd, check });
        })
        .catch(() => {});
    }, 180);
    return () => {
      ctrl.abort();
      window.clearTimeout(timer);
    };
  }, [open, trimmedCwd]);

  const workspaceChoices = useMemo(
    () => (propWorkspaces && propWorkspaces.length > 0 ? propWorkspaces : fetchedWorkspaces),
    [fetchedWorkspaces, propWorkspaces],
  );
  const activeCwdCheck = cwdCheckState?.query === trimmedCwd ? cwdCheckState.check : null;
  const cwdDiag = useMemo(
    () => botCwdDiagnostic(trimmedCwd, activeCwdCheck, permissionMode, lang),
    [activeCwdCheck, lang, permissionMode, trimmedCwd],
  );

  const handlePickFolder = async () => {
    if (saving || pickingFolder || privacy || presentationMode) return;
    try {
      const res = await pickFolder({
        initialCwd: trimmedCwd || workspaceChoices[0]?.cwd,
        prompt: t('봇이 실행될 프로젝트 폴더를 선택하세요', 'Choose the project folder where this bot will run'),
      });
      if (!res.cancelled && res.picked) {
        setCwd(res.picked);
        setFormError(null);
      }
    } catch {
      onToast(
        t(
          '폴더 선택 창을 열지 못했습니다. 아래 감지된 프로젝트를 클릭하거나 경로를 직접 입력해 주세요.',
          'Could not open the folder picker. Select a detected project below or enter a path.',
        ),
      );
    }
  };

  if (!open || !seed) return null;

  const isEdit = seed.mode === 'edit' && Boolean(seed.bot);
  const pauseTarget = editorPauseTarget(seed, liveBot, enabled);
  const minSurplusNum = draftRequest.gate?.min_surplus_pct ?? 15;
  const clock = simpleBotClock(cronExpr);
  const slots = schedTab === 'interval' ? botIntervalSlots(Number(everyMins), useActiveHours ? { start_hour: startHour, end_hour: endHour } : null) : 0;
  const needsWorktreeAck = permissionMode === 'worktree_write' && !worktreeWriteConfirmed;

  const handleSubmit = async (confirmed = false) => {
    if (presentationMode || saving || pickingFolder || pendingSave.current) return;

    if (!name.trim()) {
      setFormError(t('봇 이름을 입력해 주세요.', 'Please enter a bot name.'));
      return;
    }
    if (!cwd.trim()) {
      setFormError(t('프로젝트 폴더를 선택하거나 경로를 입력해 주세요.', 'Please choose or enter a project folder.'));
      return;
    }
    if (cwdDiag?.blocking) {
      setFormError(cwdDiag.text);
      return;
    }
    if (!prompt.trim()) {
      setFormError(t('실행 프롬프트를 입력해 주세요.', 'Please enter an execution prompt.'));
      return;
    }
    if (schedTab === 'cron' && cronExpr.trim().split(/\s+/).length !== 5) {
      setFormError(t('5필드 크론 표현식을 입력해 주세요 (예: 0 9 * * 1-5).', 'Enter a valid 5-field cron expression (e.g. 0 9 * * 1-5).'));
      return;
    }
    if (permissionMode === 'worktree_write' && !worktreeWriteConfirmed) {
      setFormError(txt.permWorktreeConfirmRequired);
      return;
    }

    setFormError(null);
    if (!confirmed && pauseTarget && botPauseWarnings(pauseTarget, lang).length) {
      setConfirmPause(true);
      return;
    }
    setSaving(true);
    try {
      const payload: CreateBotRequest = {
        ...draftRequest,
        name: name.trim(),
        cwd: cwd.trim(),
        prompt: prompt.trim(),
      };
      if (isEdit && seed.bot) {
        const updatePayload = botEditPatch(baselineRef.current ?? formFromSeed(seed, ko), currentForm(), payload);
        pendingSave.current = onSaveUpdate(seed.bot.spec.id, updatePayload);
      } else {
        pendingSave.current = onSaveCreate(payload);
      }
      await pendingSave.current;
      onClose();
    } catch (err) {
      pendingSave.current = null;
      setFormError(saveError(err));
    } finally {
      setSaving(false);
    }
  };

  return (
    <ModalShell
      framed
      labelledBy="bot-editor-title"
      onClose={() => requestClose()}
      canClose={() => !saving}
      className="max-w-5xl"
    >
      <header className={modalHeader}>
        <HardwareLed tone="signal" size="sm" />
        <Bot className="h-4 w-4 text-[var(--ink-secondary)]" aria-hidden />
        <h2 id="bot-editor-title" className="min-w-0 flex-1 truncate text-sm font-bold tracking-tight">
          {isEdit ? txt.editorEditTitle : txt.editorNewTitle}
        </h2>
        <CloseButton onClick={() => requestClose()} label={txt.btnClose} disabled={saving} />
      </header>

      {seed?.fromChat && <p className="px-5 pt-3 text-xs text-[var(--ink-secondary)]">
        {t('최근 사용자 지시 한 건으로 시작합니다. 저장 전 민감한 내용을 지우고 실행 주기와 권한을 확인하세요.',
           'Start with one recent instruction. Remove private details and check the schedule and permissions before saving.')}
      </p>}

      {confirmDiscard && (
        <div role="alert" className="shrink-0 px-5 pt-3">
          <Notice tone="warn" className="flex flex-wrap items-center gap-2">
            <AlertTriangle className="h-3.5 w-3.5 shrink-0" aria-hidden />
            <span className="min-w-0 flex-1 font-semibold">
              {t('저장하지 않은 변경 사항이 있습니다.', 'You have unsaved changes.')}
            </span>
            <button
              type="button"
              onClick={() => setConfirmDiscard(false)}
              className="te-key-primary cursor-pointer rounded-[6px] px-3 py-1.5 text-xs font-semibold"
            >
              {t('계속 편집', 'Keep editing')}
            </button>
            <button
              type="button"
              data-tone="danger"
              onClick={discardDraft}
              title="Esc"
              className="te-key cursor-pointer rounded-[6px] px-3 py-1.5 text-xs font-semibold"
            >
              {t('변경 사항 버리기', 'Discard changes')}
            </button>
          </Notice>
        </div>
      )}

      <form onSubmit={e => { e.preventDefault(); void handleSubmit(); }} className="flex min-h-0 flex-1 flex-col overflow-hidden">
        <fieldset disabled={saving} className={`${modalBody} grid min-w-0 grid-cols-1 gap-5 lg:grid-cols-12`}>
          {/* Left Column: Bot Configuration Form */}
          <div className="space-y-4 lg:col-span-7">
            {formError && <Notice tone="danger" className="mt-0">{formError}</Notice>}

            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
              <Field label={txt.fieldName}>
                <Input
                  data-autofocus=""
                  value={name}
                  onChange={setName}
                  placeholder={t('예: 테스트 상태 점검', 'e.g. Build Health Watch')}
                  required
                />
              </Field>
              <Field label={txt.fieldDescription}>
                <Input
                  value={maskDescription ? '••••••' : description}
                  onFocus={() => setEditingText('description')}
                  onBlur={() => setEditingText(null)}
                  onChange={v => { if (!maskDescription) setDescription(v); }}
                  placeholder={t('간단한 목적 메모', 'Short purpose note')}
                />
              </Field>
            </div>

            <Field label={txt.fieldCwd}>
              <fieldset disabled={pickingFolder} className="min-w-0">
              <div className="flex items-center gap-2">
                <Input
                  value={privacy && !cwdFocused && cwd.trim().length > 0 ? maskBotPath(cwd, true, presentationMode) : cwd}
                  onChange={v => {
                    if (!privacy || cwdFocused) {
                      setCwd(v);
                      if (formError) setFormError(null);
                    }
                  }}
                  onFocus={() => setCwdFocused(true)}
                  onBlur={() => setCwdFocused(false)}
                  placeholder={ko ? '폴더 선택 또는 경로 입력 (예: ~/projects/my-app)' : '/path/to/repository'}
                  className={`${INPUT_CLS} min-w-0 flex-1 font-mono-num`}
                  required
                />
                <button
                  type="button"
                  onClick={() => void handlePickFolder()}
                  disabled={saving || pickingFolder || privacy || presentationMode}
                  title={
                    privacy
                      ? t('프라이버시 모드를 끄면 폴더 탐색기를 열 수 있습니다.', 'Turn off privacy mode to browse folders.')
                      : txt.btnPickFolder
                  }
                  className="te-key-primary inline-flex shrink-0 cursor-pointer items-center gap-1.5 rounded-[6px] px-3 py-1.5 text-xs font-semibold disabled:cursor-not-allowed disabled:opacity-45"
                >
                  {pickingFolder ? (
                    <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin" aria-hidden />
                  ) : (
                    <FolderOpen className="h-3.5 w-3.5 shrink-0" aria-hidden />
                  )}
                  <span>{pickingFolder ? txt.btnPickingFolder : txt.btnPickFolder}</span>
                </button>
              </div>

              {!privacy && !presentationMode && workspaceChoices.length > 0 && (
                <div className="mt-2 space-y-1.5">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <span className="te-label text-[10px] text-[var(--ink-muted)]">{txt.recentProjectsLabel}</span>
                    {workspaceChoices.length > 6 && (
                      <select
                        aria-label={txt.moreProjectsPlaceholder}
                        value={workspaceChoices.slice(6).find(ws => matchesWorkspacePath(cwd, ws))?.cwd ?? ''}
                        onChange={e => {
                          if (e.target.value) {
                            setCwd(e.target.value);
                            if (formError) setFormError(null);
                          }
                        }}
                        className="cursor-pointer rounded-[5px] border border-[var(--border)] bg-[var(--surface-subtle)] px-2 py-0.5 font-mono-num text-[10.5px] text-[var(--ink-secondary)]"
                      >
                        <option value="">
                          {txt.moreProjectsPlaceholder} (+{workspaceChoices.length - 6})
                        </option>
                        {workspaceChoices.slice(6).map(ws => (
                          <option key={ws.cwd} value={ws.cwd}>
                            {ws.name} ({ws.display_path}){ws.branch ? ` · ${ws.branch}` : ''}
                          </option>
                        ))}
                      </select>
                    )}
                  </div>
                  <div className="flex flex-wrap items-center gap-1.5">
                    {workspaceChoices.slice(0, 6).map(ws => {
                      const selected = matchesWorkspacePath(cwd, ws);
                      return (
                        <button
                          key={ws.cwd}
                          type="button"
                          aria-pressed={selected}
                          title={ws.display_path}
                          onClick={() => {
                            setCwd(ws.cwd);
                            if (formError) setFormError(null);
                          }}
                          className={`inline-flex max-w-full cursor-pointer items-center gap-1.5 rounded-[5px] px-2 py-1 text-[11px] font-semibold ${
                            selected ? 'te-key-primary' : 'te-key text-[var(--ink-secondary)]'
                          }`}
                        >
                          {ws.is_git_repo ? (
                            <FolderGit2 className="h-3 w-3 shrink-0" aria-hidden />
                          ) : (
                            <Folder className="h-3 w-3 shrink-0" aria-hidden />
                          )}
                          <span className="max-w-36 truncate">{ws.name}</span>
                          {ws.branch && (
                            <span className="max-w-24 truncate font-mono-num text-[10px] opacity-75">
                              · {ws.branch}
                            </span>
                          )}
                        </button>
                      );
                    })}
                  </div>
                </div>
              )}

              </fieldset>
              {!privacy && !presentationMode && (
                cwdDiag ? (
                  <p
                    role={cwdDiag.blocking ? 'alert' : 'status'}
                    className={`mt-1.5 flex flex-wrap items-center gap-1.5 text-[11px] leading-relaxed ${
                      cwdDiag.tone === 'danger'
                        ? 'text-[var(--danger-ink)]'
                        : cwdDiag.tone === 'warn'
                          ? 'text-[var(--warn-ink)]'
                          : 'text-[var(--ok-ink)]'
                    }`}
                  >
                    {cwdDiag.tone === 'ok' ? (
                      cwdDiag.branch ? (
                        <GitBranch className="h-3 w-3 shrink-0" aria-hidden />
                      ) : (
                        <CheckCircle2 className="h-3 w-3 shrink-0" aria-hidden />
                      )
                    ) : (
                      <AlertTriangle className="h-3 w-3 shrink-0" aria-hidden />
                    )}
                    <span className="font-medium">{cwdDiag.text}</span>
                    {cwdDiag.branch && (
                      <code className="rounded-[4px] border border-[var(--border)] bg-[var(--surface-subtle)] px-1.5 py-px font-mono-num text-[10.5px] text-[var(--ink)]">
                        {cwdDiag.branch}
                      </code>
                    )}
                    {cwdDiag.displayPath && cwdDiag.tone === 'ok' && (
                      <span className="truncate font-mono-num text-[10.5px] text-[var(--ink-muted)]">
                        · {cwdDiag.displayPath}
                      </span>
                    )}
                  </p>
                ) : (
                  <p className="mt-1.5 text-[10.5px] leading-relaxed text-[var(--ink-muted)]">
                    {txt.fieldCwdHint}
                  </p>
                )
              )}
            </Field>

            {/* Provider Routing & Account Pin */}
            <div className="space-y-2.5">
              <span className="block text-[11px] text-[var(--ink-muted)]">{txt.fieldProvider}</span>
              <SegmentedControl
                ariaLabel={txt.fieldProvider}
                value={providerRoute}
                onChange={next => {
                  if (next !== providerRoute && next !== 'auto' && !accounts.some(a => a.id === accountId && a.provider === next)) {
                    setAccountId('');
                  }
                  setProviderRoute(next);
                }}
                options={[
                  { id: 'auto', label: txt.filterAuto },
                  { id: 'codex', label: 'Codex' },
                  { id: 'claude', label: 'Claude' },
                  { id: 'antigravity', label: 'Antigravity' },
                ]}
              />
              <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                <Field label={txt.fieldAccount}>
                  <select
                    value={accountId}
                    onChange={e => setAccountId(e.target.value)}
                    className={INPUT_CLS}
                    style={inputStyle}
                  >
                    <option value="">{txt.fieldAccountAny}</option>
                    {accountId && !matchingAccounts.some(a => a.id === accountId) && (
                      <option value={accountId} disabled>{t('고정 계정을 사용할 수 없음', 'Pinned account unavailable')}</option>
                    )}
                    {matchingAccounts.map(acc => (
                      <option key={acc.id} value={acc.id}>
                        {providerMeta(acc.provider).short} · {maskIdentity(acc.label, privacy)}
                      </option>
                    ))}
                  </select>
                </Field>
                <Field label={txt.fieldModel}>
                  <Input
                    value={model}
                    onChange={setModel}
                    placeholder={t('비워두면 CLI 기본 모델', 'Default CLI model if blank')}
                    className={`${INPUT_CLS} font-mono-num`}
                  />
                </Field>
              </div>
            </div>

            {/* Permission Mode */}
            <div className="space-y-2">
              <span className="block text-[11px] text-[var(--ink-muted)]">{txt.fieldPermission}</span>
              <SegmentedControl
                ariaLabel={txt.fieldPermission}
                value={permissionMode}
                onChange={next => {
                  setPermissionMode(next);
                  setWorktreeWriteConfirmed(false);
                }}
                options={[
                  { id: 'read_only', label: txt.permReadOnly },
                  { id: 'worktree_write', label: txt.permWorktree },
                ]}
              />
              {permissionMode === 'worktree_write' ? (
                <Notice tone="warn" className="mt-1">
                  <div className="flex items-start gap-2">
                    <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden />
                    <div className="min-w-0 flex-1">
                      <div className="font-bold">{txt.permWorktreeWarnTitle}</div>
                      <p className="mt-0.5 leading-relaxed">{txt.permWorktreeWarnBody}</p>
                      <label className="mt-2.5 flex cursor-pointer items-start gap-2 border-t border-dashed border-[var(--border)] pt-2 text-xs font-semibold text-[var(--ink)]">
                        <input
                          type="checkbox"
                          checked={worktreeWriteConfirmed}
                          onChange={e => {
                            setWorktreeWriteConfirmed(e.target.checked);
                            if (e.target.checked && formError) setFormError(null);
                          }}
                          disabled={presentationMode || saving}
                          className="mt-0.5 shrink-0"
                        />
                        <span>{txt.permWorktreeConfirmLabel}</span>
                      </label>
                    </div>
                  </div>
                </Notice>
              ) : (
                <p className="text-[11px] text-[var(--ink-muted)]">{txt.permReadOnlyDesc}</p>
              )}
            </div>

            {/* Zero-Injection Prompt */}
            <Field label={txt.fieldPrompt}>
              <textarea
                rows={4}
                value={maskPrompt ? '••••••' : prompt}
                onFocus={() => setEditingText('prompt')}
                onBlur={() => setEditingText(null)}
                onChange={e => { if (!maskPrompt) setPrompt(e.target.value); }}
                placeholder={t('격리 CLI에 전달할 프롬프트...', 'Prompt passed directly to isolated CLI...')}
                className={`${INPUT_CLS} font-mono-num leading-relaxed`}
                style={inputStyle}
                required
              />
              <span className="mt-1 flex items-center gap-1.5 text-[10.5px] text-[var(--ink-muted)]">
                <Shield className="h-3 w-3 shrink-0" aria-hidden />
                <span>{txt.zeroInjectionHint}</span>
              </span>
            </Field>

            {/* Schedule & Active Hours */}
            <div className="te-well space-y-3 p-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="te-label flex items-center gap-1.5">
                  <Clock className="h-3 w-3" aria-hidden />
                  <span>{txt.schedSection}</span>
                </span>
                <SegmentedControl
                  ariaLabel={txt.schedSection}
                  value={schedTab}
                  onChange={setSchedTab}
                  options={[
                    { id: 'cron', label: txt.schedCron },
                    { id: 'interval', label: txt.schedInterval },
                    { id: 'manual_only', label: txt.schedManual },
                  ]}
                />
              </div>

              {schedTab === 'cron' && (
                <div className="space-y-2">
                  {clock && <div className="grid grid-cols-2 gap-3">
                    <Field label={t('반복 요일', 'Repeat on')}>
                      <select className={INPUT_CLS} style={inputStyle} value={clock.day}
                        onChange={e => setCronExpr(`${clock.minute} ${clock.hour} * * ${e.target.value}`)}>
                        {clock.options.map(([id, kr, en]) => <option key={id} value={id}>{t(kr, en)}</option>)}
                      </select>
                    </Field>
                    <Field label={t('실행 시각', 'Run at')}>
                      <Input type="time" value={clock.time} required onChange={v => {
                        if (v) { const [h, m] = v.split(':').map(Number); setCronExpr(`${m} ${h} * * ${clock.day}`); }
                      }} />
                    </Field>
                  </div>}
                  <details key={clock ? 'clock' : 'custom'} open={!clock}>
                    <summary className="cursor-pointer text-xs text-[var(--ink-secondary)]">{t('직접 입력', 'Custom schedule')}</summary>
                  <Field label={txt.fieldCronExpr}>
                    <Input
                      value={cronExpr}
                      onChange={setCronExpr}
                      placeholder="0 9 * * 1-5"
                      className={`${INPUT_CLS} font-mono-num`}
                    />
                  </Field>
                  </details>
                  <div className="flex flex-wrap items-center gap-1.5">
                    {CRON_PRESETS.map(p => (
                      <button
                        key={p.expr}
                        type="button"
                        onClick={() => setCronExpr(p.expr)}
                        className="te-key cursor-pointer rounded-[4px] px-2 py-0.5 font-mono-num text-[10.5px] font-semibold"
                      >
                        {ko ? p.labelKo : p.labelEn} ({p.expr})
                      </button>
                    ))}
                  </div>
                </div>
              )}

              {schedTab === 'interval' && (
                <div className="space-y-2">
                  <Field label={txt.fieldIntervalMins}>
                    <Input
                      type="number"
                      min={5}
                      max={10080}
                      value={everyMins}
                      onChange={setEveryMins}
                      className={`${INPUT_CLS} font-mono-num`}
                    />
                  </Field>
                  <div className="flex flex-wrap items-center gap-1.5">
                    {INTERVAL_PRESETS.map(m => (
                      <button
                        key={m}
                        type="button"
                        onClick={() => setEveryMins(String(m))}
                        className="te-key cursor-pointer rounded-[4px] px-2 py-0.5 font-mono-num text-[10.5px] font-semibold"
                      >
                        {m >= 60 ? `${m / 60}h` : `${m}m`}
                      </button>
                    ))}
                  </div>
                </div>
              )}

              {slots > Number(maxRunsPerDay) && <div className="flex flex-wrap items-center gap-2 text-xs text-[var(--ink-secondary)]">
                <span>{t(`이 간격이면 하루 최대 ${slots}회 중 ${maxRunsPerDay}회까지만 실행합니다.`,
                  `The daily cap allows ${maxRunsPerDay} of up to ${slots} scheduled checks.`)}</span>
                {slots <= 96 && <button type="button" className="te-key rounded-md px-2 py-1" onClick={() => setMaxRunsPerDay(String(slots))}>
                  {t(`한도 ${slots}회로 변경`, `Set cap to ${slots}`)}</button>}
              </div>}
              <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                <Field label={txt.fieldTimezone}>
                  <input
                    list="nocap-bot-tz-list"
                    value={timezone}
                    onChange={e => setTimezone(e.target.value)}
                    className={`${INPUT_CLS} font-mono-num`}
                    style={inputStyle}
                  />
                  <datalist id="nocap-bot-tz-list">
                    {TZ_PRESETS.map(tz => (
                      <option key={tz} value={tz} />
                    ))}
                  </datalist>
                </Field>

                <div className="space-y-1.5 pt-1">
                  <label className="flex cursor-pointer items-center gap-2 text-xs font-medium text-[var(--ink)]">
                    <input
                      type="checkbox"
                      checked={useActiveHours}
                      onChange={e => setUseActiveHours(e.target.checked)}
                    />
                    <span>{txt.fieldActiveHours}</span>
                  </label>
                  {useActiveHours && (
                    <div className="flex items-center gap-1.5 font-mono-num text-xs">
                      <select
                        aria-label={txt.fieldStartHour}
                        value={startHour}
                        onChange={e => setStartHour(Number(e.target.value))}
                        className="rounded-[5px] border px-2 py-1 text-xs"
                        style={inputStyle}
                      >
                        {HOURS.map(h => (
                          <option key={h} value={h}>{String(h).padStart(2, '0')}:00</option>
                        ))}
                      </select>
                      <span className="text-[var(--ink-muted)]">→</span>
                      <select
                        aria-label={txt.fieldEndHour}
                        value={endHour}
                        onChange={e => setEndHour(Number(e.target.value))}
                        className="rounded-[5px] border px-2 py-1 text-xs"
                        style={inputStyle}
                      >
                        {HOURS.map(h => (
                          <option key={h} value={h}>{String(h).padStart(2, '0')}:00</option>
                        ))}
                      </select>
                    </div>
                  )}
                </div>
              </div>

              {schedTab !== 'manual_only' && (
                <label className="flex cursor-pointer items-center gap-2 text-xs text-[var(--ink-secondary)]">
                  <input
                    type="checkbox"
                    checked={catchUpMissed}
                    onChange={e => setCatchUpMissed(e.target.checked)}
                  />
                  <span>{txt.fieldCatchUp}</span>
                </label>
              )}
            </div>

            {/* Quota Gate Policy */}
            <div className="te-well space-y-3 p-3">
              <span className="te-label flex items-center gap-1.5">
                <Gauge className="h-3 w-3" aria-hidden />
                <span>{txt.gateSection}</span>
              </span>

              <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-3">
                <Field label={txt.fieldMinSurplus}>
                  <Input type="number" min={1} max={95} value={minSurplus} onChange={setMinSurplus} className={`${INPUT_CLS} font-mono-num`} />
                </Field>
                <Field label={txt.fieldSafetyMargin}>
                  <Input type="number" min={0} max={90} value={safetyMargin} onChange={setSafetyMargin} className={`${INPUT_CLS} font-mono-num`} />
                </Field>
                <Field label={txt.field5hHeadroom}>
                  <Input type="number" min={0} max={95} value={headroom5h} onChange={setHeadroom5h} className={`${INPUT_CLS} font-mono-num`} />
                </Field>
                <Field label={txt.fieldMaxQuotaAge}>
                  <Input type="number" min={1} max={1440} value={maxAgeMins} onChange={setMaxAgeMins} className={`${INPUT_CLS} font-mono-num`} />
                </Field>
                <Field label={txt.fieldMaxRunsDay}>
                  <Input type="number" min={1} max={96} value={maxRunsPerDay} onChange={setMaxRunsPerDay} className={`${INPUT_CLS} font-mono-num`} />
                </Field>
                <Field label={txt.fieldMaxSpendDay}>
                  <Input
                    type="number"
                    min={0}
                    step="0.5"
                    value={maxDailySpend}
                    onChange={setMaxDailySpend}
                    placeholder="—"
                    className={`${INPUT_CLS} font-mono-num`}
                  />
                </Field>
              </div>

              <Field label={txt.fieldTriggerMode}>
                <select
                  value={triggerTab}
                  onChange={e => setTriggerTab(e.target.value as TriggerTab)}
                  className={INPUT_CLS}
                  style={inputStyle}
                >
                  <option value="schedule_only">{txt.triggerScheduleOnly}</option>
                  <option value="idle_5h">{txt.triggerIdle5h}</option>
                  <option value="expiring_banked_reset">{txt.triggerBankedReset}</option>
                  <option value="expiring_api_credit">{txt.triggerApiCredit}</option>
                </select>
              </Field>

              {triggerTab === 'expiring_banked_reset' && (
                <Field label={txt.fieldWithinHours}>
                  <Input type="number" min={1} max={168} value={withinHours} onChange={setWithinHours} className={`${INPUT_CLS} font-mono-num`} />
                </Field>
              )}

              {triggerTab === 'expiring_api_credit' && (
                <div className="grid grid-cols-2 gap-2.5">
                  <Field label={txt.fieldWithinDays}>
                    <Input type="number" min={1} max={31} value={withinDays} onChange={setWithinDays} className={`${INPUT_CLS} font-mono-num`} />
                  </Field>
                  <Field label={txt.fieldMinRemainingUsd}>
                    <Input type="number" min={0} step="1" value={minRemUsd} onChange={setMinRemUsd} className={`${INPUT_CLS} font-mono-num`} />
                  </Field>
                </div>
              )}

              <div className="grid grid-cols-1 gap-2 border-t border-dashed border-[var(--border)] pt-2.5 sm:grid-cols-2">
                <Field label={txt.fieldTimeoutSecs}>
                  <Input type="number" min={15} max={1800} value={timeoutSecs} onChange={setTimeoutSecs} className={`${INPUT_CLS} font-mono-num`} />
                </Field>
                <div className="space-y-1.5 pt-1 text-xs text-[var(--ink-secondary)]">
                  <label className="flex cursor-pointer items-center gap-2">
                    <input type="checkbox" checked={notifyNeedsYou} onChange={e => setNotifyNeedsYou(e.target.checked)} />
                    <span>{txt.fieldNotifyNeedsYou}</span>
                  </label>
                  <label className="flex cursor-pointer items-center gap-2">
                    <input type="checkbox" checked={notifySuccess} onChange={e => setNotifySuccess(e.target.checked)} />
                    <span>{txt.fieldNotifySuccess}</span>
                  </label>
                  <label className="flex cursor-pointer items-center gap-2">
                    <input type="checkbox" checked={allowManual} onChange={e => setAllowManual(e.target.checked)} />
                    <span>{txt.fieldAllowManual}</span>
                  </label>
                </div>
              </div>
            </div>
          </div>

          {/* Right Column: Live Quota Gate Simulator */}
          <aside className="space-y-3 lg:col-span-5">
            <div className="bento-card space-y-3 p-3.5">
              <div className="flex items-start justify-between gap-2">
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-1.5">
                    <HardwareLed
                      tone={simLoading ? 'signal' : simResult?.admitted ? 'ok' : 'warn'}
                      size="xs"
                    />
                    <span className="te-label">{txt.simTitle}</span>
                  </div>
                  <p className="mt-1 text-[11px] leading-relaxed text-[var(--ink-muted)]">
                    {txt.simSubtitle}
                  </p>
                </div>
                <button
                  type="button"
                  onClick={() => void runSimulation(draftRequest)}
                  disabled={simLoading}
                  className="te-key inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-[5px] px-2 py-1 text-[11px] font-semibold disabled:opacity-45"
                >
                  <RefreshCw className={`h-3 w-3 ${simLoading ? 'animate-spin' : ''}`} aria-hidden />
                  <span>{txt.btnSimulate}</span>
                </button>
              </div>

              {simError && (
                <Notice tone="warn" className="mt-0">
                  {simError}
                </Notice>
              )}

              {simResult && (
                <>
                  {/* Overall Verdict Banner */}
                  <div
                    data-tone={simResult.admitted ? 'ok' : 'warn'}
                    className="te-chip space-y-1 rounded-[6px] border p-2.5 text-xs"
                  >
                    <div className="flex items-center gap-1.5 font-mono-num font-bold">
                      {simResult.admitted ? (
                        <CheckCircle2 className="h-3.5 w-3.5 shrink-0" aria-hidden />
                      ) : (
                        <ShieldAlert className="h-3.5 w-3.5 shrink-0" aria-hidden />
                      )}
                      <span>{gateResultLabel(simResult, lang)}</span>
                    </div>

                    {simResult.admitted && simResult.selected_provider && (
                      <div className="font-mono-num text-[11px]">
                        {txt.simSelectedAccount}:{' '}
                        <strong>
                          {providerMeta(simResult.selected_provider).name}
                          {simResult.selected_account_label
                            ? ` · ${maskIdentity(simResult.selected_account_label, privacy)}`
                            : ''}
                        </strong>
                      </div>
                    )}

                    {!simResult.admitted && simResult.deny_reason && (
                      <div className="space-y-0.5 text-[11px]">
                        {simResult.deny_reason === 'no_matching_accounts' && simResult.candidates.length > 0 ? (
                          <div>{txt.otherAccountSignedIn}</div>
                        ) : (
                          <>
                            <div className="font-semibold">{gateDenyLabel(simResult.deny_reason, lang)}</div>
                            <div className="opacity-90">{gateDenyDetail(simResult.deny_reason, lang)}</div>
                          </>
                        )}
                      </div>
                    )}
                  </div>

                  {/* Next Scheduled Runs */}
                  {simResult.next_scheduled_runs && simResult.next_scheduled_runs.length > 0 && (
                    <div className="te-well space-y-1.5 p-2.5">
                      <div className="te-label">{txt.simNextSchedules}</div>
                      <ul className="space-y-1 font-mono-num text-[11px] text-[var(--ink-secondary)]">
                        {simResult.next_scheduled_runs.slice(0, 3).map(iso => (
                          <li key={iso} className="flex items-center justify-between gap-2">
                            <span>{formatShortDate(iso, lang, true)}</span>
                            <span className="text-[var(--ink-muted)]">
                              <Countdown iso={iso} lang={lang} />
                            </span>
                          </li>
                        ))}
                      </ul>
                    </div>
                  )}

                  {/* Candidate Account Breakdown */}
                  <div className="space-y-2">
                    <div className="te-label">{txt.simCandidates}</div>
                    {simResult.candidates.length === 0 ? (
                      <div className="te-well px-3 py-4 text-center font-mono-num text-[11px] text-[var(--ink-muted)]">
                        {txt.simNoCandidates}
                      </div>
                    ) : (
                      <div className="max-h-[340px] space-y-2 overflow-y-auto pr-0.5">
                        {simResult.candidates.map(cand => {
                          const floor = cand.protected_pct + cand.safety_margin_pct;
                          const pin = Math.min(100, floor + minSurplusNum);
                          const isSelected = simResult.selected_account_id === cand.account_id && cand.admitted;
                          const pMeta = providerMeta(cand.provider);

                          return (
                            <div
                              key={cand.account_id}
                              data-active={isSelected ? 'true' : undefined}
                              className="bento-card space-y-1.5 p-2.5"
                            >
                              <div className="flex flex-wrap items-center justify-between gap-1.5">
                                <div className="flex min-w-0 items-center gap-1.5">
                                  <HardwareLed tone={cand.admitted ? 'ok' : 'warn'} size="xs" />
                                  <span
                                    data-provider={cand.provider}
                                    className="te-provider-chip inline-flex items-center gap-1 rounded-[4px] border px-1.5 py-0.2 font-mono-num text-[10px] font-semibold"
                                  >
                                    <span className="te-provider-mark" aria-hidden="true" />
                                    <span>{pMeta.short}</span>
                                  </span>
                                  <span className="truncate text-xs font-semibold text-[var(--ink)]">
                                    {maskIdentity(cand.label, privacy)}
                                  </span>
                                </div>
                                <ToneChip tone={cand.admitted ? 'ok' : 'warn'}>
                                  {cand.admitted
                                    ? txt.simCandidatePass
                                    : cand.deny_reason
                                      ? gateDenyLabel(cand.deny_reason, lang)
                                      : txt.simCandidateDeny}
                                </ToneChip>
                              </div>

                              <LedMeter
                                pct={cand.remaining_pct}
                                provider={cand.provider}
                                protectedPct={floor}
                                pacePin={pin}
                                height="sm"
                              />

                              <div className="grid grid-cols-3 gap-1 pt-0.5 font-mono-num text-[10px] text-[var(--ink-secondary)] sm:grid-cols-5">
                                <div>
                                  <span className="text-[var(--ink-muted)]">{txt.simColRem} </span>
                                  <strong className="text-[var(--ink)]">
                                    {cand.remaining_pct != null ? `${Math.round(cand.remaining_pct)}%` : '—'}
                                  </strong>
                                </div>
                                <div>
                                  <span className="text-[var(--ink-muted)]">{txt.simColFloor} </span>
                                  <span>{Math.round(floor)}%</span>
                                </div>
                                <div>
                                  <span className="text-[var(--ink-muted)]">{txt.simColSurplus} </span>
                                  <strong className={cand.admitted ? 'text-[var(--ok-ink)]' : 'text-[var(--warn-ink)]'}>
                                    {cand.surplus_pct != null
                                      ? `${cand.surplus_pct >= 0 ? '+' : ''}${Math.round(cand.surplus_pct)}%`
                                      : '—'}
                                  </strong>
                                </div>
                                <div>
                                  <span className="text-[var(--ink-muted)]">{txt.simCol5h} </span>
                                  <span>
                                    {cand.session_5h_remaining_pct != null
                                      ? `${Math.round(cand.session_5h_remaining_pct)}%`
                                      : '—'}
                                  </span>
                                </div>
                                <div>
                                  <span className="text-[var(--ink-muted)]">{txt.simColAge} </span>
                                  <span>{formatAgeSecs(cand.quota_age_secs, lang)}</span>
                                </div>
                              </div>

                              {!privacy && (() => {
                                const detailText = ko
                                  ? cand.admitted
                                    ? cand.surplus_pct != null
                                      ? `통과: 보호+마진 대비 잉여 +${Math.round(cand.surplus_pct)}%`
                                      : null
                                    : cand.deny_reason
                                      ? cand.deny_reason === 'no_matching_accounts'
                                        ? txt.otherAccountSignedIn
                                        : gateDenyDetail(cand.deny_reason, lang)
                                      : null
                                  : cand.detail || null;
                                return detailText ? (
                                  <div className="truncate font-mono-num text-[10px] text-[var(--ink-muted)]" title={detailText}>
                                    {detailText}
                                  </div>
                                ) : null;
                              })()}
                            </div>
                          );
                        })}
                      </div>
                    )}
                  </div>
                </>
              )}
            </div>
          </aside>
        </fieldset>

        <footer className="flex shrink-0 items-center justify-between gap-2 border-t border-dashed border-[var(--border)] bg-[var(--surface-subtle)] px-5 py-3">
          <label className="flex cursor-pointer items-center gap-2 text-xs font-semibold text-[var(--ink)]">
            <input
              type="checkbox"
              checked={enabled}
              onChange={e => setEnabled(e.target.checked)}
              disabled={presentationMode || saving}
            />
            <span>{enabled ? txt.metricArmed : txt.btnPause}</span>
            {pauseTarget && pauseTarget.pending_needs_you_count > 0 && (
              <span className="font-normal text-[var(--warn-ink)]">
                {t(`저장하면 결정 대기 ${pauseTarget.pending_needs_you_count}건이 만료됩니다.`,
                  `Saving expires ${pauseTarget.pending_needs_you_count} item(s) waiting for your decision.`)}
              </span>
            )}
          </label>

          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={() => requestClose()}
              disabled={saving}
              className="te-key cursor-pointer rounded-[6px] px-3 py-1.5 text-xs font-semibold text-[var(--ink-secondary)] disabled:opacity-45"
            >
              {txt.btnCancel}
            </button>
            <button
              type="submit"
              disabled={presentationMode || saving || pickingFolder || needsWorktreeAck}
              title={
                presentationMode
                  ? txt.demoReadOnlyBanner
                  : needsWorktreeAck
                    ? txt.permWorktreeConfirmRequired
                    : undefined
              }
              className="te-key-primary inline-flex cursor-pointer items-center gap-1.5 rounded-[6px] px-4 py-1.5 text-xs font-bold disabled:cursor-not-allowed disabled:opacity-45"
            >
              {saving && <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden />}
              <span>{isEdit ? txt.btnSaveUpdate : txt.btnSaveCreate}</span>
            </button>
          </div>
        </footer>
      </form>
      {confirmPause && pauseTarget && (
        <BotPauseDialog
          bot={pauseTarget}
          lang={lang}
          onClose={() => setConfirmPause(false)}
          onConfirm={() => { setConfirmPause(false); void handleSubmit(true); }}
        />
      )}
    </ModalShell>
  );
}
