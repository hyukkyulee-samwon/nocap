import type { ApprovalRequest, ApprovalResolution, HarnessThreadSummary, ThreadSnapshot } from '../../types';

export const waitingApproval = (thread?: HarnessThreadSummary) =>
  thread?.status === 'needs_approval' || (thread?.pending_approval_count ?? 0) > 0;

export interface ApprovalGate {
  thread: HarnessThreadSummary;
  requests: ApprovalRequest[];
}

export function approvalGate(thread?: HarnessThreadSummary, requests: ApprovalRequest[] = []): ApprovalGate | undefined {
  return thread && (waitingApproval(thread) || requests.length) ? { thread, requests } : undefined;
}

// Never infer a decline from a destructive style or use a persistent denial.
export function declineChoice({ thread, requests }: ApprovalGate) {
  const [request] = requests;
  if (requests.length !== 1 || thread.pending_approval_count > 1 || request.thread_id !== thread.thread_id || request.provider !== thread.provider
    || (request.turn_id && request.turn_id !== thread.active_turn_id) || !Number.isInteger(request.revision)) return;
  const decision = request.options?.find(o => ['deny', 'decline', 'reject_once'].includes(o.id))?.id;
  if (decision) return { id: request.approval_id, resolution: { decision, revision: request.revision } };
}

export function gateKey({ thread, requests }: ApprovalGate) {
  return JSON.stringify([thread.thread_id, thread.provider, thread.epoch, thread.active_turn_id, thread.settings?.api_credit_account_id, thread.pending_approval_count, thread.last_completed_seq ?? 0,
    requests.map(a => [a.approval_id, a.revision]).sort()]);
}

// Re-read before reserving even when keeping the approval. On a race or a lost
// response the caller keeps the user's draft and never retries automatically.
export async function confirmFollowup(gate: ApprovalGate, decline: boolean, api: {
  getHarnessThread: (id: string) => Promise<Pick<ThreadSnapshot, 'thread' | 'pending_approvals'>>;
  resolveHarnessApproval: (id: string, resolution: ApprovalResolution) => Promise<{ ok: boolean }>;
}) {
  const snapshot = await api.getHarnessThread(gate.thread.thread_id);
  const current = approvalGate(snapshot.thread, snapshot.pending_approvals);
  // A linked archive has no approval details. It may queue, but cannot decline.
  if (!current || !current.requests.length || current.requests.length !== current.thread.pending_approval_count || gateKey(gate) !== gateKey(gate.requests.length ? current : { ...current, requests: [] })) return false;
  if (!decline) return true;
  const requested = declineChoice(gate), verified = declineChoice(current);
  if (!requested || !verified || requested.resolution.decision !== verified.resolution.decision) return false;
  return (await api.resolveHarnessApproval(requested.id, requested.resolution)).ok;
}

export function isQueueKey(e: Pick<KeyboardEvent, 'key' | 'altKey' | 'ctrlKey' | 'metaKey' | 'shiftKey'>) {
  return e.key === 'Enter' && e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey;
}
