import type { OperationReceipt } from '@agistack/plugin-contracts/generated/OperationReceipt';
import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { SupervisionAction } from '@agistack/plugin-contracts/generated/SupervisionAction';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

// Presentation state only. The operation service decides which actions are legal.
export type ReviewState = {
  phase: 'checking' | 'unavailable' | 'paused' | 'guided';
  trigger?: string;
  failure?: string;
  retries?: number;
  deadline?: number;
  retryAt?: number;
  exhausted: boolean;
};

export function reviewHistory(events: readonly SessionEventDto[]) {
  const bindings = new Map<number, string>();
  const reviews = new Map<number, ReviewState>();
  for (const {payload} of events) {
    if (payload.type !== 'plugin_custom' || payload.data.plugin_id !== 'agistack.agent-runtime') continue;
    const {event_type, payload: data} = payload.data;
    if (!data || typeof data !== 'object' || Array.isArray(data) ||
        !('turn' in data) || typeof data.turn !== 'number') continue;
    const turn = data.turn;
    if (event_type === 'operation.bound.v1' && 'message' in data &&
        typeof data.message === 'string' && data.message.startsWith('op-') && data.message.length > 3) {
      bindings.set(turn, data.message.slice(3));
    }
    if (event_type !== 'supervisor.attempt.v1' && event_type !== 'supervisor.review.v1') continue;
    const phase = event_type === 'supervisor.attempt.v1' ? 'checking'
      : 'decision' in data ? data.decision : undefined;
    if (phase !== 'checking' && phase !== 'unavailable' && phase !== 'paused' && phase !== 'guided') {
      reviews.delete(turn);
      continue;
    }
    reviews.set(turn, {
      phase,
      trigger: 'trigger' in data && typeof data.trigger === 'string' ? data.trigger : undefined,
      failure: 'code' in data && typeof data.code === 'string' ? data.code : undefined,
      retries: 'attempt' in data && typeof data.attempt === 'number' ? Math.max(0, data.attempt - 1) : undefined,
      deadline: 'deadline_ms' in data && typeof data.deadline_ms === 'number' ? data.deadline_ms : undefined,
      retryAt: 'retry_at_ms' in data && typeof data.retry_at_ms === 'number' ? data.retry_at_ms : undefined,
      exhausted: 'exhausted' in data && data.exhausted === true,
    });
  }
  return {bindings, reviews};
}

// Only a verified, unstarted reservation may be continued. A successor ID
// alone is not evidence that it is safe to issue another request.
export function reservedAction(receipt?: OperationReceipt): SupervisionAction | undefined {
  if (!receipt?.successor_id || receipt.status !== 'awaiting_user' || receipt.revision == null ||
      receipt.task_id || receipt.supervision_restriction || !('reserved_supervision_action' in receipt)) return;
  const action = receipt.reserved_supervision_action;
  if (action !== 'guide' && action !== 'reassess' && action !== 'skip_once') return;
  if (receipt.failure?.code !== (action === 'guide' ? 'LOOP_PAUSED' : 'SUPERVISOR_UNAVAILABLE') ||
      !Array.isArray(receipt.failure.actions) || !receipt.failure.actions.includes(action)) return;
  return action;
}

export function reviewActions(review: ReviewState, receipt?: OperationReceipt): SupervisionAction[] {
  if (receipt?.status !== 'awaiting_user' || receipt.revision == null ||
      !Array.isArray(receipt.failure?.actions)) return [];
  const reserved = reservedAction(receipt);
  if (receipt.successor_id && !reserved) return [];
  const {code, actions} = receipt.failure;
  const allowed: SupervisionAction[] = [];
  if (code === 'SUPERVISOR_UNAVAILABLE' && review.phase === 'unavailable') {
    allowed.push('reassess');
    if (review.exhausted && !receipt.supervision_target) allowed.push('skip_once');
  } else if (code === 'LOOP_PAUSED' && review.phase === 'paused') {
    allowed.push('guide');
  } else return [];
  allowed.push('end_task');
  return allowed.filter(action => actions.includes(action) && (!reserved || action === reserved) &&
    (!receipt.supervision_restriction || action === 'end_task'));
}

export function remotePause(receipt?: OperationReceipt) {
  return receipt?.status === 'awaiting_user' && !!receipt.task_id && !!receipt.failure &&
    ['REMOTE_SUPERVISOR_UNAVAILABLE','REMOTE_LOOP_PAUSED','REMOTE_AWAITING_HUMAN'].includes(receipt.failure.code);
}

export function reviewIssue(cause: unknown, operationId: string) {
  if (!cause || typeof cause !== 'object' || !('failure' in cause)) return 'unconfirmed';
  const failure = cause.failure;
  if (!failure || typeof failure !== 'object' || !('code' in failure) ||
      !('operation_id' in failure) || failure.operation_id !== operationId) return 'unconfirmed';
  switch (failure.code) {
    case 'STALE_OPERATION':
    case 'OPERATION_CONFLICT': return 'stale';
    case 'INVALID_OPERATION': return 'invalid';
    case 'PERMISSION_DENIED': return 'denied';
    default: return 'unconfirmed';
  }
}

export function operationPath(id: string) {
  return '/operations/' + encodeURIComponent(id);
}

// A lost POST reply is reconciled with GET, including any child committed before disconnect.
export async function latestReceipt(
  routes: Pick<PluginUiSdk['routes'], 'fetch'>, sessionId: string, operationId: string,
) {
  const visited = new Set<string>();
  let id = operationId;
  while (id && !visited.has(id) && visited.size < 16) {
    visited.add(id);
    const receipt: OperationReceipt = await routes.fetch<OperationReceipt>(
      operationPath(id) + '?session_id=' + encodeURIComponent(sessionId));
    if (receipt.operation_id !== id || receipt.session_id !== sessionId) throw new Error();
    if (!receipt.successor_id || reservedAction(receipt) ||
        (receipt.status === 'failed' && receipt.failure?.actions.includes('resume'))) return receipt;
    id = receipt.successor_id;
  }
  throw new Error();
}
