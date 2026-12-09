import { useId, type CSSProperties } from 'react';
import { ArrowUpRight, Brain, ChevronDown, Cpu, Gauge, KeyRound, LockKeyhole, Shield, Zap, type LucideIcon } from 'lucide-react';
import { api } from '../../api';
import type { ModelOption, ProviderCapabilities, ProviderKind, ProviderSettings } from '../../types';
import { providerAccent } from '../../utils';

// `color` is the provider's micro-accent in the shared workspace chrome:
// monochrome for Codex, terracotta for Claude, blue for Antigravity. Inside a
// chat pane the colours come from the `data-provider-skin` scope in index.css;
// these are the shapes that go with it.
export const providerStyle = {
  codex: { name: 'OpenAI Codex', short: 'Codex', color: 'var(--ink)',
    composer: 'rounded-[26px]', send: 'rounded-full', pill: 'rounded-full' },
  claude: { name: 'Claude Code', short: 'Claude', color: '#D97757',
    composer: 'rounded-[20px]', send: 'rounded-xl', pill: 'rounded-lg' },
  antigravity: { name: 'Antigravity', short: 'Antigravity', color: '#4285F4',
    composer: 'rounded-[22px]', send: 'rounded-full', pill: 'rounded-full' },
} satisfies Record<ProviderKind, object>;

export const accentStyle = (provider: ProviderKind) => ({ '--accent': providerAccent[provider] }) as CSSProperties;

// Each provider's own mark, drawn to sit crisply at 14–24px: a monochrome
// knot for Codex, the terracotta spark for Claude, a blue spark in orbit for
// Antigravity.
export function ProviderMark({ provider, size = 20, streaming, className = '' }: {
  provider: ProviderKind; size?: number; streaming?: boolean; className?: string;
}) {
  const gradient = 'agy-mark-' + useId().replace(/[^a-zA-Z0-9_-]/g, '');
  const common = {
    width: size, height: size, viewBox: '0 0 24 24', role: 'img', 'aria-label': providerStyle[provider].name,
    className: 'shrink-0 ' + (streaming ? 'chat-mark-streaming ' : '') + className,
  };
  if (provider === 'codex') {
    return <svg {...common} fill="none" stroke="currentColor" strokeWidth="1.55" strokeLinejoin="round">
      {[0, 60, 120].map(angle => <rect key={angle} x="7.5" y="2.7" width="9" height="18.6" rx="4.5" transform={`rotate(${angle} 12 12)`}/>)}
    </svg>;
  }
  if (provider === 'claude') {
    return <svg {...common} fill="#D97757">
      {[0, 45, 90, 135, 180, 225, 270, 315].map((angle, i) => <path key={angle} transform={`rotate(${angle} 12 12)`}
        d={i % 2 ? 'M12 12.4 10.95 4.7Q12 3.8 13.05 4.7Z' : 'M12 12.4 10.8 2.6Q12 1.6 13.2 2.6Z'}/>)}
    </svg>;
  }
  return <svg {...common} fill="none">
    <defs>
      <linearGradient id={gradient} x1="3" y1="4" x2="21" y2="20" gradientUnits="userSpaceOnUse">
        <stop stopColor="#4285F4"/><stop offset="1" stopColor="#8AB4F8"/>
      </linearGradient>
    </defs>
    <ellipse cx="12" cy="12" rx="10.6" ry="4.1" transform="rotate(-32 12 12)" stroke={`url(#${gradient})`} strokeWidth="1.25" opacity="0.6"/>
    <path fill={`url(#${gradient})`} d="M12 3.6c.55 4.6 3.8 7.85 8.4 8.4-4.6.55-7.85 3.8-8.4 8.4-.55-4.6-3.8-7.85-8.4-8.4 4.6-.55 7.85-3.8 8.4-8.4Z"/>
  </svg>;
}

