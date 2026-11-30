import { timelineToolResultFailed, timelineToolResultStatus, type ToolResultStatus } from '../../../../../../../../../../../../agi-stack/apps/desktop/src/features/chat/toolResultStatus';
import { exactToolResults, sameTimelineExecution } from '../../../../../../../../../../../../agi-stack/apps/desktop/src/features/chat/timelineExecutionIdentity';
import { userMessageForDisplay } from '../../../../../../../../../../../../agi-stack/apps/desktop/src/features/chat/messageDisplayModel';
import type { AgentTimelineItem } from '../../../../../../../../../../../../agi-stack/apps/desktop/src/types';
import { foldAssistantExecutionDuplicatesForDisplay } from '../../../../../../../../../../../../agi-stack/apps/desktop/src/features/chat/assistantDuplicateDisplayModel';
import { foldHitlResponseTimelineItems } from '../../../../../../../../../../../../agi-stack/apps/desktop/src/features/chat/hitlResponseEventModel';

export { assistantDisplayDuplicateItems } from '../../../../../../../../../../../../agi-stack/apps/desktop/src/features/chat/assistantDuplicateDisplayModel';

// Pure presentation logic for the agent conversation timeline. Kept free of
// React/JSX so the node:test harness can compile and exercise it directly
// (see tests/chat-timeline-model.test.mjs).

/**
 * One rendered tool-call row: an `act` item paired with the `observe` item
 * that answers it. A lone trailing `act` is a call still in flight; a lone
 * `observe` (e.g. resumed history without its call) renders as a completed
 * call on its own.
 */
export type ToolCallPair = {
  call: AgentTimelineItem;
  result: AgentTimelineItem | null;
};

export type ToolActivityRow =
  | { kind: 'thought'; item: AgentTimelineItem }
  | { kind: 'tool_call'; pair: ToolCallPair };

export type ToolCallPairStatus = 'preparing' | 'running' | ToolResultStatus;

export type ToolCallPresentationKind =
  | 'search'
  | 'read'
  | 'command'
  | 'edit'
  | 'check'
  | 'computer_use'
  | 'repl_output'
  | 'tool';

export type ToolCallDiffStat = {
  filesChanged: number;
  additions: number;
  deletions: number;
};

export type ThoughtStreamChunk = {
  kind: 'start' | 'delta' | 'complete';
  messageId: string;
  content: string;
  eventTimeUs: number;
  eventCounter: number;
  payload?: Record<string, unknown>;
};

export type AssistantTextStreamChunk = {
  kind: 'start' | 'delta' | 'complete';
  messageId: string;
  content: string;
  eventTimeUs: number;
  eventCounter: number;
  payload?: Record<string, unknown>;
};

export type AssistantCompletionChunk = {
  messageId: string;
  content: string;
  eventTimeUs: number;
  eventCounter: number;
  turnScopedFallback?: boolean;
  payload?: Record<string, unknown>;
  metadata?: Record<string, unknown>;
  artifacts?: unknown[];
};

export type AgentExecutionSummary = {
  stepCount: number;
  artifactCount: number;
  callCount: number;
  totalCost: number;
  totalCostFormatted: string;
  totalTokens: number;
  tasks: { total: number; completed: number; remaining: number } | null;
};

export type AgentCostTracking = {
  inputTokens: number;
  outputTokens: number;
  reasoningTokens: number;
  totalTokens: number;
  costUsd: number;
  model: string;
};

export type ToolStreamEventKind = 'delta' | 'act' | 'observe';

const SKIPPED_LIVE_TIMELINE_EVENT_TYPES = new Set([
  'ack',
  'status',
  'start',
  'complete',
  'cancelled',
  'heartbeat',
  'status_update',
  'lifecycle_state_change',
  'sandbox_event',
]);

/** Protocol control events are not conversation rows; progress is intentionally displayable. */
export function shouldSkipLiveTimelineEvent(
  type: string,
  action: string | null | undefined,
): boolean {
  return (
    SKIPPED_LIVE_TIMELINE_EVENT_TYPES.has(type) ||
    action === 'subscribe' ||
    action === 'subscribe_workspace'
  );
}

/**
 * Return follow-up suggestions for the latest Agent turn. A new user message
 * starts a new turn and therefore invalidates every earlier suggestion event.
 */
export function latestAgentSuggestions(items: AgentTimelineItem[]): string[] {
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index];
    if (isUserTimelineItem(item)) return [];
    if (item.type !== 'suggestions') continue;
    const payload = isRecord(item.payload) ? item.payload : null;
    const source = Array.isArray(item.suggestions)
      ? item.suggestions
      : payload && Array.isArray(payload.suggestions)
        ? payload.suggestions
        : [];
    return source.filter(
      (suggestion): suggestion is string =>
        typeof suggestion === 'string' && suggestion.trim().length > 0,
    );
  }
  return [];
}

// These protocol events are consumed as UI state or retained only for legacy
// SSE compatibility by the Web client. Keep them in the authoritative timeline
// state, but do not expose them as conversation rows. L4 Agent lifecycle events
// likewise belong to the Agent state surface, not the message transcript.
// reflection_complete is intentionally absent because Web queues it into the
// visible timeline.
const NON_TIMELINE_EVENT_TYPES = new Set([
  'suggestions',
  'context_status',
  'execution_path_decided',
  'selection_trace',
  'policy_filtered',
  'toolset_changed',
  'canvas_updated',
  'pattern_match',
  'context_summary_generated',
  'compact_needed',
  'screenshot_update',
  'plan_mode_enter',
  'plan_mode_exit',
  'plan_created',
  'plan_updated',
  'plan_suggested',
  'plan_exploration_started',
  'plan_exploration_completed',
  'plan_draft_created',
  'plan_approved',
  'plan_rejected',
  'plan_cancelled',
  'workplan_created',
  'workplan_step_started',
  'workplan_step_completed',
  'workplan_step_failed',
  'workplan_completed',
  'workplan_failed',
  'plan_execution_start',
  'plan_execution_complete',
  'plan_mode_changed',
  'plan_status_changed',
  'plan_step_ready',
  'plan_step_complete',
  'plan_step_skipped',
  'plan_snapshot_created',
  'plan_rollback',
  'adjustment_applied',
  'task_updated',
  'agent_spawned',
  'agent_completed',
  'agent_stopped',
  'agent_message_sent',
  'agent_message_received',
]);

/** UI-state events drive affordances or replay and are not conversation log rows. */
export function timelineItemsForDisplay(items: AgentTimelineItem[]): AgentTimelineItem[] {
  const visibleItems = foldHitlResponseTimelineItems(items).flatMap((item) => {
    if (
      SKIPPED_LIVE_TIMELINE_EVENT_TYPES.has(item.type) ||
      NON_TIMELINE_EVENT_TYPES.has(item.type)
    ) {
      return [];
    }
    if (item.type !== 'message') return [userMessageForDisplay(item)];
    const message = channelInboundMessageForDisplay(item);
    return message ? [message] : [];
  });
  return foldAssistantExecutionDuplicatesForDisplay(
    foldInternalGoalControlItemsForDisplay(foldUserEventAliasesForDisplay(visibleItems)),
  );
}

/**
 * Legacy runs persisted the runtime's structured completion handshake as a
 * second assistant response. Treat that exact protocol object as control data
 * only when the user turn already contains a substantive assistant response,
 * and remove the reasoning step dedicated to producing the handshake.
 */
