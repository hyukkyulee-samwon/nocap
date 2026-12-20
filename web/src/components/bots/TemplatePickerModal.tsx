import { type ReactNode } from 'react';
import {
  Activity,
  Clock,
  FileText,
  GitPullRequest,
  Layers,
  ShieldCheck,
  Sliders,
} from 'lucide-react';
import type { Lang } from '../../i18n';
import { botPermissionLabel, BOTS_TEXT, botsTr } from '../../botsI18n';
import { HardwareLed, ToneChip } from '../InstrumentPrimitives';
import { CloseButton, modalBody, modalHeader, ModalShell, useEscape } from '../modalShared';
import { FALLBACK_BOT_TEMPLATES, formatScheduleSummary, type BotTemplate } from './botsTypes';

export interface TemplatePickerModalProps {
  open: boolean;
  lang: Lang;
  templates: readonly BotTemplate[];
  onSelect: (template: BotTemplate) => void;
  onClose: () => void;
}

function templateIcon(id: string): ReactNode {
  switch (id) {
    case 'test_build_health':
      return <Activity className="h-4 w-4" aria-hidden />;
    case 'git_diff_pr_summary':
      return <GitPullRequest className="h-4 w-4" aria-hidden />;
    case 'docs_drift_check':
      return <FileText className="h-4 w-4" aria-hidden />;
    case 'dependency_security_audit':
      return <ShieldCheck className="h-4 w-4" aria-hidden />;
    default:
      return <Sliders className="h-4 w-4" aria-hidden />;
  }
}

export function TemplatePickerModal({
  open,
  lang,
  templates,
  onSelect,
  onClose,
}: TemplatePickerModalProps) {
  useEscape(open, onClose);
  if (!open) return null;

  const txt = BOTS_TEXT[lang];
  const t = botsTr(lang);
  const ko = lang === 'ko';
  const items = templates.length > 0 ? templates : FALLBACK_BOT_TEMPLATES;

  return (
    <ModalShell framed labelledBy="bot-tpl-modal-title" onClose={onClose} className="max-w-2xl">
      <header className={modalHeader}>
        <HardwareLed tone="signal" size="sm" />
        <Layers className="h-4 w-4 text-[var(--ink-secondary)]" aria-hidden />
        <div className="min-w-0 flex-1">
          <h2 id="bot-tpl-modal-title" className="text-sm font-bold tracking-tight">
            {txt.tplModalTitle}
          </h2>
          <p className="truncate text-[11px] text-[var(--ink-muted)]">{txt.tplModalSubtitle}</p>
        </div>
        <CloseButton onClick={onClose} label={txt.btnClose} />
      </header>

      <div className={`${modalBody} space-y-2.5`}>
        {items.map((tpl, idx) => {
          const name = ko ? tpl.name_ko : tpl.name_en;
          const summary = ko ? tpl.summary_ko : tpl.summary_en;
          const prompt = ko ? tpl.prompt_ko : tpl.prompt_en;
          const sched = formatScheduleSummary(tpl.default_schedule, lang);

          return (
            <div
              key={tpl.id}
              className="bento-card flex flex-col gap-2.5 p-3.5 sm:flex-row sm:items-start sm:justify-between"
            >
              <div className="min-w-0 flex-1 space-y-1.5">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="te-well inline-flex size-7 shrink-0 items-center justify-center text-[var(--ink)]">
                    {templateIcon(tpl.id)}
                  </span>
                  <span className="font-mono-num text-[10.5px] text-[var(--ink-muted)]">
                    {String(idx + 1).padStart(2, '0')}
                  </span>
                  <h3 className="text-[13px] font-bold text-[var(--ink)]">{name}</h3>
                  <ToneChip tone={tpl.default_permission === 'worktree_write' ? 'warn' : 'ok'}>
                    {botPermissionLabel(tpl.default_permission, lang)}
                  </ToneChip>
                </div>

                <p className="text-xs leading-relaxed text-[var(--ink-secondary)]">{summary}</p>

                <div className="flex flex-wrap items-center gap-2 font-mono-num text-[11px] text-[var(--ink-muted)]">
                  <span className="inline-flex items-center gap-1">
                    <Clock className="h-3 w-3" aria-hidden />
                    <span>{sched}</span>
                  </span>
                  <span>·</span>
                  <span>
                    {t('최소 잉여', 'Min surplus')} +{Math.round(tpl.default_gate.min_surplus_pct)}%
                  </span>
                  <span>·</span>
                  <span>
                    {t('일일 상한', 'Max/day')} {tpl.default_gate.max_runs_per_day}
                  </span>
                </div>

                <div className="te-well line-clamp-2 px-2.5 py-1.5 font-mono-num text-[11px] text-[var(--ink-on-well)]">
                  {prompt}
                </div>
              </div>

              <div className="flex shrink-0 items-center sm:pt-1">
                <button
                  type="button"
                  data-autofocus={idx === 0 ? '' : undefined}
                  onClick={() => onSelect(tpl)}
                  className="te-key-primary inline-flex w-full cursor-pointer items-center justify-center rounded-[6px] px-3 py-1.5 text-xs font-semibold sm:w-auto"
                >
                  {txt.tplUseBtn}
                </button>
              </div>
            </div>
          );
        })}
      </div>
    </ModalShell>
  );
}
