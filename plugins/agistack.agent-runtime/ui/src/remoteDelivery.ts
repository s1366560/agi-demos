import type { OperationReceipt } from '@agistack/plugin-contracts/generated/OperationReceipt';
import type { LocalOperation, RecoveryStore } from '@agistack/plugin-ui-sdk';
import { remotePause } from './supervision';

const supported = new Set<OperationReceipt['status']>([
  'accepted', 'running', 'pending', 'cancelling', 'unknown', 'awaiting_user',
  'completed', 'failed', 'cancelled', 'rejected',
]);

// Only the binding and status may enter the pending queue. The optional
// response body is for a single mounted view and must never be persisted.
export type RemoteDelivery = Pick<OperationReceipt, 'task_id' | 'status' | 'revision' | 'session_created_at_ms'>;

export function remoteReceipt(
  receipt: OperationReceipt | undefined, sid: string, op: string, created?: number, prior?: RemoteDelivery,
): RemoteDelivery | undefined {
  if (!receipt || receipt.operation_id !== op || receipt.session_id !== sid ||
      typeof receipt.task_id !== 'string' || !/^[A-Za-z0-9_-]{1,128}$/.test(receipt.task_id) ||
      !supported.has(receipt.status) || receipt.successor_id != null ||
      (prior?.task_id && prior.task_id !== receipt.task_id)) return;
  const {task_id, status, revision, session_created_at_ms} = receipt;
  // Older clients returned a pause without version fields. Such a notice
  // only links to the original session and cannot authorize a final reply.
  const legacyPause = remotePause(receipt) && revision == null && session_created_at_ms == null;
  if (!legacyPause && (session_created_at_ms == null || revision == null)) return;
  if (session_created_at_ms != null && (!Number.isSafeInteger(session_created_at_ms) || session_created_at_ms < 0 ||
      (created != null && created !== session_created_at_ms))) return;
  if (prior?.session_created_at_ms != null && prior.session_created_at_ms !== session_created_at_ms) return;
  if (revision != null && (!Number.isSafeInteger(revision) || revision <= 0)) return;
  if (prior?.revision != null && (revision == null || revision < prior.revision ||
      (revision === prior.revision && status !== prior.status))) return;
  if (status === 'completed' && receipt.failure) return;
  if (status === 'awaiting_user' && !remotePause(receipt)) return;
  return {task_id, status, revision, session_created_at_ms};
}

export function remoteAnswer(receipt: OperationReceipt, sid: string, op: string,
  created: number | undefined, prior: RemoteDelivery): string | undefined {
  const verified = remoteReceipt(receipt,sid,op,created,prior);
  if (prior.status !== 'completed' || verified?.status !== 'completed' ||
      verified.revision !== prior.revision || verified.session_created_at_ms !== prior.session_created_at_ms ||
      !('final_text' in receipt) || typeof receipt.final_text !== 'string') return;
  return receipt.final_text;
}

// Even an incomplete remote acknowledgement disarms resubmission. The next
// verified query can fill in the missing binding without relying on local events.
export function remoteTracking(
  op: LocalOperation, sid: string, receipt?: OperationReceipt, created?: number, prior?: RemoteDelivery,
): RemoteDelivery | undefined {
  if (op.kind !== 'remote' && op.kind !== 'send') return;
  const bound = receipt?.session_id === sid && receipt.operation_id === op.id &&
    typeof receipt.task_id === 'string' && receipt.task_id.trim() !== '';
  const remoteUnknown = receipt?.session_id === sid && receipt.operation_id === op.id &&
    receipt.status === 'unknown' && receipt.failure?.code === 'REMOTE_OUTCOME_UNCONFIRMED';
  if (!bound && !remoteUnknown && !prior && op.kind !== 'remote') return;
  return remoteReceipt(receipt,sid,op.id,created,prior) ?? prior ??
    {status:'unknown', task_id:bound ? receipt.task_id : undefined};
}

// A remote operation can be queried after a restart, even if its receipt
// is no longer available. It must never enter the local resend path.
export async function rememberRemote(storage: RecoveryStore, op: LocalOperation) {
  if (op.kind === 'send') await storage.remember({...op,kind:'remote'});
}
