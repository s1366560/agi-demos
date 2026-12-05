import type { AgentTimelineItem } from '../../types';
import {
  isAssistantTimelineItem,
  isTransientAssistantTimelineItem,
  isTransientThoughtTimelineItem,
  isTransientToolTimelineItem,
  isTransientUserTimelineItem,
  isUserTimelineItem,
  sortTimelineItems,
  stableTimelineExecutionIdentity,
  thoughtItemsShareCompletionIdentity,
  timelineItemsShareStableIdentity,
  toolItemsShareStableCallIdentity,
  userItemsShareEventIdentity,
} from './chatTimelinePredicates';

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

/** Also repair already-hydrated aliases without mutating stored event rows. */
export function foldUserEventAliasesForDisplay(items: AgentTimelineItem[]): AgentTimelineItem[] {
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
