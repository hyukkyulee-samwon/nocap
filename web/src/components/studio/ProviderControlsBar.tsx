import { memo, useId, useMemo, type CSSProperties, type ReactNode } from 'react';
import { ArrowUpRight, Brain, ChevronDown, Cpu, Gauge, KeyRound, LockKeyhole, Shield, Zap, type LucideIcon } from 'lucide-react';
import { api } from '../../api';
import type { ModelOption, ProviderCapabilities, ProviderKind, ProviderSettings } from '../../types';
import { providerAccent } from '../../utils';

export const providerStyle = {
  codex: { name: 'OpenAI Codex', short: 'Codex', color: 'var(--provider-codex)', composer: 'rounded-[10px]', send: 'rounded-[7px]', pill: 'rounded-[5px]' },
  claude: { name: 'Claude Code', short: 'Claude', color: 'var(--provider-claude)', composer: 'rounded-[10px]', send: 'rounded-[7px]', pill: 'rounded-[5px]' },
  antigravity: { name: 'Antigravity', short: 'Antigravity', color: 'var(--provider-antigravity)', composer: 'rounded-[10px]', send: 'rounded-[7px]', pill: 'rounded-[5px]' },
} satisfies Record<ProviderKind, object>;
export const accentStyle = (provider: ProviderKind) => ({ '--accent': providerAccent[provider] }) as CSSProperties;

export const ProviderMark = memo(function ProviderMark({ provider, size = 20, streaming, className = '' }: { provider: ProviderKind; size?: number; streaming?: boolean; className?: string }) {
  const grad = 'agy-mark-' + useId().replace(/[^a-zA-Z0-9_-]/g, '');
  const common = { width: size, height: size, viewBox: '0 0 24 24', role: 'img' as const, 'aria-label': providerStyle[provider].name, className: `shrink-0 ${streaming ? 'chat-mark-streaming ' : ''}${className}` };
  if (provider === 'codex') return <svg {...common} fill="none" stroke="currentColor" strokeWidth="1.55" strokeLinejoin="round">{[0, 60, 120].map(a => <rect key={a} x="7.5" y="2.7" width="9" height="18.6" rx="4.5" transform={`rotate(${a} 12 12)`}/>)}</svg>;
  if (provider === 'claude') return <svg {...common} fill="var(--provider-claude-mark, #D97757)">{[0, 45, 90, 135, 180, 225, 270, 315].map((a, i) => <path key={a} transform={`rotate(${a} 12 12)`} d={i % 2 ? 'M12 12.4 10.95 4.7Q12 3.8 13.05 4.7Z' : 'M12 12.4 10.8 2.6Q12 1.6 13.2 2.6Z'}/>)}</svg>;
  return <svg {...common} fill="none">
    <defs><linearGradient id={grad} x1="3" y1="4" x2="21" y2="20" gradientUnits="userSpaceOnUse"><stop stopColor="var(--provider-antigravity-mark, #4285F4)"/><stop offset="1" stopColor="var(--provider-antigravity-mark-end, #8AB4F8)"/></linearGradient></defs>
    <ellipse cx="12" cy="12" rx="10.6" ry="4.1" transform="rotate(-32 12 12)" stroke={`url(#${grad})`} strokeWidth="1.25" opacity="0.6"/>
    <path fill={`url(#${grad})`} d="M12 3.6c.55 4.6 3.8 7.85 8.4 8.4-4.6.55-7.85 3.8-8.4 8.4-.55-4.6-3.8-7.85-8.4-8.4 4.6-.55 7.85-3.8 8.4-8.4Z"/>
  </svg>;
});

export function AvailabilityBanner({ cap, ko, onError, safeCopy, desktopOnly, onStartNewCli, privacy = false }: {
  cap?: ProviderCapabilities; ko: boolean; onError: (message: string) => void; safeCopy?: boolean; privacy?: boolean; desktopOnly?: boolean; onStartNewCli?: () => void;
}) {
  if (!cap || (cap.available && !desktopOnly)) return null;
  const t = (k: string, e: string) => (ko ? k : e), agy = cap.provider === 'antigravity', link = 'inline-flex cursor-pointer items-center gap-1 font-medium hover:underline';
  return <div role="status" className="flex flex-wrap items-center gap-x-3 gap-y-1 rounded-[7px] border border-[var(--chat-pill-border)] bg-[var(--chat-pill-bg)] px-3 py-1.5 text-[11.5px] text-[var(--ink-secondary)]">
    {desktopOnly && cap.available ? <span>{t('Antigravity 앱 대화 (CLI 직접 이어쓰기 미지원) · 전송 시 프롬프트 복사 후 앱으로 이동', 'Antigravity Desktop chat (CLI resume unsupported) · Copies prompt & opens app')}</span>
      : <span title={privacy ? t('CLI 상태를 확인할 수 없습니다.', 'Could not verify CLI availability.') : cap.install_hint || cap.unavailable_reason}>
        {agy && cap.unavailable_reason === 'cli_missing' ? t('agy CLI 미설치', 'agy CLI not installed') : t('라이브 CLI 사용 불가', 'Live CLI unavailable')}{safeCopy && t(' · 안전 복사 모드', ' · Safe copy mode')}
      </span>}
    <div className="ml-auto flex items-center gap-2.5">
      {desktopOnly && cap.available && onStartNewCli && <button type="button" className={`${link} text-[var(--ink)]`} onClick={onStartNewCli}>{t('CLI에서 이어가기 (맥락 포함)', 'Continue in CLI (with context)')}</button>}
      {agy && <button type="button" className={`${link} text-[var(--chat-accent-ink)]`} onClick={() => api.openNativeApp({ provider: 'antigravity', auto_paste: false, auto_send: false }).catch(e => onError(privacy ? t('앱을 열 수 없습니다.', 'Could not open app.') : String(e)))}>
        {t('Antigravity 앱 열기', 'Open Antigravity App')} <ArrowUpRight size={12}/>
      </button>}
    </div>
  </div>;
}

