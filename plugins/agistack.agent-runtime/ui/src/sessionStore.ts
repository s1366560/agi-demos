import { create } from 'zustand';

import { coveredByNetworkNotice, isTerminalNetworkError } from './networkFailure';
import type { AttachmentMetaDto } from '@agistack/plugin-contracts/generated/AttachmentMetaDto';
import type { HealthResponse } from '@agistack/plugin-contracts/generated/HealthResponse';
import type { PendingApprovalDto } from '@agistack/plugin-contracts/generated/PendingApprovalDto';
import type { PresetSummaryDto } from '@agistack/plugin-contracts/generated/PresetSummaryDto';
import type { ServerWireFrame } from '@agistack/plugin-contracts/generated/ServerWireFrame';
import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@agistack/plugin-contracts/generated/SessionSnapshotDto';
import type { SessionSummaryDto } from '@agistack/plugin-contracts/generated/SessionSummaryDto';
import type { StreamFrameDto } from '@agistack/plugin-contracts/generated/StreamFrameDto';
import type { UpdateSessionMetaRequest } from '@agistack/plugin-contracts/generated/UpdateSessionMetaRequest';

import {
  applyStreamFrame,
  extractUserEventTexts,
  isHumanUserMessage,
  mergeOlderEvents,
  resolvePrependedPagination,
  unwrapEventData,
  type ActiveStreamState,
  type ActiveStreamToolCall,
  type PendingUserInput,
  type ResolvingApproval,
  type SessionEventsPaginationMeta,
} from './sessionStreamHelpers';

import {
  applySessionLru,
  consumeMatchingPendingInput as consumePendingInput,
  deriveSessionStatus,
  insertEventOrdered,
  MAX_CACHED_SESSIONS,
  mergeHydratedEvents,
  touchLruOrder,
  type SessionRuntimeStatus,
} from './sessionCache';

export { MAX_CACHED_SESSIONS, mergeHydratedEvents };
export type {
  ActiveStreamState,
  ActiveStreamToolCall,
  PendingUserInput,
  ResolvingApproval,
  SessionEventsPaginationMeta,
  SessionRuntimeStatus,
};

interface PendingStreamBatch {
  sessionId: string;
  frame: StreamFrameDto;
}

let pendingStreamQueue: PendingStreamBatch[] = [];
let rafHandle: number | null = null;
let storeResetEpoch = 0;
let permissionRead = 0;

export const permissionTiers = ['read_only', 'workspace_write', 'full_access'];

// A slow bootstrap request must not overwrite a fresh reading from settings.
export function beginPermissionRead() {
  const generation = ++permissionRead;
  return (preset: string | null) => {
    if (generation !== permissionRead) return;
    useSessionStore.getState().setPermissionPreset(
      preset && permissionTiers.includes(preset) ? preset : null,
    );
  };
}

export function getSessionStoreResetEpoch(): number {
  return storeResetEpoch;
}

const consumeMatchingPendingInput = (
  pendingList: readonly PendingUserInput[],
  event: SessionEventDto,
): PendingUserInput[] =>
  consumePendingInput(pendingList, event, isHumanUserMessage, extractUserEventTexts, unwrapEventData);

export interface SessionStoreState {
  health: HealthResponse | null;
  wsConnected: boolean;
  sessions: string[];
  sessionSummaries: Record<string, SessionSummaryDto>;
  activeSessionId: string | null;
  presets: PresetSummaryDto[];
  presetOverrides: Record<string, string | null>;
  permissionPreset: string | null;
  eventsBySession: Record<string, SessionEventDto[]>;
  hasMoreEventsBySession: Record<string, boolean>;
  oldestEventSeqBySession: Record<string, number | null>;
  loadingOlderEventsBySession: Record<string, boolean>;
  snapshotsBySession: Record<string, SessionSnapshotDto>;
  approvalsBySession: Record<string, PendingApprovalDto[]>;
  resolvingApprovalsBySession: Record<string, Record<string, ResolvingApproval>>;
  attachmentsBySession: Record<string, AttachmentMetaDto[]>;
  streamingBySession: Record<string, ActiveStreamState>;
  pendingInputsBySession: Record<string, PendingUserInput[]>;
  cachedSessionOrder: string[];
  errorsBySession: Record<string, string>;
  sessionStatusById: Record<string, SessionRuntimeStatus>;
  lastError: string | null;