function foldInternalGoalControlItemsForDisplay(
  items: AgentTimelineItem[],
): AgentTimelineItem[] {
  const hiddenIndexes = new Set<number>();
  let previousAssistantIndex = -1;

  for (let index = 0; index < items.length; index += 1) {
    const item = items[index];
    if (isUserTimelineItem(item)) {
      previousAssistantIndex = -1;
      continue;
    }
    if (!isAssistantTimelineItem(item)) continue;
    if (!isStructuredGoalControlMessage(item)) {
      previousAssistantIndex = index;
      continue;
    }
    if (previousAssistantIndex < 0) continue;

    let controlThoughtIndex = -1;
    for (
      let thoughtIndex = index - 1;
      thoughtIndex > previousAssistantIndex;
      thoughtIndex -= 1
    ) {
      if (items[thoughtIndex].type !== 'thought') continue;
      controlThoughtIndex = thoughtIndex;
      break;
    }
    if (controlThoughtIndex < 0) continue;
    hiddenIndexes.add(index);
    hiddenIndexes.add(controlThoughtIndex);
  }

  return hiddenIndexes.size
    ? items.filter((_, index) => !hiddenIndexes.has(index))
    : items;
}

function isStructuredGoalControlMessage(item: AgentTimelineItem): boolean {
  if (!isAssistantTimelineItem(item) || typeof item.content !== 'string') return false;
  const content = item.content.trimStart();
  if (!content.startsWith('{')) return false;
  let parsed: unknown;
  try {
    parsed = JSON.parse(content);
  } catch {
    return false;
  }
  if (!isRecord(parsed)) return false;
  const keys = Object.keys(parsed).sort();
  return (
    keys.length === 2 &&
    keys[0] === 'goal_achieved' &&
    keys[1] === 'reason' &&
    typeof parsed.goal_achieved === 'boolean' &&
    typeof parsed.reason === 'string'
  );
}

function channelInboundMessageForDisplay(item: AgentTimelineItem): AgentTimelineItem | null {
  const payload = isRecord(item.payload) ? item.payload : null;
  if (!payload) return null;
  const metadata = isRecord(payload.metadata) ? payload.metadata : null;
  if (metadata?.source !== 'channel_inbound') return null;
  const role = payload?.role;
  if (role !== 'user' && role !== 'assistant') return null;
  const content = typeof payload.content === 'string' ? payload.content : '';
  const messageId =
    typeof payload.id === 'string' && payload.id.trim() ? payload.id : item.id;
  return {
    ...item,
    id: messageId,
    type: role === 'user' ? 'user_message' : 'assistant_message',
    role,
    content,
    message_id: messageId,
    metadata,
    ...(Array.isArray(payload.artifacts) ? { artifacts: payload.artifacts } : {}),
  };
}

/**
 * Apply artifact lifecycle updates to one stable timeline row. The Web client
 * treats ready/error as updates to artifact_created; preserving that identity
 * avoids duplicate rows while an upload settles.
 */
export function mergeArtifactStreamItem(
  existing: AgentTimelineItem[],
  incoming: AgentTimelineItem,
): AgentTimelineItem[] {
  const normalizedIncoming = normalizeArtifactStreamItem(incoming);
  if (incoming.type === 'artifact_ready' || incoming.type === 'artifact_error') {
    const artifactId = artifactStreamString(normalizedIncoming, ['artifactId', 'artifact_id']);
    const targetIndex = artifactId
      ? findLastArtifactCreatedIndex(existing, artifactId)
      : -1;
    if (targetIndex >= 0) {
      const incomingPayload = isRecord(normalizedIncoming.payload)
        ? normalizedIncoming.payload
        : {};
      return sortTimelineItems(
        existing.map((item, index) => {
          if (index !== targetIndex) return item;
          const currentPayload = isRecord(item.payload) ? item.payload : {};
          return {
            ...item,
            ...(normalizedIncoming.artifactId
              ? { artifactId: normalizedIncoming.artifactId }
              : {}),
            ...(normalizedIncoming.filename ? { filename: normalizedIncoming.filename } : {}),
            ...(normalizedIncoming.error ? { error: normalizedIncoming.error } : {}),
            ...(incoming.type === 'artifact_error' ? { isError: true } : {}),
            payload: { ...currentPayload, ...incomingPayload },
          };
        }),
      );
    }
  }
  return sortTimelineItems([...existing, normalizedIncoming]);
}

function normalizeArtifactStreamItem(item: AgentTimelineItem): AgentTimelineItem {
  const artifactId = artifactStreamString(item, ['artifactId', 'artifact_id']);
  const filename = artifactStreamString(item, ['filename']);
  const sourceTool = artifactStreamString(item, ['sourceTool', 'source_tool']);
  const error = artifactStreamString(item, ['error']);
  return {
    ...item,
    ...(artifactId ? { artifactId } : {}),
    ...(filename ? { filename } : {}),
    ...(sourceTool ? { sourceTool } : {}),
    ...(error ? { error } : {}),
    ...(item.type === 'artifact_error' ? { isError: true } : {}),
  };
}

function findLastArtifactCreatedIndex(items: AgentTimelineItem[], artifactId: string): number {
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index];
    if (
      item.type === 'artifact_created' &&
      artifactStreamString(item, ['artifactId', 'artifact_id']) === artifactId
    ) {
      return index;
    }
  }
  return -1;
}

function artifactStreamString(item: AgentTimelineItem, keys: string[]): string | null {
  const payload = isRecord(item.payload) ? item.payload : null;
  for (const source of [item, payload]) {
    if (!source) continue;
    for (const key of keys) {
      const value = source[key];
      if (typeof value === 'string' && value) return value;
    }
  }
  return null;
}

/**
 * Merge the three phases of a streamed tool call without creating one card
 * per argument delta. The backend gives deltas a `call_id`, then adds a
 * `tool_execution_id` on act/observe, so matching accepts either identifier.
 */
export function mergeToolStreamItem(
  existing: AgentTimelineItem[],
  incoming: AgentTimelineItem,
  kind: ToolStreamEventKind,
): AgentTimelineItem[] {
  if (kind === 'observe') {
    const activeIndex = findMatchingActiveToolIndex(existing, incoming);
    const settled =
      activeIndex < 0
        ? existing
        : existing.map((item, index) =>
            index === activeIndex
              ? {
                  ...item,
                  metadata: {
                    ...(item.metadata ?? {}),
                    streaming: false,
                    argsStreaming: false,
                  },
                }
              : item,
          );
    return sortTimelineItems([
      ...settled,
      {
        ...incoming,
        metadata: { ...(incoming.metadata ?? {}), streaming: false, argsStreaming: false },
      },
    ]);
  }

  const activeIndex = findMatchingActiveToolIndex(existing, incoming);
  if (activeIndex >= 0) {
    const updated = existing.map((item, index) => {
      if (index !== activeIndex) return item;
      return {
        ...item,
        ...incoming,
        // Keep the skeleton identity and start time stable while arguments stream.
        id: item.id,
        eventTimeUs: item.eventTimeUs,
        eventCounter: item.eventCounter,
        timestamp: item.timestamp,
        metadata: {
          ...(item.metadata ?? {}),
          ...(incoming.metadata ?? {}),
          streaming: true,
          // Web conversation parity (audit 1.7): while only act_delta chunks
          // have arrived the call is still "preparing"; the canonical act
          // marks the arguments complete and the call genuinely running.
          argsStreaming: kind === 'delta',
        },
      };
    });
    return kind === 'act'
      ? mergeConversationTimelineItems([], updated)
      : sortTimelineItems(updated);
  }

  return sortTimelineItems([
    ...existing,
    {
      ...incoming,
      metadata: {
        ...(incoming.metadata ?? {}),
        streaming: true,
        argsStreaming: kind === 'delta',
      },
    },
  ]);
}

