import type { AttachmentMetaDto } from '@agistack/plugin-contracts/generated/AttachmentMetaDto';
import type { PendingApprovalDto } from '@agistack/plugin-contracts/generated/PendingApprovalDto';
import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@agistack/plugin-contracts/generated/SessionSnapshotDto';
import type { ActiveStreamState, PendingUserInput } from './sessionStreamHelpers';

export const MAX_CACHED_SESSIONS = 24;

export type SessionRuntimeStatus = 'idle' | 'running' | 'awaiting_approval' | 'error';

export interface SessionCacheSlice {
  activeSessionId: string | null;
  cachedSessionOrder: string[];
  eventsBySession: Record<string, SessionEventDto[]>;
  hasMoreEventsBySession: Record<string, boolean>;
  oldestEventSeqBySession: Record<string, number | null>;
  loadingOlderEventsBySession: Record<string, boolean>;
  snapshotsBySession: Record<string, SessionSnapshotDto>;
  attachmentsBySession: Record<string, AttachmentMetaDto[]>;
  approvalsBySession: Record<string, PendingApprovalDto[]>;
  streamingBySession: Record<string, ActiveStreamState>;
  pendingInputsBySession: Record<string, PendingUserInput[]>;
  sessionStatusById: Record<string, SessionRuntimeStatus>;
}

export function touchLruOrder(order: readonly string[], sessionId: string): string[] {
  const filtered = order.filter((id) => id !== sessionId);
  filtered.push(sessionId);
  return filtered;
}

export function deriveSessionStatus(opts: {
  approvals?: readonly PendingApprovalDto[];
  snapshot?: SessionSnapshotDto;
  streaming?: ActiveStreamState;
  error?: string | null;
}): SessionRuntimeStatus {
  const { approvals, snapshot, streaming, error } = opts;
  if (
    (approvals && approvals.length > 0) ||
    (snapshot && snapshot.pending_hitl_calls.length > 0) ||
    snapshot?.last_turn_end_reason === 'awaiting_human'
  ) {
    return 'awaiting_approval';
  }
  if (streaming?.active) {
    return 'running';
  }
  if (error) {
    return 'error';
  }
  return 'idle';
}

export function evictLruSessionCache(
  slice: SessionCacheSlice,
  maxCached = MAX_CACHED_SESSIONS,
): Pick<
  SessionCacheSlice,
  | 'cachedSessionOrder'
  | 'eventsBySession'
  | 'hasMoreEventsBySession'
  | 'oldestEventSeqBySession'
  | 'loadingOlderEventsBySession'
  | 'snapshotsBySession'
  | 'attachmentsBySession'
> {
  if (slice.cachedSessionOrder.length <= maxCached) {
    return {
      cachedSessionOrder: slice.cachedSessionOrder,
      eventsBySession: slice.eventsBySession,
      hasMoreEventsBySession: slice.hasMoreEventsBySession,
      oldestEventSeqBySession: slice.oldestEventSeqBySession,
      loadingOlderEventsBySession: slice.loadingOlderEventsBySession,
      snapshotsBySession: slice.snapshotsBySession,
      attachmentsBySession: slice.attachmentsBySession,
    };
  }

  const protectedIds = new Set<string>();
  if (slice.activeSessionId) protectedIds.add(slice.activeSessionId);
  for (const [sid, stream] of Object.entries(slice.streamingBySession)) {
    if (stream?.active) protectedIds.add(sid);
  }
  for (const [sid, approvals] of Object.entries(slice.approvalsBySession)) {
    if (approvals && approvals.length > 0) protectedIds.add(sid);
  }
  for (const [sid, pending] of Object.entries(slice.pendingInputsBySession)) {
    if (pending && pending.length > 0) protectedIds.add(sid);
  }
  for (const [sid, status] of Object.entries(slice.sessionStatusById)) {
    if (status === 'awaiting_approval' || status === 'running') protectedIds.add(sid);
  }

  const evictableCount = slice.cachedSessionOrder.length - maxCached;
  const evicted = new Set<string>();
  for (const sid of slice.cachedSessionOrder) {
    if (evicted.size >= evictableCount) break;
    if (!protectedIds.has(sid)) {
      evicted.add(sid);
    }
  }

  if (evicted.size === 0) {
    return {
      cachedSessionOrder: slice.cachedSessionOrder,
      eventsBySession: slice.eventsBySession,
      hasMoreEventsBySession: slice.hasMoreEventsBySession,
      oldestEventSeqBySession: slice.oldestEventSeqBySession,
      loadingOlderEventsBySession: slice.loadingOlderEventsBySession,
      snapshotsBySession: slice.snapshotsBySession,
      attachmentsBySession: slice.attachmentsBySession,
    };
  }

  const eventsBySession = { ...slice.eventsBySession };
  const hasMoreEventsBySession = { ...slice.hasMoreEventsBySession };
  const oldestEventSeqBySession = { ...slice.oldestEventSeqBySession };
  const loadingOlderEventsBySession = { ...slice.loadingOlderEventsBySession };
  const snapshotsBySession = { ...slice.snapshotsBySession };
  const attachmentsBySession = { ...slice.attachmentsBySession };

  for (const sid of evicted) {
    delete eventsBySession[sid];
    delete hasMoreEventsBySession[sid];
    delete oldestEventSeqBySession[sid];
    delete loadingOlderEventsBySession[sid];
    delete snapshotsBySession[sid];
    delete attachmentsBySession[sid];
  }

  return {
    cachedSessionOrder: slice.cachedSessionOrder.filter((id) => !evicted.has(id)),
    eventsBySession,
    hasMoreEventsBySession,
    oldestEventSeqBySession,
    loadingOlderEventsBySession,
    snapshotsBySession,
    attachmentsBySession,
  };
}