  setHealth: (health: HealthResponse) => void;
  setWsConnected: (connected: boolean) => void;
  setSessions: (sessions: string[]) => void;
  setSessionSummaries: (rows: SessionSummaryDto[]) => void;
  updateSessionTitle: (sessionId: string, title: string) => void;
  updateSessionMetaLocal: (
    sessionId: string,
    update: Partial<UpdateSessionMetaRequest>,
  ) => void;
  removeSessionLocal: (sessionId: string) => void;
  addSession: (sessionId: string) => void;
  setActiveSession: (sessionId: string | null) => void;
  setPresets: (presets: PresetSummaryDto[]) => void;
  setSelectedPresetId: (presetId: string | null) => void;
  setPermissionPreset: (preset: string | null) => void;
  setApprovals: (sessionId: string, approvals: PendingApprovalDto[]) => void;
  markApprovalResolving: (
    sessionId: string,
    callId: string,
    toolName: string,
    decision: string,
    text?: string,
  ) => void;
  clearApprovalResolving: (sessionId: string, callId?: string) => void;
  setSessionAttachments: (sessionId: string, attachments: AttachmentMetaDto[]) => void;
  addPendingInput: (sessionId: string, input: PendingUserInput) => void;
  clearPendingInput: (sessionId: string, inputId?: string) => void;
  hydrateSession: (
    sessionId: string,
    events: SessionEventDto[],
    snapshot: SessionSnapshotDto,
    pagination?: SessionEventsPaginationMeta,
  ) => void;
  prependOlderEvents: (
    sessionId: string,
    olderEvents: SessionEventDto[],
    pagination: SessionEventsPaginationMeta,
  ) => void;
  setLoadingOlderEvents: (sessionId: string, loading: boolean) => void;
  ingestWireFrame: (frame: ServerWireFrame) => void;
  flushStreamBuffer: () => void;
  clearError: () => void;
  reset: () => void;
}

/** An explicit null asks the host for its default even after a recorded preset. */
export function sessionPreset(state: SessionStoreState): string | null {
  const sid = state.activeSessionId;
  if (!sid) return null;
  return Object.prototype.hasOwnProperty.call(state.presetOverrides, sid)
    ? state.presetOverrides[sid]
    : state.sessionSummaries[sid]?.agent_preset ?? null;
}

const initialState = {
  health: null,
  wsConnected: false,
  sessions: [] as string[],
  sessionSummaries: {} as Record<string, SessionSummaryDto>,
  activeSessionId: null as string | null,
  presets: [] as PresetSummaryDto[],
  presetOverrides: {} as Record<string, string | null>,
  permissionPreset: null as string | null,
  eventsBySession: {} as Record<string, SessionEventDto[]>,
  hasMoreEventsBySession: {} as Record<string, boolean>,
  oldestEventSeqBySession: {} as Record<string, number | null>,
  loadingOlderEventsBySession: {} as Record<string, boolean>,
  snapshotsBySession: {} as Record<string, SessionSnapshotDto>,
  approvalsBySession: {} as Record<string, PendingApprovalDto[]>,
  resolvingApprovalsBySession: {} as Record<string, Record<string, ResolvingApproval>>,
  attachmentsBySession: {} as Record<string, AttachmentMetaDto[]>,
  streamingBySession: {} as Record<string, ActiveStreamState>,
  pendingInputsBySession: {} as Record<string, PendingUserInput[]>,
  cachedSessionOrder: [] as string[],
  errorsBySession: {} as Record<string, string>,
  sessionStatusById: {} as Record<string, SessionRuntimeStatus>,
  lastError: null as string | null,
};

