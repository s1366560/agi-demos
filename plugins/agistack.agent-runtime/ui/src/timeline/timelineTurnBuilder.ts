import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@agistack/plugin-contracts/generated/SessionSnapshotDto';
import type { ToolCardDto } from '@agistack/plugin-contracts/generated/ToolCardDto';
import { discardedSteerMessageId } from '../sessionStreamHelpers';
import type {
  ActiveStreamState,
  PendingUserInput,
  ResolvingApproval,
} from '../sessionStreamHelpers';

import {
  classifyToolCategory,
  extractUserContent,
  normalizeHitlDecision,
  parseHitlResolution,
  stripMarkdownPreview,
  summarizeCategories,
  type ParsedHitlResolution,
  type TimelineModifiedFile,
  type TimelineProcessGroup,
  type TimelineReasoningItem,
  type TimelineToolItem,
  type TimelineToolStatus,
  type TimelineTurn,
} from './timelineExtractors';

export interface TimelineBuilderState {
  readonly operationByTurn: Map<number, string | null>;
  legacyOwnerTurn?: number;
  readonly cardByCallId: Map<string, ToolCardDto>;
  readonly turns: TimelineTurn[];
  readonly toolByCallId: Map<string, TimelineToolItem>;
  readonly toolOwnerTurnByCallId: Map<string, TimelineTurn>;
  readonly attachedCardIds: Set<string>;
  readonly absorbedTurnMap: Map<number, TimelineTurn>;
  readonly stepStartTsByKey: Map<string, number>;
  readonly resolvedCallIds: Set<string>;
  readonly turnHasExplicitLifecycle: WeakSet<TimelineTurn>;
  readonly userMessageTextsBySeq: Map<number, string>;
  readonly settledMessageIds: Set<string>;
  readonly cursor: { activeTurn: TimelineTurn | null };
  inferredTurnNum: number;
}

export function unwrapPayloadData(ev: SessionEventDto): Record<string, unknown> {
  return ((ev.payload?.data as Record<string, unknown> | undefined) ??
    ev.payload ??
    {}) as Record<string, unknown>;
}

export function peekTurnOpensWithHitlResolution(
  events: readonly SessionEventDto[],
  turnStartIdx: number,
  hasPendingResolving: boolean,
): boolean {
  for (let j = turnStartIdx + 1; j < events.length; j += 1) {
    const next = events[j];
    if (
      next.event_type === 'turn_start' ||
      next.event_type === 'turn_end' ||
      next.event_type === 'turn_ended' ||
      next.event_type === 'assistant_message'
    ) {
      return false;
    }
    if (next.event_type === 'user_message') {
      const data = unwrapPayloadData(next);
      const source = data.source as Record<string, unknown> | undefined;
      const { text } = extractUserContent(data, next.text);
      const parsed = parseHitlResolution(source, text);
      if (parsed) return true;
      const sourceKind = typeof source?.kind === 'string' ? source.kind : 'user';
      if (sourceKind === 'user') return false;
    }
  }
  return hasPendingResolving;
}

export function settleToolsInTurn(
  turn: TimelineTurn,
  fromStatuses: readonly TimelineToolStatus[],
  toStatus: TimelineToolStatus,
  opts?: { markAborted?: boolean; markError?: boolean },
): void {
  for (const item of turn.items) {
    if (item.kind !== 'process_group') continue;
    item.tools = item.tools.filter((t) => t.status !== 'preparing');
    item.entries = item.entries.filter(
      (e) => !(e.kind === 'tool' && e.item.status === 'preparing'),
    );
    for (const tool of item.tools) {
      if (fromStatuses.includes(tool.status)) {
        tool.status = toStatus;
        if (opts?.markAborted) tool.isAborted = true;
        if (opts?.markError) tool.isError = true;
      }
    }
  }
}