export function mergeAssistantTextStreamChunk(
  existing: AgentTimelineItem[],
  chunk: AssistantTextStreamChunk,
): AgentTimelineItem[] {
  const activeIndex = findActiveAssistantTextIndex(existing, chunk.messageId);
  const exactIndex =
    activeIndex < 0 ? findLastAssistantTextIndex(existing, chunk.messageId) : -1;
  if (activeIndex < 0 && exactIndex >= 0 && chunk.kind !== 'complete') {
    // The response already reached a terminal state. A delayed text_start or
    // text_delta for the same protocol identity must not reopen a duplicate row.
    return existing;
  }
  const settledIndex =
    activeIndex < 0 && chunk.kind === 'complete' ? exactIndex : -1;
  const targetIndex = activeIndex >= 0 ? activeIndex : settledIndex;
  if (targetIndex >= 0) {
    const updated = existing.map((item, index) => {
      if (index !== targetIndex) return item;
      const content =
        chunk.kind === 'delta'
          ? `${item.content ?? ''}${chunk.content}`
          : chunk.content || item.content;
      return {
        ...item,
        // Stream updates can arrive after a newer turn. Keep the response's
        // original cursor so a delayed delta/text_end cannot reorder it.
        content,
        payload: chunk.payload ?? item.payload,
        metadata: { ...(item.metadata ?? {}), streaming: chunk.kind !== 'complete' },
      };
    });
    return sortTimelineItems(updated);
  }

  if (chunk.kind === 'complete' && !chunk.content) return existing;
  const incoming: AgentTimelineItem = {
    id: `streaming-assistant-${chunk.messageId}`,
    type: 'assistant_message',
    eventTimeUs: chunk.eventTimeUs,
    eventCounter: chunk.eventCounter,
    timestamp: Math.floor(chunk.eventTimeUs / 1000),
    message_id: chunk.messageId,
    role: 'assistant',
    content: chunk.content,
    payload: chunk.payload,
    metadata: { streaming: chunk.kind !== 'complete' },
  };
  return chunk.kind === 'complete'
    ? mergeConversationTimelineItems(existing, [incoming])
    : sortTimelineItems([...existing, incoming]);
}

/**
 * Apply an authoritative `complete` event only to the response carrying the
 * same execution identity. An unmatched completion is a separate response;
 * overwriting a nearby assistant by position can corrupt another turn.
 */
export function mergeAssistantCompletionEvent(
  existing: AgentTimelineItem[],
  chunk: AssistantCompletionChunk,
): AgentTimelineItem[] {
  const exactTargetIndex = findAssistantIndexByResponseId(
    existing,
    chunk.messageId,
  );
  const turnTargetIndex =
    exactTargetIndex < 0 && chunk.turnScopedFallback
      ? findTurnSingletonAssistantIndex(existing, chunk)
      : -1;
  const targetIndex = exactTargetIndex >= 0 ? exactTargetIndex : turnTargetIndex;
  if (targetIndex >= 0) {
    const updated = existing.flatMap((item, index) => {
      if (
        exactTargetIndex >= 0 &&
        index !== targetIndex &&
        isTransientAssistantTimelineItem(item) &&
        assistantHasResponseId(item, chunk.messageId)
      ) {
        return [];
      }
      if (index !== targetIndex) return [item];
      return [
        {
          ...item,
          ...(exactTargetIndex >= 0
            ? { executionMessageId: item.executionMessageId ?? chunk.messageId }
            : {}),
          content: chunk.content || item.content,
          payload: chunk.payload ?? item.payload,
          metadata: {
            ...(item.metadata ?? {}),
            ...(chunk.metadata ?? {}),
            streaming: false,
          },
          ...(chunk.artifacts ? { artifacts: chunk.artifacts } : {}),
        },
      ];
    });
    return sortTimelineItems(updated);
  }

  const hasMetadata = Boolean(chunk.metadata && Object.keys(chunk.metadata).length > 0);
  if (!chunk.content && !hasMetadata && !chunk.artifacts?.length) return existing;
  return sortTimelineItems([
    ...existing,
    {
      id: `completed-assistant-${chunk.messageId}`,
      type: 'assistant_message',
      eventTimeUs: chunk.eventTimeUs,
      eventCounter: chunk.eventCounter,
      timestamp: Math.floor(chunk.eventTimeUs / 1000),
      message_id: chunk.messageId,
      executionMessageId: chunk.messageId,
      role: 'assistant',
      content: chunk.content,
      payload: chunk.payload,
      metadata: { ...(chunk.metadata ?? {}), streaming: false },
      ...(chunk.artifacts ? { artifacts: chunk.artifacts } : {}),
    },
  ]);
}

function findTurnSingletonAssistantIndex(
  items: AgentTimelineItem[],
  completion: Pick<AssistantCompletionChunk, 'eventTimeUs' | 'eventCounter'>,
): number {
  let turnStartIndex = -1;
  for (let index = 0; index < items.length; index += 1) {
    const item = items[index];
    if (
      !isUserTimelineItem(item) ||
      compareTimelineCursor(
        item.eventTimeUs,
        item.eventCounter,
        completion.eventTimeUs,
        completion.eventCounter,
      ) >= 0
    ) {
      continue;
    }
    if (
      turnStartIndex < 0 ||
      compareTimelineCursor(
        items[turnStartIndex].eventTimeUs,
        items[turnStartIndex].eventCounter,
        item.eventTimeUs,
        item.eventCounter,
      ) < 0
    ) {
      turnStartIndex = index;
    }
  }
  if (turnStartIndex < 0) return -1;

  const turnStart = items[turnStartIndex];
  const assistantIndexes = items.flatMap((item, index) => {
    if (!isAssistantTimelineItem(item)) return [];
    const afterTurnStart =
      compareTimelineCursor(
        item.eventTimeUs,
        item.eventCounter,
        turnStart.eventTimeUs,
        turnStart.eventCounter,
      ) > 0;
    const beforeCompletion =
      compareTimelineCursor(
        item.eventTimeUs,
        item.eventCounter,
        completion.eventTimeUs,
        completion.eventCounter,
      ) <= 0;
    return afterTurnStart && beforeCompletion ? [index] : [];
  });
  return assistantIndexes.length === 1 ? assistantIndexes[0] : -1;
}

function compareTimelineCursor(
  leftTimeUs: number,
  leftCounter: number,
  rightTimeUs: number,
  rightCounter: number,
): number {
  return leftTimeUs === rightTimeUs
    ? leftCounter - rightCounter
    : leftTimeUs - rightTimeUs;
}

/**
 * Merge authoritative history with optimistic/live state without deduplicating
 * legitimate messages by content. Optimistic user rows and live assistant text
 * streams have client-owned transient identities; promotion requires an exact
 * protocol identity or the authoritative event cursor.
 */
export function mergeConversationTimelineItems(
  existing: AgentTimelineItem[],
  incoming: AgentTimelineItem[],
  mounted: 'existing' | 'incoming' = 'existing',
): AgentTimelineItem[] {
  const merged = sortTimelineItems([...existing]);
  for (const item of sortTimelineItems([...incoming])) {
    const duplicateIndexes = merged.flatMap((current, index) =>
      timelineItemsShareIdentity(current, item) ? [index] : [],
    );
    if (duplicateIndexes.length > 0) {
      const duplicateIndexSet = new Set(duplicateIndexes);
      let reconciled = item;
      for (const duplicateIndex of duplicateIndexes) {
        reconciled = mergeTimelineIdentityPair(
          merged[duplicateIndex],
          reconciled,
        );
      }
      // History pages are the base for data precedence, but the live rows are
      // already on screen. Preserve their UI identity in either merge direction.
      const mountedItem = mounted === 'existing' ? merged[duplicateIndexes[0]] : item;
      const renderId = mountedItem.renderId ?? mountedItem.id;
      if (renderId !== (reconciled.renderId ?? reconciled.id)) {
        reconciled = { ...reconciled, renderId };
      }
      merged.splice(
        0,
        merged.length,
        ...merged.filter((_, index) => !duplicateIndexSet.has(index)),
        reconciled,
      );
      sortTimelineItems(merged);
      continue;
    }
    merged.push(item);
    sortTimelineItems(merged);
  }
  return sortTimelineItems(merged);
}

