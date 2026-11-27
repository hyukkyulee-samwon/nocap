import { useState } from 'react';
import { Plus, Trash2, X } from 'lucide-react';
import { api } from '../api';
import { TASK_OPTIONS, type Lang } from '../i18n';
import type { BankedResetCredit, PublicAccount } from '../types';
import { formatShortDate, maskIdentity } from '../utils';

interface Props {
  account: PublicAccount | null;
  lang: Lang;
  privacy: boolean;
  onClose: () => void;
  onSaved: () => void;
}

const inputStyle = {
  backgroundColor: 'var(--surface)',
  borderColor: 'var(--border-strong)',
  color: 'var(--ink)',
};

export function EditAccountModal({ account, lang, privacy, onClose, onSaved }: Props) {
  if (!account) return null;
  return (
    <EditAccountInner
      key={account.id}
      account={account}
      lang={lang}
      privacy={privacy}
      onClose={onClose}
      onSaved={onSaved}
    />
  );
}

function EditAccountInner({
  account,
  lang,
  privacy,
  onClose,
  onSaved,
}: {
  account: PublicAccount;
  lang: Lang;
  privacy: boolean;
  onClose: () => void;
  onSaved: () => void;
}) {
  const ko = lang === 'ko';
  const [label, setLabel] = useState(account.label);
  const [plan, setPlan] = useState(account.plan || '');
  const [nativeNote, setNativeNote] = useState(account.native_app_note);
  const [taskTags, setTaskTags] = useState<string[]>(account.task_tags || []);
  const [enabled, setEnabled] = useState(account.enabled);

  const [renewalDay, setRenewalDay] = useState(
    account.billing.renewal_day ? String(account.billing.renewal_day) : '',
  );
  const [nextRenewalDate, setNextRenewalDate] = useState(account.billing.next_renewal_date || '');
  const [monthlyCost, setMonthlyCost] = useState(
    account.billing.monthly_cost !== null && account.billing.monthly_cost !== undefined
      ? String(account.billing.monthly_cost)
      : '',
  );
  const [customWeeklyB, setCustomWeeklyB] = useState(
    account.billing.custom_weekly_tokens
      ? String(Math.round((account.billing.custom_weekly_tokens / 1_000_000_000) * 100) / 100)
      : '',
  );
  const [currency, setCurrency] = useState(account.billing.currency || 'USD');
  const [autoRenew, setAutoRenew] = useState(account.billing.auto_renew ?? true);

  const apiResets = account.banked_resets.filter((b) => b.source !== 'manual');
  const [manualResets, setManualResets] = useState<BankedResetCredit[]>(
    account.banked_resets.filter((b) => b.source === 'manual'),
  );
  const [newResetLabel, setNewResetLabel] = useState('');
  const [newResetExpiry, setNewResetExpiry] = useState('');

  const [sessionOverride, setSessionOverride] = useState('');
  const [weeklyOverride, setWeeklyOverride] = useState('');
  const [saving, setSaving] = useState(false);

  const handleAddReset = () => {
    setManualResets((prev) => [
      ...prev,
      {
        id: `manual-br-${Date.now()}`,
        label: newResetLabel.trim() || `Banked Reset #${prev.length + 1}`,
        expires_at: newResetExpiry ? new Date(newResetExpiry).toISOString() : null,
        source: 'manual',
      },
    ]);
    setNewResetLabel('');
    setNewResetExpiry('');
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    setSaving(true);
    try {
      await api.patchAccount(account.id, {
        label: label.trim() || account.label,
        plan: plan.trim(),
        native_app_note: nativeNote.trim(),
        task_tags: taskTags,
        enabled,
        billing: {
          renewal_day: renewalDay ? Math.max(1, Math.min(31, parseInt(renewalDay, 10))) : null,
          next_renewal_date: nextRenewalDate.trim() || null,
          monthly_cost: monthlyCost !== '' ? parseFloat(monthlyCost) : null,
          currency,
          plan_name: plan.trim() || null,
          custom_weekly_tokens:
            customWeeklyB.trim() !== ''
              ? Math.round(parseFloat(customWeeklyB) * 1_000_000_000)
              : null,
          auto_renew: autoRenew,
        },
        manual_banked_resets: manualResets,
        session_remaining: sessionOverride !== '' ? parseFloat(sessionOverride) : undefined,
        weekly_remaining: weeklyOverride !== '' ? parseFloat(weeklyOverride) : undefined,
      });
      onSaved();
      onClose();
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/45 p-4">
      <div
        className="max-h-[90vh] w-full max-w-lg overflow-y-auto rounded-2xl border p-5 shadow-xl"
        style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}
      >
        <div className="flex items-center justify-between">
          <div>
            <h2 className="text-base font-semibold">{ko ? '계정 설정' : 'Account Settings'}</h2>
            <p className="text-xs" style={{ color: 'var(--ink-muted)' }}>
              {account.provider_name} · {maskIdentity(account.email || account.label, privacy)}
            </p>
          </div>
          <button
            onClick={onClose}
            className="rounded-md p-1 transition hover:opacity-70 cursor-pointer"
            style={{ color: 'var(--ink-muted)' }}
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <form onSubmit={handleSave} className="mt-5 space-y-5">
          {/* Basic */}
          <div className="space-y-3">
            <h3 className="text-xs font-semibold">{ko ? '기본 정보' : 'General'}</h3>
            <div className="grid grid-cols-2 gap-2.5">
              <div>
                <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? '계정 별칭' : 'Label'}
                </label>
                <input
                  value={label}
                  onChange={(e) => setLabel(e.target.value)}
                  className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                  style={inputStyle}
                />
              </div>
              <div>
                <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? '플랜명' : 'Plan Tier'}
                </label>
                <input
                  value={plan}
                  onChange={(e) => setPlan(e.target.value)}
                  placeholder="Pro / Max 5x / Plus"
                  className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                  style={inputStyle}
                />
              </div>
            </div>
            <div>
              <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                {ko ? '선호 네이티브 앱 / 용도' : 'Preferred Native App / Workflow'}
              </label>
              <input
                value={nativeNote}
                onChange={(e) => setNativeNote(e.target.value)}
                className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                style={inputStyle}
              />
            </div>
            <div>
              <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                {ko ? '적합한 작업 태그' : 'Task-Fit Tags'}
              </label>
              <div className="mt-1.5 flex flex-wrap gap-1.5">
                {TASK_OPTIONS.filter((o) => o.id !== 'all').map((opt) => {
                  const selected = taskTags.includes(opt.id);
                  return (
                    <button
                      key={opt.id}
                      type="button"
                      onClick={() =>
                        setTaskTags((prev) =>
                          prev.includes(opt.id)
                            ? prev.filter((x) => x !== opt.id)
                            : [...prev, opt.id],
                        )
                      }
                      className="rounded-md border px-2.5 py-1 text-[11px] font-medium transition cursor-pointer"
                      style={
                        selected
                          ? {
                              backgroundColor: 'var(--btn-primary-bg)',
                              color: 'var(--btn-primary-ink)',
                              borderColor: 'var(--btn-primary-bg)',
                            }
                          : {
                              borderColor: 'var(--border-strong)',
                              color: 'var(--ink-secondary)',
                            }
                      }
                    >
                      {opt[lang]}
                    </button>
                  );
                })}
              </div>
            </div>
            <label className="inline-flex items-center gap-2 text-xs cursor-pointer" style={{ color: 'var(--ink-secondary)' }}>
              <input
                type="checkbox"
                checked={enabled}
                onChange={(e) => setEnabled(e.target.checked)}
              />
              {ko ? '추천 점수 및 월 구독료 집계에 포함' : 'Include in Burn Priority & monthly spend totals'}
            </label>
          </div>

          {/* Billing */}
          <div className="space-y-3 border-t pt-4" style={{ borderColor: 'var(--border)' }}>
            <div className="flex items-center justify-between">
              <h3 className="text-xs font-semibold">
                {ko ? '재결제일 · 플랜 가격 · 주간 용량' : 'Renewal · Plan Tier · Weekly Capacity'}
              </h3>
              <div className="flex items-center gap-1">
                {[
                  { label: '$20', cost: '20' },
                  { label: '$100', cost: '100' },
                  { label: '$200', cost: '200' },
                  { label: '$250', cost: '250' },
                  { label: '$500', cost: '500' },
                ].map((preset) => (
                  <button
                    key={preset.label}
                    type="button"
                    onClick={() => {
                      setMonthlyCost(preset.cost);
                      setCurrency('USD');
                    }}
                    className="rounded border px-1.5 py-0.5 font-mono-num text-[10px] hover:opacity-80 cursor-pointer"
                    style={{ borderColor: 'var(--border-strong)', color: 'var(--ink-secondary)' }}
                  >
                    {preset.label}
                  </button>
                ))}
              </div>
            </div>
            <div className="grid grid-cols-2 gap-2.5">
              <div>
                <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? '매월 결제일 (1~31)' : 'Monthly Renewal Day (1–31)'}
                </label>
                <input
                  type="number"
                  min={1}
                  max={31}
                  placeholder="15"
                  value={renewalDay}
                  onChange={(e) => setRenewalDay(e.target.value)}
                  className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                  style={inputStyle}
                />
              </div>
              <div>
                <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? '다음 결제일 지정 (선택)' : 'Next Renewal Date (optional)'}
                </label>
                <input
                  type="date"
                  value={nextRenewalDate}
                  onChange={(e) => setNextRenewalDate(e.target.value)}
                  className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                  style={inputStyle}
                />
              </div>
            </div>
            <div className="grid grid-cols-3 gap-2.5">
              <div className="col-span-2">
                <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? '월 금액' : 'Monthly Cost'}
                </label>
                <input
                  type="number"
                  step="any"
                  placeholder={ko ? '20 또는 29000' : '200'}
                  value={monthlyCost}
                  onChange={(e) => setMonthlyCost(e.target.value)}
                  className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                  style={inputStyle}
                />
              </div>
              <div>
                <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                  {ko ? '통화' : 'Currency'}
                </label>
                <select
                  value={currency}
                  onChange={(e) => setCurrency(e.target.value)}
                  className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                  style={inputStyle}
                >
                  <option value="USD">USD ($)</option>
                  <option value="KRW">KRW (₩)</option>
                </select>
              </div>
            </div>
            <div>
              <label className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                {ko
                  ? '주간 예상 총 토큰 직접 지정 (단위: B = 10억 토큰, 비워두면 실측/티어 자동 계산)'
                  : 'Custom Weekly Capacity Override (in Billions of tokens; leave blank for auto)'}
              </label>
              <input
                type="number"
                step="0.1"
                placeholder={ko ? '예: 18 (= 18B tokens/주)' : 'e.g. 18 (= 18B tokens/wk)'}
                value={customWeeklyB}
                onChange={(e) => setCustomWeeklyB(e.target.value)}
                className="mt-1 w-full rounded-lg border px-2.5 py-2 text-xs"
                style={inputStyle}
              />
            </div>
            <label className="inline-flex items-center gap-2 text-xs cursor-pointer" style={{ color: 'var(--ink-secondary)' }}>
              <input
                type="checkbox"
                checked={autoRenew}
                onChange={(e) => setAutoRenew(e.target.checked)}
              />
              {ko ? '자동 재결제 활성' : 'Auto-renew enabled'}
            </label>
          </div>

          {/* Banked Resets */}
          <div className="space-y-3 border-t pt-4" style={{ borderColor: 'var(--border)' }}>
            <h3 className="text-xs font-semibold">
              {ko ? 'Banked Reset (만료일)' : 'Banked Resets (Expiry)'}
            </h3>

            {apiResets.length > 0 && (
              <div
                className="space-y-1 rounded-lg border p-3 text-xs"
                style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
              >
                <div className="font-medium">
                  {ko ? `API 자동 감지 (${apiResets.length}개)` : `Auto-detected via API (${apiResets.length})`}
                </div>
                {apiResets.map((b) => (
                  <div
                    key={b.id}
                    className="flex justify-between text-[11px]"
                    style={{ color: 'var(--ink-secondary)' }}
                  >
                    <span>{b.label}</span>
                    <span className="font-mono-num">
                      {b.expires_at
                        ? `${ko ? '만료 ' : 'Exp '}${formatShortDate(b.expires_at, lang, true)}`
                        : ko
                          ? '만료 없음'
                          : 'No expiry'}
                    </span>
                  </div>
                ))}
              </div>
            )}

            <div className="space-y-1.5">
              {manualResets.map((b) => (
                <div
                  key={b.id}
                  className="flex items-center justify-between rounded-lg border px-3 py-2 text-xs"
                  style={{ borderColor: 'var(--border)' }}
                >
                  <div>
                    <span className="font-medium">{b.label}</span>
                    <span className="ml-2 font-mono-num text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                      {b.expires_at ? formatShortDate(b.expires_at, lang, true) : ko ? '만료 미지정' : 'No expiry'}
                    </span>
                  </div>
                  <button
                    type="button"
                    onClick={() => setManualResets((prev) => prev.filter((x) => x.id !== b.id))}
                    className="hover:text-red-500 cursor-pointer"
                    style={{ color: 'var(--ink-muted)' }}
                  >
                    <Trash2 className="h-3.5 w-3.5" />
                  </button>
                </div>
              ))}
            </div>

            <div className="grid grid-cols-12 gap-2">
              <input
                type="text"
                placeholder={ko ? '리셋권 이름' : 'Reset label'}
                value={newResetLabel}
                onChange={(e) => setNewResetLabel(e.target.value)}
                className="col-span-5 rounded-lg border px-2.5 py-1.5 text-xs"
                style={inputStyle}
              />
              <input
                type="datetime-local"
                value={newResetExpiry}
                onChange={(e) => setNewResetExpiry(e.target.value)}
                className="col-span-5 rounded-lg border px-2 py-1.5 text-[11px]"
                style={inputStyle}
              />
              <button
                type="button"
                onClick={handleAddReset}
                className="col-span-2 inline-flex items-center justify-center gap-1 rounded-lg border text-xs font-medium cursor-pointer"
                style={{ borderColor: 'var(--border-strong)', color: 'var(--ink)' }}
              >
                <Plus className="h-3.5 w-3.5" /> {ko ? '추가' : 'Add'}
              </button>
            </div>
          </div>

          {/* Manual quota override */}
          <div className="space-y-2 border-t pt-4" style={{ borderColor: 'var(--border)' }}>
            <h3 className="text-xs font-semibold">
              {ko ? '쿼터 수동 보정 (선택)' : 'Manual Quota Override (optional)'}
            </h3>
            <div className="grid grid-cols-2 gap-2.5">
              <input
                type="number"
                min={0}
                max={100}
                placeholder={ko ? '5h 잔여 %' : '5h Remaining %'}
                value={sessionOverride}
                onChange={(e) => setSessionOverride(e.target.value)}
                className="rounded-lg border px-2.5 py-2 text-xs"
                style={inputStyle}
              />
              <input
                type="number"
                min={0}
                max={100}
                placeholder={ko ? '주간 잔여 %' : 'Weekly Remaining %'}
                value={weeklyOverride}
                onChange={(e) => setWeeklyOverride(e.target.value)}
                className="rounded-lg border px-2.5 py-2 text-xs"
                style={inputStyle}
              />
            </div>
          </div>

          <div className="flex justify-end gap-2 pt-2">
            <button
              type="button"
              onClick={onClose}
              className="rounded-lg border px-4 py-2 text-xs font-medium cursor-pointer"
              style={{ borderColor: 'var(--border-strong)', color: 'var(--ink-secondary)' }}
            >
              {ko ? '취소' : 'Cancel'}
            </button>
            <button
              type="submit"
              disabled={saving}
              className="rounded-lg px-4 py-2 text-xs font-semibold cursor-pointer disabled:opacity-50"
              style={{
                backgroundColor: 'var(--btn-primary-bg)',
                color: 'var(--btn-primary-ink)',
              }}
            >
              {saving ? (ko ? '저장 중...' : 'Saving...') : ko ? '저장' : 'Save'}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