export function applyHitlResolutionToTools(
  turn: TimelineTurn,
  toolByCallId: ReadonlyMap<string, TimelineToolItem>,
  resolution: ParsedHitlResolution,
): void {
  let target: TimelineToolItem | undefined = resolution.callId
    ? toolByCallId.get(resolution.callId)
    : undefined;
  if (!target) {
    for (let i = turn.items.length - 1; i >= 0; i -= 1) {
      const item = turn.items[i];
      if (item.kind !== 'process_group') continue;
      for (let j = item.tools.length - 1; j >= 0; j -= 1) {
        if (item.tools[j].status === 'awaiting_human') {
          target = item.tools[j];
          break;
        }
      }
      if (target) break;
    }
  }
  if (!target) return;
  target.hitlDecision = resolution.decision;
  target.isError = false;
  target.status = resolution.decision === 'deny' ? 'stopped' : 'succeeded';
  if (resolution.decision === 'deny') {
    target.isAborted = true;
  }
}

export interface CreateTimelineBuilderOptions {
  startIdx?: number;
  endIdx?: number;
  seedSettledMessageIds?: Iterable<string>;
  cardByCallId?: Map<string, ToolCardDto>;
}

// Both delivery and explicit discard settle a queued preview. Only a durable
// user_message can contribute to conversation history or the HITL projection.
export function settledInboxMessageId(ev: SessionEventDto): string | undefined {
  if (ev.event_type !== 'user_message') return discardedSteerMessageId(ev);
  const { message_id } = unwrapPayloadData(ev);
  return typeof message_id === 'string' ? message_id : undefined;
}

export function createTimelineBuilderState(
  events: readonly SessionEventDto[],
  snapshot?: SessionSnapshotDto,
  options?: CreateTimelineBuilderOptions,
): TimelineBuilderState {
  const cardByCallId = options?.cardByCallId ?? new Map<string, ToolCardDto>();
  if (!options?.cardByCallId && snapshot) {
    for (const card of snapshot.tool_cards) {
      cardByCallId.set(card.call_id, card);
    }
  }

  const userMessageTextsBySeq = new Map<number, string>();
  const settledMessageIds = new Set<string>(options?.seedSettledMessageIds);
  const startIdx = Math.max(0, options?.startIdx ?? 0);
  const endIdx = Math.min(events.length, options?.endIdx ?? events.length);
  for (let i = startIdx; i < endIdx; i += 1) {
    const ev = events[i];
    const mid = settledInboxMessageId(ev);
    if (mid) settledMessageIds.add(mid);
    if (ev.event_type === 'user_message') {
      const data = unwrapPayloadData(ev);
      const source = data.source as Record<string, unknown> | undefined;
      const sourceKind = typeof source?.kind === 'string' ? source.kind : 'user';
      if (sourceKind === 'user') {
        const extracted = extractUserContent(data, ev.text).text;
        if (!parseHitlResolution(source, extracted)) {
          userMessageTextsBySeq.set(i, extracted);
        }
      }
    }
  }

  return {
    operationByTurn: new Map(),
    cardByCallId,
    turns: [],
    toolByCallId: new Map(),
    toolOwnerTurnByCallId: new Map(),
    attachedCardIds: new Set(),
    absorbedTurnMap: new Map(),
    stepStartTsByKey: new Map(),
    resolvedCallIds: new Set(),
    turnHasExplicitLifecycle: new WeakSet(),
    userMessageTextsBySeq,
    settledMessageIds,
    cursor: { activeTurn: null },
    inferredTurnNum: 0,
  };
}

export function nextUniqueTurnNum(state: TimelineBuilderState, requested: number): number {
  let candidate = requested > 0 ? requested : state.inferredTurnNum + 1;
  while (state.turns.some((t) => t.turn === candidate)) {
    candidate += 1;
  }
  state.inferredTurnNum = Math.max(state.inferredTurnNum, candidate);
  return candidate;
}

