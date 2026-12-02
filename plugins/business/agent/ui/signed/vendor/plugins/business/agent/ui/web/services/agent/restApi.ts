import { chatSocket } from '@memstack/agent-page-adapter';

import type {
  Conversation,
  CreateConversationRequest,
  CreateConversationResponse,
  PaginatedConversationsResponse,
  ConversationMessagesResponse,
  ExecutionHistoryResponse,
  ExecutionStatsResponse,
  ToolExecutionsResponse,
  ToolsListResponse,
  PendingHITLResponse,
  ListConversationsRequestOptions,
} from '@memstack/agent-page-adapter';

function call<T>(
  action: 'read' | 'mutate',
  op: string,
  payload: Record<string, unknown> = {},
  signal?: AbortSignal,
): Promise<T> {
  return chatSocket({ action, op, ...payload }, signal ? { signal } : undefined) as Promise<T>;
}

function missing(error: unknown): boolean {
  const message = error instanceof Error ? error.message : String(error);
  return message.includes('404') || message.includes('page_not_found');
}

export interface ExecutionRecoveryInfo {
  can_recover: boolean;
  stream_exists: boolean;
  recovery_source: string;
  missed_events_count: number;
}

export interface ExecutionStatusApiResponse {
  is_running: boolean;
  last_event_time_us: number;
  last_event_counter: number;
  current_message_id: string | null;
  conversation_id: string;
  recovery?: ExecutionRecoveryInfo | null;
}

export interface ConversationContextSnapshot {
  conversation_id: string;
  message_count: number;
  has_summary: boolean;
  summary_tokens: number;
  messages_in_summary: number;
  compression_level: string;
  from_cache: boolean;
  messages_covered_up_to?: number;
  summary_schema_version?: string;
}

