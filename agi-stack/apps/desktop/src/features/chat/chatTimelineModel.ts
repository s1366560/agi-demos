// Pure presentation logic for the agent conversation timeline. Kept free of
// React/JSX so the node:test harness can compile and exercise it directly
// (see tests/chat-timeline-model.test.mjs).

export { assistantDisplayDuplicateItems } from './assistantDuplicateDisplayModel';

export type {
  AgentCostTracking,
  AgentExecutionSummary,
  AssistantCompletionChunk,
  AssistantTextStreamChunk,
  PayloadCode,
  ThoughtStreamChunk,
  TimelineDayLabel,
  ToolActivityRow,
  ToolCallDiffStat,
  ToolCallPair,
  ToolCallPairStatus,
  ToolCallPresentationKind,
  ToolStreamEventKind,
} from './chatTimelineTypes';

export {
  latestAgentSuggestions,
  shouldSkipLiveTimelineEvent,
  timelineItemsForDisplay,
} from './chatTimelineDisplay';

export {
  eventScopedStreamMessageId,
  mergeAgentSendAcknowledgement,
  mergeConversationTimelineItems,
} from './chatTimelineReplay';

export {
  assistantCostTracking,
  assistantExecutionSummary,
  mergeArtifactStreamItem,
  mergeAssistantCompletionEvent,
  mergeAssistantTextStreamChunk,
  mergeCostUpdateEvent,
  mergeThoughtStreamChunk,
  mergeToolStreamItem,
} from './chatTimelineStream';

export {
  detectPayloadLanguage,
  formatToolCallDuration,
  pairToolCallItems,
  shouldShowAgentWorkingIndicator,
  thoughtTimelineDurationMs,
  timelineDayKey,
  timelineDayLabel,
  timelineRowDurationMs,
  timelineWorkingStartedAtUs,
  toolActivityPairIndex,
  toolActivityRows,
  toolCallArgumentsStreaming,
  toolCallDiffStat,
  toolCallPairDurationMs,
  toolCallPairStatus,
  toolCallPresentationKind,
  toolCallStreamingArguments,
} from './chatTimelineToolPairs';