export function ensureTurn(
  state: TimelineBuilderState,
  turnNum: number,
  seq: number,
  ts: number,
  explicitLifecycle = false,
): TimelineTurn {
  if (turnNum > 0) {
    const absorbed = state.absorbedTurnMap.get(turnNum);
    if (absorbed) {
      if (explicitLifecycle) state.turnHasExplicitLifecycle.add(absorbed);
      state.cursor.activeTurn = absorbed;
      return absorbed;
    }
  }
  if (state.cursor.activeTurn && (turnNum === 0 || state.cursor.activeTurn.turn === turnNum)) {
    if (explicitLifecycle) state.turnHasExplicitLifecycle.add(state.cursor.activeTurn);
    return state.cursor.activeTurn;
  }
  if (state.cursor.activeTurn && state.cursor.activeTurn.status === 'running') {
    state.cursor.activeTurn.status = 'completed';
    settleToolsInTurn(state.cursor.activeTurn, ['running', 'preparing'], 'stopped');
  }
  const effectiveNum = nextUniqueTurnNum(state, turnNum);
  const created: TimelineTurn = {
    turn: effectiveNum,
    anchorSeq: seq,
    status: 'running',
    endReason: null,
    hasHumanInterruption: false,
    startedAtMs: ts,
    endedAtMs: null,
    durationMs: null,
    userMessages: [],
    items: [],
    modifiedFiles: [],
    summaryCategories: [],
    usage: null,
    previewPrompt: '',
    previewResponse: '',
  };
  if (explicitLifecycle) state.turnHasExplicitLifecycle.add(created);
  state.turns.push(created);
  state.cursor.activeTurn = created;
  return created;
}

export function ensureProcessGroup(turn: TimelineTurn, seq: number): TimelineProcessGroup {
  const last = turn.items[turn.items.length - 1];
  if (last && last.kind === 'process_group') {
    return last;
  }
  const group: TimelineProcessGroup = {
    id: `pg-${turn.turn}-${seq}`,
    kind: 'process_group',
    running: false,
    categories: [],
    reasoning: [],
    tools: [],
    contexts: [],
    entries: [],
  };
  turn.items.push(group);
  return group;
}

export function appendSnapshotFallbackCards(
  state: TimelineBuilderState,
  snapshot?: SessionSnapshotDto,
): void {
  if (!snapshot) return;
  for (const card of snapshot.tool_cards) {
    if (state.attachedCardIds.has(card.call_id)) continue;
    let targetTurn =
      state.absorbedTurnMap.get(card.turn) ??
      state.turns.find((t) => t.turn === card.turn) ??
      state.turns[state.turns.length - 1];
    if (!targetTurn) {
      targetTurn = ensureTurn(state, card.turn || 1, 0, 0);
    }
    const isPendingHitl = snapshot.pending_hitl_calls.includes(card.call_id);
    const group = ensureProcessGroup(targetTurn, card.step);
    const toolItem: TimelineToolItem = {
      callId: card.call_id,
      name: card.name,
      category: classifyToolCategory(card.name),
      turn: targetTurn.turn,
      step: card.step,
      status: isPendingHitl
        ? 'awaiting_human'
        : card.status === 'succeeded'
          ? 'succeeded'
          : card.status === 'failed' || card.is_error
            ? 'failed'
            : 'running',
      isError: !isPendingHitl && card.is_error,
      card,
      subCalls: [],
    };
    state.toolByCallId.set(card.call_id, toolItem);
    state.toolOwnerTurnByCallId.set(card.call_id, targetTurn);
    group.tools.push(toolItem);
    group.entries.push({ kind: 'tool', item: toolItem });
  }
}

