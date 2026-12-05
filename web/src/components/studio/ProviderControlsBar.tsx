import { useId, useState, type CSSProperties } from 'react';
import { ArrowUpRight, Brain, ChevronDown, Cpu, Gauge, LockKeyhole, Shield, TriangleAlert, Zap, type LucideIcon } from 'lucide-react';
import { api } from '../../api';
import type { ModelOption, ProviderCapabilities, ProviderKind, ProviderSettings } from '../../types';
import { providerAccent } from '../../utils';

// Colours come from `providerAccent`; every tint below is mixed from `--accent`.
export const providerStyle = {
  codex: { name: 'OpenAI Codex', color: providerAccent.codex, composer: 'rounded-[24px] bg-[var(--surface)]' },
  claude: { name: 'Claude Code', color: providerAccent.claude, composer: 'rounded-2xl bg-[color-mix(in_srgb,var(--accent)_6%,var(--surface))]' },
  antigravity: { name: 'Antigravity', color: providerAccent.antigravity, composer: 'rounded-2xl bg-[var(--surface)]' },
} satisfies Record<ProviderKind, object>;

export const accentStyle = (provider: ProviderKind) => ({ '--accent': providerAccent[provider] }) as CSSProperties;
export const accentInk = 'text-[color-mix(in_srgb,var(--accent)_65%,var(--ink))]';
export const accentTint = 'bg-[color-mix(in_srgb,var(--accent)_10%,transparent)]';

export function ProviderBadge({ provider }: { provider: ProviderKind }) {
  const brand = providerStyle[provider];
  return <span style={accentStyle(provider)}
    className={'inline-flex shrink-0 items-center gap-1.5 rounded-full px-2.5 py-1 text-[11px] font-semibold ' +
      accentTint + ' ' + accentInk + (provider === 'claude' ? ' font-serif' : '')}>
    <span aria-hidden="true" className="size-1.5 rounded-full bg-[var(--accent)]"/>
    {brand.name}
  </span>;
}

export function AvailabilityBanner({ cap, ko, onError, safeCopy }: {
  cap?: ProviderCapabilities; ko: boolean; onError: (message: string) => void; safeCopy?: boolean;
}) {
  if (!cap || cap.available) return null;
  const agy = cap.provider === 'antigravity';
  return <div role="status" className="flex flex-wrap items-center gap-x-3 gap-y-1 rounded-lg bg-[var(--surface-subtle)] px-2.5 py-1.5 text-[11px] text-[var(--ink-secondary)]">
    <span title={cap.install_hint || cap.unavailable_reason}>{agy && cap.unavailable_reason === 'cli_missing'
      ? (ko ? 'agy CLI 미설치' : 'agy CLI not installed') : (ko ? '라이브 CLI 사용 불가' : 'Live CLI unavailable')}
      {safeCopy && (ko ? ' · 안전 복사 모드' : ' · Safe copy mode')}
    </span>
    {agy && <button type="button" style={accentStyle('antigravity')} className={'ml-auto inline-flex items-center gap-1 font-medium ' + accentInk}
      onClick={() => api.openNativeApp({ provider: 'antigravity', auto_paste: false, auto_send: false }).catch(e => onError(String(e)))}>
      {ko ? 'Antigravity 앱 열기' : 'Open Antigravity App'} <ArrowUpRight size={12}/>
    </button>}
  </div>;
}