const LABELS: Record<string, [string, string]> = {
  minimal: ['Minimal', '최소'], low: ['Low', '낮음'], medium: ['Medium', '중간'], high: ['High', '높음'], xhigh: ['XHigh', '매우 높음'],
  max: ['Max', '최대'], ultra: ['Ultra', '울트라'], priority: ['Fast', '빠르게'], fast: ['Fast', '빠르게'], ultrafast: ['Ultrafast', '초고속'], flex: ['Flex', '유연'],
  'read-only': ['Read-only', '읽기 전용'], 'workspace-write': ['Workspace', '작업공간 쓰기'], 'danger-full-access': ['Full Access', '전체 접근'],
  'on-request': ['On request', '요청 시'], untrusted: ['Untrusted', '신뢰하지 않음'], never: ['Never', '승인 요청 안 함'],
  default: ['Ask', '확인 후 실행'], acceptEdits: ['Accept Edits', '편집 허용'], plan: ['Plan', '계획'], auto: ['Auto', '자동 실행'],
  dontAsk: ["Don't Ask", '묻지 않기'], bypassPermissions: ['Bypass', '권한 검사 생략'],
  persistent: ['Persistent', '지속'], manual: ['Manual', '수동'],
};
const AGY_LABELS: Record<string, [string, string]> = { default: ['Ask', '확인 후 실행'], plan: ['Plan', '계획 모드'], 'accept-edits': ['Accept Edits', '자동 편집'], auto: ['Auto', '자동 실행'] };
const LISTS = {
  agyModes: ['auto', 'accept-edits', 'plan', 'default'], claudeModes: ['bypassPermissions', 'auto', 'dontAsk', 'acceptEdits', 'plan', 'default'],
  sandbox: ['danger-full-access', 'workspace-write', 'read-only'], approval: ['never', 'on-request', 'untrusted'],
  apiSandbox: ['read-only', 'workspace-write'], apiApproval: ['on-request', 'untrusted', 'never'],
  efforts: ['low', 'medium', 'high', 'xhigh', 'max'], stdEfforts: ['low', 'medium', 'high'], xhighEfforts: ['low', 'medium', 'high', 'xhigh'],
};
const EFFORT_IN_ID = /-(?:minimal|low|medium|high|xhigh|max)$/i;
/** Claude's 1M-context tag: `claude-opus-5-6[1m]`, `opus[1m]`. */
const untagged = (id: string) => id.replace(/\[1m\]$/i, '');
/** Codex sends Fast as `priority`, so a saved `fast` is that tier when the model lists only the wire name. */
const tierIn = (tiers: ModelOption['service_tiers'], saved?: string) =>
  saved === 'fast' && !tiers.some(tier => tier.id === 'fast') && tiers.some(tier => tier.id === 'priority') ? 'priority' : saved;
