import type { ToolResultStatus } from './toolResultStatus';
import type { AgentTimelineItem } from '../../types';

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

export type TimelineDayLabel =
  | { kind: 'today' }
  | { kind: 'yesterday' }
  | { kind: 'date'; date: string };

export type PayloadCode = {
  code: string;
  language: 'json' | 'text';
};
