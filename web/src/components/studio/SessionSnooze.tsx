import { useEffect, useRef, useState } from 'react';
import { AlarmClock } from 'lucide-react';
import { api } from '../../api';
import { ModalShell, useEscape } from '../modalShared';

export function SessionSnooze({ id, epoch, ko, notify, className }: {
  id: string; epoch: string; ko: boolean; notify: (text: string) => void; className: string;
}) {
  const [open, setOpen] = useState(false);
  const [until, setUntil] = useState<number>();
  const [busy, setBusy] = useState(false);
  const saving = useRef(false);
  const label = ko ? '나중에 알림' : 'Remind me later';
  const close = () => { if (!saving.current) { setOpen(false); setUntil(undefined); } };
  useEscape(open, close);
  useEffect(() => {
    if (!open) return;
    let live = true;
    api.sessionSnooze(id).then(result => {
      if (live) setUntil(result.until_ms);
    }, () => {
      if (live) { close(); notify(ko ? '예약 정보를 가져오지 못했습니다.' : 'Could not load this reminder.'); }
    });
    return () => { live = false; };
  }, [open, id, epoch]);
  const time = (ms: number) => new Date(ms).toLocaleTimeString(ko ? 'ko-KR' : 'en-US', { hour: 'numeric', minute: '2-digit' });
  async function save(minutes: number) {
    if (saving.current || until === undefined) return;
    saving.current = true;
    setBusy(true);
    try {
      const { until_ms } = await api.sessionSnooze(id, { epoch, minutes, expected_until_ms: until });
      notify(until_ms ? (ko ? time(until_ms) + '에 다시 알려드릴게요.' : 'Reminder set for ' + time(until_ms))
        : ko ? '알림 예약을 취소했습니다.' : 'Reminder cancelled.');
    } catch (error) {
      if (error instanceof Error && error.message.includes('session_notifications_disabled')) {
        notify(ko ? '설정에서 세션 완료 알림을 켠 뒤 다시 예약해 주세요.' : 'Turn on session completion notifications in Settings to schedule a reminder.');
        return;
      }
      notify(ko ? '저장 여부를 확인하지 못했습니다. 예약 시간을 다시 확인하세요.' : 'Could not confirm the change. Check the reminder again.');
    } finally {
      saving.current = false; setBusy(false); close();
    }
  }
  return <>
    <button type="button" className={className} aria-label={label} onClick={() => setOpen(true)}><AlarmClock size={14}/></button>
    {open && <ModalShell className="max-w-sm space-y-3 overflow-auto p-5" label={label} onClose={close}>
      <h3 className="font-semibold">{label}</h3>
      <p className="text-sm text-[var(--ink-secondary)]">{ko ? '이 시간 동안 완료 알림을 미룹니다. 승인 요청은 바로 알려드려요.' : 'Pause completion notifications for this chat. Approval requests still arrive immediately.'}</p>
      {until === undefined && <p role="status" className="text-xs">{ko ? '확인 중…' : 'Checking…'}</p>}
      {!!until && <p className="text-sm font-medium">{ko ? '알림 예정 ' : 'Scheduled for '}{time(until)}</p>}
      <div className="flex gap-2">
        {[15, 60, 240].map((minutes, i) => <button key={minutes} type="button" className="te-key flex-1 rounded-md py-2 text-sm disabled:opacity-40"
          disabled={busy || until === undefined} onClick={() => void save(minutes)}>
          {(ko ? ['15분 뒤', '1시간 뒤', '4시간 뒤'] : ['15 min', '1 hour', '4 hours'])[i]}
        </button>)}
      </div>
      <div className="flex items-center justify-end gap-2 text-sm">
        {!!until && <button type="button" className="mr-auto py-2 text-[var(--danger-ink)]" disabled={busy} onClick={() => void save(0)}>{ko ? '알림 예약 취소' : 'Cancel reminder'}</button>}
        <button type="button" data-autofocus className="px-2 py-2" disabled={busy} onClick={close}>{ko ? '닫기' : 'Close'}</button>
      </div>
    </ModalShell>}
  </>;
}