/**
 * Bind the client-generated optimistic row to the stable execution identity
 * returned by the cloud send_message acknowledgement.
 */
export function mergeAgentSendAcknowledgement(
  existing: AgentTimelineItem[],
  clientMessageId: string,
  executionMessageId: string,
): AgentTimelineItem[] {
  let changed = false;
  const rebound = existing.map((item) => {
    if (
      !isTransientUserTimelineItem(item) ||
      item.message_id !== clientMessageId
    ) {
      return item;
    }
    changed = true;
    return {
      ...item,
      message_id: executionMessageId,
      executionMessageId,
      metadata: {
        ...(item.metadata ?? {}),
        clientMessageId,
      },
    };
  });
  return changed ? mergeConversationTimelineItems([], rebound) : existing;
}

/** Build an identity unique to one final event whose protocol message ID is absent. */
export function eventScopedStreamMessageId(
  conversationId: string,
  eventType: string,
  eventTimeUs: number,
  eventCounter: number,
): string {
  return `unassociated-${conversationId}-${eventType}-${eventTimeUs}-${eventCounter}`;
}

/**
 * Fold a live cost event into the current assistant response. Cost events are
 * response metadata, not standalone narrative rows, and may arrive in either
 * the websocket aggregate shape or the domain event token-map shape.
 */
export function mergeCostUpdateEvent(
  existing: AgentTimelineItem[],
  data: Record<string, unknown>,
): AgentTimelineItem[] {
  const messageId =
    recordString(data, 'executionMessageId', 'execution_message_id') ??
    recordString(data, 'messageId', 'message_id');
  if (!messageId) return existing;
  const targetIndex = findAssistantIndexByResponseId(existing, messageId);
  if (targetIndex < 0) return existing;

  const tokens = isRecord(data.tokens) ? data.tokens : null;
  const previous = assistantCostTracking(existing[targetIndex]);
  const inputSnapshot = optionalFiniteNumber(data.inputTokens ?? data.input_tokens);
  const outputSnapshot = optionalFiniteNumber(data.outputTokens ?? data.output_tokens);
  const reasoningSnapshot = optionalFiniteNumber(
    data.reasoningTokens ?? data.reasoning_tokens,
  );
  const stepInputTokens = optionalFiniteNumber(tokens?.input) ?? 0;
  const stepOutputTokens = optionalFiniteNumber(tokens?.output) ?? 0;
  const stepReasoningTokens = optionalFiniteNumber(tokens?.reasoning) ?? 0;
  const inputTokens =
    inputSnapshot ?? (tokens ? (previous?.inputTokens ?? 0) + stepInputTokens : 0);
  const outputTokens =
    outputSnapshot ?? (tokens ? (previous?.outputTokens ?? 0) + stepOutputTokens : 0);
  const reasoningTokens =
    reasoningSnapshot ??
    (tokens ? (previous?.reasoningTokens ?? 0) + stepReasoningTokens : 0);
  const cumulativeTokens = optionalFiniteNumber(
    data.cumulativeTokens ?? data.cumulative_tokens,
  );
  const totalSnapshot = optionalFiniteNumber(data.totalTokens ?? data.total_tokens);
  const stepTotalTokens =
    optionalFiniteNumber(tokens?.total) ??
    stepInputTokens + stepOutputTokens + stepReasoningTokens;
  const totalTokens =
    cumulativeTokens ??
    totalSnapshot ??
    (tokens
      ? (previous?.totalTokens ?? 0) + stepTotalTokens
      : inputTokens + outputTokens + reasoningTokens);
  const cumulativeCost = optionalFiniteNumber(
    data.cumulativeCostUsd ?? data.cumulative_cost_usd,
  );
  const costSnapshot = optionalFiniteNumber(data.costUsd ?? data.cost_usd);
  const stepCost = optionalFiniteNumber(data.cost) ?? 0;
  const costUsd =
    cumulativeCost ??
    costSnapshot ??
    (tokens ? (previous?.costUsd ?? 0) + stepCost : stepCost);
  const model = typeof data.model === 'string' ? data.model : (previous?.model ?? '');

  return existing.map((item, index) => {
    if (index !== targetIndex) return item;
    const metadata = isRecord(item.metadata) ? item.metadata : {};
    const rawSummary = isRecord(metadata.executionSummary)
      ? metadata.executionSummary
      : isRecord(metadata.execution_summary)
        ? metadata.execution_summary
        : {};
    const rawTotalTokens = isRecord(rawSummary.totalTokens)
      ? rawSummary.totalTokens
      : isRecord(rawSummary.total_tokens)
        ? rawSummary.total_tokens
        : {};
    return {
      ...item,
      metadata: {
        ...metadata,
        executionSummary: {
          ...rawSummary,
          totalCost: costUsd,
          totalCostFormatted: `$${costUsd.toFixed(6)}`,
          totalTokens: { ...rawTotalTokens, total: totalTokens },
        },
        costTracking: {
          inputTokens,
          outputTokens,
          reasoningTokens,
          totalTokens,
          costUsd,
          model,
        },
      },
    };
  });
}

export function assistantCostTracking(item: AgentTimelineItem): AgentCostTracking | null {
  const metadata = isRecord(item.metadata) ? item.metadata : null;
  const tracking = metadata?.costTracking ?? metadata?.cost_tracking;
  const summary = metadata?.executionSummary ?? metadata?.execution_summary;
  const totals = isRecord(summary) ? summary.totalTokens ?? summary.total_tokens : null;
  // Completion persists the run-wide breakdown. Live tracking may represent a
  // partially received run and must never override the authoritative totals.
  const raw = isRecord(totals) && totals.input !== undefined && totals.output !== undefined
    ? {
        inputTokens: totals.input,
        outputTokens: totals.output,
        reasoningTokens: totals.reasoning,
        totalTokens: totals.total,
        costUsd: isRecord(summary) ? summary.totalCost ?? summary.total_cost : undefined,
        model: isRecord(tracking) ? tracking.model : '',
      }
    : tracking;
  if (!isRecord(raw)) return null;

  const inputTokens = optionalFiniteNumber(raw.inputTokens ?? raw.input_tokens);
  const outputTokens = optionalFiniteNumber(raw.outputTokens ?? raw.output_tokens);
  const reasoningValue = raw.reasoningTokens ?? raw.reasoning_tokens;
  const reasoningTokens = reasoningValue === undefined ? 0 : optionalFiniteNumber(reasoningValue);
  const totalTokens = optionalFiniteNumber(raw.totalTokens ?? raw.total_tokens);
  const costUsd = optionalFiniteNumber(raw.costUsd ?? raw.cost_usd);
  if (
    inputTokens === null ||
    outputTokens === null ||
    reasoningTokens === null ||
    totalTokens === null ||
    costUsd === null
  ) {
    return null;
  }

  return {
    inputTokens,
    outputTokens,
    reasoningTokens,
    totalTokens,
    costUsd,
    model: recordString(raw, 'model', 'model') ?? '',
  };
}

