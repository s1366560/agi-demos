import { sameTimelineExecution } from './timelineExecutionIdentity';
import type { AgentTimelineItem } from '../../types';
import type {
  AssistantCompletionChunk,
  AssistantTextStreamChunk,
  ThoughtStreamChunk,
  ToolStreamEventKind,
} from './chatTimelineTypes';
import {
  assistantHasResponseId,
  compareTimelineCursor,
  finiteNumber,
  isAssistantTimelineItem,
  isRecord,
  isTransientAssistantTimelineItem,
  isUserTimelineItem,
  optionalFiniteNumber,
  recordNumber,
  recordString,
  sortTimelineItems,
} from './chatTimelinePredicates';
import { mergeConversationTimelineItems } from './chatTimelineReplay';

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
