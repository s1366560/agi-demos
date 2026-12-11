import { create } from 'zustand';

import type { AttachmentMetaDto } from '@/generated/AttachmentMetaDto';
import type { DeliverableDto } from '@/generated/DeliverableDto';
import type { HealthResponse } from '@/generated/HealthResponse';
import type { PendingApprovalDto } from '@/generated/PendingApprovalDto';
import type { PlanDocumentDto } from '@/generated/PlanDocumentDto';
import type { PresetSummaryDto } from '@/generated/PresetSummaryDto';
import type { ServerWireFrame } from '@/generated/ServerWireFrame';
import type { SessionEventDto } from '@/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@/generated/SessionSnapshotDto';
import type { SessionSummaryDto } from '@/generated/SessionSummaryDto';
import type { StreamFrameDto } from '@/generated/StreamFrameDto';
import type { TodoItemDto } from '@/generated/TodoItemDto';
import { normalizeWorkspaceInfo } from '@/components/workspace/workspaceUtils';

import type { UpdateSessionMetaRequest } from '@/generated/UpdateSessionMetaRequest';
import type { WorkspaceInfoDto } from '@/generated/WorkspaceInfoDto';

export interface ActiveStreamToolCall {
  callId: string;
  name?: string;
  rawArguments: string;
}

export interface ActiveStreamState {
  turn: number;
  step: number;
  text: string;
  thinking: string;
  toolCallDeltas: Record<string, string>;
  toolCalls?: Record<string, ActiveStreamToolCall>;
  active: boolean;
  interrupted?: boolean;
  startedAtMs?: number;
  thinkingStartedAtMs?: number;
  thinkingEndedAtMs?: number;
}

export interface PendingUserInput {
  id: string;
  text: string;
  placement: 'turn' | 'steering';
  attachmentIds: string[];
  createdAtMs: number;
}

export interface ResolvingApproval {
  callId: string;
  toolName: string;
  decision: string;
  text?: string;
  startedAtMs: number;
}

interface PendingStreamBatch {
  sessionId: string;
  frame: StreamFrameDto;
}

let pendingStreamQueue: PendingStreamBatch[] = [];
let rafHandle: number | null = null;

function applyStreamFrame(
  prev: ActiveStreamState | undefined,
  frame: StreamFrameDto,
): ActiveStreamState {
  const now = Date.now();
  const sameTurn = Boolean(prev && prev.turn === frame.turn);
  const sameStep = Boolean(sameTurn && prev && prev.step === frame.step && prev.active);
  const preservedStart = sameTurn && prev?.startedAtMs ? prev.startedAtMs : now;

  switch (frame.frame) {
    case 'start':
      return {
        turn: frame.turn,
        step: frame.step,
        text: '',
        thinking: '',
        toolCallDeltas: {},
        toolCalls: {},
        active: true,
        interrupted: false,
        startedAtMs: preservedStart,
      };
    case 'text_delta': {
      const base = sameStep ? prev : undefined;
      return {
        turn: frame.turn,
        step: frame.step,
        text: (base?.text ?? '') + frame.text,
        thinking: base?.thinking ?? '',
        toolCallDeltas: base?.toolCallDeltas ?? {},
        toolCalls: base?.toolCalls ?? {},
        active: true,
        interrupted: false,
        startedAtMs: preservedStart,
        thinkingStartedAtMs: base?.thinkingStartedAtMs,
        thinkingEndedAtMs:
          base?.thinkingStartedAtMs && !base.thinkingEndedAtMs ? now : base?.thinkingEndedAtMs,
      };
    }
    case 'thinking_delta': {
      const base = sameStep ? prev : undefined;
      return {
        turn: frame.turn,
        step: frame.step,
        text: base?.text ?? '',
        thinking: (base?.thinking ?? '') + frame.text,
        toolCallDeltas: base?.toolCallDeltas ?? {},
        toolCalls: base?.toolCalls ?? {},
        active: true,
        interrupted: false,
        startedAtMs: preservedStart,
        thinkingStartedAtMs: base?.thinkingStartedAtMs ?? now,
        thinkingEndedAtMs: undefined,
      };
    }
    case 'tool_call_delta': {
      const base = sameStep ? prev : undefined;
      const nextDeltas = { ...(base?.toolCallDeltas ?? {}) };
      nextDeltas[frame.call_id] = (nextDeltas[frame.call_id] ?? '') + frame.delta;

      const prevToolCalls = base?.toolCalls ?? {};
      const existingCall = prevToolCalls[frame.call_id];
      const nextName =
        typeof frame.name === 'string' && frame.name.trim()
          ? frame.name.trim()
          : existingCall?.name;
      const nextCalls: Record<string, ActiveStreamToolCall> = {
        ...prevToolCalls,
        [frame.call_id]: {
          callId: frame.call_id,
          name: nextName,
          rawArguments: (existingCall?.rawArguments ?? '') + frame.delta,
        },
      };

      return {
        turn: frame.turn,
        step: frame.step,
        text: base?.text ?? '',
        thinking: base?.thinking ?? '',
        toolCallDeltas: nextDeltas,
        toolCalls: nextCalls,
        active: true,
        interrupted: false,
        startedAtMs: preservedStart,
        thinkingStartedAtMs: base?.thinkingStartedAtMs,
        thinkingEndedAtMs:
          base?.thinkingStartedAtMs && !base.thinkingEndedAtMs ? now : base?.thinkingEndedAtMs,
      };
    }
    case 'end': {
      const matchEnd = Boolean(sameTurn && prev && prev.step === frame.step);
      const base = matchEnd ? prev : undefined;
      return {
        turn: frame.turn,
        step: frame.step,
        text: base?.text ?? '',
        thinking: base?.thinking ?? '',
        toolCallDeltas: base?.toolCallDeltas ?? {},
        toolCalls: base?.toolCalls ?? {},
        active: false,
        interrupted: Boolean(frame.interrupted),
        startedAtMs: preservedStart,
        thinkingStartedAtMs: base?.thinkingStartedAtMs,
        thinkingEndedAtMs:
          base?.thinkingStartedAtMs && !base.thinkingEndedAtMs ? now : base?.thinkingEndedAtMs,
      };
    }
  }
}