export function assistantExecutionSummary(
  item: AgentTimelineItem,
): AgentExecutionSummary | null {
  const metadata = isRecord(item.metadata) ? item.metadata : null;
  const raw = metadata?.executionSummary ?? metadata?.execution_summary;
  if (!isRecord(raw)) return null;
  const tasks = isRecord(raw.tasks)
    ? {
        total: finiteNumber(raw.tasks.total),
        completed: finiteNumber(raw.tasks.completed),
        remaining: finiteNumber(raw.tasks.remaining),
      }
    : null;
  const tokens = isRecord(raw.totalTokens)
    ? raw.totalTokens
    : isRecord(raw.total_tokens)
      ? raw.total_tokens
      : null;
  const summary = {
    stepCount: recordNumber(raw, 'stepCount', 'step_count'),
    artifactCount: recordNumber(raw, 'artifactCount', 'artifact_count'),
    callCount: recordNumber(raw, 'callCount', 'call_count'),
    totalCost: recordNumber(raw, 'totalCost', 'total_cost'),
    totalCostFormatted:
      recordString(raw, 'totalCostFormatted', 'total_cost_formatted') ?? '$0.000000',
    totalTokens: tokens ? finiteNumber(tokens.total) : 0,
    tasks,
  };
  const visible =
    summary.stepCount > 0 ||
    summary.artifactCount > 0 ||
    summary.callCount > 0 ||
    summary.totalCost > 0 ||
    summary.totalTokens > 0 ||
    Boolean(summary.tasks && summary.tasks.total > 0);
  return visible ? summary : null;
}

export function mergeThoughtStreamChunk(
  existing: AgentTimelineItem[],
  chunk: ThoughtStreamChunk,
): AgentTimelineItem[] {
  const exactActiveIndex = findActiveThoughtIndex(existing, chunk.messageId);
  const activeIndex =
    exactActiveIndex >= 0
      ? exactActiveIndex
      : chunk.kind === 'complete' && chunk.messageId.startsWith('unassociated-')
        ? findOnlyActiveThoughtIndex(existing)
        : -1;
  if (chunk.kind !== 'start' && activeIndex >= 0) {
    const updated = existing.map((item, index) => {
      if (index !== activeIndex) return item;
      return {
        ...item,
        // Preserve the thought skeleton's position when a delayed chunk from
        // an older turn arrives after newer conversation activity.
        content:
          chunk.kind === 'delta'
            ? `${item.content ?? ''}${chunk.content}`
            : chunk.content || item.content,
        payload: chunk.payload ?? item.payload,
        metadata: {
          ...(item.metadata ?? {}),
          streaming: chunk.kind !== 'complete',
          ...(chunk.kind === 'complete'
            ? {
                thoughtCompletionEventTimeUs: chunk.eventTimeUs,
                thoughtCompletionEventCounter: chunk.eventCounter,
              }
            : {}),
        },
      };
    });
    return chunk.kind === 'complete'
      ? mergeConversationTimelineItems([], updated)
      : sortTimelineItems(updated);
  }

  const appended = [
    ...existing,
    {
      id: `streaming-thought-${chunk.messageId}-${chunk.eventTimeUs}-${chunk.eventCounter}`,
      type: 'thought',
      eventTimeUs: chunk.eventTimeUs,
      eventCounter: chunk.eventCounter,
      timestamp: Math.floor(chunk.eventTimeUs / 1000),
      message_id: chunk.messageId,
      content: chunk.content,
      payload: chunk.payload,
      metadata: {
        streaming: chunk.kind !== 'complete',
        ...(chunk.kind === 'complete'
          ? {
              thoughtCompletionEventTimeUs: chunk.eventTimeUs,
              thoughtCompletionEventCounter: chunk.eventCounter,
            }
          : {}),
      },
    },
  ];
  return chunk.kind === 'complete'
    ? mergeConversationTimelineItems([], appended)
    : sortTimelineItems(appended);
}

function findActiveThoughtIndex(items: AgentTimelineItem[], messageId: string): number {
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index];
    if (
      item.type === 'thought' &&
      item.message_id === messageId &&
      item.metadata?.streaming === true
    ) {
      return index;
    }
  }
  return -1;
}

function findOnlyActiveThoughtIndex(items: AgentTimelineItem[]): number {
  let activeIndex = -1;
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index];
    if (item.type !== 'thought' || item.metadata?.streaming !== true) continue;
    if (activeIndex >= 0) return -1;
    activeIndex = index;
  }
  return activeIndex;
}

function findActiveAssistantTextIndex(items: AgentTimelineItem[], messageId: string): number {
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index];
    if (
      item.role === 'assistant' &&
      assistantHasResponseId(item, messageId) &&
      item.metadata?.streaming === true
    ) {
      return index;
    }
  }
  return -1;
}

function findLastAssistantTextIndex(items: AgentTimelineItem[], messageId: string): number {
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index];
    if (item.role === 'assistant' && assistantHasResponseId(item, messageId)) return index;
  }
  return -1;
}

function findAssistantIndexByResponseId(
  items: AgentTimelineItem[],
  responseId: string,
): number {
  let transientIndex = -1;
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index];
    if (!isAssistantTimelineItem(item) || !assistantHasResponseId(item, responseId)) continue;
    if (!isTransientAssistantTimelineItem(item)) return index;
    if (transientIndex < 0) transientIndex = index;
  }
  return transientIndex;
}

function isAssistantTimelineItem(item: AgentTimelineItem): boolean {
  return item.role === 'assistant' || item.type === 'assistant_message';
}

function isUserTimelineItem(item: AgentTimelineItem): boolean {
  return (
    item.role === 'user' ||
    item.type === 'user_message' ||
    channelInboundMessageForDisplay(item)?.role === 'user'
  );
}

function isTransientUserTimelineItem(item: AgentTimelineItem): boolean {
  return (
    isUserTimelineItem(item) &&
    (item.id.startsWith('optimistic-user-') || Boolean(item.metadata?.optimistic))
  );
}

function isTransientAssistantTimelineItem(item: AgentTimelineItem): boolean {
  return (
    isAssistantTimelineItem(item) &&
    (item.id.startsWith('streaming-assistant-') ||
      item.id.startsWith('completed-assistant-'))
  );
}

function isTransientThoughtTimelineItem(item: AgentTimelineItem): boolean {
  return item.type === 'thought' && item.id.startsWith('streaming-thought-');
}

function thoughtCompletionCursor(
  item: AgentTimelineItem,
): { eventTimeUs: number; eventCounter: number } | null {
  if (isTransientThoughtTimelineItem(item)) {
    const metadata = isRecord(item.metadata) ? item.metadata : null;
    const eventTimeUs = optionalFiniteNumber(metadata?.thoughtCompletionEventTimeUs);
    const eventCounter = nonNegativeInteger(metadata?.thoughtCompletionEventCounter);
    return eventTimeUs === null || eventCounter === null
      ? null
      : { eventTimeUs, eventCounter };
  }
  return item.type === 'thought'
    ? { eventTimeUs: item.eventTimeUs, eventCounter: item.eventCounter }
    : null;
}

function thoughtItemsShareCompletionIdentity(
  current: AgentTimelineItem,
  incoming: AgentTimelineItem,
): boolean {
  if (
    current.type !== 'thought' ||
    incoming.type !== 'thought' ||
    isTransientThoughtTimelineItem(current) === isTransientThoughtTimelineItem(incoming)
  ) {
    return false;
  }
  const currentCursor = thoughtCompletionCursor(current);
  const incomingCursor = thoughtCompletionCursor(incoming);
  return Boolean(
    currentCursor &&
      incomingCursor &&
      currentCursor.eventTimeUs === incomingCursor.eventTimeUs &&
      currentCursor.eventCounter === incomingCursor.eventCounter,
  );
}

function isTransientToolTimelineItem(item: AgentTimelineItem): boolean {
  return item.type === 'act' && item.id.startsWith('act_delta-');
}