export const restApi = {
  async createConversation(
    request: CreateConversationRequest
  ): Promise<CreateConversationResponse> {
    return call('mutate', 'create', { body: { ...request } });
  },

  async listConversations(
    projectId: string,
    status?: 'active' | 'archived' | 'deleted',
    limit = 10,
    offset = 0,
    signal?: AbortSignal,
    options?: ListConversationsRequestOptions
  ): Promise<PaginatedConversationsResponse> {
    const params: Record<string, string | number | boolean> = {
      project_id: projectId,
      limit,
      offset,
    };
    if (status) {
      params.status = status;
    }
    if (options?.workspaceId) {
      params.workspace_id = options.workspaceId;
    }
    if (options?.groupByWorkspace) {
      params.group_by_workspace = true;
    }
    if (options?.unboundOnly) {
      params.unbound_only = true;
    }
    if (options?.executionTarget) {
      params.execution_target = options.executionTarget;
    }
    const { project_id: _project, ...query } = params;
    return call('read', 'conversations', { query }, signal);
  },

  async getConversation(conversationId: string, projectId: string): Promise<Conversation | null> {
    void projectId;
    try {
      return await call('read', 'conversation', { conversation_id: conversationId });
    } catch (error) {
      if (missing(error)) return null;
      throw error;
    }
  },

  async getContextStatus(
    conversationId: string,
    projectId: string
  ): Promise<ConversationContextSnapshot> {
    void projectId;
    return call('read', 'context-status', { conversation_id: conversationId });
  },

  async deleteConversation(conversationId: string, projectId: string): Promise<void> {
    void projectId;
    await call('mutate', 'delete', { conversation_id: conversationId });
  },

  async updateConversationTitle(
    conversationId: string,
    projectId: string,
    title: string
  ): Promise<Conversation> {
    void projectId;
    return call('mutate', 'title', { conversation_id: conversationId, body: { title } });
  },

  async updateConversationConfig(
    conversationId: string,
    projectId: string,
    config: {
      approval_mode?: 'ask' | 'auto_edit' | 'full_access';
      selected_agent_id?: string | null;
      llm_model_override?: string | null;
      llm_overrides?: Record<string, unknown> | null;
    }
  ): Promise<Conversation> {
    void projectId;
    return call('mutate', 'config', { conversation_id: conversationId, body: config });
  },

  async updateConversationMode(
    conversationId: string,
    projectId: string,
    payload: {
      conversation_mode?: string | null;
      workspace_id?: string | null;
      linked_workspace_task_id?: string | null;
    }
  ): Promise<Conversation> {
    void projectId;
    return call('mutate', 'mode', { conversation_id: conversationId, body: payload });
  },

  async generateConversationTitle(
    conversationId: string,
    projectId: string
  ): Promise<Conversation> {
    void projectId;
    return call('mutate', 'generate-title', { conversation_id: conversationId, body: {} });
  },

  async generateConversationSummary(
    conversationId: string,
    projectId: string
  ): Promise<Conversation> {
    void projectId;
    return call('mutate', 'summary', { conversation_id: conversationId, body: {} });
  },

  async requestToolUndo(
    conversationId: string,
    executionId: string
  ): Promise<{ status: string; message_id: string; tool_name: string }> {
    return call('mutate', 'undo', {
      conversation_id: conversationId,
      execution_id: executionId,
      body: {},
    });
  },

  async getConversationMessages(
    conversationId: string,
    projectId: string,
    limit = 50,
    fromTimeUs?: number,
    fromCounter?: number,
    beforeTimeUs?: number,
    beforeCounter?: number
  ): Promise<ConversationMessagesResponse> {
    void projectId;
    const query: Record<string, string | number> = { limit };
    if (fromTimeUs !== undefined) query.from_time_us = fromTimeUs;
    if (fromCounter !== undefined) query.from_counter = fromCounter;
    if (beforeTimeUs !== undefined) query.before_time_us = beforeTimeUs;
    if (beforeCounter !== undefined) query.before_counter = beforeCounter;

    const response = await call<ConversationMessagesResponse>('read', 'messages', {
      conversation_id: conversationId,
      query,
    });

    return {
      ...response,
      has_more: response.has_more,
      first_time_us: response.first_time_us ?? null,
      first_counter: response.first_counter ?? null,
      last_time_us: response.last_time_us ?? null,
      last_counter: response.last_counter ?? null,
    };
  },

  async listTools(): Promise<ToolsListResponse> {
    return call('read', 'tools');
  },

  async getPendingHITLRequests(
    conversationId: string,
    requestType?: 'clarification' | 'decision' | 'env_var'
  ): Promise<PendingHITLResponse> {
    return call('read', 'hitl-pending', {
      conversation_id: conversationId,
      ...(requestType ? { query: { request_type: requestType } } : {}),
    });
  },

  async getExecutionHistory(
    conversationId: string,
    projectId: string,
    limit = 50,
    statusFilter?: string,
    toolFilter?: string
  ): Promise<ExecutionHistoryResponse> {
    void projectId;
    const query: Record<string, string | number> = { limit };
    if (statusFilter) query.status = statusFilter;
    if (toolFilter) query.tool = toolFilter;
    return call('read', 'execution', { conversation_id: conversationId, query });
  },

  async getExecutionStats(
    conversationId: string,
    projectId: string
  ): Promise<ExecutionStatsResponse> {
    void projectId;
    return call('read', 'execution-stats', { conversation_id: conversationId });
  },

  async getToolExecutions(
    conversationId: string,
    projectId: string,
    messageId?: string,
    limit = 50
  ): Promise<ToolExecutionsResponse> {
    void projectId;
    const query: Record<string, string | number> = { limit };
    if (messageId) query.message_id = messageId;
    return call('read', 'tool-executions', { conversation_id: conversationId, query });
  },

  async getConversationEvents(
    conversationId: string,
    limit = 100,
    beforeTimeUs?: number,
    beforeCounter?: number
  ): Promise<{
    events: Array<Record<string, unknown>>;
    has_more: boolean;
  }> {
    const query: Record<string, string | number> = { limit };
    if (beforeTimeUs !== undefined) query.before_time_us = beforeTimeUs;
    if (beforeCounter !== undefined) query.before_counter = beforeCounter;
    return call('read', 'events', { conversation_id: conversationId, query });
  },

  async getExecutionStatus(
    conversationId: string,
    checkRecovery = false,
    sinceTimeUs?: number,
    sinceCounter?: number
  ): Promise<ExecutionStatusApiResponse> {
    const query: Record<string, string | number | boolean> = {
      include_recovery: checkRecovery,
    };
    if (sinceTimeUs !== undefined) query.from_time_us = sinceTimeUs;
    if (sinceCounter !== undefined) query.from_counter = sinceCounter;
    return call('read', 'execution-status', { conversation_id: conversationId, query });
  },

  async respondToEnvVarHttp(requestId: string, values: Record<string, string>): Promise<void> {
    await call('mutate', 'hitl-respond', {
      body: { request_id: requestId, hitl_type: 'env_var', response_data: { values } },
    });
  },

  async respondToClarificationHttp(requestId: string, answer: string): Promise<void> {
    await call('mutate', 'hitl-respond', {
      body: { request_id: requestId, hitl_type: 'clarification', response_data: { answer } },
    });
  },

  async respondToDecisionHttp(requestId: string, decision: string | string[]): Promise<void> {
    await call('mutate', 'hitl-respond', {
      body: { request_id: requestId, hitl_type: 'decision', response_data: { decision } },
    });
  },

  async respondToPermissionHttp(
    requestId: string,
    granted: boolean,
    approvalMode?: 'auto_edit' | 'full_access'
  ): Promise<void> {
    await call('mutate', 'hitl-respond', {
      body: {
        request_id: requestId,
        hitl_type: 'permission',
        response_data: { granted, action: granted ? 'allow' : 'deny', scope: 'once' },
        ...(granted && approvalMode ? { approval_mode: approvalMode } : {}),
      },
    });
  },

  async respondToA2UIActionHttp(
    requestId: string,
    actionName: string,
    sourceComponentId: string,
    context: Record<string, unknown>
  ): Promise<void> {
    await call('mutate', 'hitl-respond', {
      body: {
        request_id: requestId,
        hitl_type: 'a2ui_action',
        response_data: {
          action_name: actionName,
          source_component_id: sourceComponentId,
          context,
        },
      },
    });
  },
};