const labels: Record<string, [string, string]> = {
  low: ['Low', '낮음'], medium: ['Medium', '중간'], high: ['High', '높음'], xhigh: ['XHigh', '매우 높음'],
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
const claudeModels: Record<string, string> = {
  'claude-fable-5-2': 'Fable 5.2', 'claude-opus-5-5': 'Opus 5.5', fable: 'Fable', opus: 'Opus', sonnet: 'Sonnet',
};

export function defaultSettingsFor(provider: ProviderKind, raw?: string | null, cap?: ProviderCapabilities): ProviderSettings {
  const name = raw?.trim().toLowerCase();
  if (!name) return { provider };
  const advertised = cap?.models.find(m => [m.id, m.display_name].some(s => s.toLowerCase() === name));
  if (advertised) return { provider, model: advertised.id };
  const patterns = {
    codex: /^(?:gpt-[a-z0-9]+|codex-[a-z0-9]+|o[1-9]\d*)(?:[.-][a-z0-9]+)*$/,
    claude: /^(?:claude-(?:[a-z0-9]+-)*[a-z0-9]+|fable|opus|sonnet|haiku)$/,
    antigravity: /^(?:gemini|claude|gpt|agy)-[a-z0-9]+(?:[.-][a-z0-9]+)*$/,
  };
  return patterns[provider].test(name) ? { provider, model: name } : { provider };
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
function Select({ icon: Icon, name, value, choices, fallback, hint, onChange, advertisedOnly, unavailable, risky = dangerous }: {
  icon: LucideIcon; name: string; value?: string; choices: Choice[]; fallback: string; hint?: string;
  advertisedOnly?: boolean; unavailable?: string; risky?: Set<string>; onChange: (value?: string) => void;
}) {
  const option = choices.find(c => c.id === value);
  const custom = value && !option && !advertisedOnly;
  const stale = !!value && !option && advertisedOnly;
  const current = option?.label ?? (custom ? value : stale ? unavailable : fallback);
  const danger = !!value && risky.has(value);
  const Glyph = danger ? TriangleAlert : Icon;
  return <label title={name + ' · ' + current + (!value && hint ? ' — ' + hint : '')}
    className={'relative inline-flex min-w-0 max-w-full items-center gap-1 rounded-full border px-2 py-1 text-[11px] font-medium focus-within:ring-2 focus-within:ring-current ' +
      (danger ? 'border-[var(--danger-border)] bg-[var(--danger-bg)] text-[var(--danger-ink)]'
        : 'border-[var(--border)] bg-[var(--surface-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--surface-hover)]')}>
    <Glyph size={12} aria-hidden="true" className="shrink-0"/><span className="max-w-36 truncate">{current}</span><ChevronDown size={10} aria-hidden="true"/>
    <select aria-label={name} value={stale ? '__unavailable__' : value ?? ''} onChange={e => onChange(e.target.value || undefined)}
      className="absolute inset-0 h-full w-full cursor-pointer opacity-0 disabled:cursor-default">
      {stale && <option value="__unavailable__" disabled hidden>{unavailable}</option>}
      <option value="">{fallback}</option>
      {custom && <option value={value}>{value}</option>}
      {choices.map(c => <option key={c.id} value={c.id}>{risky.has(c.id) ? '⚠ ' : ''}{c.label}</option>)}
    </select>
  </label>;
}

export default function ProviderControlsBar({ settings, cap, onChange, disabled, ko, observedModels = [], allowModelInput }: {
  settings: ProviderSettings; cap?: ProviderCapabilities; onChange: (next: ProviderSettings) => void;
  disabled?: boolean; ko: boolean; observedModels?: string[]; allowModelInput?: boolean;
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
  const defaultModel = models.find(m => m.is_default);
  const selected = settings.model ? models.find(m => m.id === settings.model) : defaultModel;
  const agy = settings.provider === 'antigravity';
  const risky = agy ? agyDangerous : dangerous;
  const label = (id: string, fallback = id) => ((agy && agyLabels[id]) || labels[id])?.[ko ? 1 : 0] ?? fallback;
  const choices = (ids: string[]) => ids.map(id => ({ id, label: label(id) }));
  const modelsById = new Map(models.map(m => [m.id, m.display_name]));
  if (settings.provider === 'claude') {
    for (const [id, name] of Object.entries(claudeModels)) {
      if (!modelsById.has(id) || modelsById.get(id) === id) modelsById.set(id, name);
    }
  }
  if (settings.provider === 'antigravity' && !models.length) {
    for (const id of observedModels) modelsById.set(id, id);
  }
  const effortsFor = (model?: ModelOption) => {
    const advertised = model?.supported_efforts;
    // agy advertises no efforts of its own, so an empty list means the ones `agy --effort` accepts.
    if (advertised && (advertised.length || !agy)) return advertised;
    return settings.provider === 'codex' ? [] : efforts;
  };
  function changeModel(model?: string) {
    const next = { ...settings, model };
    const option = model ? models.find(m => m.id === model) : defaultModel;
    if (next.effort && !effortsFor(option).includes(next.effort)) delete next.effort;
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
  return <fieldset disabled={disabled || !cap?.available} aria-label={ko ? '모델 설정' : 'Model settings'}
    className="flex min-w-0 flex-wrap items-center gap-1 disabled:opacity-55">
    {settings.provider === 'antigravity' && allowModelInput && cap?.available && !models.length
      ? <label className="inline-flex min-w-0 items-center gap-1 rounded-full border border-[var(--border)] bg-[var(--surface-subtle)] px-2 py-1 text-[11px] text-[var(--ink-secondary)] focus-within:ring-2">
        <Cpu size={12} aria-hidden="true"/>
        <input aria-label={ko ? '모델' : 'Model'} list={suggestionsId} value={settings.model ?? ''} autoComplete="off" spellCheck={false}
          placeholder={ko ? '기본 모델' : 'Default model'} className="w-28 min-w-0 bg-transparent outline-none"
          onChange={e => changeModel(e.target.value || undefined)}
          onKeyDown={e => { if (e.key === 'Enter' && !e.nativeEvent.isComposing && e.keyCode !== 229) e.preventDefault(); }}/>
        <datalist id={suggestionsId}>{observedModels.map(id => <option key={id} value={id}/>)}</datalist>
      </label>
      : <Select icon={Cpu} name={ko ? '모델' : 'Model'} value={settings.model} fallback={defaultModel?.display_name ?? (ko ? '기본 모델' : 'Default model')}
        choices={Array.from(modelsById, ([id, label]) => ({ id, label }))} onChange={changeModel}/>}
    <Select icon={Brain} name={ko ? '추론 강도' : 'Reasoning effort'} choices={choices(effortsFor(selected))}
      fallback={selected?.default_effort ? resolved(label(selected.default_effort)) : (ko ? '자동 강도' : 'Auto effort')}
      value={settings.effort} advertisedOnly unavailable={unavailable} onChange={effort => onChange({ ...settings, effort })}/>
    {settings.provider === 'codex' && <>
      {!!selected?.service_tiers.length && <Select icon={Zap} name={ko ? '속도' : 'Speed'} value={settings.service_tier} advertisedOnly unavailable={unavailable}
        fallback={resolved(ko ? '표준' : 'Standard')} choices={selected.service_tiers.map(t => ({ id: t.id, label: label(t.id, t.name) }))}
        onChange={service_tier => onChange({ ...settings, service_tier })}/>}
      <Select icon={Shield} name={ko ? '샌드박스' : 'Sandbox'} value={settings.sandbox_mode} fallback={resolved(label('workspace-write'))} hint={codexHint}
        choices={choices(cap?.sandbox_modes.length ? cap.sandbox_modes : ['read-only', 'workspace-write', 'danger-full-access'])}
        onChange={sandbox_mode => guarded(sandbox_mode, settings.sandbox_mode, s => s.provider === 'codex' ? { ...s, sandbox_mode } : s)}/>
      <Select icon={LockKeyhole} name={ko ? '승인 정책' : 'Approval policy'} value={settings.approval_policy} fallback={resolved(label('on-request'))} hint={codexHint}
        choices={choices(cap?.approval_policies.length ? cap.approval_policies : ['on-request', 'untrusted', 'never'])}
        onChange={approval_policy => guarded(approval_policy, settings.approval_policy, s => s.provider === 'codex' ? { ...s, approval_policy } : s)}/>
    </>}
    {/* Claude treats an unset mode as `default`, so the two share one entry. */}
    {settings.provider === 'claude' && <Select icon={Shield} name={ko ? '권한 모드' : 'Permission mode'} fallback={resolved(label('default'))}
      choices={choices(claudeModes)} value={settings.permission_mode === 'default' ? undefined : settings.permission_mode}
      onChange={permission_mode => guarded(permission_mode, settings.permission_mode, s => s.provider === 'claude' ? { ...s, permission_mode } : s)}/>}
    {/* As with Claude, an unset mode and `default` share one entry. */}
    {settings.provider === 'antigravity' && <Select icon={Gauge} name={ko ? '모드' : 'Mode'} fallback={label('default')} risky={risky}
      choices={choices((cap?.permission_modes.length ? cap.permission_modes : agyModes).filter(id => id !== 'default'))}
      value={settings.mode === 'default' ? undefined : settings.mode} advertisedOnly unavailable={unavailable}
      onChange={mode => guarded(mode, settings.mode, s => s.provider === 'antigravity' ? { ...s, mode } : s)}/>}
    {pending && <span role="alert" className="inline-flex items-center gap-1 rounded-full border border-[var(--danger-border)] bg-[var(--danger-bg)] py-0.5 pl-2 pr-0.5 text-[11px] font-medium text-[var(--danger-ink)]">
      <TriangleAlert size={12} aria-hidden="true" className="shrink-0"/>
      <span className="mr-0.5">{ko ? `${pending.label} — 정말 전환?` : `Switch to ${pending.label}?`}</span>
      <button type="button" className="rounded-full bg-[var(--danger-ink)] px-2 py-0.5 font-semibold text-[var(--surface)]"
        onClick={() => { setConfirm(null); onChange(pending.apply(settings)); }}>{ko ? '확인' : 'Confirm'}</button>
      <button type="button" className="rounded-full px-2 py-0.5 text-[var(--ink-secondary)] hover:bg-[var(--surface-hover)]"
        onClick={() => setConfirm(null)}>{ko ? '취소' : 'Cancel'}</button>
    </span>}
  </fieldset>;
}