function toolItemsShareStableCallIdentity(
  current: AgentTimelineItem,
  incoming: AgentTimelineItem,
): boolean {
  if (
    current.type !== incoming.type ||
    (current.type !== 'act' && current.type !== 'observe')
  ) {
    return false;
  }
  if (!sameTimelineExecution(current, incoming)) return false;
  const currentPayload = isRecord(current.payload) ? current.payload : null;
  const incomingPayload = isRecord(incoming.payload) ? incoming.payload : null;
  const hasExecution = (item: AgentTimelineItem, payload: Record<string, unknown> | null) =>
    [item.tool_execution_id, item.execution_id, payload?.tool_execution_id, payload?.execution_id]
      .some((value) => typeof value === 'string' && value.length > 0);
  if (hasExecution(current, currentPayload) && hasExecution(incoming, incomingPayload)) return true;
  return current.type === 'act' &&
    isTransientToolTimelineItem(current) !== isTransientToolTimelineItem(incoming);
}

/** HTTP admission projections and socket replay use different row ids for the
 * same persisted user event. Both its event cursor and message identity must
 * agree; repeated sends and shared execution ids alone are never duplicates. */
function userItemsShareEventIdentity(
  current: AgentTimelineItem,
  incoming: AgentTimelineItem,
): boolean {
  return (
    isUserTimelineItem(current) &&
    isUserTimelineItem(incoming) &&
    !isTransientUserTimelineItem(current) &&
    !isTransientUserTimelineItem(incoming) &&
    Number.isSafeInteger(current.eventTimeUs) && current.eventTimeUs > 0 &&
    Number.isSafeInteger(current.eventCounter) && current.eventCounter >= 0 &&
    current.eventTimeUs === incoming.eventTimeUs &&
    current.eventCounter === incoming.eventCounter &&
    timelineItemsShareStableIdentity(current, incoming)
  );
}

/** Also repair already-hydrated aliases without mutating stored event rows. */
function foldUserEventAliasesForDisplay(items: AgentTimelineItem[]): AgentTimelineItem[] {
  const result: AgentTimelineItem[] = [];
  const cursors = new Map<string, number[]>();
  for (const item of items) {
    if (!isUserTimelineItem(item) || isTransientUserTimelineItem(item)) {
      result.push(item);
      continue;
    }
    const key = `${item.eventTimeUs}:${item.eventCounter}`;
    const indexes = cursors.get(key) ?? [];
    const duplicateIndex = indexes.find((index) => userItemsShareEventIdentity(result[index], item));
    if (duplicateIndex !== undefined) {
      result[duplicateIndex] = mergeTimelineIdentityPair(result[duplicateIndex], item);
    } else {
      cursors.set(key, [...indexes, result.length]);
      result.push(item);
    }
  }
  return result;
}

function timelineItemsShareIdentity(
  current: AgentTimelineItem,
  incoming: AgentTimelineItem,
): boolean {
  if (current.id === incoming.id) return true;
  if (userItemsShareEventIdentity(current, incoming)) return true;
  if (thoughtItemsShareCompletionIdentity(current, incoming)) return true;
  if (toolItemsShareStableCallIdentity(current, incoming)) return true;
  if (!timelineItemsArePromotablePair(current, incoming)) return false;
  if (
    isAssistantTimelineItem(current) &&
    isAssistantTimelineItem(incoming) &&
    current.eventTimeUs === incoming.eventTimeUs &&
    current.eventCounter === incoming.eventCounter
  ) {
    return true;
  }
  return timelineItemsShareStableIdentity(current, incoming);
}

function mergeTimelineIdentityPair(
  current: AgentTimelineItem,
  incoming: AgentTimelineItem,
): AgentTimelineItem {
  if (thoughtItemsShareCompletionIdentity(current, incoming)) {
    return mergeTransientAndCanonicalThought(current, incoming);
  }
  if (toolItemsShareStableCallIdentity(current, incoming)) {
    return mergeToolIdentityPair(current, incoming);
  }
  if (
    isUserTimelineItem(current) &&
    isUserTimelineItem(incoming) &&
    isTransientUserTimelineItem(current) !== isTransientUserTimelineItem(incoming)
  ) {
    return mergeTransientAndCanonicalUser(current, incoming);
  }
  if (
    isAssistantTimelineItem(current) &&
    isAssistantTimelineItem(incoming) &&
    isTransientAssistantTimelineItem(current) !==
      isTransientAssistantTimelineItem(incoming)
  ) {
    return mergeTransientAndCanonicalAssistant(current, incoming);
  }
  return { ...current, ...incoming };
}

function timelineItemsArePromotablePair(
  current: AgentTimelineItem,
  incoming: AgentTimelineItem,
): boolean {
  if (isUserTimelineItem(current) && isUserTimelineItem(incoming)) {
    return isTransientUserTimelineItem(current) !== isTransientUserTimelineItem(incoming);
  }
  if (isAssistantTimelineItem(current) && isAssistantTimelineItem(incoming)) {
    return (
      isTransientAssistantTimelineItem(current) !==
      isTransientAssistantTimelineItem(incoming)
    );
  }
  return false;
}

function stableTimelineExecutionIdentity(item: AgentTimelineItem): string | null {
  const identity = item.executionMessageId ?? item.message_id;
  return isStableTimelineIdentity(identity) ? identity : null;
}

function timelineItemsShareStableIdentity(
  current: AgentTimelineItem,
  incoming: AgentTimelineItem,
): boolean {
  const incomingIdentities = new Set(
    [incoming.executionMessageId, incoming.message_id].filter(isStableTimelineIdentity),
  );
  return [current.executionMessageId, current.message_id]
    .filter(isStableTimelineIdentity)
    .some((identity) => incomingIdentities.has(identity));
}

function isStableTimelineIdentity(identity: string | null | undefined): identity is string {
  return Boolean(
    identity &&
    !identity.startsWith('stream-') &&
    !identity.startsWith('unassociated-'),
  );
}

function assistantHasResponseId(item: AgentTimelineItem, responseId: string): boolean {
  return item.executionMessageId === responseId || item.message_id === responseId;
}

function mergeTransientAndCanonicalUser(
  current: AgentTimelineItem,
  incoming: AgentTimelineItem,
): AgentTimelineItem {
  const currentIsTransient = isTransientUserTimelineItem(current);
  const transient = currentIsTransient ? current : incoming;
  const canonical = currentIsTransient ? incoming : current;
  return {
    ...transient,
    ...canonical,
    executionMessageId:
      canonical.executionMessageId ??
      transient.executionMessageId ??
      stableTimelineExecutionIdentity(canonical) ??
      stableTimelineExecutionIdentity(transient),
    content: canonical.content || transient.content,
    metadata: {
      ...(transient.metadata ?? {}),
      ...(canonical.metadata ?? {}),
      optimistic: false,
    },
  };
}

function mergeTransientAndCanonicalAssistant(
  current: AgentTimelineItem,
  incoming: AgentTimelineItem,
): AgentTimelineItem {
  const currentIsTransient = isTransientAssistantTimelineItem(current);
  const transient = currentIsTransient ? current : incoming;
  const canonical = currentIsTransient ? incoming : current;
  return {
    ...transient,
    ...canonical,
    executionMessageId:
      canonical.executionMessageId ??
      transient.executionMessageId ??
      stableTimelineExecutionIdentity(transient),
    content: canonical.content || transient.content,
    metadata: {
      ...(transient.metadata ?? {}),
      ...(canonical.metadata ?? {}),
      streaming: false,
    },
    ...(canonical.artifacts
      ? { artifacts: canonical.artifacts }
      : transient.artifacts
        ? { artifacts: transient.artifacts }
        : {}),
  };
}

