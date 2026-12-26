const PHASE_MAP: Record<string, Phase> = {
  inprogress: 'active', running: 'active', started: 'active', active: 'active', streaming: 'active', pending: 'pending',
  completed: 'done', complete: 'done', success: 'done', succeeded: 'done', done: 'done', failed: 'failed', error: 'failed', errored: 'failed',
  skipped: 'skipped', stopped: 'stopped', declined: 'stopped', denied: 'stopped', cancelled: 'stopped', canceled: 'stopped', interrupted: 'stopped',
};
export type Phase = 'active' | 'done' | 'failed' | 'stopped' | 'skipped' | 'pending' | 'other';
export const phaseOf = (status?: string): Phase | undefined => (status ? PHASE_MAP[status.toLowerCase().replace(/[\s_-]/g, '')] ?? 'other' : undefined);
export const isChangePhase = (phase?: Phase) => phase !== 'failed' && phase !== 'stopped' && phase !== 'skipped';