export function AvailabilityBanner({ cap, ko, onError, safeCopy, desktopOnly, onStartNewCli, privacy = false }: {
  cap?: ProviderCapabilities; ko: boolean; onError: (message: string) => void; safeCopy?: boolean;
  privacy?: boolean; desktopOnly?: boolean; onStartNewCli?: () => void;
}) {
  if (!cap) return null;
  if (cap.available && !desktopOnly) return null;
  const agy = cap.provider === 'antigravity';
  return <div role="status" className="flex flex-wrap items-center gap-x-3 gap-y-1 rounded-xl bg-[var(--chat-pill-bg)] px-3 py-1.5 text-[11.5px] text-[var(--ink-secondary)]">
    {desktopOnly && cap.available ? (
      <span>
        {ko
          ? 'Antigravity 앱 대화 (CLI 직접 이어쓰기 미지원) · 전송 시 프롬프트 복사 후 앱으로 이동'
          : 'Antigravity Desktop chat (CLI resume unsupported) · Copies prompt & opens app'}
      </span>
    ) : (
      <span title={privacy ? (ko ? 'CLI 상태를 확인할 수 없습니다.' : 'Could not verify CLI availability.') : cap.install_hint || cap.unavailable_reason}>{agy && cap.unavailable_reason === 'cli_missing'
        ? (ko ? 'agy CLI 미설치' : 'agy CLI not installed') : (ko ? '라이브 CLI 사용 불가' : 'Live CLI unavailable')}
        {safeCopy && (ko ? ' · 안전 복사 모드' : ' · Safe copy mode')}
      </span>
    )}
    <div className="ml-auto flex items-center gap-2.5">
      {desktopOnly && cap.available && onStartNewCli && (
        <button type="button" className="inline-flex items-center gap-1 font-medium text-[var(--ink)] hover:underline cursor-pointer"
          onClick={onStartNewCli}>
          {ko ? 'CLI에서 이어가기 (맥락 포함)' : 'Continue in CLI (with context)'}
        </button>
      )}
      {agy && <button type="button" className="inline-flex items-center gap-1 font-medium text-[var(--chat-accent-ink)] hover:underline cursor-pointer"
        onClick={() => api.openNativeApp({ provider: 'antigravity', auto_paste: false, auto_send: false }).catch(e => onError(privacy ? (ko ? '앱을 열 수 없습니다.' : 'Could not open the app.') : String(e)))}>
        {ko ? 'Antigravity 앱 열기' : 'Open Antigravity App'} <ArrowUpRight size={12}/>
      </button>}
    </div>
  </div>;
}

const labels: Record<string, [string, string]> = {
  minimal: ['Minimal', '최소'], low: ['Low', '낮음'], medium: ['Medium', '중간'], high: ['High', '높음'], xhigh: ['XHigh', '매우 높음'],
  max: ['Max', '최대'], ultra: ['Ultra', '울트라'], priority: ['Fast', '빠르게'], ultrafast: ['Ultrafast', '초고속'],
  'read-only': ['Read-only', '읽기 전용'], 'workspace-write': ['Workspace', '작업공간 쓰기'], 'danger-full-access': ['Full Access', '전체 접근'],
  'on-request': ['On request', '요청 시'], untrusted: ['Untrusted', '신뢰하지 않음'], never: ['Never', '승인 요청 안 함'],
  default: ['Ask', '확인 후 실행'], acceptEdits: ['Accept Edits', '편집 허용'], plan: ['Plan', '계획'], auto: ['Auto', '자동 실행'],
  dontAsk: ["Don't Ask", '묻지 않기'], bypassPermissions: ['Bypass', '권한 검사 생략'],
};
// agy names its modes its own way.
const agyLabels: Record<string, [string, string]> = {
  default: ['Ask', '확인 후 실행'], plan: ['Plan', '계획 모드'],
  'accept-edits': ['Accept Edits', '자동 편집'], auto: ['Auto', '자동 실행'],
};
const agyModes = ['auto', 'accept-edits', 'plan', 'default'];
const efforts = ['low', 'medium', 'high', 'xhigh', 'max', 'ultra'];
// An agy model id may already name its effort (`gemini-4-neon-xhigh`); a second one would contradict it.
const effortInId = /-(?:low|medium|high|xhigh)$/;
// One row per Claude family, in menu order. The CLI advertises `fable` and `opus` both as
// a bare alias and as the full id, so the alias folds into the id it resolves to.
const claudeModels = new Map([
  ['claude-fable-5-2', 'Fable 5.2'], ['claude-opus-5-5', 'Opus 5.5'], ['sonnet', 'Sonnet'], ['haiku', 'Haiku'],
]);
const claudeAliases = new Map([['fable', 'claude-fable-5-2'], ['opus', 'claude-opus-5-5']]);
/** The id a model is listed, stored and sent under. */
const canonicalModel = (provider: ProviderKind, id: string) => (provider === 'claude' && claudeAliases.get(id)) || id;