function unwrapEventData(event: SessionEventDto): Record<string, unknown> {
  return ((event.payload?.data as Record<string, unknown> | undefined) ??
    event.payload ??
    {}) as Record<string, unknown>;
}

function extractUserEventTexts(event: SessionEventDto): {
  fullText: string;
  firstText: string;
  hasImages: boolean;
} {
  const data = unwrapEventData(event);
  if (Array.isArray(data.content)) {
    const parts: string[] = [];
    let hasImages = false;
    for (const block of data.content) {
      if (block && typeof block === 'object') {
        const b = block as Record<string, unknown>;
        const kind = b.kind ?? b.type;
        if (kind === 'image_ref') {
          hasImages = true;
        } else if ((kind === 'text' || !kind) && typeof b.text === 'string') {
          parts.push(b.text);
        }
      }
    }
    const firstText = (parts[0] ?? '').trim();
    const fullText = parts.join('\n').trim();
    return { fullText, firstText, hasImages };
  }
  const fallback = (event.text ?? '').trim();
  return { fullText: fallback, firstText: fallback, hasImages: false };
}

const INTERNAL_HITL_PREFIXES = [
  '[HITL Approved Once]',
  '[HITL Approved Session]',
  '[HITL Denied]',
  "[Human Answer to '",
];

function isHumanUserMessage(event: SessionEventDto): boolean {
  if (event.event_type !== 'user_message') return false;
  const data = unwrapEventData(event);
  const source = data.source as Record<string, unknown> | undefined;
  const kind = typeof source?.kind === 'string' ? source.kind : 'user';
  if (kind !== 'user') return false;
  const { firstText } = extractUserEventTexts(event);
  if (INTERNAL_HITL_PREFIXES.some((prefix) => firstText.startsWith(prefix))) {
    return false;
  }
  return true;
}