function mergeTransientAndCanonicalThought(
  current: AgentTimelineItem,
  incoming: AgentTimelineItem,
): AgentTimelineItem {
  const currentIsTransient = isTransientThoughtTimelineItem(current);
  const transient = currentIsTransient ? current : incoming;
  const canonical = currentIsTransient ? incoming : current;
  return {
    ...transient,
    ...canonical,
    message_id: canonical.message_id ?? transient.message_id,
    executionMessageId:
      canonical.executionMessageId ?? transient.executionMessageId,
    content: canonical.content || transient.content,
    payload: canonical.payload ?? transient.payload,
    metadata: {
      ...(transient.metadata ?? {}),
      ...(canonical.metadata ?? {}),
      streaming: false,
    },
  };
}

function mergeToolIdentityPair(
  current: AgentTimelineItem,
  incoming: AgentTimelineItem,
): AgentTimelineItem {
  if (isTransientToolTimelineItem(current) !== isTransientToolTimelineItem(incoming)) {
    const currentIsTransient = isTransientToolTimelineItem(current);
    const transient = currentIsTransient ? current : incoming;
    const canonical = currentIsTransient ? incoming : current;
    return {
      ...transient,
      ...canonical,
      message_id: canonical.message_id ?? transient.message_id,
      executionMessageId:
        canonical.executionMessageId ?? transient.executionMessageId,
      payload: canonical.payload ?? transient.payload,
      metadata: {
        ...(transient.metadata ?? {}),
        ...(canonical.metadata ?? {}),
        // Promotion to the canonical act means the arguments finished
        // streaming — never leave the skeleton's preparing flag behind.
        argsStreaming: false,
      },
    };
  }
  return {
    ...current,
    ...incoming,
    metadata: {
      ...(current.metadata ?? {}),
      ...(incoming.metadata ?? {}),
    },
  };
}

function sortTimelineItems(items: AgentTimelineItem[]): AgentTimelineItem[] {
  return items.sort((left, right) => {
    if (left.eventTimeUs !== right.eventTimeUs) return left.eventTimeUs - right.eventTimeUs;
    return left.eventCounter - right.eventCounter;
  });
}

export function pairToolCallItems(items: AgentTimelineItem[]): ToolCallPair[] {
  const unique = [...new Map(items.map((item) => [item.id, item])).values()];
  const visible = unique.filter((item) => !(
    isTransientToolTimelineItem(item) &&
    item.metadata?.streaming !== true &&
    !transientToolItemHasCanonicalExecution(item)
  ));
  const results = exactToolResults(visible);
  const claimed = new Set([...results.values()].map((item) => item.id));
  return visible.filter((item) => !claimed.has(item.id)).map((call) => ({
    call, result: results.get(call.id) ?? null,
  }));
}

function transientToolItemHasCanonicalExecution(item: AgentTimelineItem): boolean {
  const payload = isRecord(item.payload) ? item.payload : null;
  return [item.tool_execution_id, payload?.tool_execution_id, payload?.execution_id].some(
    (identifier) => typeof identifier === 'string' && identifier.length > 0,
  );
}

/** Share one exact-identity pairing pass across all presentation groups. */
export function toolActivityPairIndex(
  timelineItems: readonly AgentTimelineItem[],
): ReadonlyMap<string, ToolCallPair> {
  const pairs = new Map<string, ToolCallPair>();
  let segment: AgentTimelineItem[] = [];
  const flush = () => {
    for (const pair of pairToolCallItems(segment)) pairs.set(pair.call.id, pair);
    segment = [];
  };
  for (const item of timelineItems) {
    // Preserve protocol turn/run boundaries before selecting tool rows. Call ids
    // may be reused by producers that do not include a run scope in old history.
    if (item.role === 'user' || [
      'user_message', 'complete', 'run_status', 'environment_selected',
      'agent_conversation_finished', 'conversation_finished',
    ].includes(item.type)) {
      flush();
    } else if (item.type === 'act' || item.type === 'observe') {
      segment.push(item);
    }
  }
  flush();
  return pairs;
}

/** Resolve explicit result identities before splitting presentation groups. */
export function toolActivityRows(
  items: readonly AgentTimelineItem[],
  pairIndex: ReadonlyMap<string, ToolCallPair> = toolActivityPairIndex(items),
): ToolActivityRow[] {
  const rows: ToolActivityRow[] = [];
  const renderedIds = new Set<string>();
  for (const item of items) {
    if (renderedIds.has(item.id)) continue;
    renderedIds.add(item.id);
    if (item.type === 'thought') {
      rows.push({ kind: 'thought', item });
    } else {
      const pair = pairIndex.get(item.id);
      if (pair) rows.push({ kind: 'tool_call', pair });
    }
  }
  return rows;
}

export function toolCallPairStatus(pair: ToolCallPair): ToolCallPairStatus {
  if (pair.result) {
    return timelineToolResultStatus(pair.result);
  }
  if (timelineToolResultFailed(pair.call)) return 'failed';
  if (pair.call.type === 'observe') return timelineToolResultStatus(pair.call);
  // Web conversation parity (audit 1.7): a call whose arguments are still
  // streaming (only act_delta chunks so far) is "preparing", not yet running.
  if (toolCallArgumentsStreaming(pair.call)) return 'preparing';
  return 'running';
}

/**
 * Whether the call's arguments are still streaming in. The live path sets
 * `metadata.argsStreaming` in mergeToolStreamItem; the transient-skeleton
 * fallback covers delta rows that arrived through other merge paths (a
 * promoted skeleton carries the canonical execution id and is running).
 */
export function toolCallArgumentsStreaming(call: AgentTimelineItem): boolean {
  if (call.type !== 'act') return false;
  const metadata = isRecord(call.metadata) ? call.metadata : null;
  if (metadata?.argsStreaming === true) return true;
  if (metadata?.argsStreaming === false) return false;
  return (
    isTransientToolTimelineItem(call) &&
    metadata?.streaming === true &&
    !transientToolItemHasCanonicalExecution(call)
  );
}

/**
 * The live partial argument text for a preparing call: streamed deltas carry
 * the accumulated JSON fragment as a string; already-parsed objects render
 * pretty-printed. Returns '' when nothing has streamed yet.
 */
export function toolCallStreamingArguments(call: AgentTimelineItem): string {
  const input = call.toolInput;
  if (typeof input === 'string') return input;
  if (isRecord(input) && Object.keys(input).length > 0) {
    try {
      return JSON.stringify(input, null, 2);
    } catch {
      return '';
    }
  }
  const payload = isRecord(call.payload) ? call.payload : null;
  const accumulated = payload?.accumulated_arguments ?? payload?.accumulatedArguments;
  return typeof accumulated === 'string' ? accumulated : '';
}

export function toolCallPairDurationMs(pair: ToolCallPair): number | null {
  if (!pair.result) return null;
  const deltaUs = pair.result.eventTimeUs - pair.call.eventTimeUs;
  return deltaUs > 0 ? deltaUs / 1000 : null;
}

export function formatToolCallDuration(durationMs: number): string {
  if (!Number.isFinite(durationMs) || durationMs < 0) return '';
  if (durationMs < 1000) return `${Math.round(durationMs)}ms`;
  if (durationMs < 10_000) return `${(durationMs / 1000).toFixed(1)}s`;
  if (durationMs < 60_000) return `${Math.round(durationMs / 1000)}s`;
  const minutes = Math.floor(durationMs / 60_000);
  const seconds = Math.round((durationMs % 60_000) / 1000);
  return `${minutes}m ${seconds}s`;
}

/* Web conversation parity 2026-12 (ThinkingBlock): the thought card carries a
   duration badge instead of a wall-clock time — while the thought streams the
   badge reads `now − start`; once the final chunk lands it reads
   `completion − start` (mergeThoughtStreamChunk records the completion
   timestamp on the item). Returns null when no timing data exists (persisted
   history without a completion marker), in which case the badge is omitted
   entirely rather than falling back to a wall-clock. */
