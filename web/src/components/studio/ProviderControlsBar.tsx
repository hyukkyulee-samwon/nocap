import { useId, useState, type CSSProperties } from 'react';
import { ArrowUpRight, Brain, ChevronDown, Cpu, Gauge, LockKeyhole, Shield, TriangleAlert, Zap, type LucideIcon } from 'lucide-react';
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
  default: ['Ask', '확인 후 실행'], acceptEdits: ['Accept Edits', '편집 허용'], plan: ['Plan', '계획'], auto: ['Auto', '자동'],
  dontAsk: ["Don't Ask", '묻지 않기'], bypassPermissions: ['Bypass', '권한 검사 생략'],
};
// agy names its modes its own way, and its `default` is what an unset mode resolves to.
const agyLabels: Record<string, [string, string]> = {
  default: ['Default', '확인 후 실행 (기본)'], plan: ['Plan', '계획 모드'],
  'accept-edits': ['Accept Edits', '자동 편집'], auto: ['Auto', '자동 실행'],
};
const agyModes = ['default', 'plan', 'accept-edits', 'auto'];
const efforts = ['low', 'medium', 'high', 'xhigh', 'max'];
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

export function defaultSettingsFor(provider: ProviderKind, raw?: string | null, cap?: ProviderCapabilities): ProviderSettings {
  const name = raw?.trim().toLowerCase();
  if (!name) return { provider };
  const advertised = cap?.models.find(m => [m.id, m.display_name].some(s => s.toLowerCase() === name));
  if (advertised) return { provider, model: canonicalModel(provider, advertised.id) };
  if (provider === 'claude') {
    // A session may record the menu name ("Fable 5.2") rather than an id.
    for (const [id, label] of claudeModels) if (label.toLowerCase() === name) return { provider, model: id };
  }
  const patterns = {
    codex: /^(?:gpt-[a-z0-9]+|codex-[a-z0-9]+|o[1-9]\d*)(?:[.-][a-z0-9]+)*$/,
    claude: /^(?:claude-(?:[a-z0-9]+-)*[a-z0-9]+|fable|opus|sonnet|haiku)$/,
    antigravity: /^(?:gemini|claude|gpt|agy)-[a-z0-9]+(?:[.-][a-z0-9]+)*$/,
  };
  return patterns[provider].test(name) ? { provider, model: canonicalModel(provider, name) } : { provider };
}

// Modes that let the agent act without a sandbox or without asking first.
const dangerous = new Set(['danger-full-access', 'never', 'bypassPermissions', 'dontAsk']);
// agy's `auto` runs every tool unasked. Claude's mode of the same name still classifies each action.
const agyDangerous = new Set(['auto']);
// A new chat starts with none of these, whichever provider's field holds one.
const inherited = new Set([...dangerous, ...agyDangerous]);

