/**
 * SubAgent API Service
 *
 * Provides API methods for SubAgent management including CRUD operations,
 * template-based creation, and statistics retrieval.
 */

import { controlSubagent } from '@memstack/agent-page-adapter';

import type {
  SubAgentResponse,
  SubAgentCreate,
  SubAgentUpdate,
  SubAgentsListResponse,
  SubAgentTemplatesResponse,
  SubAgentStatsResponse,
  SubAgentMatchResponse,
} from '@memstack/agent-page-adapter';

function call<T>(payload: Record<string, unknown>): Promise<T> {
  return controlSubagent(payload) as Promise<T>;
}

interface TenantScopedOptions {
  tenant_id?: string | null | undefined;
}

const tenantParams = (options: TenantScopedOptions = {}): { tenant_id?: string } =>
  options.tenant_id ? { tenant_id: options.tenant_id } : {};

const tenantConfig = (options: TenantScopedOptions = {}) => {
  const params = tenantParams(options);
  return params.tenant_id ? { params } : undefined;
};

const requestConfig = (params: Record<string, string | boolean | undefined>) => {
  const cleanParams = Object.fromEntries(
    Object.entries(params).filter(([, value]) => value !== undefined)
  );
  return Object.keys(cleanParams).length > 0 ? { params: cleanParams } : undefined;
};

export interface SubAgentListParams {
  enabled_only?: boolean | undefined;
  source?: 'filesystem' | 'database' | undefined;
  include_filesystem?: boolean | undefined;
  tenant_id?: string | null | undefined;
  search?: string | undefined;
  sort?: 'name' | 'invocations' | 'success_rate' | 'recent' | undefined;
  skip?: number | undefined;
  offset?: number | undefined;
  limit?: number | undefined;
}

export interface FilesystemSubAgent {
  name: string;
  display_name: string;
  description: string;
  model: string;
  tools: string[];
  file_path: string;
  source_type: string;
  enabled: boolean;
}

export interface FilesystemSubAgentListResponse {
  subagents: FilesystemSubAgent[];
  total: number;
  scanned_dirs: string[];
  errors: string[];
}

export const subagentAPI = {
  list: async (params: SubAgentListParams = {}): Promise<SubAgentsListResponse> => {
    const { skip, offset, tenant_id: _tenant, ...rest } = params;
    return call({ action: 'list', query: { ...rest, offset: offset ?? skip } });
  },

  /**
   * List filesystem-only SubAgents
   */
  listFilesystem: async (
    _options: TenantScopedOptions = {}
  ): Promise<FilesystemSubAgentListResponse> => {
    return call({ action: 'filesystem' });
  },

  /**
   * Import a filesystem SubAgent into the database for customization
   */
  importFilesystem: async (
    name: string,
    _projectId?: string,
    _options: TenantScopedOptions = {}
  ): Promise<SubAgentResponse> => {
    return call({ action: 'import', name });
  },

  /**
   * Create a new SubAgent
   */
  create: async (
    data: SubAgentCreate,
    options: TenantScopedOptions = {}
  ): Promise<SubAgentResponse> => {
    void options;
    return call({ action: 'create', body: data });
  },

  /**
   * Get a SubAgent by ID
   */
  get: async (subagentId: string, options: TenantScopedOptions = {}): Promise<SubAgentResponse> => {
    void options;
    return call({ action: 'get', subagent_id: subagentId });
  },

  /**
   * Update a SubAgent
   */
  update: async (
    subagentId: string,
    data: SubAgentUpdate,
    options: TenantScopedOptions = {}
  ): Promise<SubAgentResponse> => {
    void options;
    return call({ action: 'update', subagent_id: subagentId, body: data });
  },

  /**
   * Delete a SubAgent
   */
  delete: async (subagentId: string, options: TenantScopedOptions = {}): Promise<void> => {
    void options;
    await call({ action: 'delete', subagent_id: subagentId });
  },

  /**
   * Enable or disable a SubAgent
   */
  toggle: async (
    subagentId: string,
    enabled: boolean,
    options: TenantScopedOptions = {}
  ): Promise<SubAgentResponse> => {
    void options;
    return call({ action: 'enable', subagent_id: subagentId, enabled });
  },

  /**
   * Get SubAgent statistics
   */
  getStats: async (
    subagentId: string,
    options: TenantScopedOptions = {}
  ): Promise<SubAgentStatsResponse> => {
    void options;
    return call({ action: 'stats', subagent_id: subagentId });
  },

  /**
   * List available SubAgent templates
   */
  listTemplates: async (options: TenantScopedOptions = {}): Promise<SubAgentTemplatesResponse> => {
    void options;
    return call({ action: 'templates' });
  },

  /**
   * Create a SubAgent from a template
   */
  createFromTemplate: async (
    templateId: string,
    options: TenantScopedOptions = {}
  ): Promise<SubAgentResponse> => {
    void options;
    return call({ action: 'install', template_id: templateId });
  },

  /**
   * Match a query to find the best SubAgent
   */
  match: async (
    taskDescription: string,
    options: TenantScopedOptions = {}
  ): Promise<SubAgentMatchResponse> => {
    void options;
    return call({ action: 'match', body: { task_description: taskDescription } });
  },

  /**
   * Cancel a running background SubAgent execution.
   * Sets a Redis cancel signal that the BackgroundExecutor will pick up.
   */
  cancelExecution: async (
    executionId: string,
    conversationId: string,
    reason?: string
  ): Promise<{
    execution_id: string;
    cancelled: boolean;
    cancel_requested?: boolean;
    message: string;
  }> => {
    return call({
      action: 'cancel',
      execution_id: executionId,
      conversation_id: conversationId,
      reason,
    });
  },
};

export default subagentAPI;