export function thoughtTimelineDurationMs(
  item: AgentTimelineItem,
  nowMs: number,
): number | null {
  if (item.type !== 'thought') return null;
  const startUs = item.eventTimeUs;
  if (typeof startUs !== 'number' || !Number.isFinite(startUs) || startUs <= 0) {
    return null;
  }
  const metadata = isRecord(item.metadata) ? item.metadata : null;
  if (metadata?.streaming === true) {
    if (!Number.isFinite(nowMs)) return null;
    const elapsedMs = nowMs - startUs / 1000;
    return elapsedMs > 0 ? elapsedMs : null;
  }
  const completionUs = optionalFiniteNumber(
    metadata?.thoughtCompletionEventTimeUs,
  );
  if (completionUs === null) return null;
  const deltaMs = (completionUs - startUs) / 1000;
  return deltaMs > 0 ? deltaMs : null;
}

/* Web conversation parity 2026-12 (execution rows show duration only): the
   generic lifecycle/runtime row meta renders a duration when the event
   reports one (duration_ms / durationMs on the item or its payload) and
   nothing otherwise — never a wall-clock time. */
export function timelineRowDurationMs(item: AgentTimelineItem): number | null {
  const direct =
    optionalFiniteNumber(item.duration_ms) ??
    optionalFiniteNumber(item.durationMs);
  if (direct !== null) return direct;
  const payload = isRecord(item.payload) ? item.payload : null;
  if (!payload) return null;
  return (
    optionalFiniteNumber(payload.duration_ms) ??
    optionalFiniteNumber(payload.durationMs)
  );
}

export function toolCallPresentationKind(pair: ToolCallPair): ToolCallPresentationKind {
  for (const item of [pair.result, pair.call]) {
    const kind = item && isRecord(item.display) ? item.display.kind : null;
    if (
      kind === 'search' ||
      kind === 'read' ||
      kind === 'command' ||
      kind === 'edit' ||
      kind === 'check' ||
      kind === 'computer_use' ||
      kind === 'repl_output'
    ) {
      return kind;
    }
  }
  return 'tool';
}

export function toolCallDiffStat(pair: ToolCallPair): ToolCallDiffStat | null {
  for (const item of [pair.result, pair.call]) {
    if (!item) continue;
    const metadata = isRecord(item.fileMetadata)
      ? item.fileMetadata
      : isRecord(item.toolOutput) && isRecord(item.toolOutput.fileMetadata)
        ? item.toolOutput.fileMetadata
        : null;
    const diffStat = metadata && isRecord(metadata.diffStat) ? metadata.diffStat : null;
    if (!diffStat) continue;
    const filesChanged = nonNegativeInteger(diffStat.filesChanged);
    const additions = nonNegativeInteger(diffStat.additions);
    const deletions = nonNegativeInteger(diffStat.deletions);
    if (filesChanged === null && additions === null && deletions === null) continue;
    return {
      filesChanged: filesChanged ?? 0,
      additions: additions ?? 0,
      deletions: deletions ?? 0,
    };
  }
  return null;
}

export function timelineWorkingStartedAtUs(items: AgentTimelineItem[]): number | null {
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index];
    if (
      item.type === 'run_status' &&
      isRecord(item.payload) &&
      item.payload.status === 'running'
    ) {
      return item.eventTimeUs;
    }
  }
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index];
    if (isUserTimelineItem(item)) return item.eventTimeUs;
  }
  return null;
}

export type TimelineDayLabel =
  | { kind: 'today' }
  | { kind: 'yesterday' }
  | { kind: 'date'; date: string };

/** Calendar-day bucket key (local timezone) used to place day dividers. */
export function timelineDayKey(eventTimeUs: number | undefined): string {
  if (!eventTimeUs) return '';
  const date = new Date(Math.floor(eventTimeUs / 1000));
  return `${date.getFullYear()}-${date.getMonth()}-${date.getDate()}`;
}

export function timelineDayLabel(eventTimeUs: number, nowMs = Date.now()): TimelineDayLabel {
  const itemMs = Math.floor(eventTimeUs / 1000);
  const diffDays = Math.round((startOfDay(nowMs) - startOfDay(itemMs)) / 86_400_000);
  if (diffDays <= 0) return { kind: 'today' };
  if (diffDays === 1) return { kind: 'yesterday' };
  const date = new Date(itemMs);
  const sameYear = date.getFullYear() === new Date(nowMs).getFullYear();
  const formatter = new Intl.DateTimeFormat(
    undefined,
    sameYear
      ? { month: 'short', day: 'numeric' }
      : { year: 'numeric', month: 'short', day: 'numeric' },
  );
  return { kind: 'date', date: formatter.format(date) };
}

/**
 * Whether the timeline tail should show the pulsing "agent is working"
 * indicator: the run is live, no HITL card is blocking, and the last event
 * is not already an in-flight assistant stream or a finished answer.
 */
export function shouldShowAgentWorkingIndicator(args: {
  items: AgentTimelineItem[];
  presence: 'live' | 'recorded';
  awaitingHitl: boolean;
}): boolean {
  const { items, presence, awaitingHitl } = args;
  if (presence !== 'live' || awaitingHitl || items.length === 0) return false;
  const last = items[items.length - 1];
  if (last.metadata?.streaming) return false;
  if (last.role === 'assistant' || last.type === 'assistant_message') return false;
  if (['agent_conversation_finished', 'complete', 'error'].includes(last.type)) return false;
  if (last.type === 'run_status') {
    const payload = isRecord(last.payload) ? last.payload : {};
    const status = payload.status ?? last.status;
    if (['completed', 'failed', 'stopped', 'cancelled', 'canceled'].includes(String(status))) return false;
  }
  return true;
}

export type PayloadCode = {
  code: string;
  language: 'json' | 'text';
};

/**
 * Render a tool payload/input/output value for display: objects and
 * JSON-looking strings become pretty-printed `json` blocks, everything else
 * stays plain text (terminal output, prose, logs).
 */
export function detectPayloadLanguage(value: unknown): PayloadCode {
  if (typeof value === 'string') {
    const trimmed = value.trim();
    if (trimmed.length > 1 && (trimmed.startsWith('{') || trimmed.startsWith('['))) {
      try {
        return { code: JSON.stringify(JSON.parse(trimmed), null, 2), language: 'json' };
      } catch {
        // Not actually JSON — fall through to plain text.
      }
    }
    return { code: value, language: 'text' };
  }
  try {
    return { code: JSON.stringify(value, null, 2), language: 'json' };
  } catch {
    return { code: String(value), language: 'text' };
  }
}

function findMatchingActiveToolIndex(
  items: AgentTimelineItem[],
  incoming: AgentTimelineItem,
): number {
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const candidate = items[index];
    if (
      candidate.type === 'act' &&
      candidate.metadata?.streaming === true &&
      sameTimelineExecution(candidate, incoming)
    ) {
      return index;
    }
  }
  return -1;
}

function startOfDay(timeMs: number): number {
  const date = new Date(timeMs);
  date.setHours(0, 0, 0, 0);
  return date.getTime();
}

function nonNegativeInteger(value: unknown): number | null {
  return typeof value === 'number' && Number.isInteger(value) && value >= 0 ? value : null;
}

function finiteNumber(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value) ? value : 0;
}

function optionalFiniteNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : null;
}

function recordNumber(
  record: Record<string, unknown>,
  camelKey: string,
  snakeKey: string,
): number {
  return finiteNumber(record[camelKey] ?? record[snakeKey]);
}

function recordString(
  record: Record<string, unknown>,
  camelKey: string,
  snakeKey: string,
): string | null {
  const value = record[camelKey] ?? record[snakeKey];
  return typeof value === 'string' && value ? value : null;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === 'object' && !Array.isArray(value);
}