/** `settings` without any mode that skips the sandbox or the approval prompt. */
export function withoutDangerousModes(settings: ProviderSettings): ProviderSettings {
  const next = { ...settings };
  const risky = (value?: string) => !!value && inherited.has(value);
  if (next.provider === 'codex') {
    if (risky(next.sandbox_mode)) delete next.sandbox_mode;
    if (risky(next.approval_policy)) delete next.approval_policy;
  } else if (next.provider === 'claude') {
    if (risky(next.permission_mode)) delete next.permission_mode;
  } else if (risky(next.mode)) delete next.mode;
  return next;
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
const warning = 'border-[var(--danger-border)] bg-[var(--danger-bg)] text-[var(--danger-ink)]';

function Select({ icon: Icon, name, value, choices, fallback, hint, onChange, advertisedOnly, unavailable, risky = dangerous, variant, accent }: {
  icon?: LucideIcon; name: string; value?: string; choices: Choice[]; fallback: string; hint?: string;
  advertisedOnly?: boolean; unavailable?: string; risky?: Set<string>; onChange: (value?: string) => void;
  variant: ProviderKind; accent?: boolean;
}) {
  const option = choices.find(c => c.id === value);
  const custom = value && !option && !advertisedOnly;
  const stale = !!value && !option && advertisedOnly;
  const current = option?.label ?? (custom ? value : stale ? unavailable : fallback);
  const danger = !!value && risky.has(value);
  const Glyph = danger ? TriangleAlert : Icon;
  return <label title={name + ' · ' + current + (!value && hint ? ' — ' + hint : '')}
    className={'relative inline-flex min-w-0 max-w-full items-center gap-1 border font-medium leading-5 transition-colors focus-within:ring-1 focus-within:ring-[var(--border-strong)] ' +
      trigger[variant].shape + ' ' + (danger ? warning : accent ? tinted : trigger[variant].tone)}>
    {Glyph && <Glyph size={12} aria-hidden="true" className="shrink-0 opacity-80"/>}<span className="max-w-40 truncate">{current}</span>
    <ChevronDown size={11} aria-hidden="true" className="shrink-0 opacity-45"/>
    <select aria-label={name} value={stale ? '__unavailable__' : value ?? ''} onChange={e => onChange(e.target.value || undefined)}
      className="absolute inset-0 h-full w-full cursor-pointer opacity-0 disabled:cursor-default">
      {stale && <option value="__unavailable__" disabled hidden>{unavailable}</option>}
      <option value="">{fallback}</option>
      {custom && <option value={value}>{value}</option>}
      {choices.map(c => <option key={c.id} value={c.id}>{risky.has(c.id) ? '⚠ ' : ''}{c.label}</option>)}
    </select>
  </label>;
}

export default function ProviderControlsBar({ settings, cap, onChange, disabled, ko, observedModels = [], allowModelInput, privacy = false }: {
  settings: ProviderSettings; cap?: ProviderCapabilities; onChange: (next: ProviderSettings) => void;
  disabled?: boolean; ko: boolean; observedModels?: string[]; allowModelInput?: boolean; privacy?: boolean;
}) {
  const suggestionsId = useId();
  const [confirm, setConfirm] = useState<{
    provider: ProviderKind; label: string; apply: (current: ProviderSettings) => ProviderSettings;
  } | null>(null);
  const pending = confirm?.provider === settings.provider ? confirm : null;
  const unavailable = ko ? '사용 불가' : 'Unavailable';
  // What the CLI resolves an unset value to, so the pill never reads just "default".
  const resolved = (text: string) => text + (ko ? ' (기본)' : ' (default)');
  const codexHint = ko ? '미지정 시 Codex 설정(config.toml)을 따릅니다' : 'Unset follows your Codex config.toml';
  const models = cap?.models ?? [];
  const canonical = (id: string) => canonicalModel(settings.provider, id);
  // Settings saved before the alias was folded may still hold `fable` or `opus`.
  const model = settings.model ? canonical(settings.model) : undefined;
  // The CLI may advertise a model under either spelling.
  const advertised = (id?: string) => id ? models.find(m => m.id === id) ?? models.find(m => canonical(m.id) === id) : undefined;
  const defaultModel = models.find(m => m.is_default);
  const selected = model ? advertised(model) : defaultModel;
  const agy = settings.provider === 'antigravity';
  const risky = agy ? agyDangerous : dangerous;
  const label = (id: string, fallback = id) => ((agy && agyLabels[id]) || labels[id])?.[ko ? 1 : 0] ?? fallback;
  const choices = (ids: string[]) => ids.map(id => ({ id, label: label(id) }));
  const modelsById = new Map<string, string>(settings.provider === 'claude' ? claudeModels : undefined);
  for (const m of models) {
    if (settings.provider !== 'claude') modelsById.set(m.id, m.display_name);
    // An alias row folds into the full id it resolves to, which is already listed.
    else if (canonical(m.id) === m.id) modelsById.set(m.id, claudeModelName(m.id, m.display_name));
  }
  if (agy && !privacy && !models.length) {
    for (const id of observedModels) modelsById.set(id, id);
  }
  const effortsFor = (option?: ModelOption, id = option?.id) => {
    if (agy && id && effortInId.test(id)) return [];
    // An advertised model takes exactly the efforts it lists, which may be none.
    if (option) return option.supported_efforts;
    // A model nobody advertised, such as a typed agy id, takes what the CLI's own flag accepts.
    return settings.provider === 'codex' ? [] : efforts;
  };
  const effortChoices = effortsFor(selected, model);
  function changeModel(model?: string) {
    const next = { ...settings, model };
    const option = model ? advertised(model) : defaultModel;
    if (next.effort && !effortsFor(option, model).includes(next.effort)) delete next.effort;
    if (next.provider === 'codex' && !option?.service_tiers.some(t => t.id === next.service_tier)) delete next.service_tier;
    onChange(next);
  }
  // Entering a dangerous mode takes one explicit confirmation; leaving one does not.
  function guarded(value: string | undefined, current: string | undefined, apply: (current: ProviderSettings) => ProviderSettings) {
    if (value && value !== current && risky.has(value)) {
      setConfirm({ provider: settings.provider, label: label(value), apply });
    } else {
      setConfirm(null);
      onChange(apply(settings));
    }
  }
  const claudeModes = (cap?.permission_modes.length ? cap.permission_modes
    : ['acceptEdits', 'plan', 'auto', 'dontAsk', 'bypassPermissions']).filter(id => id !== 'default');
  const variant = settings.provider;
  // Codex and Claude name the model and effort in plain text; Antigravity gives every chip its glyph.
  const glyph = (icon: LucideIcon) => agy ? icon : undefined;
  return <fieldset disabled={disabled || !cap?.available} aria-label={ko ? '모델 설정' : 'Model settings'}
    className={'flex min-w-0 flex-wrap items-center disabled:opacity-55 ' + (agy ? 'gap-1' : 'gap-px')}>
    {agy && allowModelInput && cap?.available && !models.length
      ? <label className={'inline-flex min-w-0 items-center gap-1 border focus-within:ring-2 focus-within:ring-current ' + trigger.antigravity.shape + ' ' + tinted}>
        <Cpu size={13} aria-hidden="true" className="shrink-0"/>
        <input key={privacy ? 'private' : 'visible'} aria-label={ko ? '모델' : 'Model'} type={privacy ? 'password' : 'text'}
          list={privacy ? undefined : suggestionsId} value={privacy ? undefined : settings.model ?? ''} autoComplete="off" spellCheck={false}
          placeholder={privacy && settings.model ? (ko ? '모델 숨김' : 'Model hidden') : (ko ? '기본 모델' : 'Default model')}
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
        advertisedOnly={agy && privacy} unavailable={ko ? '모델 숨김' : 'Model hidden'}
        fallback={(defaultModel && (modelsById.get(canonical(defaultModel.id)) ?? defaultModel.display_name)) ?? (ko ? '기본 모델' : 'Default model')}
        choices={Array.from(modelsById, ([id, label]) => ({ id, label }))} onChange={changeModel}/>}
    {/* An agy model with no effort left to choose shows no control, unless a stored one still needs clearing. */}
    {(!agy || effortChoices.length > 0 || !!settings.effort) && <Select variant={variant} icon={glyph(Brain)} name={ko ? '추론 강도' : 'Reasoning effort'} choices={choices(effortChoices)}
      fallback={selected?.default_effort ? resolved(label(selected.default_effort)) : (ko ? '자동 강도' : 'Auto effort')}
      value={settings.effort} advertisedOnly unavailable={unavailable} onChange={effort => onChange({ ...settings, effort })}/>}
    {settings.provider === 'codex' && <>
      {!!selected?.service_tiers.length && <Select variant={variant} icon={Zap} name={ko ? '속도' : 'Speed'} value={settings.service_tier} advertisedOnly unavailable={unavailable}
        fallback={resolved(ko ? '표준' : 'Standard')} choices={selected.service_tiers.map(t => ({ id: t.id, label: label(t.id, t.name) }))}
        onChange={service_tier => onChange({ ...settings, service_tier })}/>}
      <Select variant={variant} icon={Shield} name={ko ? '샌드박스' : 'Sandbox'} value={settings.sandbox_mode} fallback={resolved(label('workspace-write'))} hint={codexHint}
        choices={choices(cap?.sandbox_modes.length ? cap.sandbox_modes : ['read-only', 'workspace-write', 'danger-full-access'])}
        onChange={sandbox_mode => guarded(sandbox_mode, settings.sandbox_mode, s => s.provider === 'codex' ? { ...s, sandbox_mode } : s)}/>
      <Select variant={variant} icon={LockKeyhole} name={ko ? '승인 정책' : 'Approval policy'} value={settings.approval_policy} fallback={resolved(label('on-request'))} hint={codexHint}
        choices={choices(cap?.approval_policies.length ? cap.approval_policies : ['on-request', 'untrusted', 'never'])}
        onChange={approval_policy => guarded(approval_policy, settings.approval_policy, s => s.provider === 'codex' ? { ...s, approval_policy } : s)}/>
    </>}
    {/* Claude treats an unset mode as `default`, so the two share one entry. */}
    {settings.provider === 'claude' && <Select variant={variant} icon={Shield} name={ko ? '권한 모드' : 'Permission mode'} fallback={resolved(label('default'))}
      choices={choices(claudeModes)} value={settings.permission_mode === 'default' ? undefined : settings.permission_mode}
      onChange={permission_mode => guarded(permission_mode, settings.permission_mode, s => s.provider === 'claude' ? { ...s, permission_mode } : s)}/>}
    {/* As with Claude, an unset mode and `default` share one entry. */}
    {settings.provider === 'antigravity' && <Select variant={variant} icon={Gauge} name={ko ? '모드' : 'Mode'} fallback={label('default')} risky={risky}
      choices={choices((cap?.permission_modes.length ? cap.permission_modes : agyModes).filter(id => id !== 'default'))}
      value={settings.mode === 'default' ? undefined : settings.mode} advertisedOnly unavailable={unavailable}
      onChange={mode => guarded(mode, settings.mode, s => s.provider === 'antigravity' ? { ...s, mode } : s)}/>}
    {pending && <span role="alert" className="inline-flex items-center gap-1 rounded-full border border-[var(--danger-border)] bg-[var(--danger-bg)] py-0.5 pl-2 pr-0.5 text-[11.5px] font-medium text-[var(--danger-ink)]">
      <TriangleAlert size={12} aria-hidden="true" className="shrink-0"/>
      <span className="mr-0.5">{ko ? `${pending.label} — 정말 전환?` : `Switch to ${pending.label}?`}</span>
      <button type="button" className="rounded-full bg-[var(--danger-ink)] px-2 py-0.5 font-semibold text-[var(--chat-canvas)]"
        onClick={() => { setConfirm(null); onChange(pending.apply(settings)); }}>{ko ? '확인' : 'Confirm'}</button>
      <button type="button" className="rounded-full px-2 py-0.5 text-[var(--ink-secondary)] hover:bg-[var(--surface-hover)]"
        onClick={() => setConfirm(null)}>{ko ? '취소' : 'Cancel'}</button>
    </span>}
  </fieldset>;
}