export function applySessionLru(
  s: SessionCacheSlice,
  sessionId: string,
  overrides: Partial<SessionCacheSlice> = {},
) {
  return evictLruSessionCache(
    {
      activeSessionId: overrides.activeSessionId ?? s.activeSessionId,
      cachedSessionOrder: touchLruOrder(s.cachedSessionOrder, sessionId),
      eventsBySession: overrides.eventsBySession ?? s.eventsBySession,
      hasMoreEventsBySession: overrides.hasMoreEventsBySession ?? s.hasMoreEventsBySession,
      oldestEventSeqBySession: overrides.oldestEventSeqBySession ?? s.oldestEventSeqBySession,
      loadingOlderEventsBySession:
        overrides.loadingOlderEventsBySession ?? s.loadingOlderEventsBySession,
      snapshotsBySession: overrides.snapshotsBySession ?? s.snapshotsBySession,
      attachmentsBySession: overrides.attachmentsBySession ?? s.attachmentsBySession,
      approvalsBySession: overrides.approvalsBySession ?? s.approvalsBySession,
      streamingBySession: overrides.streamingBySession ?? s.streamingBySession,
      pendingInputsBySession: overrides.pendingInputsBySession ?? s.pendingInputsBySession,
      sessionStatusById: overrides.sessionStatusById ?? s.sessionStatusById,
    },
    MAX_CACHED_SESSIONS,
  );
}

export function insertEventOrdered(
  existing: readonly SessionEventDto[],
  event: SessionEventDto,
): SessionEventDto[] {
  const n = existing.length;
  if (n === 0 || existing[n - 1].seq < event.seq) {
    return [...existing, event];
  }
  for (let i = n - 1; i >= 0; i -= 1) {
    if (existing[i].seq === event.seq) {
      return existing as SessionEventDto[];
    }
    if (existing[i].seq < event.seq) {
      return [...existing.slice(0, i + 1), event, ...existing.slice(i + 1)];
    }
  }
  return [event, ...existing];
}

export function mergeHydratedEvents(
  existing: readonly SessionEventDto[] | undefined,
  incoming: readonly SessionEventDto[],
): SessionEventDto[] {
  const bySeq = new Map<number, SessionEventDto>();
  let maxIncomingSeq = -1;
  for (const ev of incoming) {
    bySeq.set(ev.seq, ev);
    if (ev.seq > maxIncomingSeq) {
      maxIncomingSeq = ev.seq;
    }
  }
  if (existing) {
    for (const ev of existing) {
      if (ev.seq > maxIncomingSeq) {
        bySeq.set(ev.seq, ev);
      }
    }
  }
  return Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
}

export function consumeMatchingPendingInput(
  pendingList: readonly PendingUserInput[],
  event: SessionEventDto,
  isHuman: (ev: SessionEventDto) => boolean,
  extractTexts: (ev: SessionEventDto) => { fullText: string; firstText: string; hasImages: boolean },
  unwrapData: (ev: SessionEventDto) => Record<string, unknown>,
): PendingUserInput[] {
  if (pendingList.length === 0 || !isHuman(event)) {
    return pendingList as PendingUserInput[];
  }
  const { fullText, firstText, hasImages } = extractTexts(event);
  const messageId = unwrapData(event).message_id;
  const matchIdx = pendingList.findIndex((item) => {
    if (item.operationId) return messageId === 'op-' + item.operationId;
    if (typeof messageId === 'string' && messageId.startsWith('op-')) return false;
    const t = item.text.trim();
    if (t && (t === fullText || t === firstText)) return true;
    if (
      !t &&
      item.attachmentIds.length > 0 &&
      (hasImages || fullText === '' || firstText.startsWith('[Attachment '))
    ) {
      return true;
    }
    return false;
  });
  if (matchIdx < 0) return pendingList as PendingUserInput[];
  return pendingList.filter((_, idx) => idx !== matchIdx);
}
