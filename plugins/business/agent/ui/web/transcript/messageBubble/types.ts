/**
 * MessageBubble Compound Component Types
 *
 * Defines the type system for the compound MessageBubble component.
 */

import type {
  TimelineEvent,
  ActEvent,
  ObserveEvent,
  ArtifactCreatedEvent,
  ArtifactReference,
} from '@memstack/agent-page-adapter';

// Re-export commonly used types
export type { TimelineEvent, ActEvent, ObserveEvent, ArtifactCreatedEvent };

// ========================================
// Event Type Extractors
// ========================================

export type UserMessageEvent = Extract<TimelineEvent, { type: 'user_message' }>;
export type AssistantMessageEvent = Extract<TimelineEvent, { type: 'assistant_message' }>;
export type TextDeltaEvent = Extract<TimelineEvent, { type: 'text_delta' }>;
export type TextEndEvent = Extract<TimelineEvent, { type: 'text_end' }>;
export type ThoughtEvent = Extract<TimelineEvent, { type: 'thought' }>;
export type WorkPlanEvent = Extract<TimelineEvent, { type: 'work_plan' }>;

// ========================================
// Component Props
// ========================================

/**
 * Common props for all message bubble sub-components
 */
export interface MessageBubbleProps {
  /** The timeline event to render */
  event: TimelineEvent;
  /** Whether currently streaming */
  isStreaming?: boolean | undefined;
  /** All timeline events (for finding related events like observe for act) */
  allEvents?: TimelineEvent[] | undefined;
  /** Whether this message is pinned */
  isPinned?: boolean | undefined;
  /** Callback to toggle pin state */
  onPin?: (() => void) | undefined;
}

/**
 * Props for the root MessageBubble component
 */
export interface MessageBubbleRootProps extends MessageBubbleProps {
  /** Children for compound component pattern */
  children?: React.ReactNode | undefined;
  /** Callback when user clicks Reply on a message */
  onReply?: (() => void) | undefined;
  /** Callback when user clicks Retry on an assistant message */
  onRetry?: (() => void) | undefined;
  /** Callback when user clicks Edit on a user message */
  onEdit?: (() => void) | undefined;
  /** Callback when user clicks Delete on a user message */
  onDelete?: (() => void) | undefined;
}

/**
 * Props for User Message sub-component
 */
export interface UserMessageFileMetadata {
  filename: string;
  sandbox_path?: string | undefined;
  mime_type: string;
  size_bytes: number;
}

export interface UserMessageProps {
  content: string;
  timestamp?: number | undefined;
  onReply?: (() => void) | undefined;
  onEdit?: (() => void) | undefined;
  onDelete?: (() => void) | undefined;
  forcedSkillName?: string | undefined;
  forcedSubAgentName?: string | undefined;
  fileMetadata?: UserMessageFileMetadata[] | undefined;
}

/**
 * Props for Assistant Message sub-component
 */
export interface AssistantMessageProps {
  content: string;
  timestamp?: number | undefined;
  metadata?: Record<string, unknown> | undefined;
  artifacts?: ArtifactReference[] | undefined;
  isStreaming?: boolean | undefined;
  isPinned?: boolean | undefined;
  onPin?: (() => void) | undefined;
  onReply?: (() => void) | undefined;
  onRetry?: (() => void) | undefined;
}

/**
 * Props for Text Delta sub-component
 */
export interface TextDeltaProps {
  content: string;
  timestamp?: number | undefined;
}

/**
 * Props for Thought sub-component
 */
export interface ThoughtProps {
  content: string;
  timestamp?: number | undefined;
}

/**
 * Props for Tool Execution sub-component
 */
export interface ToolExecutionProps {
  event: ActEvent;
  observeEvent?: ObserveEvent | undefined;
}

/**
 * Props for Work Plan sub-component
 */
export interface WorkPlanProps {
  event: WorkPlanEvent;
}

/**
 * Props for Text End sub-component
 */
export interface TextEndProps {
  event: TextEndEvent;
  isPinned?: boolean | undefined;
  onPin?: (() => void) | undefined;
  onReply?: (() => void) | undefined;
  onRetry?: (() => void) | undefined;
}

/**
 * Props for Artifact Created sub-component
 */
export interface ArtifactCreatedProps {
  event: ArtifactCreatedEvent & { error?: string | undefined };
}

/**
 * MessageBubble compound component interface
 */
export interface MessageBubbleCompound extends React.FC<MessageBubbleRootProps> {
  /** User message renderer */
  User: React.FC<UserMessageProps>;
  /** Assistant message renderer */
  Assistant: React.FC<AssistantMessageProps>;
  /** Text delta (streaming) renderer */
  TextDelta: React.FC<TextDeltaProps>;
  /** Thought/reasoning renderer */
  Thought: React.FC<ThoughtProps>;
  /** Tool execution renderer */
  ToolExecution: React.FC<ToolExecutionProps>;
  /** Work plan renderer */
  WorkPlan: React.FC<WorkPlanProps>;
  /** Text end renderer */
  TextEnd: React.FC<TextEndProps>;
  /** Artifact created renderer */
  ArtifactCreated: React.FC<ArtifactCreatedProps>;
  /** Root component alias */
  Root: React.FC<MessageBubbleRootProps>;
}
