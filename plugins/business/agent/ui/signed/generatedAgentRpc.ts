// Generated from plugins/business/agent/contributions.json.
// Commands SHA-256: cd73daa90dcdc00a7770b2c7393d51b29b599dba13c6cd962413e2757f7a0d79
// Do not edit by hand; run: python3 scripts/generate_typed_page_rpc.py

import type {
  RichPageCallOptions,
  RichPageRuntime,
} from '../../../../../sdk/memstack-plugin-sdk/src/pageRuntime';

export const AGENT_RPC_COMMANDS = {
  validateSkill: "validate-skill",
  chatList: "chat-list",
  chatCreate: "chat-create",
  chatHistory: "chat-history",
  chatTurn: "chat-turn",
  chatFollow: "chat-follow",
  chatCancel: "chat-cancel",
  chatRename: "chat-rename",
  chatInteractions: "chat-interactions",
  chatRespond: "chat-respond",
  chatUpload: "chat-upload",
  chatAttachedTurn: "chat-attached-turn",
  activityList: "activity-list",
  activityMark: "activity-mark",
  reviewLatest: "review-latest",
  reviewDetails: "review-details",
  dashboardRead: "dashboard-read",
  dashboardTrace: "dashboard-trace",
  dashboardConfigure: "dashboard-configure",
  chatComposerRead: "chat-composer-read",
  chatComposerSave: "chat-composer-save",
  chatModels: "chat-models",
  chatProjectContext: "chat-project-context",
  chatSaveTemplate: "chat-save-template",
  chatCanvasFiles: "chat-canvas-files",
  chatWelcome: "chat-welcome",
  chatLifecycleControl: "chat-lifecycle-control",
  chatVoiceAuthorize: "chat-voice-authorize",
  tenantSessionList: "tenant-session-list",
  tenantSessionCreate: "tenant-session-create",
  tenantSessionOpen: "tenant-session-open",
  chatSocket: "chat-socket",
  subagentControl: "subagent-control",
  sandboxBytes: "sandbox-bytes",
  planRead: "plan-read",
  definitions: "definitions",
  eventReplay: "event-replay",
  executionStatus: "execution-status",
  reflectionPlaybooks: "reflection-playbooks",
  reflectionVerdicts: "reflection-verdicts",
} as const;

export type AgentRpcCommandId =
  (typeof AGENT_RPC_COMMANDS)[keyof typeof AGENT_RPC_COMMANDS];

export interface AgentRpcCommandInputMap {
  readonly "validate-skill": Record<string, unknown>;
  readonly "chat-list": Record<string, unknown>;
  readonly "chat-create": Record<string, unknown>;
  readonly "chat-history": Record<string, unknown>;
  readonly "chat-turn": Record<string, unknown>;
  readonly "chat-follow": Record<string, unknown>;
  readonly "chat-cancel": Record<string, unknown>;
  readonly "chat-rename": Record<string, unknown>;
  readonly "chat-interactions": Record<string, unknown>;
  readonly "chat-respond": Record<string, unknown>;
  readonly "chat-upload": Record<string, unknown>;
  readonly "chat-attached-turn": Record<string, unknown>;
  readonly "activity-list": Record<string, unknown>;
  readonly "activity-mark": Record<string, unknown>;
  readonly "review-latest": Record<string, unknown>;
  readonly "review-details": Record<string, unknown>;
  readonly "dashboard-read": Record<string, unknown>;
  readonly "dashboard-trace": Record<string, unknown>;
  readonly "dashboard-configure": Record<string, unknown>;
  readonly "chat-composer-read": Record<string, unknown>;
  readonly "chat-composer-save": Record<string, unknown>;
  readonly "chat-models": Record<string, unknown>;
  readonly "chat-project-context": Record<string, unknown>;
  readonly "chat-save-template": Record<string, unknown>;
  readonly "chat-canvas-files": Record<string, unknown>;
  readonly "chat-welcome": Record<string, unknown>;
  readonly "chat-lifecycle-control": Record<string, unknown>;
  readonly "chat-voice-authorize": Record<string, unknown>;
  readonly "tenant-session-list": Record<string, unknown>;
  readonly "tenant-session-create": Record<string, unknown>;
  readonly "tenant-session-open": Record<string, unknown>;
  readonly "chat-socket": Record<string, unknown>;
  readonly "subagent-control": Record<string, unknown>;
  readonly "sandbox-bytes": Record<string, unknown>;
  readonly "plan-read": Record<string, unknown>;
  readonly "definitions": Record<string, unknown>;
  readonly "event-replay": { readonly "conversation_id": string; readonly "from_time_us"?: number; readonly "from_counter"?: number; readonly "limit"?: number };
  readonly "execution-status": { readonly "conversation_id": string; readonly "include_recovery"?: boolean; readonly "from_time_us"?: number };
  readonly "reflection-playbooks": { readonly "project_id": string; readonly "limit"?: number };
  readonly "reflection-verdicts": { readonly "project_id": string; readonly "limit"?: number };
}

export function invokeAgentRpc<
  K extends AgentRpcCommandId,
  TResult = Record<string, unknown>,
>(
  command: K,
  payload: AgentRpcCommandInputMap[K],
  options?: RichPageCallOptions,
  sdk: Pick<RichPageRuntime, 'invoke'> = window.memstack
): Promise<TResult> {
  return sdk.invoke(
    command,
    payload as Record<string, unknown>,
    options
  ) as Promise<TResult>;
}