export function mergeResolvingApprovals(
  state: TimelineBuilderState,
  resolvingApprovals?: Readonly<Record<string, ResolvingApproval>>,
): ResolvingApproval[] {
  const resolvingList = resolvingApprovals ? Object.values(resolvingApprovals) : [];
  for (const rec of resolvingList) {
    if (state.resolvedCallIds.has(rec.callId)) continue;
    const decision = normalizeHitlDecision(rec.decision);
    if (!decision) continue;
    const targetTurn =
      state.toolOwnerTurnByCallId.get(rec.callId) ??
      [...state.turns].reverse().find((t) => t.status === 'awaiting_human') ??
      state.turns[state.turns.length - 1];
    if (!targetTurn) continue;
    const parsed: ParsedHitlResolution = {
      decision,
      callId: rec.callId,
      toolName: rec.toolName,
      detail: rec.text?.trim() || undefined,
    };
    applyHitlResolutionToTools(targetTurn, state.toolByCallId, parsed);
    targetTurn.status = 'running';
    targetTurn.endedAtMs = null;
    targetTurn.endReason = null;
    targetTurn.items.push({
      id: `hitl-res-opt-${rec.callId}`,
      kind: 'hitl_resolution',
      seq: Number.MAX_SAFE_INTEGER - 2,
      callId: rec.callId,
      toolName: rec.toolName,
      decision,
      detail: decision === 'answer' ? rec.text?.trim() || undefined : undefined,
      timestampMs: rec.startedAtMs,
      pending: true,
    });
  }
  return resolvingList;
}

export function mergePendingInputs(
  state: TimelineBuilderState,
  pendingInputs?: readonly PendingUserInput[],
): void {
  if (!pendingInputs || pendingInputs.length === 0) return;
  for (const pending of pendingInputs) {
    if (pending.placement === 'turn') {
      const lastTurn = state.turns[state.turns.length - 1];
      if (
        lastTurn &&
        lastTurn.status === 'running' &&
        lastTurn.userMessages.length === 0 &&
        !lastTurn.trigger
      ) {
        lastTurn.userMessages.push({
          seq: Number.MAX_SAFE_INTEGER - 1,
          text: pending.text,
          images: pending.attachmentIds,
          timestampMs: pending.createdAtMs,
          pending: true,
          pendingId: pending.id,
        });
      } else {
        if (lastTurn && lastTurn.status === 'awaiting_human') {
          lastTurn.status = 'stopped';
          settleToolsInTurn(lastTurn, ['awaiting_human', 'running', 'preparing'], 'stopped', {
            markAborted: true,
          });
        }
        const pendingTurnNum = nextUniqueTurnNum(
          state,
          (state.turns[state.turns.length - 1]?.turn ?? 0) + 1,
        );
        const pendingTurn: TimelineTurn = {
          turn: pendingTurnNum,
          anchorSeq: Number.MAX_SAFE_INTEGER - 1,
          status: 'running',
          endReason: null,
          hasHumanInterruption: false,
          startedAtMs: pending.createdAtMs,
          endedAtMs: null,
          durationMs: null,
          userMessages: [
            {
              seq: Number.MAX_SAFE_INTEGER - 1,
              text: pending.text,
              images: pending.attachmentIds,
              timestampMs: pending.createdAtMs,
              pending: true,
              pendingId: pending.id,
            },
          ],
          items: [],
          modifiedFiles: [],
          summaryCategories: [],
          usage: null,
          previewPrompt: stripMarkdownPreview(pending.text, 120),
          previewResponse: '',
        };
        state.turns.push(pendingTurn);
      }
    }
  }
}