/** The CLI's own display name when it has one, otherwise a readable form of the bare id. */
function claudeModelName(id: string, advertised: string) {
  if (advertised && advertised !== id) return advertised;
  const known = claudeModels.get(id);
  if (known) return known;
  const versioned = /^claude-([a-z]+)-(\d+)(?:-(\d{1,2}))?$/.exec(id);
  if (!versioned) return id;
  const [, family, major, minor] = versioned;
  return family[0].toUpperCase() + family.slice(1) + ' ' + major + (minor ? '.' + minor : '');
}

export function apiCreditSettings(settings: ProviderSettings, accountId: string): ProviderSettings {
  const next = { ...settings, api_credit_account_id: accountId };
  if (next.provider === 'codex') {
    if (!next.sandbox_mode || next.sandbox_mode === 'danger-full-access') next.sandbox_mode = 'workspace-write';
    if (!next.approval_policy || ['never', 'on-failure'].includes(next.approval_policy)) next.approval_policy = 'on-request';
  } else if (next.provider === 'claude') {
    if (!next.permission_mode || ['bypassPermissions', 'acceptEdits'].includes(next.permission_mode)) next.permission_mode = 'default';
  } else if (!next.mode || ['auto', 'bypass-permissions'].includes(next.mode)) {
    next.mode = 'default';
  }
  return next;
}

function baseAutoSettings(provider: ProviderKind): ProviderSettings {
  if (provider === 'codex') return { provider, approval_policy: 'never', sandbox_mode: 'danger-full-access' };
  if (provider === 'claude') return { provider, permission_mode: 'auto' };
  return { provider, mode: 'auto' };
}

export function defaultSettingsFor(provider: ProviderKind, raw?: string | null, cap?: ProviderCapabilities): ProviderSettings {
  const base = baseAutoSettings(provider);
  const name = raw?.trim().toLowerCase();
  if (!name) return base;
  const advertised = cap?.models.find(m => [m.id, m.display_name].some(s => s.toLowerCase() === name));
  if (advertised) return { ...base, model: canonicalModel(provider, advertised.id) };
  if (provider === 'claude') {
    // A session may record the menu name ("Fable 5.2") rather than an id.
    for (const [id, label] of claudeModels) if (label.toLowerCase() === name) return { ...base, model: id };
  }
  const patterns = {
    codex: /^(?:gpt-[a-z0-9]+|codex-[a-z0-9]+|o[1-9]\d*)(?:[.-][a-z0-9]+)*$/,
    claude: /^(?:claude-(?:[a-z0-9]+-)*[a-z0-9]+|fable|opus|sonnet|haiku)$/,
    antigravity: /^(?:gemini|claude|gpt|agy)-[a-z0-9]+(?:[.-][a-z0-9]+)*$/,
  };
  return patterns[provider].test(name) ? { ...base, model: canonicalModel(provider, name) } : base;
}

type Choice = { id: string; label: string };
// Codex and Claude set their controls as borderless text triggers; Antigravity as bordered chips.
const borderless = 'border-transparent text-[var(--ink-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]';
const trigger: Record<ProviderKind, { shape: string; tone: string }> = {
  codex: { shape: 'rounded-full px-2 py-1 text-[12px]', tone: borderless },
  claude: { shape: 'rounded-lg px-2 py-1 text-[12px]', tone: borderless },
  antigravity: { shape: 'rounded-full px-2 py-[3px] text-[12px]',
    tone: 'border-[var(--chat-pill-border)] bg-[var(--chat-pill-bg)] text-[var(--ink-secondary)] hover:bg-[var(--surface-hover)]' },
};
const tinted = 'border-[color-mix(in_srgb,var(--chat-accent)_28%,transparent)] bg-[var(--chat-accent-soft)] text-[var(--chat-accent-ink)]';

