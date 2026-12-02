/**
 * Timeline utility functions for HITL event handling and message conversion.
 *
 * Extracted from agentV3.ts to reduce file size and improve maintainability.
 * Contains pure functions with no store dependencies.
 */

import type { Message, TimelineEvent } from '@memstack/agent-page-adapter';
import type {
  ClarificationAnsweredTimelineEvent,
  DecisionAnsweredTimelineEvent,
  EnvVarProvidedTimelineEvent,
  PermissionRepliedTimelineEvent,
  PermissionGrantedTimelineEvent,
} from '@memstack/agent-page-adapter';

/**
 * Whether a timeline event is a permission card that was answered with Allow.
 *
 * This describes the outcome only; automatic approval provenance is checked
 * separately before deciding whether a timeline card can be omitted.
 */
export function isGrantedPermissionEvent(event: TimelineEvent): boolean {
  if (event.type === 'permission_replied' || event.type === 'permission_granted') {
    // granted is required on these projection shapes; a malformed event
    // without it is falsy and simply stays visible.
    return event.granted;
  }
  if (event.type === 'permission_asked' || event.type === 'permission_requested') {
    return Boolean(event.answered) && Boolean(event.granted);
  }
  return false;
}

/** Hide only exact requests confirmed automatically allowed, never pending/manual/denied. */
export function filterAutomaticPermissionEvents(
  timeline: TimelineEvent[],
  approvedRequestIds: readonly string[] = []
): TimelineEvent[] {
  const automatic = new Map(approvedRequestIds.map((id) => [id, true]));
  for (const event of timeline) {
    if (
      event.type === 'permission_replied' ||
      event.type === 'permission_granted' ||
      ((event.type === 'permission_asked' || event.type === 'permission_requested') &&
        event.answered)
    ) {
      automatic.set(
        event.requestId,
        event.granted === true &&
          (event.autoApproved === true || automatic.get(event.requestId) === true)
      );
    }
  }
  return timeline.filter((event) => {
    if (
      event.type !== 'permission_asked' &&
      event.type !== 'permission_requested' &&
      event.type !== 'permission_replied' &&
      event.type !== 'permission_granted'
    )
      return true;
    return !event.requestId || automatic.get(event.requestId) !== true;
  });
}

/**
 * Type guard to check if event has requestId property
 */
function hasRequestId(event: TimelineEvent): event is TimelineEvent & { requestId: string } {
  return 'requestId' in event && typeof (event as { requestId?: unknown }).requestId === 'string';
}

/**
 * Update HITL event in timeline when user responds
 * Finds the matching event by requestId and updates its answered state
 *
 * @param timeline - Current timeline array
 * @param requestId - The HITL request ID to find
 * @param eventType - Type of HITL event to match
 * @param updates - Fields to update (answered, answer/decision/values)
 * @returns Updated timeline with the HITL event marked as answered
 */
export function updateHITLEventInTimeline(
  timeline: TimelineEvent[],
  requestId: string,
  eventType: 'clarification_asked' | 'decision_asked' | 'env_var_requested' | 'permission_asked',
  updates: {
    answered: boolean;
    answer?: string | undefined;
    decision?: string | string[] | undefined;
    values?: Record<string, string> | undefined;
    granted?: boolean | undefined;
  }
): TimelineEvent[] {
  return timeline.map((event) => {
    if (event.type === eventType && hasRequestId(event) && event.requestId === requestId) {
      return { ...event, ...updates };
    }
    return event;
  });
}

/**
 * Merge HITL response events (_answered/_provided/_replied/_granted) into their
 * corresponding request events (_asked/_requested) so only one card renders.
 *
 * For each response event, find the matching request event by requestId,
 * mark it as answered with the response value, then remove the response event.
 */
export function mergeHITLResponseEvents(timeline: TimelineEvent[]): TimelineEvent[] {
  // Map from response type to { requestType, field to copy }
  const responseTypeMap: Record<
    string,
    {
      requestType: string;
      mapFn: (resp: TimelineEvent) => Record<string, unknown>;
    }
  > = {
    clarification_answered: {
      requestType: 'clarification_asked',
      mapFn: (r) => {
        const event = r as ClarificationAnsweredTimelineEvent;
        return { answered: true, answer: event.answer };
      },
    },
    decision_answered: {
      requestType: 'decision_asked',
      mapFn: (r) => {
        const event = r as DecisionAnsweredTimelineEvent;
        return { answered: true, decision: event.decision };
      },
    },
    env_var_provided: {
      requestType: 'env_var_requested',
      mapFn: (r) => {
        const event = r as EnvVarProvidedTimelineEvent;
        return {
          answered: true,
          providedVariables: event.variableNames,
        };
      },
    },
    permission_replied: {
      requestType: 'permission_asked',
      mapFn: (r) => {
        const event = r as PermissionRepliedTimelineEvent;
        return { answered: true, granted: event.granted, autoApproved: event.autoApproved };
      },
    },
    permission_granted: {
      requestType: 'permission_asked',
      mapFn: (r) => {
        const event = r as PermissionGrantedTimelineEvent;
        return {
          answered: true,
          granted: event.granted,
          autoApproved: event.autoApproved,
        };
      },
    },
  };

  // Collect response events keyed by requestId
  const responsesByRequestId = new Map<string, Record<string, unknown>>();
  const responseEventIds = new Set<string>();

  for (const event of timeline) {
    const mapping = responseTypeMap[event.type];
    if (mapping && hasRequestId(event)) {
      const requestId = event.requestId;
      responsesByRequestId.set(requestId, mapping.mapFn(event));
      responseEventIds.add(event.id);
    }
  }

  if (responsesByRequestId.size === 0) return timeline;

  // Merge into request events and filter out response events
  return timeline
    .map((event) => {
      if (hasRequestId(event)) {
        const requestId = event.requestId;
        if (responsesByRequestId.has(requestId)) {
          const requestTypes = [
            'clarification_asked',
            'decision_asked',
            'env_var_requested',
            'permission_asked',
            'permission_requested',
          ];
          if (requestTypes.includes(event.type)) {
            return {
              ...event,
              ...responsesByRequestId.get(requestId),
            };
          }
        }
      }
      return event;
    })
    .filter((event) => !responseEventIds.has(event.id));
}

/**
 * Convert TimelineEvent[] to Message[] - Simple 1:1 conversion without merging
 * Each timeline event maps directly to a message for natural ordering
 */
export function timelineToMessages(timeline: TimelineEvent[]): Message[] {
  const messages: Message[] = [];

  for (const event of timeline) {
    switch (event.type) {
      case 'user_message': {
        const userEvent = event;
        messages.push({
          id: event.id,
          conversation_id: '',
          role: 'user',
          content: userEvent.content || '',
          message_type: 'text' as const,
          created_at: new Date(event.timestamp).toISOString(),
        });
        break;
      }

      case 'assistant_message': {
        const assistantEvent = event;
        messages.push({
          id: event.id,
          conversation_id: '',
          role: 'assistant',
          content: assistantEvent.content || '',
          message_type: 'text' as const,
          created_at: new Date(event.timestamp).toISOString(),
        });
        break;
      }

      case 'text_end': {
        const textEndEvent = event;
        messages.push({
          id: event.id,
          conversation_id: '',
          role: 'assistant',
          content: textEndEvent.fullText || '',
          message_type: 'text' as const,
          created_at: new Date(event.timestamp).toISOString(),
        });
        break;
      }

      // Other event types are rendered directly from timeline, not as messages
      default:
        break;
    }
  }

  return messages;
}
