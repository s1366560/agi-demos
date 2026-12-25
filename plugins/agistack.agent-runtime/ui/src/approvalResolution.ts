import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { HostRuntimeBridgeApi, RecoveryStore } from '@agistack/plugin-ui-sdk';
import type { ResolveApprovalOutcome } from './ApprovalCard';
import type { AgentRuntimeClient } from './agentRuntimeClient';
import { getSessionStoreResetEpoch, useSessionStore } from './sessionStore';

export function deriveApprovalTurn(
  events: readonly SessionEventDto[] | undefined,
  snapshotTurn: number | undefined,
  callId: string,
): number {
  let maxTurn = snapshotTurn && snapshotTurn > 0 ? snapshotTurn : 0;
  if (events) {
    for (let i = events.length - 1; i >= 0; i -= 1) {
      const p = events[i].payload;
      if (p.type === 'tool_call' && p.data.call_id === callId && p.data.turn > 0) {
        return p.data.turn;
      }
      if (
        (p.type === 'turn_start' || p.type === 'turn_end' || p.type === 'tool_call') &&
        p.data.turn > maxTurn
      ) {
        maxTurn = p.data.turn;
      }
    }
  }
  return maxTurn;
}

export function classifyApprovalError(err: unknown): {
  rejected: boolean;
  status?: number;
  code?: string;
} {
  const rec = (err ?? {}) as {
    status?: unknown;
    message?: unknown;
    failure?: { code?: unknown };
  };
  let status = typeof rec.status === 'number' && rec.status > 0 ? rec.status : undefined;
  if (status === undefined && typeof rec.message === 'string') {
    const match = /\bHTTP (\d{3})\b/.exec(rec.message);
    if (match) status = Number(match[1]);
  }
  const code = typeof rec.failure?.code === 'string' ? rec.failure.code : undefined;
  const rejected =
    status === 400 ||
    status === 403 ||
    status === 409 ||
    code === 'STALE_OPERATION' ||
    code === 'INVALID_OPERATION' ||
    code === 'OPERATION_CONFLICT' ||
    code === 'PERMISSION_DENIED';
  return { rejected, status, code };
}

export function approvalFeedbackMessage(
  kind: 'accepted' | 'unavailable' | 'storage' | 'rejected' | 'permission' | 'unconfirmed',
  isQuestion: boolean,
  zh: boolean,
): string {
  if (isQuestion) {
    switch (kind) {
      case 'accepted':
        return zh ? '回复已接收，正在原会话继续处理。' : 'Reply received; continuing in this session.';
      case 'unavailable':
        return zh
          ? '当前提问状态已更新，请核对后重新提交，已保留草稿。'
          : 'Question state refreshed. Please review and try again; your draft was kept.';
      case 'storage':
        return zh
          ? '未能记录本地提交凭证，回复未发送，已保留当前草稿。'
          : 'Could not record submission receipt locally. Reply was not sent and your draft was kept.';
      case 'permission':
        return zh
          ? '当前权限不足，未能提交回复，已保留当前草稿。'
          : 'Permission denied. Reply was not submitted and your draft was kept.';
      case 'rejected':
        return zh
          ? '当前提问状态已变更或已过期，未能提交，已保留草稿并刷新状态。'
          : 'Question state changed or expired. Reply was not submitted; your draft was kept and state refreshed.';
      case 'unconfirmed':
        return zh
          ? '回复是否已送达尚未确认，未自动重试，已保留草稿，请核对会话状态。'
          : 'Reply delivery is unconfirmed. Not retried automatically; your draft was kept—check session status.';
    }
  }
  switch (kind) {
    case 'accepted':
      return zh ? '审批已接收。' : 'Approval decision received.';
    case 'unavailable':
      return zh ? '待审批状态已更新，请核对后重试。' : 'Approval state refreshed. Please review and try again.';
    case 'storage':
      return zh ? '未能记录本地审批凭证，未发送请求。' : 'Could not record approval receipt locally; request not sent.';
    case 'permission':
      return zh ? '当前权限不足，未能提交审批。' : 'Permission denied. Approval was not submitted.';
    case 'rejected':
      return zh ? '审批已过期或状态变更，已刷新待审批列表。' : 'Approval expired or changed; pending approvals refreshed.';
    case 'unconfirmed':
      return zh ? '审批结果尚未确认，请核对回执。' : 'Approval outcome unknown. Check the receipt.';
  }
}