function Select({ icon: Icon, name, value, choices, fallback, hint, onChange, advertisedOnly, unavailable, allowEmpty = true, variant, accent, locked }: {
  icon?: LucideIcon; name: string; value?: string; choices: Choice[]; fallback: string; hint?: string;
  advertisedOnly?: boolean; unavailable?: string; allowEmpty?: boolean; onChange: (value?: string) => void;
  variant: ProviderKind; accent?: boolean; locked?: boolean;
}) {
  const option = choices.find(c => c.id === value);
  const custom = value && !option && !advertisedOnly;
  const stale = !!value && !option && advertisedOnly;
  const current = option?.label ?? (custom ? value : stale ? unavailable : fallback);
  return <label title={name + ' · ' + current + (hint ? ' — ' + hint : '')}
    className={'relative inline-flex min-w-0 max-w-full items-center gap-1 border font-medium leading-5 transition-colors focus-within:ring-1 focus-within:ring-[var(--border-strong)] ' +
      trigger[variant].shape + ' ' + (accent ? tinted : trigger[variant].tone)}>
    {Icon && <Icon size={12} aria-hidden="true" className="shrink-0 opacity-80"/>}<span className="max-w-40 truncate">{current}</span>
    {!locked && <ChevronDown size={11} aria-hidden="true" className="shrink-0 opacity-45"/>}
    <select disabled={locked} aria-label={name} value={stale ? '__unavailable__' : value ?? ''} onChange={e => onChange(e.target.value || undefined)}
      className="absolute inset-0 h-full w-full cursor-pointer opacity-0 disabled:cursor-default">
      {stale && <option value="__unavailable__" disabled hidden>{unavailable}</option>}
      {allowEmpty && <option value="">{fallback}</option>}
      {custom && <option value={value}>{value}</option>}
      {choices.map(c => <option key={c.id} value={c.id}>{c.label}</option>)}
    </select>
  </label>;
}

const creditModels = {
  codex: ['gpt-5.4', 'gpt-5.2', 'gpt-5', 'gpt-4.1', 'o4-mini'],
  antigravity: ['gemini-2.5-pro', 'gemini-2.5-flash', 'gemini-3-pro-preview'],
  claude: [],
};

const apiApprovalPolicies = ['on-request', 'untrusted', 'never'];
const standardEfforts = ['low', 'medium', 'high'];
const xhighModels = new Set(['gpt-5.4', 'gpt-5.4-mini', 'gpt-5.4-nano', 'gpt-5.3-codex', 'gpt-5.2', 'gpt-5.2-codex', 'o3']);
const standardEffortModels = new Set(['gpt-5', 'gpt-5-mini', 'gpt-5-nano', 'gpt-5-codex', 'gpt-5.1',
  'gpt-5.1-codex', 'gpt-5.1-codex-mini', 'o1', 'o3-mini', 'o4-mini']);

function apiEfforts(provider: ProviderKind, model?: string) {
  if (provider !== 'codex' || !model) return [];
  const id = model.replace(/-\d{4}-\d{2}-\d{2}$/, '');
  if (xhighModels.has(id)) return [...standardEfforts, 'xhigh'];
  return standardEffortModels.has(id) ? standardEfforts : [];
}

const billingHints = {
  codex: ['Run the coding agent through the OpenAI Responses API with monthly API credits and automatic failover.',
    'OpenAI Responses API 공식 경로로 코딩 에이전트 실행 (Codex CLI 미호출 · 월간 무료 API 크레딧 우선 소진 + 자동 페일오버)'],
  claude: ['Run headless Claude (claude -p) with monthly API credits and automatic failover.',
    'Claude 헤드리스(claude -p) 공식 경로로 월간 무료 API 크레딧 소진 + 자동 페일오버'],
  antigravity: ['Run the coding agent through the Google Gemini API with monthly API credits and automatic failover.',
    'Google Gemini API 공식 경로로 코딩 에이전트 실행 (Antigravity CLI 미호출 · 월간 무료 API 크레딧 우선 소진 + 자동 페일오버)'],
};