export function mergeActiveStreamState(
  state: TimelineBuilderState,
  streaming: ActiveStreamState | undefined,
  resolvingList: readonly ResolvingApproval[],
): void {
  if (streaming && streaming.active) {
    const absorbed = streaming.turn > 0 ? state.absorbedTurnMap.get(streaming.turn) : undefined;
    const exactRunning =
      absorbed && (absorbed.status === 'running' || absorbed.status === 'awaiting_human')
        ? absorbed
        : state.turns.find((t) => t.turn === streaming.turn && t.status === 'running');
    const lastTurn = state.turns[state.turns.length - 1];
    const canAttachLastRunning =
      lastTurn &&
      lastTurn.status === 'running' &&
      (streaming.turn === 0 ||
        lastTurn.turn === streaming.turn ||
        lastTurn.userMessages.some((u) => Boolean(u.pending)) ||
        resolvingList.length > 0);

    const turn =
      exactRunning ??
      (canAttachLastRunning
        ? lastTurn
        : ensureTurn(
            state,
            streaming.turn || state.inferredTurnNum + 1,
            0,
            streaming.startedAtMs ?? Date.now(),
          ));
    turn.status = 'running';

    if (streaming.thinking.trim()) {
      const group = ensureProcessGroup(turn, 999_999);
      const thinkingStillActive = !streaming.thinkingEndedAtMs && !streaming.text;
      if (thinkingStillActive) group.running = true;
      const thinkingDurationMs =
        streaming.thinkingStartedAtMs && streaming.thinkingEndedAtMs
          ? Math.max(0, streaming.thinkingEndedAtMs - streaming.thinkingStartedAtMs)
          : undefined;
      const reasoningItem: TimelineReasoningItem = {
        id: `think-stream-${streaming.turn}-${streaming.step}`,
        text: streaming.thinking,
        streaming: thinkingStillActive,
        startedAtMs: streaming.thinkingStartedAtMs,
        durationMs: thinkingDurationMs,
      };
      group.reasoning.push(reasoningItem);
      group.entries.push({ kind: 'reasoning', item: reasoningItem });
    }

    const activeCalls = streaming.toolCalls
      ? Object.values(streaming.toolCalls)
      : Object.entries(streaming.toolCallDeltas).map(([callId, rawArguments]) => ({
          callId,
          name: undefined,
          rawArguments,
        }));

    for (const tc of activeCalls) {
      if (state.toolByCallId.has(tc.callId)) continue;
      const group = ensureProcessGroup(turn, 999_998);
      group.running = true;
      const toolName = tc.name?.trim() || 'tool';
      const toolItem: TimelineToolItem = {
        callId: tc.callId,
        name: toolName,
        category: classifyToolCategory(toolName),
        turn: turn.turn,
        step: streaming.step,
        status: 'preparing',
        isError: false,
        rawArguments: tc.rawArguments,
        subCalls: [],
      };
      group.tools.push(toolItem);
      group.entries.push({ kind: 'tool', item: toolItem });
    }

    if (streaming.text) {
      turn.items.push({
        id: `stream-${streaming.turn}-${streaming.step}`,
        kind: 'assistant_reply',
        seq: Number.MAX_SAFE_INTEGER,
        text: streaming.text,
        streaming: true,
        hasToolCalls: activeCalls.length > 0,
        isFinalAnswer: false,
        interrupted: false,
      });
    }
  } else if (streaming && !streaming.active && streaming.interrupted && streaming.text.trim()) {
    const turn =
      (streaming.turn > 0 ? state.absorbedTurnMap.get(streaming.turn) : undefined) ??
      state.turns.find((t) => t.turn === streaming.turn) ??
      state.turns[state.turns.length - 1];
    if (turn) {
      const hasSettledText = turn.items.some(
        (it) => it.kind === 'assistant_reply' && it.text.trim() === streaming.text.trim(),
      );
      if (!hasSettledText) {
        turn.items.push({
          id: `stream-aborted-${streaming.turn}-${streaming.step}`,
          kind: 'assistant_reply',
          seq: Number.MAX_SAFE_INTEGER,
          text: streaming.text,
          streaming: false,
          hasToolCalls: false,
          isFinalAnswer: true,
          interrupted: true,
        });
      }
    }
  }
}

