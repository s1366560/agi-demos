/**
 * The only host surface a signed page may use.
 *
 * Pages talk to the workbench through the handshake on `window.memstack`.
 * They do not import host modules, and the host does not rewrite their imports.
 */

export const PAGE_HANDSHAKE_PROTOCOL = 'memstack.page.handshake/1';
export const PAGE_HANDSHAKE_VERSION = 1;

export interface PageHandshake {
  readonly type: 'hello';
  readonly protocol: typeof PAGE_HANDSHAKE_PROTOCOL;
  readonly versions: readonly number[];
  readonly capabilities: readonly string[];
  readonly mountId: string;
  readonly generation: string;
}

export interface PageRuntime {
  readonly handshake: PageHandshake | null;
  hasCapability(name: string): boolean;
  invoke(
    name: string,
    payload?: Record<string, unknown>,
    options?: { signal?: AbortSignal; onEvent?: (value: unknown) => void },
  ): Promise<unknown>;
  getContext(): Promise<unknown>;
}

interface PageWindow {
  memstack?: PageRuntime;
}

function runtime(): PageRuntime {
  const page = (globalThis as PageWindow).memstack;
  if (!page) throw new Error('page_runtime_unavailable');
  return page;
}

/** The handshake the host already sent, or null before it arrives. */
export function readHandshake(): PageHandshake | null {
  const hello = runtime().handshake;
  if (
    !hello ||
    hello.type !== 'hello' ||
    hello.protocol !== PAGE_HANDSHAKE_PROTOCOL ||
    !Array.isArray(hello.versions) ||
    !hello.versions.includes(PAGE_HANDSHAKE_VERSION) ||
    typeof hello.mountId !== 'string' ||
    !hello.mountId ||
    typeof hello.generation !== 'string' ||
    !hello.generation
  ) {
    return null;
  }
  return hello;
}

/** True when this host offered the capability for the negotiated protocol. */
export function hasCapability(name: string): boolean {
  const hello = readHandshake();
  return hello !== null && hello.capabilities.includes(name) && runtime().hasCapability(name);
}

/**
 * Call a host capability. A page degrades when the host did not offer it:
 * the call is not sent.
 */
export function callCapability<T>(name: string, call: () => Promise<T>): Promise<T> {
  if (!hasCapability(name)) return Promise.reject(new Error('page_capability_unavailable'));
  return call();
}

export function invoke(
  name: string,
  payload?: Record<string, unknown>,
  options?: { signal?: AbortSignal; onEvent?: (value: unknown) => void },
): Promise<unknown> {
  return callCapability('invoke', () => runtime().invoke(name, payload, options));
}

export function getContext(): Promise<unknown> {
  return callCapability('scope', () => runtime().getContext());
}

export type {
  RichPageCallOptions,
  RichPageContext,
  RichPageFileContent,
  RichPageNavigateOptions,
  RichPageRuntime,
} from '../pageRuntime';

export {
  formatDateOnly,
  formatDateTime,
  formatDateTimeFull,
  formatCallDuration,
  formatDistanceToNow,
  formatDistanceToNowCN,
  formatDuration,
  formatDurationVerbose,
  formatRelativeTime,
  formatTimeOnly,
} from './dates';
export { logger } from './logger';
export {
  getWebOperationAvailabilityV2,
  runWebOperationV2,
  subscribeWebOperationAvailabilityV2,
  WebOperationCleanupErrorV2,
} from './operation';
export type { PageOperationGeneration, WebOperationContextV2 } from './operation';
export { onTenantScopeRetired, retireTenantScope } from './scope';
export { colors, darkTheme, lightTheme } from './theme/antdTheme';
export type { ThemeConfig } from './theme/antdTheme';
export { coalesceToolCallDrafts, getPersistedToolStatus } from './toolCallTimeline';
export { normalizeExecutionSummary } from './executionSummary';
export type {
  ACPConfigValue,
  ACPConfigValueType,
  ACPRunnerPool,
  ACPRunnerTokenResponse,
  ACPTransport,
  TenantExternalACPAgent,
  UpsertACPRunnerPoolRequest,
} from './types/acp';
export { ACP_SECRET_UNCHANGED_SENTINEL } from './types/acp';
export type {
  ActivityReadReceipt,
  ActivityReadState,
  ActiveAgentRun,
  ActiveModelCapabilities,
  ChangeFile,
  ChangeHunk,
  ChangeLine,
  ChangeScope,
  ChangeSnapshot,
  ChangeSnapshotStatus,
  GetChangesOptions,
  ProjectMyWorkResponse,
  ProjectStats,
  ProjectWorkGroup,
  ProjectWorkItem,
  ProjectWorkStatus,
  PromptTemplateData,
  RecentSkill,
  RunInputAllowedAction,
  RunInputDelivery,
  RunSummary,
  SessionDetailViewModel,
  SessionStage,
  SystemInfoResponse,
  TaskSseEvent,
  TaskStreamHandlers,
  TemplateVariable,
  TrendingEntity,
  UpdateActivityReadStateRequest,
} from './viewModels';

export type * from './types/agent';
export type { LLMConfigOverrides, Memory, MemoryListResponse, MemoryUpdate } from './types/memory';
export {
  MAX_CONCURRENT_STREAMING_CONVERSATIONS,
  createDefaultConversationState,
  getHITLSummaryFromState,
} from './types/conversationState';
export type {
  ConversationState,
  CostTrackingState,
  HITLSummary,
} from './types/conversationState';
export type {
  ClarificationResponseData,
  DecisionResponseData,
  EnvVarRequestData,
  EnvVarResponseData,
  HITLResponseData,
  HITLType,
  PermissionResponseData,
} from './types/hitl.unified';
export type { UnknownError } from './types/common';
export {
  DEFAULT_GENERAL_AGENT_ID,
  callDefinitions,
  chatSocket,
  controlSubagent,
  readPlan,
  readSandboxBytes,
} from './ports';
export type { PageCallOptions } from './ports';
export { PageChatSocket } from './chat/pageChatSocket';
export type { PageChatSocketOptions } from './chat/pageChatSocket';
export type { ServerMessage, WebSocketStatus } from './chat/messages';
export { parseLifecycleStateData, parseSandboxStateData } from './chat/messageParsers';
export { routeSubagentLifecycleMessage, routeToHandler } from './chat/messageRouter';
export {
  deleteConversationState,
  loadConversationState,
  saveConversationState,
} from './conversationDB';
export { tabSync } from './tabSync';
export type { TabSyncMessage } from './tabSync';
export { appendSSEEventToTimeline } from './sseEventAdapter';
export { isCanvasPreviewable } from './preview';
export type { AgentTimelineItem } from './timeline/timelineTypes';
export {
  timelineToolResultFailed,
  timelineToolResultStatus,
} from './timeline/toolResultStatus';
export type { ToolResultStatus } from './timeline/toolResultStatus';
export { exactToolResults, sameTimelineExecution } from './timeline/timelineExecutionIdentity';
export { userMessageForDisplay } from './timeline/messageDisplayModel';
export {
  assistantDisplayDuplicateItems,
  foldAssistantExecutionDuplicatesForDisplay,
} from './timeline/assistantDuplicateDisplayModel';
export { foldHitlResponseTimelineItems } from './timeline/hitlResponseEventModel';