const CLAUDE_MODELS = new Map([['claude-fable-5-2', 'Fable 5.2'], ['claude-opus-5-6', 'Opus 5.6'], ['claude-sonnet-5-6', 'Sonnet 5.6'], ['haiku', 'Haiku']]);
const CLAUDE_ALIASES = new Map([['fable', 'claude-fable-5-2'], ['opus', 'claude-opus-5-6'], ['sonnet', 'claude-sonnet-5-6']]);
/** Highest to lowest; the same order the backend uses to clamp a saved effort to what the model supports. */
const EFFORT_LADDER = ['persistent', 'ultra', 'max', 'xhigh', 'high', 'medium', 'low', 'minimal'];
/** The effort a saved preference resolves to: itself, the nearest lower one, else the lowest one supported. */
function effectiveEffort(saved: string, supported: readonly string[], fallback?: string | null): string | undefined {
  if (!supported.length) return undefined;
  if (supported.includes(saved)) return saved;
  const rank = EFFORT_LADDER.indexOf(saved);
  if (rank < 0) return fallback ?? undefined;
  return EFFORT_LADDER.slice(rank + 1).find(e => supported.includes(e))
    ?? EFFORT_LADDER.slice(0, rank).reverse().find(e => supported.includes(e))
    ?? fallback ?? undefined;
}
// Frozen alias → versioned-ID rewrites only apply when the Mac has not advertised a live catalog that
// already lists the alias itself (so `opus` stays `opus` and tracks whatever Opus the CLI now resolves).
// A catalog that lists only some other version of that family wins over the frozen ID.
const canonicalModel = (provider: ProviderKind, id: string, live?: readonly ModelOption[]): string => {
  const base = untagged(id);
  if (provider === 'claude' && base !== id) return live?.some(m => m.id === id) ? id : canonicalModel(provider, base, live) + '[1m]';
  const frozen = provider === 'claude' && !live?.some(m => m.id === id) ? CLAUDE_ALIASES.get(id) : undefined;
  if (!frozen || live?.some(m => m.id === frozen)) return frozen ?? id;
  return live?.find(m => m.id.startsWith(`claude-${id}-`))?.id ?? frozen;
};
function claudeModelName(id: string, advertised: string): string {
  if (advertised && advertised !== id) return advertised;
  const base = untagged(id); if (base !== id) return `${claudeModelName(base, '')} (1M)`;
  const known = CLAUDE_MODELS.get(id); if (known) return known;
  const m = /^claude-([a-z]+)-(\d+)(?:-(\d{1,2}))?$/.exec(id);
  return m ? `${m[1][0].toUpperCase()}${m[1].slice(1)} ${m[2]}${m[3] ? '.' + m[3] : ''}` : id;
}

const BASE_AUTO: Record<ProviderKind, ProviderSettings> = {
  codex: { provider: 'codex', approval_policy: 'never', sandbox_mode: 'danger-full-access' },
  claude: { provider: 'claude', permission_mode: 'bypassPermissions' },
  antigravity: { provider: 'antigravity', mode: 'auto' },
};
const MODEL_PATTERNS: Record<ProviderKind, RegExp> = {
  codex: /^(?:gpt-[a-z0-9]+|codex-[a-z0-9]+|o[1-9]\d*)(?:[.-][a-z0-9]+)*$/,
  claude: /^(?:claude-(?:[a-z0-9]+-)*[a-z0-9]+|fable|opus|sonnet|haiku)(?:\[1m\])?$/,
  antigravity: /^(?:gemini|claude|gpt|agy)-[a-z0-9]+(?:[.-][a-z0-9]+)*$/,
};

export function apiCreditSettings(settings: ProviderSettings, accountId: string): ProviderSettings {
  const next: ProviderSettings = { ...settings, api_credit_account_id: accountId };
  if (next.provider === 'codex') {
    if (!next.sandbox_mode || next.sandbox_mode === 'danger-full-access') next.sandbox_mode = 'workspace-write';
    if (!next.approval_policy || ['never', 'on-failure'].includes(next.approval_policy)) next.approval_policy = 'on-request';
  } else if (next.provider === 'claude') {
    if (!next.permission_mode || ['auto', 'acceptEdits', 'bypassPermissions', 'dontAsk'].includes(next.permission_mode)) next.permission_mode = 'default';
  } else if (!next.mode || ['auto', 'accept-edits', 'bypass-permissions'].includes(next.mode)) next.mode = 'default';
  return next;
}

export function defaultSettingsFor(provider: ProviderKind, raw?: string | null, cap?: ProviderCapabilities): ProviderSettings {
  const base: ProviderSettings = { ...BASE_AUTO[provider] }, name = raw?.trim().toLowerCase();
  if (!name) return base;
  const adv = cap?.models.find(m => m.id.toLowerCase() === name || m.display_name.toLowerCase() === name);
  if (adv) return { ...base, model: canonicalModel(provider, adv.id, cap?.models) };
  if (provider === 'claude' && !cap?.models.length) for (const [id, lbl] of CLAUDE_MODELS) if (lbl.toLowerCase() === name) return { ...base, model: id };
  return MODEL_PATTERNS[provider].test(name) ? { ...base, model: canonicalModel(provider, name, cap?.models) } : base;
}