export const useSessionStore = create<SessionStoreState>((set, get) => ({
  ...initialState,

  setHealth: (health) => set({ health }),

  setWsConnected: (wsConnected) => set({ wsConnected }),

  setSessions: (sessions) => set({ sessions }),

  setSessionSummaries: (rows) =>
    set((s) => {
      const map: Record<string, SessionSummaryDto> = { ...s.sessionSummaries };
      for (const row of rows) {
        map[row.session_id] = row;
      }
      return { sessionSummaries: map };
    }),

  updateSessionTitle: (sessionId, title) =>
    set((s) => {
      const prev = s.sessionSummaries[sessionId];
      const now = Date.now();
      return {
        sessionSummaries: {
          ...s.sessionSummaries,
          [sessionId]: {
            ...prev,
            session_id: sessionId,
            title,
            parent_session_id: prev?.parent_session_id ?? null,
            agent_preset: prev?.agent_preset ?? null,
            workspace_root: prev?.workspace_root ?? null,
            pinned: prev?.pinned ?? false,
            archived: prev?.archived ?? false,
            created_at_ms: prev?.created_at_ms ?? now,
            updated_at_ms: now,
          },
        },
      };
    }),

  updateSessionMetaLocal: (sessionId, update) =>
    set((s) => {
      const prev = s.sessionSummaries[sessionId];
      const now = Date.now();
      const nextArchived = update.archived ?? prev?.archived ?? false;
      const nextPinned = nextArchived ? false : (update.pinned ?? prev?.pinned ?? false);
      return {
        sessionSummaries: {
          ...s.sessionSummaries,
          [sessionId]: {
            ...prev,
            session_id: sessionId,
            title:
              update.title !== undefined && update.title !== null
                ? update.title
                : (prev?.title ?? null),
            parent_session_id: prev?.parent_session_id ?? null,
            agent_preset: prev?.agent_preset ?? null,
            workspace_root:
              update.workspace_root !== undefined && update.workspace_root !== null
                ? update.workspace_root
                : (prev?.workspace_root ?? null),
            pinned: nextPinned,
            archived: nextArchived,
            created_at_ms: prev?.created_at_ms ?? now,
            updated_at_ms: now,
          },
        },
      };
    }),

  removeSessionLocal: (sessionId) =>
    set((s) => {
      const nextSessions = s.sessions.filter((id) => id !== sessionId);
      const nextSummaries = { ...s.sessionSummaries };
      delete nextSummaries[sessionId];
      const presetOverrides = { ...s.presetOverrides };
      delete presetOverrides[sessionId];
      const nextEvents = { ...s.eventsBySession };
      delete nextEvents[sessionId];
      const nextHasMore = { ...s.hasMoreEventsBySession };
      delete nextHasMore[sessionId];
      const nextOldest = { ...s.oldestEventSeqBySession };
      delete nextOldest[sessionId];
      const nextLoadingOlder = { ...s.loadingOlderEventsBySession };
      delete nextLoadingOlder[sessionId];
      const nextSnaps = { ...s.snapshotsBySession };
      delete nextSnaps[sessionId];
      const nextApprovals = { ...s.approvalsBySession };
      delete nextApprovals[sessionId];
      const nextResolving = { ...s.resolvingApprovalsBySession };
      delete nextResolving[sessionId];
      const nextAttachments = { ...s.attachmentsBySession };
      delete nextAttachments[sessionId];
      const nextStreaming = { ...s.streamingBySession };
      delete nextStreaming[sessionId];
      const nextPending = { ...s.pendingInputsBySession };
      delete nextPending[sessionId];
      const nextErrors = { ...s.errorsBySession };
      delete nextErrors[sessionId];
      const nextStatuses = { ...s.sessionStatusById };
      delete nextStatuses[sessionId];
      const nextOrder = s.cachedSessionOrder.filter((id) => id !== sessionId);
      const nextActive =
        s.activeSessionId === sessionId ? (nextSessions[0] ?? null) : s.activeSessionId;
      return {
        sessions: nextSessions,
        presetOverrides,
        sessionSummaries: nextSummaries,
        eventsBySession: nextEvents,
        hasMoreEventsBySession: nextHasMore,
        oldestEventSeqBySession: nextOldest,
        loadingOlderEventsBySession: nextLoadingOlder,
        snapshotsBySession: nextSnaps,
        approvalsBySession: nextApprovals,
        resolvingApprovalsBySession: nextResolving,
        attachmentsBySession: nextAttachments,
        streamingBySession: nextStreaming,
        pendingInputsBySession: nextPending,
        cachedSessionOrder: nextOrder,
        errorsBySession: nextErrors,
        sessionStatusById: nextStatuses,
        activeSessionId: nextActive,
        lastError: nextActive ? (nextErrors[nextActive] ?? null) : null,
      };
    }),

  addSession: (sessionId) =>
    set((s) => ({
      sessions: s.sessions.includes(sessionId) ? s.sessions : [sessionId, ...s.sessions],
    })),

  setActiveSession: (activeSessionId) => set((s) => {
    const switching = activeSessionId !== s.activeSessionId;
    const candidateErr = activeSessionId
      ? (s.errorsBySession[activeSessionId] ?? (switching ? null : s.lastError))
      : (switching ? null : s.lastError);
    const nextLastError = activeSessionId && coveredByNetworkNotice(candidateErr, s.eventsBySession[activeSessionId])
      ? null
      : candidateErr;
    const nextOrder = activeSessionId && (s.eventsBySession[activeSessionId] || s.snapshotsBySession[activeSessionId])
      ? touchLruOrder(s.cachedSessionOrder, activeSessionId)
      : s.cachedSessionOrder;
    return {
      activeSessionId,
      cachedSessionOrder: nextOrder,
      lastError: nextLastError,
    };
  }),

  setPresets: (presets) => set({ presets }),

  setSelectedPresetId: (id) => set(s => s.activeSessionId
    ? { presetOverrides: { ...s.presetOverrides, [s.activeSessionId]: id } }
    : s),

  setPermissionPreset: (permissionPreset) => set({ permissionPreset }),

  setApprovals: (sessionId, approvals) =>
    set((s) => ({
      approvalsBySession: { ...s.approvalsBySession, [sessionId]: approvals },
      sessionStatusById: {
        ...s.sessionStatusById,
        [sessionId]: deriveSessionStatus({
          approvals,
          snapshot: s.snapshotsBySession[sessionId],
          streaming: s.streamingBySession[sessionId],
          error: s.errorsBySession[sessionId],
        }),
      },
    })),

  markApprovalResolving: (sessionId, callId, toolName, decision, text) =>
    set((s) => {
      const existingApprovals = s.approvalsBySession[sessionId] ?? [];
      const nextApprovals = existingApprovals.filter((a) => a.call_id !== callId);
      const prevResolving = s.resolvingApprovalsBySession[sessionId] ?? {};
      return {
        approvalsBySession: {
          ...s.approvalsBySession,
          [sessionId]: nextApprovals,
        },
        resolvingApprovalsBySession: {
          ...s.resolvingApprovalsBySession,
          [sessionId]: {
            ...prevResolving,
            [callId]: {
              callId,
              toolName,
              decision,
              text,
              startedAtMs: Date.now(),
            },
          },
        },
      };
    }),

  clearApprovalResolving: (sessionId, callId) =>
    set((s) => {
      const prev = s.resolvingApprovalsBySession[sessionId];
      if (!prev) return s;
      const nextMap = { ...s.resolvingApprovalsBySession };
      if (!callId) {
        delete nextMap[sessionId];
      } else {
        const nextForSession = { ...prev };
        delete nextForSession[callId];
        if (Object.keys(nextForSession).length === 0) {
          delete nextMap[sessionId];
        } else {
          nextMap[sessionId] = nextForSession;
        }
      }
      return { resolvingApprovalsBySession: nextMap };
    }),

  setSessionAttachments: (sessionId, attachments) =>
    set((s) => ({
      attachmentsBySession: { ...s.attachmentsBySession, [sessionId]: attachments },
    })),

  addPendingInput: (sessionId, input) =>
    set((s) => ({
      pendingInputsBySession: {
        ...s.pendingInputsBySession,
        [sessionId]: [...(s.pendingInputsBySession[sessionId] ?? []), input],
      },
    })),

  clearPendingInput: (sessionId, inputId) =>
    set((s) => {
      const existing = s.pendingInputsBySession[sessionId];
      if (!existing || existing.length === 0) return s;
      const nextList = inputId ? existing.filter((it) => it.id !== inputId) : [];
      const nextPending = { ...s.pendingInputsBySession };
      if (nextList.length === 0) {
        delete nextPending[sessionId];
      } else {
        nextPending[sessionId] = nextList;
      }
      return { pendingInputsBySession: nextPending };
    }),

  hydrateSession: (sessionId, events, snapshot, pagination) =>
    set((s) => {
      const mergedEvents = mergeHydratedEvents(s.eventsBySession[sessionId], events);
      // History and snapshot are independent reads. Even a complete page can
      // arrive with a snapshot taken before the live turn started.
      const current = s.snapshotsBySession[sessionId];
      const nextSnap = current && current.event_count > snapshot.event_count ? current : snapshot;

      let nextPending = s.pendingInputsBySession;
      let pendingList = s.pendingInputsBySession[sessionId];
      if (pendingList && pendingList.length > 0) {
        for (const ev of mergedEvents) {
          pendingList = consumeMatchingPendingInput(pendingList, ev);
          if (pendingList.length === 0) break;
        }
        nextPending = { ...s.pendingInputsBySession };
        if (pendingList.length === 0) {
          delete nextPending[sessionId];
        } else {
          nextPending[sessionId] = pendingList;
        }
      }

      let nextStreaming = s.streamingBySession;
      const curStream = s.streamingBySession[sessionId];
      if (
        curStream &&
        nextSnap.last_turn_end_reason !== null &&
        curStream.turn <= nextSnap.current_turn &&
        !curStream.active
      ) {
        nextStreaming = { ...s.streamingBySession };
        delete nextStreaming[sessionId];
      }

      const mergedMin = mergedEvents.length > 0 ? mergedEvents[0].seq : null;
      const prevOldest = s.oldestEventSeqBySession[sessionId] ?? null;
      const rawOldest = pagination ? pagination.oldestSeq : prevOldest;
      const nextOldest =
        rawOldest !== null && mergedMin !== null
          ? Math.min(rawOldest, mergedMin)
          : (rawOldest ?? mergedMin);
      const nextHasMore = Boolean(
        (pagination ? pagination.hasMore : s.hasMoreEventsBySession[sessionId]) &&
          mergedEvents.length > 0 &&
          nextOldest !== null &&
          nextOldest > 0,
      );

      let nextErrors = s.errorsBySession;
      if (nextErrors[sessionId] && coveredByNetworkNotice(nextErrors[sessionId], mergedEvents)) {
        nextErrors = { ...nextErrors };
        delete nextErrors[sessionId];
      }
      const nextStatuses = {
        ...s.sessionStatusById,
        [sessionId]: deriveSessionStatus({
          approvals: s.approvalsBySession[sessionId],
          snapshot: nextSnap,
          streaming: nextStreaming[sessionId],
          error: nextErrors[sessionId],
        }),
      };
      const evicted = applySessionLru(s, sessionId, {
        eventsBySession: { ...s.eventsBySession, [sessionId]: mergedEvents },
        hasMoreEventsBySession: { ...s.hasMoreEventsBySession, [sessionId]: nextHasMore },
        oldestEventSeqBySession: { ...s.oldestEventSeqBySession, [sessionId]: nextOldest },
        loadingOlderEventsBySession: { ...s.loadingOlderEventsBySession, [sessionId]: false },
        snapshotsBySession: { ...s.snapshotsBySession, [sessionId]: nextSnap },
        streamingBySession: nextStreaming,
        pendingInputsBySession: nextPending,
        sessionStatusById: nextStatuses,
      });

      return {
        sessions: s.sessions.includes(sessionId) ? s.sessions : [sessionId, ...s.sessions],
        lastError: sessionId === s.activeSessionId && coveredByNetworkNotice(s.lastError, mergedEvents)
          ? null
          : s.lastError,
        ...evicted,
        errorsBySession: nextErrors,
        sessionStatusById: nextStatuses,
        pendingInputsBySession: nextPending,
        streamingBySession: nextStreaming,
      };
    }),

  prependOlderEvents: (sessionId, olderEvents, pagination) =>
    set((s) => {
      const merged = mergeOlderEvents(s.eventsBySession[sessionId], olderEvents);
      const prevOldest = s.oldestEventSeqBySession[sessionId] ?? null;
      const resolved = resolvePrependedPagination(prevOldest, merged, olderEvents.length, pagination);
      return {
        eventsBySession: { ...s.eventsBySession, [sessionId]: merged },
        hasMoreEventsBySession: { ...s.hasMoreEventsBySession, [sessionId]: resolved.hasMore },
        oldestEventSeqBySession: { ...s.oldestEventSeqBySession, [sessionId]: resolved.oldestSeq },
        loadingOlderEventsBySession: { ...s.loadingOlderEventsBySession, [sessionId]: false },
      };
    }),

  setLoadingOlderEvents: (sessionId, loading) =>
    set((s) => {
      if (Boolean(s.loadingOlderEventsBySession[sessionId]) === loading) return s;
      return {
        loadingOlderEventsBySession: { ...s.loadingOlderEventsBySession, [sessionId]: loading },
      };
    }),

  flushStreamBuffer: () => {
    if (rafHandle !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(rafHandle);
      rafHandle = null;
    }
    if (pendingStreamQueue.length === 0) return;
    const batch = pendingStreamQueue;
    pendingStreamQueue = [];
    set((s) => {
      const nextStreaming = { ...s.streamingBySession };
      const nextStatuses = { ...s.sessionStatusById };
      for (const item of batch) {
        const updated = applyStreamFrame(
          nextStreaming[item.sessionId],
          item.frame,
        );
        nextStreaming[item.sessionId] = updated;
        nextStatuses[item.sessionId] = deriveSessionStatus({
          approvals: s.approvalsBySession[item.sessionId],
          snapshot: s.snapshotsBySession[item.sessionId],
          streaming: updated,
          error: s.errorsBySession[item.sessionId],
        });
      }
      return { streamingBySession: nextStreaming, sessionStatusById: nextStatuses };
    });
  },

  ingestWireFrame: (wireFrame) => {
    switch (wireFrame.wire) {
      case 'session_event': {
        get().flushStreamBuffer();
        const { session_id, event } = wireFrame;
        set((s) => {
          const existing = s.eventsBySession[session_id] ?? [];
          const nextEvents = insertEventOrdered(existing, event);
          if (nextEvents === existing) return s;
          const nextStreaming = { ...s.streamingBySession };
          const evType = event.event_type;
          const data = unwrapEventData(event);
          const evTurn = typeof data.turn === 'number' ? data.turn : 0;
          const evStep = typeof data.step === 'number' ? data.step : 0;
          const curStream = nextStreaming[session_id];

          if (evType === 'turn_end' || evType === 'turn_ended') {
            if (!curStream || evTurn === 0 || curStream.turn <= evTurn) {
              delete nextStreaming[session_id];
            }
          } else if (
            evType === 'assistant_message' ||
            evType === 'step_end' ||
            evType === 'assistant_attempt'
          ) {
            if (
              !curStream ||
              evTurn === 0 ||
              curStream.turn < evTurn ||
              (curStream.turn === evTurn && (evStep === 0 || curStream.step <= evStep))
            ) {
              delete nextStreaming[session_id];
            }
          }

          let nextPending = s.pendingInputsBySession;
          const pendingList = s.pendingInputsBySession[session_id];
          if (pendingList && pendingList.length > 0 && isHumanUserMessage(event)) {
            const remaining = consumeMatchingPendingInput(pendingList, event);
            if (remaining !== pendingList) {
              nextPending = { ...s.pendingInputsBySession };
              if (remaining.length === 0) {
                delete nextPending[session_id];
              } else {
                nextPending[session_id] = remaining;
              }
            }
          }

          let nextResolving = s.resolvingApprovalsBySession;
          const endReason = String(data.reason ?? '').toLowerCase();
          if (
            nextResolving[session_id] &&
            (evType === 'user_message' ||
              evType === 'assistant_message' ||
              ((evType === 'turn_end' || evType === 'turn_ended') &&
                endReason !== 'awaiting_human'))
          ) {
            nextResolving = { ...s.resolvingApprovalsBySession };
            delete nextResolving[session_id];
          }

          let nextErrors = s.errorsBySession;
          if (
            nextErrors[session_id] &&
            (evType === 'turn_end' || evType === 'assistant_attempt') &&
            coveredByNetworkNotice(nextErrors[session_id], nextEvents)
          ) {
            nextErrors = { ...nextErrors };
            delete nextErrors[session_id];
          }
          const nextStatus: SessionRuntimeStatus =
            (evType === 'turn_end' || evType === 'turn_ended') && endReason === 'awaiting_human'
              ? 'awaiting_approval'
              : deriveSessionStatus({
                  approvals: s.approvalsBySession[session_id],
                  snapshot: s.snapshotsBySession[session_id],
                  streaming: nextStreaming[session_id],
                  error: nextErrors[session_id],
                });
          const nextStatuses = { ...s.sessionStatusById, [session_id]: nextStatus };
          const evicted = applySessionLru(s, session_id, {
            eventsBySession: { ...s.eventsBySession, [session_id]: nextEvents },
            streamingBySession: nextStreaming,
            pendingInputsBySession: nextPending,
            sessionStatusById: nextStatuses,
          });

          return {
            sessions: s.sessions.includes(session_id)
              ? s.sessions
              : [session_id, ...s.sessions],
            lastError: session_id === s.activeSessionId &&
              (evType === 'turn_end' || evType === 'assistant_attempt') &&
              coveredByNetworkNotice(s.lastError, nextEvents)
                ? null
                : s.lastError,
            ...evicted,
            errorsBySession: nextErrors,
            sessionStatusById: nextStatuses,
            streamingBySession: nextStreaming,
            pendingInputsBySession: nextPending,
            resolvingApprovalsBySession: nextResolving,
          };
        });
        break;
      }
      case 'stream_frame': {
        pendingStreamQueue.push({
          sessionId: wireFrame.session_id,
          frame: wireFrame.frame,
        });
        if (typeof requestAnimationFrame === 'function') {
          if (rafHandle === null) {
            rafHandle = requestAnimationFrame(() => {
              rafHandle = null;
              get().flushStreamBuffer();
            });
          }
        } else {
          get().flushStreamBuffer();
        }
        break;
      }
      case 'projection': {
        set((s) => {
          const sid = wireFrame.session_id;
          if (s.snapshotsBySession[sid]?.event_count > wireFrame.snapshot.event_count) return s;
          let nextResolving = s.resolvingApprovalsBySession;
          const curResolving = s.resolvingApprovalsBySession[sid];
          if (
            curResolving &&
            wireFrame.snapshot.last_turn_end_reason !== 'awaiting_human'
          ) {
            const nextForSession: Record<string, ResolvingApproval> = {};
            for (const [cid, rec] of Object.entries(curResolving)) {
              if (wireFrame.snapshot.pending_hitl_calls.includes(cid)) {
                nextForSession[cid] = rec;
              }
            }
            nextResolving = { ...s.resolvingApprovalsBySession };
            if (Object.keys(nextForSession).length === 0) {
              delete nextResolving[sid];
            } else {
              nextResolving[sid] = nextForSession;
            }
          }
          const nextStatuses = {
            ...s.sessionStatusById,
            [sid]: deriveSessionStatus({
              approvals: s.approvalsBySession[sid],
              snapshot: wireFrame.snapshot,
              streaming: s.streamingBySession[sid],
              error: s.errorsBySession[sid],
            }),
          };
          const evicted = applySessionLru(s, sid, {
            snapshotsBySession: { ...s.snapshotsBySession, [sid]: wireFrame.snapshot },
            sessionStatusById: nextStatuses,
          });
          return {
            ...evicted,
            sessionStatusById: nextStatuses,
            resolvingApprovalsBySession: nextResolving,
          };
        });
        break;
      }
      case 'error': {
        set((s) => {
          const sid = wireFrame.session_id;
          const id = wireFrame.operation_id;
          if (id && sid) {
            const pending = s.pendingInputsBySession[sid];
            if (pending?.some(item => item.operationId === id)) {
              return { pendingInputsBySession: { ...s.pendingInputsBySession,
                [sid]: pending.map(item => item.operationId === id ? { ...item, deferred: true } : item) } };
            }
            // A durable failed turn has its own inline notice.
            if (s.eventsBySession[sid]?.some(ev => ev.payload.type === 'user_message' &&
              ev.payload.data.message_id === 'op-' + id)) return s;
          }
          const targetEvents = sid ? s.eventsBySession[sid] : (s.activeSessionId ? s.eventsBySession[s.activeSessionId] : undefined);
          if (isTerminalNetworkError(wireFrame.message) && coveredByNetworkNotice(wireFrame.message, targetEvents)) return s;
          const code = wireFrame.failure?.code ?? wireFrame.message;
          const nextErrors = sid ? { ...s.errorsBySession, [sid]: code } : s.errorsBySession;
          const nextStatuses = sid
            ? { ...s.sessionStatusById, [sid]: 'error' as SessionRuntimeStatus }
            : s.sessionStatusById;
          const updateActive = !sid || sid === s.activeSessionId;
          return {
            errorsBySession: nextErrors,
            sessionStatusById: nextStatuses,
            lastError: updateActive ? code : s.lastError,
          };
        });
        break;
      }
    }
  },

  clearError: () => set((s) => {
    const sid = s.activeSessionId;
    if (!sid || !s.errorsBySession[sid]) return { lastError: null };
    const nextErrors = { ...s.errorsBySession };
    delete nextErrors[sid];
    return {
      lastError: null,
      errorsBySession: nextErrors,
      sessionStatusById: {
        ...s.sessionStatusById,
        [sid]: deriveSessionStatus({
          approvals: s.approvalsBySession[sid],
          snapshot: s.snapshotsBySession[sid],
          streaming: s.streamingBySession[sid],
        }),
      },
    };
  }),

  reset: () => {
    storeResetEpoch += 1;
    permissionRead += 1;
    pendingStreamQueue = [];
    if (rafHandle !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(rafHandle);
      rafHandle = null;
    }
    set(initialState);
  },
}));