function insertEventOrdered(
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

function consumeMatchingPendingInput(
  pendingList: readonly PendingUserInput[],
  event: SessionEventDto,
): PendingUserInput[] {
  if (pendingList.length === 0 || !isHumanUserMessage(event)) {
    return pendingList as PendingUserInput[];
  }
  const { fullText, firstText, hasImages } = extractUserEventTexts(event);
  const matchIdx = pendingList.findIndex((item) => {
    const t = item.text.trim();
    if (t && (t === fullText || t === firstText)) return true;
    if (!t && item.attachmentIds.length > 0 && (hasImages || fullText === '' || firstText.startsWith('[Attachment '))) {
      return true;
    }
    return false;
  });
  if (matchIdx < 0) return pendingList as PendingUserInput[];
  return pendingList.filter((_, idx) => idx !== matchIdx);
}

export interface SessionStoreState {
  health: HealthResponse | null;
  wsConnected: boolean;
  workspaceInfo: WorkspaceInfoDto | null;
  sessions: string[];
  sessionSummaries: Record<string, SessionSummaryDto>;
  activeSessionId: string | null;
  presets: PresetSummaryDto[];
  selectedPresetId: string | null;
  permissionPreset: string;
  eventsBySession: Record<string, SessionEventDto[]>;
  snapshotsBySession: Record<string, SessionSnapshotDto>;
  approvalsBySession: Record<string, PendingApprovalDto[]>;
  resolvingApprovalsBySession: Record<string, Record<string, ResolvingApproval>>;
  modeBySession: Record<string, string>;
  planBySession: Record<string, PlanDocumentDto | null>;
  todosBySession: Record<string, TodoItemDto[]>;
  deliverablesBySession: Record<string, DeliverableDto[]>;
  attachmentsBySession: Record<string, AttachmentMetaDto[]>;
  streamingBySession: Record<string, ActiveStreamState>;
  pendingInputsBySession: Record<string, PendingUserInput[]>;
  lastError: string | null;

  setHealth: (health: HealthResponse) => void;
  setWsConnected: (connected: boolean) => void;
  setWorkspaceInfo: (info: WorkspaceInfoDto | null) => void;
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
  setPermissionPreset: (preset: string) => void;
  setApprovals: (sessionId: string, approvals: PendingApprovalDto[]) => void;
  markApprovalResolving: (
    sessionId: string,
    callId: string,
    toolName: string,
    decision: string,
    text?: string,
  ) => void;
  clearApprovalResolving: (sessionId: string, callId?: string) => void;
  setSessionMode: (sessionId: string, mode: string) => void;
  setSessionPlan: (sessionId: string, plan: PlanDocumentDto | null) => void;
  setSessionTodos: (sessionId: string, todos: TodoItemDto[]) => void;
  setSessionDeliverables: (sessionId: string, deliverables: DeliverableDto[]) => void;
  setSessionAttachments: (sessionId: string, attachments: AttachmentMetaDto[]) => void;
  addPendingInput: (sessionId: string, input: PendingUserInput) => void;
  clearPendingInput: (sessionId: string, inputId?: string) => void;
  hydrateSession: (
    sessionId: string,
    events: SessionEventDto[],
    snapshot: SessionSnapshotDto,
  ) => void;
  ingestWireFrame: (frame: ServerWireFrame) => void;
  flushStreamBuffer: () => void;
  clearError: () => void;
  reset: () => void;
}

const initialState = {
  health: null,
  wsConnected: false,
  workspaceInfo: null as WorkspaceInfoDto | null,
  sessions: [] as string[],
  sessionSummaries: {} as Record<string, SessionSummaryDto>,
  activeSessionId: null as string | null,
  presets: [] as PresetSummaryDto[],
  selectedPresetId: null as string | null,
  permissionPreset: 'full_access',
  eventsBySession: {} as Record<string, SessionEventDto[]>,
  snapshotsBySession: {} as Record<string, SessionSnapshotDto>,
  approvalsBySession: {} as Record<string, PendingApprovalDto[]>,
  resolvingApprovalsBySession: {} as Record<string, Record<string, ResolvingApproval>>,
  modeBySession: {} as Record<string, string>,
  planBySession: {} as Record<string, PlanDocumentDto | null>,
  todosBySession: {} as Record<string, TodoItemDto[]>,
  deliverablesBySession: {} as Record<string, DeliverableDto[]>,
  attachmentsBySession: {} as Record<string, AttachmentMetaDto[]>,
  streamingBySession: {} as Record<string, ActiveStreamState>,
  pendingInputsBySession: {} as Record<string, PendingUserInput[]>,
  lastError: null as string | null,
};

export const useSessionStore = create<SessionStoreState>((set, get) => ({
  ...initialState,

  setHealth: (health) => set({ health }),

  setWsConnected: (wsConnected) => set({ wsConnected }),

  setWorkspaceInfo: (workspaceInfo) =>
    set({ workspaceInfo: workspaceInfo ? normalizeWorkspaceInfo(workspaceInfo) : null }),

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
            session_id: sessionId,
            title,
            parent_session_id: prev?.parent_session_id ?? null,
            agent_preset: prev?.agent_preset ?? null,
            workspace_root: prev?.workspace_root ?? s.workspaceInfo?.current_root ?? null,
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
                : (prev?.workspace_root ?? s.workspaceInfo?.current_root ?? null),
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
      const nextEvents = { ...s.eventsBySession };
      delete nextEvents[sessionId];
      const nextSnaps = { ...s.snapshotsBySession };
      delete nextSnaps[sessionId];
      const nextApprovals = { ...s.approvalsBySession };
      delete nextApprovals[sessionId];
      const nextResolving = { ...s.resolvingApprovalsBySession };
      delete nextResolving[sessionId];
      const nextModes = { ...s.modeBySession };
      delete nextModes[sessionId];
      const nextPlans = { ...s.planBySession };
      delete nextPlans[sessionId];
      const nextTodos = { ...s.todosBySession };
      delete nextTodos[sessionId];
      const nextDeliverables = { ...s.deliverablesBySession };
      delete nextDeliverables[sessionId];
      const nextAttachments = { ...s.attachmentsBySession };
      delete nextAttachments[sessionId];
      const nextStreaming = { ...s.streamingBySession };
      delete nextStreaming[sessionId];
      const nextPending = { ...s.pendingInputsBySession };
      delete nextPending[sessionId];
      return {
        sessions: nextSessions,
        sessionSummaries: nextSummaries,
        eventsBySession: nextEvents,
        snapshotsBySession: nextSnaps,
        approvalsBySession: nextApprovals,
        resolvingApprovalsBySession: nextResolving,
        modeBySession: nextModes,
        planBySession: nextPlans,
        todosBySession: nextTodos,
        deliverablesBySession: nextDeliverables,
        attachmentsBySession: nextAttachments,
        streamingBySession: nextStreaming,
        pendingInputsBySession: nextPending,
        activeSessionId:
          s.activeSessionId === sessionId ? (nextSessions[0] ?? null) : s.activeSessionId,
      };
    }),

  addSession: (sessionId) =>
    set((s) => ({
      sessions: s.sessions.includes(sessionId) ? s.sessions : [sessionId, ...s.sessions],
    })),

  setActiveSession: (activeSessionId) => set({ activeSessionId }),

  setPresets: (presets) =>
    set((s) => ({
      presets,
      selectedPresetId: s.selectedPresetId ?? presets[0]?.id ?? null,
    })),

  setSelectedPresetId: (selectedPresetId) => set({ selectedPresetId }),

  setPermissionPreset: (permissionPreset) => set({ permissionPreset }),

  setApprovals: (sessionId, approvals) =>
    set((s) => ({
      approvalsBySession: { ...s.approvalsBySession, [sessionId]: approvals },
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

  setSessionMode: (sessionId, mode) =>
    set((s) => ({
      modeBySession: { ...s.modeBySession, [sessionId]: mode },
    })),

  setSessionPlan: (sessionId, plan) =>
    set((s) => ({
      planBySession: { ...s.planBySession, [sessionId]: plan },
    })),

  setSessionTodos: (sessionId, todos) =>
    set((s) => ({
      todosBySession: { ...s.todosBySession, [sessionId]: todos },
    })),

  setSessionDeliverables: (sessionId, deliverables) =>
    set((s) => ({
      deliverablesBySession: { ...s.deliverablesBySession, [sessionId]: deliverables },
    })),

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

  hydrateSession: (sessionId, events, snapshot) =>
    set((s) => {
      const mergedEvents = mergeHydratedEvents(s.eventsBySession[sessionId], events);
      const nextSnap =
        s.snapshotsBySession[sessionId] &&
        s.snapshotsBySession[sessionId].event_count > snapshot.event_count &&
        mergedEvents.length > events.length
          ? s.snapshotsBySession[sessionId]
          : snapshot;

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

      return {
        sessions: s.sessions.includes(sessionId) ? s.sessions : [sessionId, ...s.sessions],
        eventsBySession: { ...s.eventsBySession, [sessionId]: mergedEvents },
        snapshotsBySession: { ...s.snapshotsBySession, [sessionId]: nextSnap },
        pendingInputsBySession: nextPending,
        streamingBySession: nextStreaming,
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
      for (const item of batch) {
        nextStreaming[item.sessionId] = applyStreamFrame(
          nextStreaming[item.sessionId],
          item.frame,
        );
      }
      return { streamingBySession: nextStreaming };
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
          if (
            nextResolving[session_id] &&
            (evType === 'user_message' ||
              evType === 'assistant_message' ||
              ((evType === 'turn_end' || evType === 'turn_ended') &&
                String(data.reason ?? '').toLowerCase() !== 'awaiting_human'))
          ) {
            nextResolving = { ...s.resolvingApprovalsBySession };
            delete nextResolving[session_id];
          }

          return {
            sessions: s.sessions.includes(session_id)
              ? s.sessions
              : [session_id, ...s.sessions],
            eventsBySession: { ...s.eventsBySession, [session_id]: nextEvents },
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
          return {
            snapshotsBySession: {
              ...s.snapshotsBySession,
              [sid]: wireFrame.snapshot,
            },
            resolvingApprovalsBySession: nextResolving,
          };
        });
        break;
      }
      case 'error': {
        set((s) => {
          const nextPending = { ...s.pendingInputsBySession };
          const nextResolving = { ...s.resolvingApprovalsBySession };
          if (s.activeSessionId) {
            delete nextPending[s.activeSessionId];
            delete nextResolving[s.activeSessionId];
          }
          return {
            lastError: wireFrame.message,
            pendingInputsBySession: nextPending,
            resolvingApprovalsBySession: nextResolving,
          };
        });
        break;
      }
    }
  },

  clearError: () => set({ lastError: null }),

  reset: () => {
    pendingStreamQueue = [];
    if (rafHandle !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(rafHandle);
      rafHandle = null;
    }
    set(initialState);
  },
}));
