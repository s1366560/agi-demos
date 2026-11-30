import { userMessageForDisplay } from './messageDisplayModel';
import { foldAssistantExecutionDuplicatesForDisplay } from './assistantDuplicateDisplayModel';
import { foldHitlResponseTimelineItems } from './hitlResponseEventModel';
import type { AgentTimelineItem } from '../../types';
import {
  channelInboundMessageForDisplay,
  isAssistantTimelineItem,
  isRecord,
  isUserTimelineItem,
} from './chatTimelinePredicates';
import { foldUserEventAliasesForDisplay } from './chatTimelineReplay';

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