export function finalizeTimelineTurns(
  state: TimelineBuilderState,
  streaming: ActiveStreamState | undefined,
  snapshot: SessionSnapshotDto | undefined,
  hasOptimisticResolving: boolean,
  startTurnIdx = 0,
): void {
  const { turns } = state;
  for (let i = Math.max(0, startTurnIdx); i < turns.length; i += 1) {
    const turn = turns[i];
    const isLastTurn = i === turns.length - 1;
    const isPendingOnly =
      turn.items.length === 0 && turn.userMessages.some((u) => Boolean(u.pending));

    // Strictly earlier turns can never remain `running` or `awaiting_human` once a newer turn exists.
    if (!isLastTurn) {
      if (turn.status === 'awaiting_human') {
        turn.status = 'stopped';
        settleToolsInTurn(turn, ['awaiting_human', 'running', 'preparing'], 'stopped', {
          markAborted: true,
        });
      } else if (turn.status === 'running') {
        turn.status = 'completed';
        settleToolsInTurn(turn, ['running', 'preparing', 'awaiting_human'], 'stopped');
      }
    } else if (
      turn.status === 'running' &&
      !state.turnHasExplicitLifecycle.has(turn) &&
      !isPendingOnly &&
      !hasOptimisticResolving &&
      !streaming?.active
    ) {
      const hasAnyReply = turn.items.some((it) => it.kind === 'assistant_reply' && !it.streaming);
      const hasActiveTools = turn.items.some(
        (it) =>
          it.kind === 'process_group' &&
          it.tools.some(
            (t) =>
              t.status === 'running' || t.status === 'preparing' || t.status === 'awaiting_human',
          ),
      );
      if (hasAnyReply && !hasActiveTools && !snapshot?.pending_hitl_calls.length) {
        turn.status = 'completed';
      }
    }

    if (turn.uncertainTool && turn.status === 'completed') turn.status = 'stopped';
    let finalReplyIdx = -1;
    let lastReplyIdx = -1;
    for (let idx = 0; idx < turn.items.length; idx += 1) {
      const item = turn.items[idx];
      if (item.kind === 'assistant_reply') {
        lastReplyIdx = idx;
        if (!item.hasToolCalls) {
          finalReplyIdx = idx;
        }
      }
    }
    const chosenFinalIdx =
      finalReplyIdx >= 0
        ? finalReplyIdx
        : turn.status !== 'running' && turn.status !== 'awaiting_human'
          ? lastReplyIdx
          : -1;
    if (chosenFinalIdx >= 0) {
      const chosen = turn.items[chosenFinalIdx];
      if (chosen.kind === 'assistant_reply') {
        chosen.isFinalAnswer = true;
      }
    }

    const allTools: TimelineToolItem[] = [];
    const diffMap = new Map<string, TimelineModifiedFile>();

    for (const item of turn.items) {
      if (item.kind !== 'process_group') continue;
      item.categories = summarizeCategories(item.tools);
      item.running =
        turn.status === 'running' &&
        (item.tools.some((t) => t.status === 'running' || t.status === 'preparing') ||
          item.reasoning.some((r) => r.streaming));
      for (const tool of item.tools) {
        allTools.push(tool);
        if (tool.card?.view?.card === 'diff') {
          const prev = diffMap.get(tool.card.view.path);
          diffMap.set(tool.card.view.path, {
            path: tool.card.view.path,
            addedLines: (prev?.addedLines ?? 0) + tool.card.view.added_lines,
            removedLines: (prev?.removedLines ?? 0) + tool.card.view.removed_lines,
          });
        }
      }
    }

    turn.summaryCategories = summarizeCategories(allTools);
    turn.modifiedFiles = Array.from(diffMap.values());

    const firstPrompt = turn.userMessages[0]?.text || turn.trigger?.summary || '';
    turn.previewPrompt = stripMarkdownPreview(firstPrompt, 120);
    if (lastReplyIdx >= 0) {
      const lastReply = turn.items[lastReplyIdx];
      if (lastReply.kind === 'assistant_reply') {
        turn.previewResponse = stripMarkdownPreview(lastReply.text, 220);
      }
    }
  }
}
