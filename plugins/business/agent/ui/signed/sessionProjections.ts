/**
 * Client-side reducer consuming `SessionProjectionsSnapshot` & transient
 * `AssistantStreamFrame` from `agistack-core::agent::projections` (ADR-0018).
 */

import { normalizeToolCardView, type ToolCardView } from "./toolCardPresentation";

export type CompactStreamFrame =
  | { kind: "text_delta"; text: string }
  | { kind: "thinking_delta"; text: string }
  | { kind: "tool_call_delta"; call_id: string; delta: string };

export type AssistantStreamFrame =
  | { frame: "start"; turn: number; step: number }
  | { frame: "chunk"; turn: number; step: number; delta: CompactStreamFrame }
  | { frame: "end"; turn: number; step: number; interrupted: boolean };

export interface TeamTaskSnapshot {
  id: string;
  revision: number;
  subject: string;
  status: "pending" | "in_progress" | "completed" | "deleted";
  owner_id?: string | null;
  blocked_by: string[];
  write_scopes: string[];
}

export interface SubagentCatalogEntry {
  child_session_id: string;
  parent_session_id: string;
  name: string;
  mode: string;
  label: string;
}

export interface PtcDispatchProjection {
  sub_call_id: string;
  name: string;
  is_error: boolean;
  preview: string;
}

export interface ToolCardProjection {
  call_id: string;
  name: string;
  turn: number;
  step: number;
  status: "running" | "succeeded" | "failed";
  is_error: boolean;
  view?: ToolCardView | null;
  ptc_dispatches?: PtcDispatchProjection[];
}

export interface TokenUsage {
  prompt_tokens: number;
  completion_tokens: number;
  cached_tokens: number;
}

export interface WriteScopeWarning {
  task_a: string;
  task_b: string;
  scope_a: string;
  scope_b: string;
}

export interface SessionProjectionsSnapshot {
  session_id: string;
  event_count: number;
  active_surface_count: number;
  current_turn: number;
  total_usage: TokenUsage;
  team_tasks: TeamTaskSnapshot[];
  write_scope_warnings?: WriteScopeWarning[];
  subagent_catalog: SubagentCatalogEntry[];
  tool_cards: ToolCardProjection[];
  pending_inbox_next_turn: number;
  pending_inbox_next_step: number;
  interrupted_compaction?: string | null;
}

export interface SignedProjectionState {
  snapshot: SessionProjectionsSnapshot | null;
  streaming: boolean;
  draftText: string;
  draftThinking: string;
  interrupted: boolean;
}

export const INITIAL_SIGNED_PROJECTION_STATE: SignedProjectionState = {
  snapshot: null,
  streaming: false,
  draftText: "",
  draftThinking: "",
  interrupted: false,
};

export function applySessionSnapshot(
  state: SignedProjectionState,
  rawSnapshot: SessionProjectionsSnapshot,
): SignedProjectionState {
  const normalizedCards = rawSnapshot.tool_cards.map((card) => ({
    ...card,
    view: card.view ? normalizeToolCardView(card.view, card.name) : null,
    ptc_dispatches: card.ptc_dispatches ?? [],
  }));
  return {
    ...state,
    snapshot: {
      ...rawSnapshot,
      tool_cards: normalizedCards,
    },
  };
}

export function upsertLiveToolCard(
  state: SignedProjectionState,
  sessionId: string,
  card: ToolCardProjection,
): SignedProjectionState {
  const normalized: ToolCardProjection = {
    ...card,
    view: card.view ? normalizeToolCardView(card.view, card.name) : null,
    ptc_dispatches: card.ptc_dispatches ?? [],
  };
  const base: SessionProjectionsSnapshot = state.snapshot ?? {
    session_id: sessionId,
    event_count: 0,
    active_surface_count: 0,
    current_turn: card.turn ?? 1,
    total_usage: { prompt_tokens: 0, completion_tokens: 0, cached_tokens: 0 },
    team_tasks: [],
    subagent_catalog: [],
    tool_cards: [],
    pending_inbox_next_turn: 0,
    pending_inbox_next_step: 0,
    interrupted_compaction: null,
  };
  const existingIdx = base.tool_cards.findIndex((c) => c.call_id === normalized.call_id);
  const nextCards =
    existingIdx >= 0
      ? base.tool_cards.map((c, idx) =>
          idx === existingIdx
            ? {
                ...c,
                ...normalized,
                view: normalized.view ?? c.view ?? null,
                ptc_dispatches:
                  normalized.ptc_dispatches && normalized.ptc_dispatches.length > 0
                    ? normalized.ptc_dispatches
                    : c.ptc_dispatches ?? [],
              }
            : c,
        )
      : [...base.tool_cards, normalized];
  return {
    ...state,
    snapshot: {
      ...base,
      tool_cards: nextCards,
    },
  };
}

export function applyAssistantStreamFrame(
  state: SignedProjectionState,
  frame: AssistantStreamFrame,
): SignedProjectionState {
  switch (frame.frame) {
    case "start":
      return {
        ...state,
        streaming: true,
        draftText: "",
        draftThinking: "",
        interrupted: false,
      };
    case "chunk":
      switch (frame.delta.kind) {
        case "text_delta":
          return { ...state, streaming: true, draftText: state.draftText + frame.delta.text };
        case "thinking_delta":
          return {
            ...state,
            streaming: true,
            draftThinking: state.draftThinking + frame.delta.text,
          };
        case "tool_call_delta":
          return { ...state, streaming: true };
      }
      break;
    case "end":
      return {
        ...state,
        streaming: false,
        interrupted: frame.interrupted,
      };
  }
  return state;
}