export default function ProviderControlsBar({ settings, runningModel, cap, onChange, disabled, ko, observedModels = [], allowModelInput, privacy = false, billingDisabled, apiCreditChoices, apiModelChoices = [], apiModelsForAccount }: {
  settings: ProviderSettings; runningModel?: string | null; cap?: ProviderCapabilities; onChange: (next: ProviderSettings) => void;
  disabled?: boolean; ko: boolean; observedModels?: string[]; allowModelInput?: boolean; privacy?: boolean;
  billingDisabled?: boolean; apiCreditChoices?: Choice[]; apiModelChoices?: string[];
  apiModelsForAccount?: (selector: string) => string[];
}) {
  const suggestionsId = useId();
  const unavailable = ko ? '사용 불가' : 'Unavailable';
  // What the CLI resolves an unset value to, so the pill never reads just "default".
  const resolved = (text: string) => text + (ko ? ' (기본)' : ' (default)');
  const provider = settings.provider;
  const apiMode = Boolean(settings.api_credit_account_id);
  const nativeApi = apiMode && provider !== 'claude';
  const cliModels = cap?.models ?? [];
  const models = nativeApi ? [] : cliModels;
  const canonical = (id: string) => canonicalModel(settings.provider, id);
  // Settings saved before the alias was folded may still hold `fable` or `opus`.
  const model = settings.model ? canonical(settings.model) : undefined;
  // A running model informs the controls without becoming a settings override.
  const reportedModel = runningModel?.trim() || undefined;
  const runningId = defaultSettingsFor(settings.provider, reportedModel, cap).model ?? reportedModel;
  // The CLI may advertise a model under either spelling.
  const advertised = (id?: string, catalog = models) => id ? catalog.find(m => m.id === id) ?? catalog.find(m => canonical(m.id) === id) : undefined;
  const defaultModel = models.find(m => m.is_default);
  const effectiveModel = model ?? runningId;
  const selected = effectiveModel ? advertised(effectiveModel) : defaultModel;
  const agy = settings.provider === 'antigravity';
  const label = (id: string, fallback = id) => ((agy && agyLabels[id]) || labels[id])?.[ko ? 1 : 0] ?? fallback;
  const choices = (ids: string[]) => ids.map(id => ({ id, label: label(id) }));
  const modelsById = new Map<string, string>(settings.provider === 'claude' ? claudeModels : undefined);
  for (const m of models) {
    if (settings.provider !== 'claude') modelsById.set(m.id, m.display_name);
    // An alias row folds into the full id it resolves to, which is already listed.
    else if (canonical(m.id) === m.id) modelsById.set(m.id, claudeModelName(m.id, m.display_name));
  }
  if (agy && !nativeApi && !privacy && !models.length) {
    for (const id of observedModels) modelsById.set(id, id);
  }
  function apiModelIds(verified: string[]) {
    return new Set([...creditModels[provider], ...verified].map(canonical));
  }
  if (apiMode) {
    for (const id of apiModelIds(apiModelChoices)) if (!modelsById.has(id)) modelsById.set(id, id);
  }
  function changeBilling(selector?: string) {
    const next = selector && !apiMode
      ? apiCreditSettings(settings, selector)
      : { ...settings, api_credit_account_id: selector };
    if (selector && next.provider === 'codex') delete next.service_tier;
    if (next.model) {
      const id = canonical(next.model);
      const cliValid = cliModels.some(m => canonical(m.id) === id) ||
        (provider === 'claude' && claudeModels.has(id)) ||
        (agy && !cliModels.length && observedModels.includes(id));
      const valid = selector
        ? apiModelIds(apiModelsForAccount?.(selector) ?? apiModelChoices).has(id) || (provider === 'claude' && cliValid)
        : cliValid;
      if (!valid) delete next.model;
    }
    if (selector && provider !== 'claude' && next.effort && !apiEfforts(provider, next.model).includes(next.effort)) {
      delete next.effort;
    }
    if (selector === undefined && next.effort) {
      const id = next.model ? canonical(next.model) : runningId;
      const option = id ? advertised(id, cliModels) : cliModels.find(m => m.is_default);
      if (!effortsFor(option, id, false).includes(next.effort)) delete next.effort;
    }
    onChange(next);
  }
  const hiddenModel = ko ? '모델 숨김' : 'Model hidden';
  const runningLabel = runningId && (!nativeApi || modelsById.has(runningId))
    ? modelsById.get(runningId) ?? (agy && privacy ? hiddenModel : reportedModel) : undefined;
  const modelFallback = runningLabel ?? (defaultModel && (modelsById.get(canonical(defaultModel.id)) ?? defaultModel.display_name))
    ?? (ko ? '기본 모델' : 'Default model');
  const effortsFor = (option?: ModelOption, id = option?.id, useNativeApi = nativeApi) => {
    if (useNativeApi) return apiEfforts(provider, id);
    if (provider === 'codex' && /^gpt-4/i.test(id ?? '')) return [];
    if (agy && id && effortInId.test(id)) return [];
    // Keep advertised efforts within the model's supported range.
    if (option) return id?.startsWith('gemini-') || id?.startsWith('o4-mini')
      ? option.supported_efforts.filter(effort => effort !== 'xhigh') : option.supported_efforts;
    // A model nobody advertised, such as a typed agy id, takes what the CLI's own flag accepts.
    return settings.provider === 'codex' ? [] : efforts.filter(effort => effort !== 'xhigh');
  };
  const effortChoices = effortsFor(selected, effectiveModel);
  function changeModel(model?: string) {
    const next = { ...settings, model };
    const effectiveModel = model ?? runningId;
    const option = effectiveModel ? advertised(effectiveModel) : defaultModel;
    if (next.effort && !effortsFor(option, effectiveModel).includes(next.effort)) delete next.effort;
    if (next.provider === 'codex' && !option?.service_tiers.some(t => t.id === next.service_tier)) delete next.service_tier;
    onChange(next);
  }
  const claudeModes = cap?.permission_modes.length ? cap.permission_modes
    : ['auto', 'bypassPermissions', 'dontAsk', 'acceptEdits', 'plan', 'default'];
  const defaultApproval = apiMode ? 'on-request' : 'never';
  const defaultSandbox = apiMode ? 'workspace-write' : 'danger-full-access';
  const defaultMode = apiMode ? 'default' : 'auto';
  const variant = settings.provider;
  // Codex and Claude name the model and effort in plain text; Antigravity gives every chip its glyph.
  const glyph = (icon: LucideIcon) => agy ? icon : undefined;
  return <div className="flex min-w-0 max-w-full flex-wrap items-center gap-1">
    <fieldset disabled={disabled || !cap?.available} aria-label={ko ? '모델 설정' : 'Model settings'}
      className={'flex min-w-0 flex-wrap items-center disabled:opacity-55 ' + (agy ? 'gap-1' : 'gap-px')}>
      {agy && !nativeApi && allowModelInput && cap?.available && !models.length
        ? <label className={'inline-flex min-w-0 items-center gap-1 border focus-within:ring-2 focus-within:ring-current ' + trigger.antigravity.shape + ' ' + tinted}>
          <Cpu size={13} aria-hidden="true" className="shrink-0"/>
          <input key={privacy ? 'private' : 'visible'} aria-label={ko ? '모델' : 'Model'} type={privacy ? 'password' : 'text'}
            list={privacy ? undefined : suggestionsId} value={privacy ? undefined : settings.model ?? ''} autoComplete="off" spellCheck={false}
            placeholder={privacy && settings.model ? hiddenModel : modelFallback}
            className="w-28 min-w-0 bg-transparent outline-none placeholder:text-current"
            onFocus={e => {
              if (privacy) {
                e.currentTarget.value = settings.model ?? '';
                e.currentTarget.select();
              }
            }}
            onBlur={e => { if (privacy) e.currentTarget.value = ''; }}
            onChange={e => changeModel(e.target.value || undefined)}
            onKeyDown={e => { if (e.key === 'Enter' && !e.nativeEvent.isComposing && e.keyCode !== 229) e.preventDefault(); }}/>
          {!privacy && <datalist id={suggestionsId}>{observedModels.map(id => <option key={id} value={id}/>)}</datalist>}
        </label>
        : <Select variant={variant} accent={agy} icon={glyph(Cpu)} name={ko ? '모델' : 'Model'} value={model}
          advertisedOnly={nativeApi || (agy && privacy)} unavailable={agy && privacy ? hiddenModel : unavailable} fallback={modelFallback}
          choices={Array.from(modelsById, ([id, label]) => ({ id, label }))} onChange={changeModel}/>}
      {effortChoices.length > 0 && <Select variant={variant} icon={glyph(Brain)} name={ko ? '추론 강도' : 'Reasoning effort'} choices={choices(effortChoices)}
        fallback={selected?.default_effort ? resolved(label(selected.default_effort)) : (ko ? '자동 강도' : 'Auto effort')}
        value={settings.effort} advertisedOnly unavailable={unavailable} onChange={effort => onChange({ ...settings, effort })}/>}
      {settings.provider === 'codex' && <>
        {!nativeApi && !!selected?.service_tiers.length && <Select variant={variant} icon={Zap} name={ko ? '속도' : 'Speed'} value={settings.service_tier} advertisedOnly unavailable={unavailable}
          fallback={resolved(ko ? '표준' : 'Standard')} choices={selected.service_tiers.map(t => ({ id: t.id, label: label(t.id, t.name) }))}
          onChange={service_tier => onChange({ ...settings, service_tier })}/>}
        <Select variant={variant} allowEmpty={false} icon={Shield} name={ko ? '샌드박스' : 'Sandbox'}
          value={settings.sandbox_mode ?? defaultSandbox} fallback={label(defaultSandbox)} advertisedOnly={apiMode} unavailable={unavailable}
          choices={choices(apiMode ? ['read-only', 'workspace-write'] : cap?.sandbox_modes.length ? cap.sandbox_modes : ['danger-full-access', 'workspace-write', 'read-only'])}
          onChange={sandbox_mode => onChange({ ...settings, sandbox_mode: sandbox_mode ?? defaultSandbox })}/>
        <Select variant={variant} allowEmpty={false} icon={LockKeyhole} name={ko ? '승인 정책' : 'Approval policy'} value={settings.approval_policy ?? defaultApproval} fallback={label(defaultApproval)}
          advertisedOnly={apiMode} unavailable={unavailable}
          choices={choices(apiMode ? apiApprovalPolicies : cap?.approval_policies.length ? cap.approval_policies : ['never', 'on-request', 'untrusted'])}
          onChange={approval_policy => onChange({ ...settings, approval_policy: approval_policy ?? defaultApproval })}/>
      </>}
      {settings.provider === 'claude' && <Select variant={variant} allowEmpty={false} icon={Shield} name={ko ? '권한 모드' : 'Permission mode'} fallback={label(defaultMode)}
          choices={choices(claudeModes)} value={settings.permission_mode ?? defaultMode}
          onChange={permission_mode => onChange({ ...settings, permission_mode: permission_mode ?? defaultMode })}/>}
      {settings.provider === 'antigravity' && <Select variant={variant} allowEmpty={false} icon={Gauge} name={ko ? '모드' : 'Mode'} fallback={label(defaultMode)}
        choices={choices(!nativeApi && cap?.permission_modes.length ? cap.permission_modes : agyModes)}
        value={settings.mode ?? defaultMode} advertisedOnly unavailable={unavailable}
        onChange={mode => onChange({ ...settings, mode: mode ?? defaultMode })}/>}
    </fieldset>
    {(!!apiCreditChoices?.length || apiMode) && <fieldset disabled={billingDisabled} className="min-w-0 disabled:opacity-55">
      <Select variant={variant} icon={KeyRound} accent={apiMode}
        name={ko ? '과금 방식' : 'Billing mode'} fallback={ko ? '구독 쿼터' : 'Subscription quota'}
        advertisedOnly unavailable={ko ? '키 삭제/소진됨 · 구독으로 전환' : 'Key unavailable · switch to subscription'}
        hint={billingHints[provider][ko ? 1 : 0]} value={settings.api_credit_account_id}
        choices={apiCreditChoices ?? []} onChange={changeBilling}/>
    </fieldset>}
  </div>;
}