export function createTypedAgentRpc(
  sdk?: Pick<RichPageRuntime, 'invoke'>
) {
  const call = <K extends AgentRpcCommandId, TResult = Record<string, unknown>>(
    command: K,
    payload: AgentRpcCommandInputMap[K],
    options?: RichPageCallOptions
  ): Promise<TResult> => invokeAgentRpc<K, TResult>(command, payload, options, sdk ?? window.memstack);
  return {
    invoke: call,
    validateSkill: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["validate-skill"], options?: RichPageCallOptions): Promise<TResult> => call("validate-skill", payload, options),
    chatList: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-list"], options?: RichPageCallOptions): Promise<TResult> => call("chat-list", payload, options),
    chatCreate: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-create"], options?: RichPageCallOptions): Promise<TResult> => call("chat-create", payload, options),
    chatHistory: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-history"], options?: RichPageCallOptions): Promise<TResult> => call("chat-history", payload, options),
    chatTurn: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-turn"], options?: RichPageCallOptions): Promise<TResult> => call("chat-turn", payload, options),
    chatFollow: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-follow"], options?: RichPageCallOptions): Promise<TResult> => call("chat-follow", payload, options),
    chatCancel: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-cancel"], options?: RichPageCallOptions): Promise<TResult> => call("chat-cancel", payload, options),
    chatRename: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-rename"], options?: RichPageCallOptions): Promise<TResult> => call("chat-rename", payload, options),
    chatInteractions: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-interactions"], options?: RichPageCallOptions): Promise<TResult> => call("chat-interactions", payload, options),
    chatRespond: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-respond"], options?: RichPageCallOptions): Promise<TResult> => call("chat-respond", payload, options),
    chatUpload: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-upload"], options?: RichPageCallOptions): Promise<TResult> => call("chat-upload", payload, options),
    chatAttachedTurn: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-attached-turn"], options?: RichPageCallOptions): Promise<TResult> => call("chat-attached-turn", payload, options),
    activityList: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["activity-list"], options?: RichPageCallOptions): Promise<TResult> => call("activity-list", payload, options),
    activityMark: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["activity-mark"], options?: RichPageCallOptions): Promise<TResult> => call("activity-mark", payload, options),
    reviewLatest: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["review-latest"], options?: RichPageCallOptions): Promise<TResult> => call("review-latest", payload, options),
    reviewDetails: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["review-details"], options?: RichPageCallOptions): Promise<TResult> => call("review-details", payload, options),
    dashboardRead: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["dashboard-read"], options?: RichPageCallOptions): Promise<TResult> => call("dashboard-read", payload, options),
    dashboardTrace: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["dashboard-trace"], options?: RichPageCallOptions): Promise<TResult> => call("dashboard-trace", payload, options),
    dashboardConfigure: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["dashboard-configure"], options?: RichPageCallOptions): Promise<TResult> => call("dashboard-configure", payload, options),
    chatComposerRead: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-composer-read"], options?: RichPageCallOptions): Promise<TResult> => call("chat-composer-read", payload, options),
    chatComposerSave: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-composer-save"], options?: RichPageCallOptions): Promise<TResult> => call("chat-composer-save", payload, options),
    chatModels: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-models"], options?: RichPageCallOptions): Promise<TResult> => call("chat-models", payload, options),
    chatProjectContext: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-project-context"], options?: RichPageCallOptions): Promise<TResult> => call("chat-project-context", payload, options),
    chatSaveTemplate: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-save-template"], options?: RichPageCallOptions): Promise<TResult> => call("chat-save-template", payload, options),
    chatCanvasFiles: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-canvas-files"], options?: RichPageCallOptions): Promise<TResult> => call("chat-canvas-files", payload, options),
    chatWelcome: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-welcome"], options?: RichPageCallOptions): Promise<TResult> => call("chat-welcome", payload, options),
    chatLifecycleControl: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-lifecycle-control"], options?: RichPageCallOptions): Promise<TResult> => call("chat-lifecycle-control", payload, options),
    chatVoiceAuthorize: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-voice-authorize"], options?: RichPageCallOptions): Promise<TResult> => call("chat-voice-authorize", payload, options),
    tenantSessionList: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["tenant-session-list"], options?: RichPageCallOptions): Promise<TResult> => call("tenant-session-list", payload, options),
    tenantSessionCreate: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["tenant-session-create"], options?: RichPageCallOptions): Promise<TResult> => call("tenant-session-create", payload, options),
    tenantSessionOpen: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["tenant-session-open"], options?: RichPageCallOptions): Promise<TResult> => call("tenant-session-open", payload, options),
    chatSocket: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["chat-socket"], options?: RichPageCallOptions): Promise<TResult> => call("chat-socket", payload, options),
    subagentControl: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["subagent-control"], options?: RichPageCallOptions): Promise<TResult> => call("subagent-control", payload, options),
    sandboxBytes: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["sandbox-bytes"], options?: RichPageCallOptions): Promise<TResult> => call("sandbox-bytes", payload, options),
    planRead: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["plan-read"], options?: RichPageCallOptions): Promise<TResult> => call("plan-read", payload, options),
    definitions: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["definitions"], options?: RichPageCallOptions): Promise<TResult> => call("definitions", payload, options),
    eventReplay: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["event-replay"], options?: RichPageCallOptions): Promise<TResult> => call("event-replay", payload, options),
    executionStatus: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["execution-status"], options?: RichPageCallOptions): Promise<TResult> => call("execution-status", payload, options),
    reflectionPlaybooks: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["reflection-playbooks"], options?: RichPageCallOptions): Promise<TResult> => call("reflection-playbooks", payload, options),
    reflectionVerdicts: <TResult = Record<string, unknown>>(payload: AgentRpcCommandInputMap["reflection-verdicts"], options?: RichPageCallOptions): Promise<TResult> => call("reflection-verdicts", payload, options),
  } as const;
}

export type TypedAgentRpcClient = ReturnType<typeof createTypedAgentRpc>;
