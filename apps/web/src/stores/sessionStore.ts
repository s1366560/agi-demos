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
import type { UpdateSessionMetaRequest } from '@/generated/UpdateSessionMetaRequest';
import type { WorkspaceInfoDto } from '@/generated/WorkspaceInfoDto';

export interface ActiveStreamState {
  turn: number;
  step: number;
  text: string;
  thinking: string;
  toolCallDeltas: Record<string, string>;
  active: boolean;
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
  switch (frame.frame) {
    case 'start':
      return {
        turn: frame.turn,
        step: frame.step,
        text: '',
        thinking: '',
        toolCallDeltas: {},
        active: true,
      };
    case 'text_delta':
      return {
        turn: frame.turn,
        step: frame.step,
        text: (prev?.text ?? '') + frame.text,
        thinking: prev?.thinking ?? '',
        toolCallDeltas: prev?.toolCallDeltas ?? {},
        active: true,
      };
    case 'thinking_delta':
      return {
        turn: frame.turn,
        step: frame.step,
        text: prev?.text ?? '',
        thinking: (prev?.thinking ?? '') + frame.text,
        toolCallDeltas: prev?.toolCallDeltas ?? {},
        active: true,
      };
    case 'tool_call_delta': {
      const nextCalls = { ...(prev?.toolCallDeltas ?? {}) };
      nextCalls[frame.call_id] = (nextCalls[frame.call_id] ?? '') + frame.delta;
      return {
        turn: frame.turn,
        step: frame.step,
        text: prev?.text ?? '',
        thinking: prev?.thinking ?? '',
        toolCallDeltas: nextCalls,
        active: true,
      };
    }
    case 'end':
      return {
        turn: frame.turn,
        step: frame.step,
        text: prev?.text ?? '',
        thinking: prev?.thinking ?? '',
        toolCallDeltas: prev?.toolCallDeltas ?? {},
        active: false,
      };
  }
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
  modeBySession: Record<string, string>;
  planBySession: Record<string, PlanDocumentDto | null>;
  todosBySession: Record<string, TodoItemDto[]>;
  deliverablesBySession: Record<string, DeliverableDto[]>;
  attachmentsBySession: Record<string, AttachmentMetaDto[]>;
  streamingBySession: Record<string, ActiveStreamState>;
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
  setSessionMode: (sessionId: string, mode: string) => void;
  setSessionPlan: (sessionId: string, plan: PlanDocumentDto | null) => void;
  setSessionTodos: (sessionId: string, todos: TodoItemDto[]) => void;
  setSessionDeliverables: (sessionId: string, deliverables: DeliverableDto[]) => void;
  setSessionAttachments: (sessionId: string, attachments: AttachmentMetaDto[]) => void;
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
  modeBySession: {} as Record<string, string>,
  planBySession: {} as Record<string, PlanDocumentDto | null>,
  todosBySession: {} as Record<string, TodoItemDto[]>,
  deliverablesBySession: {} as Record<string, DeliverableDto[]>,
  attachmentsBySession: {} as Record<string, AttachmentMetaDto[]>,
  streamingBySession: {} as Record<string, ActiveStreamState>,
  lastError: null as string | null,
};

export const useSessionStore = create<SessionStoreState>((set, get) => ({
  ...initialState,

  setHealth: (health) => set({ health }),

  setWsConnected: (wsConnected) => set({ wsConnected }),

  setWorkspaceInfo: (workspaceInfo) => set({ workspaceInfo }),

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
            title: update.title !== undefined && update.title !== null ? update.title : (prev?.title ?? null),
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
      return {
        sessions: nextSessions,
        sessionSummaries: nextSummaries,
        eventsBySession: nextEvents,
        snapshotsBySession: nextSnaps,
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

  hydrateSession: (sessionId, events, snapshot) =>
    set((s) => ({
      sessions: s.sessions.includes(sessionId) ? s.sessions : [sessionId, ...s.sessions],
      eventsBySession: { ...s.eventsBySession, [sessionId]: events },
      snapshotsBySession: { ...s.snapshotsBySession, [sessionId]: snapshot },
    })),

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
          const already = existing.some((e) => e.seq === event.seq);
          const nextEvents = already ? existing : [...existing, event];
          const nextStreaming = { ...s.streamingBySession };
          if (event.event_type === 'assistant_message' || event.event_type === 'turn_ended') {
            delete nextStreaming[session_id];
          }
          return {
            sessions: s.sessions.includes(session_id)
              ? s.sessions
              : [session_id, ...s.sessions],
            eventsBySession: { ...s.eventsBySession, [session_id]: nextEvents },
            streamingBySession: nextStreaming,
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
        set((s) => ({
          snapshotsBySession: {
            ...s.snapshotsBySession,
            [wireFrame.session_id]: wireFrame.snapshot,
          },
        }));
        break;
      }
      case 'error': {
        set({ lastError: wireFrame.message });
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
