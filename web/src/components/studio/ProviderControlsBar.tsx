import { ArrowUpRight } from 'lucide-react';
import { api } from '../../api';
import type { ProviderCapabilities, ProviderKind, ProviderSettings } from '../../types';

export const providerStyle = {
  codex: { name: 'OpenAI Codex', color: '#10b981', composer: 'rounded-3xl', badge: 'bg-emerald-500/10 text-emerald-700 [.dark_&]:text-emerald-300' },
  claude: { name: 'Claude Code', color: '#c77750', composer: 'rounded-xl', badge: 'bg-amber-500/10 text-amber-800 [.dark_&]:text-amber-300' },
  antigravity: { name: 'Antigravity', color: '#6366f1', composer: 'rounded-2xl', badge: 'bg-indigo-500/10 text-indigo-700 [.dark_&]:text-indigo-300' },
} satisfies Record<ProviderKind, object>;

export function AvailabilityBanner({ cap, ko, onError }: {
  cap?: ProviderCapabilities; ko: boolean; onError: (message: string) => void;
}) {
  if (!cap || cap.available) return null;
  const agy = cap.provider === 'antigravity';
  return <div role="status" className="rounded-xl border border-[var(--border)] bg-[var(--surface-subtle)] px-3 py-2 text-xs">
    <strong>{agy && cap.unavailable_reason === 'cli_missing'
      ? (ko ? 'agy CLI 설치 필요' : 'agy CLI required')
      : (ko ? '라이브 CLI 사용 불가' : 'Live CLI unavailable')}</strong>
    <p className="my-1 text-[var(--ink-secondary)]">{cap.install_hint || (agy
      ? (ko ? 'Antigravity의 agy CLI를 설치하고 PATH에 추가하세요.' : 'Install the Antigravity agy CLI and add it to your PATH.')
      : cap.unavailable_reason)}</p>
    {agy && <button type="button" className="inline-flex items-center gap-1 font-semibold"
      onClick={() => api.openNativeApp({ provider: 'antigravity', auto_paste: false, auto_send: false })
        .catch(e => onError(String(e)))}>
      {ko ? 'Antigravity 앱 열기' : 'Open Antigravity App'} <ArrowUpRight size={13}/>
    </button>}
  </div>;
}

type Choice = { id: string; label: string };
function Select({ name, value, choices, onChange, ko, fallback }: {
  name: string; value?: string; choices: (string | Choice)[]; ko: boolean;
  fallback?: string; onChange: (value?: string) => void;
}) {
  const entries = choices.map(v => typeof v === 'string' ? { id: v, label: v } : v);
  if (value && !entries.some(v => v.id === value)) entries.push({ id: value, label: value });
  return <label className="flex min-w-0 flex-col gap-0.5 text-[10px] font-medium text-[var(--ink-muted)]">
    {name}
    <select value={value ?? ''} onChange={e => onChange(e.target.value || undefined)}
      className="max-w-44 rounded-md border border-[var(--border)] bg-[var(--surface)] px-1.5 py-1 text-[11px] text-[var(--ink)]">
      <option value="">{fallback || (ko ? '자동' : 'Auto')}</option>
      {entries.map(v => <option key={v.id} value={v.id}>{v.label}</option>)}
    </select>
  </label>;
}

export default function ProviderControlsBar({ settings, cap, onChange, disabled, ko }: {
  settings: ProviderSettings; cap?: ProviderCapabilities; onChange: (next: ProviderSettings) => void;
  disabled?: boolean; ko: boolean;
}) {
  const models = cap?.models ?? [];
  const defaultModel = models.find(m => m.is_default);
  const selected = settings.model ? models.find(m => m.id === settings.model) : defaultModel;
  const modelsById = new Map(models.map(m => [m.id, m.display_name]));
  if (settings.provider === 'claude') {
    for (const id of ['fable', 'opus', 'sonnet', 'claude-fable-5-2', 'claude-opus-5-5'])
      if (!modelsById.has(id)) modelsById.set(id, id);
  }
  const changeModel = (model?: string) => {
    const next = { ...settings, model };
    const option = model ? models.find(m => m.id === model) : defaultModel;
    if (option && next.effort && !option.supported_efforts.includes(next.effort)) delete next.effort;
    if (next.provider === 'codex' && next.service_tier && option?.service_tiers.length
      && !option.service_tiers.some(t => t.id === next.service_tier)) delete next.service_tier;
    onChange(next);
  };
  const efforts = settings.provider === 'claude' ? ['low', 'medium', 'high', 'xhigh', 'max'] : selected?.supported_efforts ?? [];
  return <fieldset disabled={disabled || !cap?.available} aria-label={ko ? '모델 설정' : 'Model settings'}
    className="flex flex-wrap items-end gap-x-2 gap-y-1.5 disabled:opacity-55">
    <Select name={ko ? '모델' : 'Model'} value={settings.model} ko={ko} fallback={defaultModel?.display_name}
      choices={Array.from(modelsById, ([id, label]) => ({ id, label }))} onChange={changeModel}/>
    {(settings.provider !== 'antigravity' || efforts.length > 0) &&
      <Select name={ko ? '추론 강도' : 'Reasoning effort'} choices={efforts} fallback={selected?.default_effort}
        value={efforts.find(e => e === settings.effort)} ko={ko} onChange={effort => onChange({ ...settings, effort })}/>}
    {settings.provider === 'codex' && <>
      <Select name={ko ? '속도' : 'Speed'} value={settings.service_tier} ko={ko}
        choices={selected?.service_tiers.length ? selected.service_tiers.map(t => ({ id: t.id, label: t.name }))
          : ['default', { id: 'priority', label: ko ? '빠르게' : 'Fast' }, 'ultrafast']}
        onChange={service_tier => onChange({ ...settings, service_tier })}/>
      <Select name={ko ? '승인 정책' : 'Approval policy'} value={settings.approval_policy} ko={ko}
        choices={cap?.approval_policies.length ? cap.approval_policies : ['untrusted', 'on-request', 'never']}
        onChange={approval_policy => onChange({ ...settings, approval_policy })}/>
      <Select name={ko ? '샌드박스' : 'Sandbox'} value={settings.sandbox_mode} ko={ko}
        choices={cap?.sandbox_modes.length ? cap.sandbox_modes : ['read-only', 'workspace-write', 'danger-full-access']}
        onChange={sandbox_mode => onChange({ ...settings, sandbox_mode })}/>
    </>}
    {settings.provider === 'claude' && <Select name={ko ? '권한 모드' : 'Permission mode'} ko={ko}
      choices={cap?.permission_modes.length ? cap.permission_modes : ['default', 'acceptEdits', 'plan', 'auto', 'dontAsk', 'bypassPermissions']}
      value={settings.permission_mode} onChange={permission_mode => onChange({ ...settings, permission_mode })}/>}
    {settings.provider === 'antigravity' && <Select name={ko ? '모드' : 'Mode'} ko={ko}
      choices={cap?.permission_modes ?? []} value={settings.mode} onChange={mode => onChange({ ...settings, mode })}/>}
  </fieldset>;
}