type Choice = { id: string; label: string };
const BORDERLESS = 'border-transparent text-[var(--ink-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]';
const TRIGGER: Record<ProviderKind, { shape: string; tone: string }> = {
  codex: { shape: 'rounded-[5px] px-2 py-1 text-[11.5px]', tone: BORDERLESS },
  claude: { shape: 'rounded-[5px] px-2 py-1 text-[11.5px]', tone: BORDERLESS },
  antigravity: { shape: 'rounded-[5px] px-2 py-[3px] text-[11.5px]', tone: 'border-[var(--chat-pill-border)] bg-[var(--chat-pill-bg)] text-[var(--ink-secondary)] hover:bg-[var(--surface-hover)]' },
};
const TINTED = 'border-[color-mix(in_srgb,var(--chat-accent)_28%,transparent)] bg-[var(--chat-accent-soft)] text-[var(--chat-accent-ink)]';

const Select = memo(function Select({ icon: Icon, name, value, choices, fallback, emptyLabel, hint, onChange, advertisedOnly, unavailable, allowEmpty = true, variant, accent, locked, ko = false }: {
  icon?: LucideIcon; name: string; value?: string; choices: Choice[]; fallback: string; emptyLabel?: string; hint?: string; advertisedOnly?: boolean; unavailable?: string; allowEmpty?: boolean;
  onChange: (value?: string) => void; variant: ProviderKind; accent?: boolean; locked?: boolean; ko?: boolean;
}) {
  const opt = choices.find(c => c.id === value), custom = !!value && !opt && !advertisedOnly, stale = !!value && !opt && advertisedOnly;
  const customLabel = custom ? (LABELS[value]?.[ko ? 1 : 0] ?? value) : undefined;
  const current = opt?.label ?? (custom ? customLabel : stale ? unavailable : fallback);
  return <label title={`${name} · ${current}${hint ? ' — ' + hint : ''}`}
    className={`relative inline-flex min-w-0 max-w-full items-center gap-1 border font-medium leading-5 transition-colors focus-within:ring-1 focus-within:ring-[var(--border-strong)] ${TRIGGER[variant].shape} ${accent ? TINTED : TRIGGER[variant].tone}`}>
    {Icon && <Icon size={12} aria-hidden="true" className="shrink-0 opacity-80"/>}<span className="max-w-40 truncate">{current}</span>
    {!locked && <ChevronDown size={11} aria-hidden="true" className="shrink-0 opacity-45"/>}
    <select disabled={locked} aria-label={name} value={stale ? '__unavailable__' : value ?? ''} onChange={e => onChange(e.target.value || undefined)} className="absolute inset-0 h-full w-full cursor-pointer opacity-0 disabled:cursor-default">
      {stale && <option value="__unavailable__" disabled hidden>{unavailable}</option>}
      {allowEmpty && <option value="">{emptyLabel ?? fallback}</option>}
      {custom && <option value={value}>{LABELS[value]?.[ko ? 1 : 0] ?? value}</option>}
      {choices.map(c => <option key={c.id} value={c.id}>{c.label}</option>)}
    </select>
  </label>;
});

const CLIS = Object.keys(providerStyle) as ProviderKind[];
/** Which CLI carries this chat on. */
export const CliPicker = memo(function CliPicker({ provider, capabilities, disabled, ko, onSwitch, stopsTurn }: {
  provider: ProviderKind; capabilities: ProviderCapabilities[]; disabled?: boolean; stopsTurn?: boolean; ko: boolean; onSwitch: (next: ProviderKind) => void;
}) {
  const name = ko ? '이 대화를 이어갈 CLI' : 'CLI for this chat', missing = (id: ProviderKind) => id !== provider && capabilities.find(c => c.provider === id)?.available === false;
  const warning = stopsTurn ? (ko ? '현재 답변 중단' : 'Stops current reply') : '';
  return <label title={`${name} · ${providerStyle[provider].short}${warning ? ' · ' + warning : ''}`}
    className={`relative inline-flex shrink-0 items-center gap-1 border font-medium leading-5 transition-colors focus-within:ring-1 focus-within:ring-[var(--border-strong)] ${TRIGGER[provider].shape} ${TRIGGER[provider].tone} ${disabled ? 'opacity-55' : ''}`}>
    <ProviderMark provider={provider} size={13}/><span className="composer-cli-name">{providerStyle[provider].short}</span><ChevronDown size={11} aria-hidden="true" className="shrink-0 opacity-45"/>
    <select disabled={disabled} aria-label={name} value={provider} onChange={e => onSwitch(e.target.value as ProviderKind)} className="absolute inset-0 h-full w-full cursor-pointer opacity-0 disabled:cursor-default">
      {CLIS.map(id => <option key={id} value={id} disabled={missing(id)}>{providerStyle[id].short}{missing(id) ? (ko ? ' (사용 불가)' : ' (unavailable)') : id !== provider && warning ? ' · ' + warning : ''}</option>)}
    </select>
  </label>;
});