export interface ResolveApprovalContext {
  sid: string;
  callId: string;
  decision: string;
  text?: string;
  zh: boolean;
  inFlight: Set<string>;
  storage: RecoveryStore;
  client: AgentRuntimeClient;
  hostRuntime: HostRuntimeBridgeApi;
  markApprovalResolving: (sid: string, callId: string, toolName: string, decision: string, text?: string) => void;
  clearApprovalResolving: (sid: string, callId?: string) => void;
  refreshApprovals: (sid: string) => Promise<void>;
  refreshSummaries: () => Promise<void>;
}

export async function resolveApprovalOperation(
  ctx: ResolveApprovalContext,
): Promise<ResolveApprovalOutcome> {
  const {
    sid, callId, decision, text, zh, inFlight, storage, client, hostRuntime,
    markApprovalResolving, clearApprovalResolving, refreshApprovals, refreshSummaries,
  } = ctx;
  const key = `${sid}:${callId}`;
  const state = useSessionStore.getState();
  if (inFlight.has(key) || state.resolvingApprovalsBySession[sid]?.[callId]) {
    return { ok: false, code: 'IN_FLIGHT' };
  }
  const approval = state.approvalsBySession[sid]?.find((a) => a.call_id === callId);
  const isQuestion = approval?.kind === 'ask_user' || decision === 'answer';
  inFlight.add(key);
  const epoch = getSessionStoreResetEpoch();
  let storageRemembered = false;
  const id = crypto.randomUUID();
  try {
    let turn = deriveApprovalTurn(
      state.eventsBySession[sid],
      state.snapshotsBySession[sid]?.current_turn,
      callId,
    );
    if (approval && turn <= 0) {
      try {
        const freshSnap = await client.getSnapshot(sid);
        if (epoch !== getSessionStoreResetEpoch()) return { ok: false, code: 'SESSION_RESET' };
        if (freshSnap.current_turn > 0) turn = freshSnap.current_turn;
      } catch { /* fall through to prompt unavailable handling */ }
    }
    if (!approval || turn <= 0) {
      await refreshApprovals(sid);
      const msg = approvalFeedbackMessage('unavailable', isQuestion, zh);
      hostRuntime.notify(msg);
      return { ok: false, code: 'PROMPT_UNAVAILABLE', message: msg };
    }
    const toolName = approval.tool_name;
    if (!isQuestion) markApprovalResolving(sid, callId, toolName, decision, text);
    if (!(await storage.remember({ id, kind: 'approval', turn }))) {
      if (!isQuestion) clearApprovalResolving(sid, callId);
      const msg = approvalFeedbackMessage('storage', isQuestion, zh);
      hostRuntime.notify(msg);
      return { ok: false, code: 'RECOVERY_UNAVAILABLE', message: msg };
    }
    storageRemembered = true;
    if (epoch !== getSessionStoreResetEpoch()) return { ok: false, code: 'SESSION_RESET' };
    await client.resolveApproval(sid, callId, {
      decision,
      text: text ?? null,
      operation_id: id,
      expected_turn: turn,
      expected_approval_ms: approval.created_at_ms,
    });
    if (epoch === getSessionStoreResetEpoch() && isQuestion) {
      markApprovalResolving(sid, callId, toolName, decision, text);
    }
    await storage.forget(id);
    storageRemembered = false;
    return { ok: true, operationId: id, message: approvalFeedbackMessage('accepted', isQuestion, zh) };
  } catch (err) {
    if (epoch !== getSessionStoreResetEpoch()) return { ok: false, code: 'SESSION_RESET' };
    clearApprovalResolving(sid, callId);
    const info = classifyApprovalError(err);
    if (info.rejected && storageRemembered) {
      await storage.forget(id);
      storageRemembered = false;
    }
    const msg = approvalFeedbackMessage(
      info.rejected
        ? (info.status === 403 || info.code === 'PERMISSION_DENIED' ? 'permission' : 'rejected')
        : 'unconfirmed',
      isQuestion,
      zh,
    );
    hostRuntime.notify(msg);
    return {
      ok: false,
      code: info.code ?? (info.status ? `HTTP_${info.status}` : 'UNCONFIRMED'),
      message: msg,
      operationId: id,
    };
  } finally {
    inFlight.delete(key);
    if (epoch === getSessionStoreResetEpoch()) {
      await refreshApprovals(sid);
      void refreshSummaries();
    }
  }
}

