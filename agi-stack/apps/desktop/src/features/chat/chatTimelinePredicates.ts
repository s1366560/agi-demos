import { sameTimelineExecution } from './timelineExecutionIdentity';
import type { AgentTimelineItem } from '../../types';

export function channelInboundMessageForDisplay(item: AgentTimelineItem): AgentTimelineItem | null {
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

export function compareTimelineCursor(
  leftTimeUs: number,
  leftCounter: number,
  rightTimeUs: number,
  rightCounter: number,
): number {
  return leftTimeUs === rightTimeUs
    ? leftCounter - rightCounter
    : leftTimeUs - rightTimeUs;
}

export function isAssistantTimelineItem(item: AgentTimelineItem): boolean {
  return item.role === 'assistant' || item.type === 'assistant_message';
}

export function isUserTimelineItem(item: AgentTimelineItem): boolean {
  return (
    item.role === 'user' ||
    item.type === 'user_message' ||
    channelInboundMessageForDisplay(item)?.role === 'user'
  );
}

export function isTransientUserTimelineItem(item: AgentTimelineItem): boolean {
  return (
    isUserTimelineItem(item) &&
    (item.id.startsWith('optimistic-user-') || Boolean(item.metadata?.optimistic))
  );
}

export function isTransientAssistantTimelineItem(item: AgentTimelineItem): boolean {
  return (
    isAssistantTimelineItem(item) &&
    (item.id.startsWith('streaming-assistant-') ||
      item.id.startsWith('completed-assistant-'))
  );
}

export function isTransientThoughtTimelineItem(item: AgentTimelineItem): boolean {
  return item.type === 'thought' && item.id.startsWith('streaming-thought-');
}

export function thoughtCompletionCursor(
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

export function thoughtItemsShareCompletionIdentity(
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

export function isTransientToolTimelineItem(item: AgentTimelineItem): boolean {
  return item.type === 'act' && item.id.startsWith('act_delta-');
}

export function toolItemsShareStableCallIdentity(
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
export function userItemsShareEventIdentity(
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

export function stableTimelineExecutionIdentity(item: AgentTimelineItem): string | null {
  const identity = item.executionMessageId ?? item.message_id;
  return isStableTimelineIdentity(identity) ? identity : null;
}

export function timelineItemsShareStableIdentity(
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

export function isStableTimelineIdentity(identity: string | null | undefined): identity is string {
  return Boolean(
    identity &&
    !identity.startsWith('stream-') &&
    !identity.startsWith('unassociated-'),
  );
}

export function assistantHasResponseId(item: AgentTimelineItem, responseId: string): boolean {
  return item.executionMessageId === responseId || item.message_id === responseId;
}

export function sortTimelineItems(items: AgentTimelineItem[]): AgentTimelineItem[] {
  return items.sort((left, right) => {
    if (left.eventTimeUs !== right.eventTimeUs) return left.eventTimeUs - right.eventTimeUs;
    return left.eventCounter - right.eventCounter;
  });
}

export function startOfDay(timeMs: number): number {
  const date = new Date(timeMs);
  date.setHours(0, 0, 0, 0);
  return date.getTime();
}

export function nonNegativeInteger(value: unknown): number | null {
  return typeof value === 'number' && Number.isInteger(value) && value >= 0 ? value : null;
}

export function finiteNumber(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value) ? value : 0;
}

export function optionalFiniteNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : null;
}

export function recordNumber(
  record: Record<string, unknown>,
  camelKey: string,
  snakeKey: string,
): number {
  return finiteNumber(record[camelKey] ?? record[snakeKey]);
}

export function recordString(
  record: Record<string, unknown>,
  camelKey: string,
  snakeKey: string,
): string | null {
  const value = record[camelKey] ?? record[snakeKey];
  return typeof value === 'string' && value ? value : null;
}

export function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === 'object' && !Array.isArray(value);
}