const CREDIT_MODELS: Record<ProviderKind, string[]> = { codex: ['gpt-5.4', 'gpt-5.2', 'gpt-5', 'gpt-4.1', 'o4-mini'], antigravity: ['gemini-2.5-pro', 'gemini-2.5-flash', 'gemini-3-pro-preview'], claude: [] };
const EMPTY_STR: string[] = [], EMPTY_MODELS: ModelOption[] = [], EMPTY_CHOICES: Choice[] = [];
// Mirrors default_studio_model in api_credits.rs for the selected account.
export function apiDefaultModel(provider: 'codex' | 'antigravity', verified: string[] = EMPTY_STR) {
  const preferred = provider === 'codex' ? ['gpt-5.4', 'gpt-5.2', 'gpt-5', 'gpt-4.1', 'gpt-4o'] : CREDIT_MODELS.antigravity;
  const allowed = (id: string) => !/-(pro|tts|audio|image|live|realtime|search)|deep-research/i.test(id);
  for (const id of preferred) if (verified.includes(id)) return id;
  for (const id of preferred) {
    const variant = verified.find(v => v.startsWith(id + '-') && allowed(v.slice(id.length)));
    if (variant) return variant;
  }
  return verified.find(allowed) ?? verified[0] ?? preferred[0];
}
export const codexApiDefault = (verified?: string[]) => apiDefaultModel('codex', verified);
export const apiEfforts = (provider: ProviderKind, model?: string, saved?: string) => {
  if (provider === 'antigravity') {
    const id = model?.trim().replace(/^models\//, '');
    if (id && (!/^gemini-(2\.5-|3|4)/.test(id) || /-(image|tts|audio|live)/.test(id))) return EMPTY_STR;
    const levels = id?.includes('-flash') ? LISTS.stdEfforts : LISTS.xhighEfforts;
    // A saved desktop Minimal has its own Gemini budget (512 tokens), so it isn't clamped to Low.
    return saved === 'minimal' ? ['minimal', ...levels] : levels;
  }
  if (provider !== 'codex') return EMPTY_STR;
  const id = model?.trim() || codexApiDefault(), version = /^gpt-(\d+)(?:\.(\d+))?(?:-|$)/.exec(id);
  if (/^(o[134]|codex-mini)(?:-|$)/.test(id)) return LISTS.stdEfforts;
  if (!version || +version[1] < 5 || id.includes('-chat')) return EMPTY_STR;
  return +version[1] > 5 || +version[2] >= 2 || id.startsWith('gpt-5.1-codex-max') ? LISTS.xhighEfforts : LISTS.stdEfforts;
};
const BILLING_HINTS: Record<ProviderKind, [string, string]> = {
  codex: ['OpenAI Responses API with monthly API credits & auto-failover.', 'OpenAI Responses API (월간 무료 API 크레딧 우선 소진 + 자동 페일오버)'],
  claude: ['Headless Claude (claude -p) with monthly API credits & auto-failover.', 'Claude 헤드리스(claude -p) · 월간 무료 API 크레딧 + 자동 페일오버'],
  antigravity: ['Google Gemini API with monthly API credits & auto-failover.', 'Google Gemini API (월간 무료 API 크레딧 우선 소진 + 자동 페일오버)'],
};

export default memo(function ProviderControlsBar({
  settings, runningModel, cap, onChange, disabled, ko, observedModels = EMPTY_STR, allowModelInput,
  privacy = false, renderSecondary, billingDisabled, apiCreditChoices, apiModelChoices = EMPTY_STR, apiModelsForAccount, apiDefaultModels,
}: {
  settings: ProviderSettings; runningModel?: string | null; cap?: ProviderCapabilities; onChange: (next: ProviderSettings) => void;
  disabled?: boolean; ko: boolean; observedModels?: string[]; allowModelInput?: boolean; privacy?: boolean;
  renderSecondary?: (controls: ReactNode) => ReactNode;
  billingDisabled?: boolean; apiCreditChoices?: Choice[]; apiModelChoices?: string[]; apiModelsForAccount?: (selector: string) => string[]; apiDefaultModels?: string[];
}) {
  const t = (k: string, e: string) => (ko ? k : e), suggestionsId = useId(), provider = settings.provider, agy = provider === 'antigravity';
  const apiMode = Boolean(settings.api_credit_account_id), nativeApi = apiMode && provider !== 'claude';
  const cliModels = cap?.models ?? EMPTY_MODELS, models = nativeApi ? EMPTY_MODELS : cliModels;
  const canonical = (id: string) => canonicalModel(provider, id, cliModels);
  const label = (id: string, fb = id) => ((agy && AGY_LABELS[id]) || LABELS[id])?.[ko ? 1 : 0] ?? fb;
  const model = settings.model ? canonical(settings.model) : undefined, reportedModel = runningModel?.trim() || undefined;
  const runningId = defaultSettingsFor(provider, reportedModel, cap).model ?? reportedModel;
  const advertised = (id?: string, cat = models) => {
    if (!id) return undefined;
    const hit = cat.find(m => m.id === id) ?? cat.find(m => canonical(m.id) === id);
    if (hit) return hit;
    if (agy) {
      const eff = settings.effort || 'high';
      return cat.find(m => m.id === `${id}-${eff}`) ?? cat.find(m => m.id.startsWith(`${id}-`) && EFFORT_IN_ID.test(m.id));
    }
    if (provider !== 'claude') return undefined;
    // A running thread reports the resolved ID (claude-opus-5-6) while the live catalog lists the alias (opus).
    const name = claudeModelName(id, '');
    return name === id ? undefined : cat.find(m => claudeModelName(m.id, m.display_name) === name);
  };
  const defaultModel = models.find(m => m.is_default), effectiveModel = model ?? (nativeApi ? apiDefaultModel(provider, apiDefaultModels ?? apiModelChoices) : runningId);
  // A catalog that lists only the untagged model still says which efforts its 1M variant takes.
  const selected = effectiveModel ? advertised(effectiveModel) ?? advertised(untagged(effectiveModel)) : defaultModel;
  const taggedModel = provider === 'claude' && !privacy && model && untagged(model) !== model && !advertised(model) ? model : undefined;
  const { modelsById, modelChoices } = useMemo(() => {
    // Claude: a live catalog from the Mac is authoritative (new models show their advertised names);
    // the frozen CLAUDE_MODELS list is only an offline fallback.
    const map = new Map<string, string>(provider === 'claude' && !models.length ? CLAUDE_MODELS : undefined);
    for (const m of models) map.set(m.id, provider === 'claude' ? claudeModelName(m.id, m.display_name) : m.display_name);
    if (agy && !nativeApi && !privacy && !models.length) for (const id of observedModels) map.set(id, id);
    if (apiMode) for (const id of [...CREDIT_MODELS[provider], ...apiModelChoices].map(x => canonicalModel(provider, x, models))) if (!map.has(id)) map.set(id, id);
    if (taggedModel) { const base = map.get(untagged(taggedModel)); map.set(taggedModel, base ? `${base} (1M)` : claudeModelName(taggedModel, '')); }
    return { modelsById: map, modelChoices: Array.from(map, ([id, lbl]) => ({ id, label: lbl })) };
  }, [provider, models, agy, nativeApi, privacy, observedModels, apiMode, apiModelChoices, taggedModel]);
  const effortsFor = (opt?: ModelOption, id = opt?.id, useNative = nativeApi) => {
    if (useNative) return apiEfforts(provider, id, settings.effort);
    if ((provider === 'codex' && /^gpt-4/i.test(id ?? '')) || (agy && id && EFFORT_IN_ID.test(id))) return EMPTY_STR;
    if (opt) return id?.startsWith('o4-mini') ? opt.supported_efforts.filter(e => e !== 'xhigh') : opt.supported_efforts;
    return provider === 'codex' ? EMPTY_STR : LISTS.efforts;
  };
  const optLists = useMemo(() => {
    const toChoices = (ids: string[]) => ids.map(id => ({ id, label: label(id) }));
    return {
      effort: toChoices(effortsFor(selected, effectiveModel)), speed: (selected?.service_tiers ?? []).map(tier => ({ id: tier.id, label: label(tier.id, tier.name) })),
      sandbox: toChoices(apiMode ? LISTS.apiSandbox : cap?.sandbox_modes.length ? cap.sandbox_modes : LISTS.sandbox),
      approval: toChoices(apiMode ? LISTS.apiApproval : cap?.approval_policies.length ? cap.approval_policies : LISTS.approval),
      claudeMode: toChoices(cap?.permission_modes.length ? cap.permission_modes : LISTS.claudeModes),
      agyMode: toChoices(!nativeApi && cap?.permission_modes.length ? cap.permission_modes : LISTS.agyModes),
    };
  }, [selected, effectiveModel, apiMode, nativeApi, provider, agy, ko, settings.effort, cap?.sandbox_modes, cap?.approval_policies, cap?.permission_modes]);
  function changeBilling(selector?: string) {
    const next = selector && !apiMode ? apiCreditSettings(settings, selector) : { ...settings, api_credit_account_id: selector };
    if (selector && next.provider === 'codex') delete next.service_tier;
    if (next.model) {
      const id = canonical(next.model);
      const cliOk = cliModels.some(m => canonical(m.id) === id) || (provider === 'claude' && (CLAUDE_MODELS.has(untagged(id)) || cliModels.some(m => canonical(m.id) === untagged(id)))) || (agy && !cliModels.length && observedModels.includes(id));
      const apiSet = new Set([...CREDIT_MODELS[provider], ...(apiModelsForAccount?.(selector ?? '') ?? apiModelChoices)].map(canonical));
      if (!(selector ? apiSet.has(id) || (provider === 'claude' && cliOk) : cliOk)) delete next.model;
    }
    onChange(next); // The saved effort is a preference: it stays, and is only clamped for the models that need it.
  }
  function changeModel(nextModel?: string) {
    const next = { ...settings, model: nextModel }, eff = nextModel ?? runningId, opt = eff ? advertised(eff) : defaultModel;
    const tiers = opt?.service_tiers ?? [];
    if (next.provider === 'codex' && !tiers.some(tier => tier.id === tierIn(tiers, next.service_tier))) delete next.service_tier;
    onChange(next);
  }
  const unavailable = t('사용 불가', 'Unavailable'), hiddenModel = t('모델 숨김', 'Model hidden'), resolved = (s: string) => s + t(' (기본)', ' (default)');
  const runningOpt = runningId ? advertised(runningId) : undefined;
  const runningLabel = runningId && (!nativeApi || (modelsById.has(runningId) && runningId === effectiveModel))
    ? modelsById.get(runningId) ?? (runningOpt && modelsById.get(runningOpt.id)) ?? (privacy ? hiddenModel : provider === 'claude' ? claudeModelName(runningId, '') : reportedModel)
    : undefined;
  const defaultLabel = (defaultModel && (modelsById.get(canonical(defaultModel.id)) ?? defaultModel.display_name)) ?? t('기본 모델', 'Default model'), modelFallback = runningLabel ?? defaultLabel;
  // The empty option means "not pinned". While a model is pinned, the running one is that pin, so it says nothing about the default.
  const unpinned = model ? defaultLabel : modelFallback, unpinnedLabel = unpinned === model || modelChoices.some(c => c.label === unpinned) ? resolved(unpinned) : unpinned;
  const defApproval = apiMode ? 'on-request' : 'never', defSandbox = apiMode ? 'workspace-write' : 'danger-full-access', defMode = apiMode ? 'default' : provider === 'claude' ? 'bypassPermissions' : 'auto';
  const cliDefault = t('CLI 기본값', 'CLI default');
  const glyph = (icon: LucideIcon) => (agy ? icon : undefined);
  const savedEffort = settings.effort, effortName = t('추론 강도', 'Reasoning effort'), effortIds = optLists.effort.map(c => c.id);
  const clampedEffort = !!savedEffort && effortIds.length > 0 && !effortIds.includes(savedEffort);
  const usedEffort = clampedEffort ? effectiveEffort(savedEffort, effortIds, selected?.default_effort) : undefined;
  const effortHint = !savedEffort ? undefined
    : clampedEffort ? t(`저장된 '${label(savedEffort)}' 설정은 유지되며, 이 모델에서는 지원되는 강도로 자동 조정됩니다.`, `Your saved ${label(savedEffort)} preference is kept; this model uses the closest effort it supports.`)
    : t(`이 모델은 추론 강도를 사용하지 않습니다. 저장된 '${label(savedEffort)}' 설정은 유지됩니다.`, `This model does not use reasoning effort. Your saved ${label(savedEffort)} preference is kept.`);
  const secondary = <>
    <fieldset disabled={disabled || !cap?.available} aria-label={t('실행 설정', 'Execution settings')} className="flex min-w-0 flex-wrap items-center gap-1 disabled:opacity-55">
      {optLists.effort.length > 0 && <Select ko={ko} variant={provider} icon={glyph(Brain)} name={effortName} hint={clampedEffort ? effortHint : undefined} choices={optLists.effort} fallback={selected?.default_effort ? resolved(label(selected.default_effort)) : t('자동 강도', 'Auto effort')} value={savedEffort} advertisedOnly
        unavailable={usedEffort ? label(usedEffort) + t(' (자동 조정)', ' (clamped)') : t('자동 강도', 'Auto effort')} onChange={effort => onChange({ ...settings, effort })}/>}
      {!optLists.effort.length && savedEffort && <span title={effortHint} aria-label={`${effortName} · ${effortHint}`} className="inline-flex cursor-default items-center gap-1 px-2 py-1 text-[11px] leading-5 text-[var(--ink-muted)]">
        <Brain size={12} aria-hidden="true" className="shrink-0 opacity-60"/>{t('강도 미사용', 'Effort unused')}
      </span>}
      {provider === 'codex' && <>
        {!nativeApi && optLists.speed.length > 0 && <Select ko={ko} variant={provider} icon={Zap} name={t('속도', 'Speed')} value={tierIn(selected?.service_tiers ?? [], settings.service_tier)} advertisedOnly unavailable={unavailable} fallback={resolved(t('표준', 'Standard'))} choices={optLists.speed} onChange={service_tier => onChange({ ...settings, service_tier })}/>}
        <Select ko={ko} variant={provider} allowEmpty={!apiMode} icon={Shield} name={t('샌드박스', 'Sandbox')} value={apiMode ? (settings.sandbox_mode ?? defSandbox) : settings.sandbox_mode} fallback={apiMode ? label(defSandbox) : cliDefault} advertisedOnly={apiMode} unavailable={unavailable} choices={optLists.sandbox} onChange={sandbox_mode => onChange({ ...settings, sandbox_mode: apiMode ? (sandbox_mode ?? defSandbox) : sandbox_mode })}/>
        <Select ko={ko} variant={provider} allowEmpty={!apiMode} icon={LockKeyhole} name={t('승인 정책', 'Approval policy')} value={apiMode ? (settings.approval_policy ?? defApproval) : settings.approval_policy} fallback={apiMode ? label(defApproval) : cliDefault} advertisedOnly={apiMode} unavailable={unavailable} choices={optLists.approval} onChange={approval_policy => onChange({ ...settings, approval_policy: apiMode ? (approval_policy ?? defApproval) : approval_policy })}/>
      </>}
      {provider === 'claude' && <Select ko={ko} variant={provider} allowEmpty={!apiMode} icon={Shield} name={t('권한 모드', 'Permission mode')} fallback={apiMode ? label(defMode) : cliDefault} choices={optLists.claudeMode} value={apiMode ? (settings.permission_mode ?? defMode) : settings.permission_mode} onChange={permission_mode => onChange({ ...settings, permission_mode: apiMode ? (permission_mode ?? defMode) : permission_mode })}/>}
      {agy && <Select ko={ko} variant={provider} allowEmpty={!apiMode} icon={Gauge} name={t('모드', 'Mode')} fallback={apiMode ? label(defMode) : cliDefault} choices={optLists.agyMode} value={apiMode ? (settings.mode ?? defMode) : settings.mode} advertisedOnly unavailable={unavailable} onChange={mode => onChange({ ...settings, mode: apiMode ? (mode ?? defMode) : mode })}/>}
    </fieldset>
    {(!!apiCreditChoices?.length || apiMode) && <fieldset disabled={billingDisabled} className="min-w-0 disabled:opacity-55">
      <Select ko={ko} variant={provider} icon={KeyRound} accent={apiMode} name={t('과금 방식', 'Billing mode')} fallback={t('구독 쿼터', 'Subscription quota')} unavailable={t('키 삭제/소진됨 · 구독으로 전환', 'Key unavailable · switch to subscription')} advertisedOnly hint={BILLING_HINTS[provider][ko ? 1 : 0]} value={settings.api_credit_account_id} choices={apiCreditChoices ?? EMPTY_CHOICES} onChange={changeBilling}/>
    </fieldset>}
  </>;
  return <div className={renderSecondary ? 'flex min-w-0 flex-1 items-center gap-1' : 'flex min-w-0 max-w-full flex-wrap items-center gap-1'}>
    <fieldset disabled={disabled || !cap?.available} aria-label={t('모델 설정', 'Model settings')} className="flex min-w-0 max-w-full items-center disabled:opacity-55">
      {agy && !nativeApi && allowModelInput && cap?.available && !models.length ? (
        <label className={`inline-flex min-w-0 items-center gap-1 border focus-within:ring-2 focus-within:ring-current ${TRIGGER.antigravity.shape} ${TINTED}`}>
          <Cpu size={13} aria-hidden="true" className="shrink-0"/>
          <input key={privacy ? 'private' : 'visible'} aria-label={t('모델', 'Model')} type={privacy ? 'password' : 'text'} list={privacy ? undefined : suggestionsId}
            value={privacy ? undefined : settings.model ?? ''} autoComplete="off" spellCheck={false} placeholder={privacy && settings.model ? hiddenModel : modelFallback}
            className="w-28 min-w-0 bg-transparent outline-none placeholder:text-current"
            onFocus={e => { if (privacy) { e.currentTarget.value = settings.model ?? ''; e.currentTarget.select(); } }}
            onBlur={e => { if (privacy) e.currentTarget.value = ''; }} onChange={e => changeModel(e.target.value || undefined)}
            onKeyDown={e => { if (e.key === 'Enter' && !e.nativeEvent.isComposing && e.keyCode !== 229) e.preventDefault(); }}/>
          {!privacy && <datalist id={suggestionsId}>{observedModels.map(id => <option key={id} value={id}/>)}</datalist>}
        </label>
      ) : <Select ko={ko} variant={provider} accent={agy} icon={glyph(Cpu)} name={t('모델', 'Model')} value={model ? (advertised(model)?.id ?? model) : undefined} advertisedOnly={nativeApi || privacy} unavailable={privacy ? hiddenModel : unavailable} fallback={modelFallback} emptyLabel={unpinnedLabel} choices={modelChoices} onChange={changeModel}/>}
    </fieldset>
    {renderSecondary ? renderSecondary(secondary) : secondary}
  </div>;
});
