import { hostApiClient } from '@/services/hostApiClient';
import { PLUGIN_IDS, pluginFetch, pluginRouteUrl } from '@/services/httpBase';

import type { AddMcpServerRequest } from '@/generated/AddMcpServerRequest';
import type { AddWorkspaceFolderRequest } from '@/generated/AddWorkspaceFolderRequest';
import type { ApprovePlanRequest } from '@/generated/ApprovePlanRequest';
import type { AttachmentMetaDto } from '@/generated/AttachmentMetaDto';
import type { AuditEntryDto } from '@/generated/AuditEntryDto';
import type { CapabilitiesStatusDto } from '@/generated/CapabilitiesStatusDto';
import type { ConnectExecdRequest } from '@/generated/ConnectExecdRequest';
import type { CreateDirectoryRequest } from '@/generated/CreateDirectoryRequest';
import type { CreateMemoryRequest } from '@/generated/CreateMemoryRequest';
import type { CreateSessionRequest } from '@/generated/CreateSessionRequest';
import type { CreateSessionResponse } from '@/generated/CreateSessionResponse';
import type { CreateTerminalRequest } from '@/generated/CreateTerminalRequest';
import type { CreateWorktreeRequest } from '@/generated/CreateWorktreeRequest';
import type { DeliverableDto } from '@/generated/DeliverableDto';
import type { DirectoryListResponse } from '@/generated/DirectoryListResponse';
import type { DistillSessionResponse } from '@/generated/DistillSessionResponse';
import type { ExecutionModeDto } from '@/generated/ExecutionModeDto';
import type { FileContentResponse } from '@/generated/FileContentResponse';
import type { ForkSessionRequest } from '@/generated/ForkSessionRequest';
import type { GraphSliceDto } from '@/generated/GraphSliceDto';
import type { McpServerSummaryDto } from '@/generated/McpServerSummaryDto';
import type { MemoryItemDto } from '@/generated/MemoryItemDto';
import type { PendingApprovalDto } from '@/generated/PendingApprovalDto';
import type { PermissionPresetDto } from '@/generated/PermissionPresetDto';
import type { PlanDocumentDto } from '@/generated/PlanDocumentDto';
import type { PresetSummaryDto } from '@/generated/PresetSummaryDto';
import type { ProjectRuleDto } from '@/generated/ProjectRuleDto';
import type { RegisterWorkflowRequest } from '@/generated/RegisterWorkflowRequest';
import type { RenameSessionRequest } from '@/generated/RenameSessionRequest';
import type { ResolveApprovalRequest } from '@/generated/ResolveApprovalRequest';
import type { RevertFileRequest } from '@/generated/RevertFileRequest';
import type { RunWorkflowRequest } from '@/generated/RunWorkflowRequest';
import type { ScheduleDto } from '@/generated/ScheduleDto';
import type { SendMessageRequest } from '@/generated/SendMessageRequest';
import type { SendMessageResponse } from '@/generated/SendMessageResponse';
import type { SessionEventDto } from '@/generated/SessionEventDto';
import type { SessionLineageDto } from '@/generated/SessionLineageDto';
import type { SessionSearchHitDto } from '@/generated/SessionSearchHitDto';
import type { SessionSnapshotDto } from '@/generated/SessionSnapshotDto';
import type { SessionSummaryDto } from '@/generated/SessionSummaryDto';
import type { SettingsNamespaceDto } from '@/generated/SettingsNamespaceDto';
import type { SkillSummaryDto } from '@/generated/SkillSummaryDto';
import type { SteerRequest } from '@/generated/SteerRequest';
import type { SwitchWorkspaceRequest } from '@/generated/SwitchWorkspaceRequest';
import type { SwitchWorkspaceResponse } from '@/generated/SwitchWorkspaceResponse';
import type { ConfigureLlmProviderRequest } from '@/generated/ConfigureLlmProviderRequest';
import type { ConfigureLlmProviderResponse } from '@/generated/ConfigureLlmProviderResponse';
import type { LlmRouterStatusDto } from '@/generated/LlmRouterStatusDto';
import type { ModelsDevCanonicalModelDto } from '@/generated/ModelsDevCanonicalModelDto';
import type { ModelsDevCatalogResponseDto } from '@/generated/ModelsDevCatalogResponseDto';
import type { ModelsDevCatalogStatusDto } from '@/generated/ModelsDevCatalogStatusDto';
import type { ModelsDevProviderDetailDto } from '@/generated/ModelsDevProviderDetailDto';
import type { TelemetrySummaryDto } from '@/generated/TelemetrySummaryDto';
import type { TerminalSessionDto } from '@/generated/TerminalSessionDto';
import type { TestLlmRequest } from '@/generated/TestLlmRequest';
import type { TestLlmResponse } from '@/generated/TestLlmResponse';
import type { TodoItemDto } from '@/generated/TodoItemDto';
import type { ToggleSkillRequest } from '@/generated/ToggleSkillRequest';
import type { UpdateSessionMetaRequest } from '@/generated/UpdateSessionMetaRequest';
import type { UpdateWorkspaceFoldersRequest } from '@/generated/UpdateWorkspaceFoldersRequest';
import type { UploadAttachmentRequest } from '@/generated/UploadAttachmentRequest';
import type { WorkflowRunDto } from '@/generated/WorkflowRunDto';
import type { WorkflowSummaryDto } from '@/generated/WorkflowSummaryDto';
import type { WorkspaceChangeDto } from '@/generated/WorkspaceChangeDto';
import type { WorkspaceFileEntryDto } from '@/generated/WorkspaceFileEntryDto';
import type { WorkspaceInfoDto } from '@/generated/WorkspaceInfoDto';
import type { WorkspaceReloadResponse } from '@/generated/WorkspaceReloadResponse';
import type { WorktreeDto } from '@/generated/WorktreeDto';

interface RawSessionHeader {
  session_id: string;
  title?: string | null;
  parent_session_id?: string | null;
  agent_preset?: string | null;
  workspace_root?: string | null;
  pinned?: boolean;
  archived?: boolean;
  created_at_ms?: number;
  updated_at_ms?: number;
}

/**
 * Typed HTTP clients targeting strictly isolated `/api/v1/p/{plugin_id}/*`
 * routes owned by zero-privilege business plugins.
 */
export const pluginApiClients = {
  pluginFetch,

  listPresets: (): Promise<PresetSummaryDto[]> =>
    pluginFetch<PresetSummaryDto[]>(PLUGIN_IDS.AGENT_RUNTIME, '/presets'),

  getPermissionPreset: (): Promise<PermissionPresetDto> =>
    pluginFetch<PermissionPresetDto>(PLUGIN_IDS.AGENT_RUNTIME, '/permissions'),

  setPermissionPreset: (req: PermissionPresetDto): Promise<PermissionPresetDto> =>
    pluginFetch<PermissionPresetDto>(PLUGIN_IDS.AGENT_RUNTIME, '/permissions', {
      method: 'PUT',
      body: JSON.stringify(req),
    }),

  listSessions: async (): Promise<string[]> => {
    const rows = await pluginFetch<RawSessionHeader[]>(PLUGIN_IDS.AGENT_RUNTIME, '/sessions');
    return rows.map((r) => r.session_id);
  },

  listSessionSummaries: async (): Promise<SessionSummaryDto[]> => {
    const rows = await pluginFetch<RawSessionHeader[]>(PLUGIN_IDS.AGENT_RUNTIME, '/sessions');
    return rows.map((r) => ({
      session_id: r.session_id,
      title: r.title ?? null,
      parent_session_id: r.parent_session_id ?? null,
      agent_preset: r.agent_preset ?? null,
      workspace_root: r.workspace_root ?? null,
      pinned: Boolean(r.pinned),
      archived: Boolean(r.archived),
      created_at_ms: r.created_at_ms ?? 0,
      updated_at_ms: r.updated_at_ms ?? 0,
    }));
  },

  searchSessions: (q: string, limit = 20): Promise<SessionSearchHitDto[]> => {
    const params = new URLSearchParams({ q, limit: String(limit) });
    return pluginFetch<SessionSearchHitDto[]>(
      PLUGIN_IDS.AGENT_RUNTIME,
      `/sessions/search?${params.toString()}`,
    );
  },

  createSession: (
    req: Partial<CreateSessionRequest> = {},
  ): Promise<CreateSessionResponse> =>
    pluginFetch<CreateSessionResponse>(PLUGIN_IDS.AGENT_RUNTIME, '/sessions', {
      method: 'POST',
      body: JSON.stringify({
        title: req.title ?? null,
        preset_id: req.preset_id ?? null,
        workspace_root: req.workspace_root ?? null,
      } satisfies CreateSessionRequest),
    }),

  getSnapshot: (sessionId: string): Promise<SessionSnapshotDto> =>
    pluginFetch<SessionSnapshotDto>(
      PLUGIN_IDS.AGENT_RUNTIME,
      `/sessions/${encodeURIComponent(sessionId)}`,
    ),

  renameSession: (
    sessionId: string,
    req: RenameSessionRequest,
  ): Promise<{ session_id: string; title: string; updated: boolean }> =>
    pluginFetch<{ updated: boolean }>(
      PLUGIN_IDS.AGENT_RUNTIME,
      `/sessions/${encodeURIComponent(sessionId)}/title`,
      { method: 'PUT', body: JSON.stringify(req) },
    ).then((res) => ({ session_id: sessionId, title: req.title, updated: res.updated })),

  updateSessionMeta: (
    sessionId: string,
    req: Partial<UpdateSessionMetaRequest>,
  ): Promise<{ session_id: string; updated: boolean }> =>
    pluginFetch<{ session_id: string; updated: boolean }>(
      PLUGIN_IDS.AGENT_RUNTIME,
      `/sessions/${encodeURIComponent(sessionId)}/meta`,
      {
        method: 'PUT',
        body: JSON.stringify({
          title: req.title ?? null,
          workspace_root: req.workspace_root ?? null,
          pinned: req.pinned ?? null,
          archived: req.archived ?? null,
        } satisfies UpdateSessionMetaRequest),
      },
    ),

  deleteSession: (sessionId: string): Promise<{ session_id: string; deleted: boolean }> =>
    pluginFetch<{ id: string; deleted: boolean }>(
      PLUGIN_IDS.AGENT_RUNTIME,
      `/sessions/${encodeURIComponent(sessionId)}`,
      { method: 'DELETE' },
    ).then((res) => ({ session_id: res.id, deleted: res.deleted })),

  getEvents: (sessionId: string): Promise<SessionEventDto[]> =>
    pluginFetch<SessionEventDto[]>(
      PLUGIN_IDS.AGENT_RUNTIME,
      `/sessions/${encodeURIComponent(sessionId)}/events`,
    ),

  getSessionLineage: (sessionId: string): Promise<SessionLineageDto> =>
    pluginFetch<SessionLineageDto>(
      PLUGIN_IDS.AGENT_RUNTIME,
      `/sessions/${encodeURIComponent(sessionId)}/lineage`,
    ),

  exportSessionUrl: (sessionId: string, format: 'md' | 'jsonl'): string =>
    pluginRouteUrl(
      PLUGIN_IDS.AGENT_RUNTIME,
      `/sessions/${encodeURIComponent(sessionId)}/export?format=${format}`,
    ),

  sendMessage: (sessionId: string, req: SendMessageRequest): Promise<SendMessageResponse> =>
    pluginFetch<SendMessageResponse>(
      PLUGIN_IDS.AGENT_RUNTIME,
      `/sessions/${encodeURIComponent(sessionId)}/messages`,
      { method: 'POST', body: JSON.stringify(req) },
    ),

  steerSession: (sessionId: string, req: SteerRequest): Promise<{ ok: boolean }> =>
    pluginFetch<{ ok: boolean }>(
      PLUGIN_IDS.AGENT_RUNTIME,
      `/sessions/${encodeURIComponent(sessionId)}/steer`,
      { method: 'POST', body: JSON.stringify(req) },
    ),

  cancelSession: (sessionId: string): Promise<{ cancelled: boolean }> =>
    pluginFetch<{ cancelled: boolean }>(
      PLUGIN_IDS.AGENT_RUNTIME,
      `/sessions/${encodeURIComponent(sessionId)}/cancel`,
      { method: 'POST' },
    ),

  forkSession: (
    sessionId: string,
    req: ForkSessionRequest = { child_session_id: null },
  ): Promise<CreateSessionResponse> =>
    pluginFetch<CreateSessionResponse>(
      PLUGIN_IDS.AGENT_RUNTIME,
      `/sessions/${encodeURIComponent(sessionId)}/fork`,
      { method: 'POST', body: JSON.stringify(req) },
    ),

  listApprovals: (sessionId: string): Promise<PendingApprovalDto[]> =>
    pluginFetch<PendingApprovalDto[]>(
      PLUGIN_IDS.AGENT_RUNTIME,
      `/sessions/${encodeURIComponent(sessionId)}/approvals`,
    ),

  resolveApproval: (
    sessionId: string,
    callId: string,
    req: ResolveApprovalRequest,
  ): Promise<SendMessageResponse> =>
    pluginFetch<SendMessageResponse>(
      PLUGIN_IDS.AGENT_RUNTIME,
      `/sessions/${encodeURIComponent(sessionId)}/approvals/${encodeURIComponent(callId)}`,
      { method: 'POST', body: JSON.stringify(req) },
    ),

  listSessionAttachments: (sessionId: string): Promise<AttachmentMetaDto[]> =>
    pluginFetch<AttachmentMetaDto[]>(
      PLUGIN_IDS.AGENT_RUNTIME,
      `/sessions/${encodeURIComponent(sessionId)}/attachments`,
    ),

  uploadAttachment: (req: UploadAttachmentRequest): Promise<AttachmentMetaDto> =>
    pluginFetch<AttachmentMetaDto>(
      PLUGIN_IDS.AGENT_RUNTIME,
      `/sessions/${encodeURIComponent(req.session_id)}/attachments`,
      { method: 'POST', body: JSON.stringify(req) },
    ),

  attachmentUrl: (attachmentId: string): string =>
    pluginRouteUrl(PLUGIN_IDS.AGENT_RUNTIME, `/attachments/${encodeURIComponent(attachmentId)}`),

  getSessionMode: (sessionId: string): Promise<ExecutionModeDto> =>
    pluginFetch<ExecutionModeDto>(
      PLUGIN_IDS.PLAN_TODO,
      `/sessions/${encodeURIComponent(sessionId)}/mode`,
    ),

  setSessionMode: (sessionId: string, req: ExecutionModeDto): Promise<ExecutionModeDto> =>
    pluginFetch<ExecutionModeDto>(
      PLUGIN_IDS.PLAN_TODO,
      `/sessions/${encodeURIComponent(sessionId)}/mode`,
      { method: 'PUT', body: JSON.stringify(req) },
    ),

  getSessionPlan: (sessionId: string): Promise<PlanDocumentDto | null> =>
    pluginFetch<PlanDocumentDto | null>(
      PLUGIN_IDS.PLAN_TODO,
      `/sessions/${encodeURIComponent(sessionId)}/plan`,
    ),

  approveSessionPlan: (
    sessionId: string,
    req: ApprovePlanRequest,
  ): Promise<{ plan: PlanDocumentDto; turn: SendMessageResponse }> =>
    pluginFetch<{ plan: PlanDocumentDto; turn: SendMessageResponse }>(
      PLUGIN_IDS.PLAN_TODO,
      `/sessions/${encodeURIComponent(sessionId)}/plan/approve`,
      { method: 'POST', body: JSON.stringify(req) },
    ),

  listSessionTodos: (sessionId: string): Promise<TodoItemDto[]> =>
    pluginFetch<TodoItemDto[]>(
      PLUGIN_IDS.PLAN_TODO,
      `/sessions/${encodeURIComponent(sessionId)}/todos`,
    ),

  listSessionDeliverables: (sessionId: string): Promise<DeliverableDto[]> =>
    pluginFetch<DeliverableDto[]>(
      PLUGIN_IDS.DELIVERABLES,
      `/sessions/${encodeURIComponent(sessionId)}/deliverables`,
    ),

  listWorkspaceChanges: (): Promise<WorkspaceChangeDto[]> =>
    pluginFetch<WorkspaceChangeDto[]>(PLUGIN_IDS.DELIVERABLES, '/changes'),

  revertWorkspaceFile: (req: RevertFileRequest): Promise<{ path: string; reverted: boolean }> =>
    pluginFetch<{ path: string; reverted: boolean }>(PLUGIN_IDS.DELIVERABLES, '/revert', {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  listSkills: (): Promise<SkillSummaryDto[]> =>
    pluginFetch<SkillSummaryDto[]>(PLUGIN_IDS.SKILLS_RULES, '/skills'),

  toggleSkill: (name: string, req: ToggleSkillRequest): Promise<SkillSummaryDto> =>
    pluginFetch<SkillSummaryDto>(
      PLUGIN_IDS.SKILLS_RULES,
      `/skills/${encodeURIComponent(name)}`,
      { method: 'PUT', body: JSON.stringify(req) },
    ),

  listProjectRules: (): Promise<ProjectRuleDto[]> =>
    pluginFetch<ProjectRuleDto[]>(PLUGIN_IDS.SKILLS_RULES, '/rules'),

  reloadWorkspaceExtensions: async (): Promise<WorkspaceReloadResponse> => {
    await pluginFetch<{ root: string; notified: number }>(
      PLUGIN_IDS.DEV_WORKSPACE,
      '/workspace/reload',
      { method: 'POST' },
    );
    const [skills, rules, workflows] = await Promise.all([
      pluginApiClients.listSkills().catch(() => []),
      pluginApiClients.listProjectRules().catch(() => []),
      pluginApiClients.listWorkflows().catch(() => []),
    ]);
    return {
      skills_count: skills.length,
      rules_count: rules.length,
      workflows_count: workflows.length,
    };
  },

  listWorkflows: (): Promise<WorkflowSummaryDto[]> =>
    pluginFetch<WorkflowSummaryDto[]>(PLUGIN_IDS.WORKFLOWS, '/workflows'),

  registerWorkflow: (req: RegisterWorkflowRequest): Promise<WorkflowSummaryDto> =>
    pluginFetch<WorkflowSummaryDto>(PLUGIN_IDS.WORKFLOWS, '/workflows', {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  runWorkflow: (id: string, req: RunWorkflowRequest): Promise<WorkflowRunDto> =>
    pluginFetch<WorkflowRunDto>(
      PLUGIN_IDS.WORKFLOWS,
      `/workflows/${encodeURIComponent(id)}/run`,
      { method: 'POST', body: JSON.stringify(req) },
    ),

  listWorkflowRuns: (): Promise<WorkflowRunDto[]> => Promise.resolve([]),

  getWorkspaceInfo: (): Promise<WorkspaceInfoDto> =>
    pluginFetch<WorkspaceInfoDto>(PLUGIN_IDS.DEV_WORKSPACE, '/workspace'),

  switchWorkspace: async (req: SwitchWorkspaceRequest): Promise<SwitchWorkspaceResponse> => {
    const res = await pluginFetch<WorkspaceInfoDto>(
      PLUGIN_IDS.DEV_WORKSPACE,
      '/workspace/switch',
      { method: 'POST', body: JSON.stringify(req) },
    );
    return {
      current_root: res.current_root,
      folders: res.folders ?? [],
      recent_workspaces: res.recent_workspaces ?? [],
      workspaces: res.workspaces ?? [],
      skills_count: 0,
      workflows_count: 0,
      rules_count: 0,
      lsp_active: false,
      lsp_language: null,
    };
  },

  addWorkspaceFolder: (req: AddWorkspaceFolderRequest): Promise<WorkspaceInfoDto> =>
    pluginFetch<WorkspaceInfoDto>(PLUGIN_IDS.DEV_WORKSPACE, '/workspace/folders', {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  removeWorkspaceFolder: (path: string, workspaceRoot?: string): Promise<WorkspaceInfoDto> => {
    const params = new URLSearchParams({ path });
    if (workspaceRoot) params.set('workspace_root', workspaceRoot);
    return pluginFetch<WorkspaceInfoDto>(
      PLUGIN_IDS.DEV_WORKSPACE,
      `/workspace/folders?${params.toString()}`,
      { method: 'DELETE' },
    );
  },

  updateWorkspaceFolders: (req: UpdateWorkspaceFoldersRequest): Promise<WorkspaceInfoDto> =>
    pluginFetch<WorkspaceInfoDto>(PLUGIN_IDS.DEV_WORKSPACE, '/workspace/folders', {
      method: 'PUT',
      body: JSON.stringify(req),
    }),

  removeRecentWorkspace: (path: string): Promise<WorkspaceInfoDto> => {
    const params = new URLSearchParams({ path });
    return pluginFetch<WorkspaceInfoDto>(
      PLUGIN_IDS.DEV_WORKSPACE,
      `/workspace/recent?${params.toString()}`,
      { method: 'DELETE' },
    );
  },

  searchWorkspaceFiles: (q: string, limit = 20): Promise<WorkspaceFileEntryDto[]> => {
    const params = new URLSearchParams({ q, limit: String(limit) });
    return pluginFetch<WorkspaceFileEntryDto[]>(
      PLUGIN_IDS.DEV_WORKSPACE,
      `/files?${params.toString()}`,
    );
  },

  readWorkspaceFileContent: (
    path: string,
    maxBytes?: number,
    folderRoot?: string,
  ): Promise<FileContentResponse> => {
    const params = new URLSearchParams({ path });
    if (maxBytes !== undefined) params.set('max_bytes', String(maxBytes));
    if (folderRoot) params.set('folder_root', folderRoot);
    return pluginFetch<FileContentResponse>(
      PLUGIN_IDS.DEV_WORKSPACE,
      `/files/content?${params.toString()}`,
    );
  },

  listDirectory: (path?: string, showHidden = false): Promise<DirectoryListResponse> => {
    const params = new URLSearchParams();
    if (path) params.set('path', path);
    if (showHidden) params.set('show_hidden', 'true');
    const qs = params.toString();
    return pluginFetch<DirectoryListResponse>(
      PLUGIN_IDS.DEV_WORKSPACE,
      `/fs/list${qs ? `?${qs}` : ''}`,
    );
  },

  createDirectory: (req: CreateDirectoryRequest): Promise<{ path: string; created: boolean }> =>
    pluginFetch<{ path: string; created: boolean }>(PLUGIN_IDS.DEV_WORKSPACE, '/fs/mkdir', {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  listWorktrees: (): Promise<WorktreeDto[]> =>
    pluginFetch<WorktreeDto[]>(PLUGIN_IDS.DEV_WORKSPACE, '/worktrees'),

  createWorktree: (req: CreateWorktreeRequest): Promise<WorktreeDto> =>
    pluginFetch<WorktreeDto>(PLUGIN_IDS.DEV_WORKSPACE, '/worktrees', {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  listTerminals: (): Promise<TerminalSessionDto[]> =>
    pluginFetch<TerminalSessionDto[]>(PLUGIN_IDS.DEV_WORKSPACE, '/terminals'),

  createTerminal: (
    req: CreateTerminalRequest = { cwd: null, cols: 100, rows: 28 },
  ): Promise<TerminalSessionDto> =>
    pluginFetch<TerminalSessionDto>(PLUGIN_IDS.DEV_WORKSPACE, '/terminals', {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  closeTerminal: (terminalId: string): Promise<{ terminal_id: string; closed: boolean }> =>
    pluginFetch<{ terminal_id: string; closed: boolean }>(
      PLUGIN_IDS.DEV_WORKSPACE,
      `/terminals/${encodeURIComponent(terminalId)}`,
      { method: 'DELETE' },
    ),

  listMemories: (projectId = 'default', q?: string): Promise<MemoryItemDto[]> => {
    const params = new URLSearchParams({ project_id: projectId });
    if (q && q.trim()) params.set('q', q.trim());
    return pluginFetch<MemoryItemDto[]>(PLUGIN_IDS.MEMORY_GRAPH, `/memories?${params.toString()}`);
  },

  createMemory: (req: CreateMemoryRequest): Promise<MemoryItemDto> =>
    pluginFetch<MemoryItemDto>(PLUGIN_IDS.MEMORY_GRAPH, '/memories', {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  deleteMemory: (id: string): Promise<{ deleted: boolean }> =>
    pluginFetch<{ deleted: boolean }>(
      PLUGIN_IDS.MEMORY_GRAPH,
      `/memories/${encodeURIComponent(id)}`,
      { method: 'DELETE' },
    ),

  getGraphSlice: (projectId = 'default'): Promise<GraphSliceDto> =>
    pluginFetch<GraphSliceDto>(
      PLUGIN_IDS.MEMORY_GRAPH,
      `/graph?project_id=${encodeURIComponent(projectId)}`,
    ),

  distillSession: (sessionId: string): Promise<DistillSessionResponse> =>
    pluginFetch<DistillSessionResponse>(
      PLUGIN_IDS.MEMORY_GRAPH,
      `/distill/${encodeURIComponent(sessionId)}`,
      { method: 'POST' },
    ),

  listSchedules: (scopeId = 'default'): Promise<ScheduleDto[]> =>
    pluginFetch<ScheduleDto[]>(
      PLUGIN_IDS.ORCHESTRATION,
      `/schedules?scope=${encodeURIComponent(scopeId)}`,
    ),

  createSchedule: (payload: Record<string, unknown>, scopeId = 'default'): Promise<ScheduleDto> =>
    pluginFetch<ScheduleDto>(PLUGIN_IDS.ORCHESTRATION, '/schedules', {
      method: 'POST',
      body: JSON.stringify({ scope_id: scopeId, ...payload }),
    }),

  cancelSchedule: (id: string, _scopeId = 'default'): Promise<{ cancelled: boolean }> =>
    pluginFetch<{ cancelled: boolean }>(
      PLUGIN_IDS.ORCHESTRATION,
      `/schedules/${encodeURIComponent(id)}`,
      { method: 'DELETE' },
    ),

  listMcpServers: (): Promise<McpServerSummaryDto[]> =>
    pluginFetch<McpServerSummaryDto[]>(PLUGIN_IDS.MCP, '/servers'),

  addMcpServer: (req: AddMcpServerRequest): Promise<McpServerSummaryDto> =>
    pluginFetch<McpServerSummaryDto>(PLUGIN_IDS.MCP, '/servers', {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  deleteMcpServer: (name: string): Promise<{ removed: boolean; name: string }> =>
    pluginFetch<{ removed: boolean; name: string }>(
      PLUGIN_IDS.MCP,
      `/servers/${encodeURIComponent(name)}`,
      { method: 'DELETE' },
    ),

  reloadMcpServer: (name: string): Promise<{ reloaded: boolean; name: string; tool_count: number }> =>
    pluginFetch<{ name: string; tool_count: number }>(
      PLUGIN_IDS.MCP,
      `/servers/${encodeURIComponent(name)}/reload`,
      { method: 'POST' },
    ).then((r) => ({ reloaded: true, name: r.name, tool_count: r.tool_count })),

  connectExecdWorkspace: (req: ConnectExecdRequest): Promise<McpServerSummaryDto> =>
    pluginFetch<McpServerSummaryDto>(PLUGIN_IDS.MCP, '/execd/mount', {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  getLlmStatus: (): Promise<LlmRouterStatusDto> =>
    pluginFetch<LlmRouterStatusDto>(PLUGIN_IDS.LLM_ROUTER, '/status'),

  getLlmCatalog: (opts?: {
    q?: string;
    configuredOnly?: boolean;
    supportedOnly?: boolean;
  }): Promise<ModelsDevCatalogResponseDto> => {
    const params = new URLSearchParams();
    if (opts?.q?.trim()) params.set('q', opts.q.trim());
    if (opts?.configuredOnly) params.set('configured_only', 'true');
    if (opts?.supportedOnly) params.set('supported_only', 'true');
    const qs = params.toString();
    return pluginFetch<ModelsDevCatalogResponseDto>(
      PLUGIN_IDS.LLM_ROUTER,
      `/catalog${qs ? `?${qs}` : ''}`,
    );
  },

  getLlmCatalogProvider: (
    providerId: string,
    opts?: {
      q?: string;
      toolCall?: boolean;
      vision?: boolean;
      reasoning?: boolean;
      includeDeprecated?: boolean;
    },
  ): Promise<ModelsDevProviderDetailDto> => {
    const params = new URLSearchParams();
    if (opts?.q?.trim()) params.set('q', opts.q.trim());
    if (opts?.toolCall) params.set('tool_call', 'true');
    if (opts?.vision) params.set('vision', 'true');
    if (opts?.reasoning) params.set('reasoning', 'true');
    if (opts?.includeDeprecated) params.set('include_deprecated', 'true');
    const qs = params.toString();
    return pluginFetch<ModelsDevProviderDetailDto>(
      PLUGIN_IDS.LLM_ROUTER,
      `/catalog/providers/${encodeURIComponent(providerId)}${qs ? `?${qs}` : ''}`,
    );
  },

  searchLlmCatalogModels: (opts?: {
    q?: string;
    toolCall?: boolean;
    vision?: boolean;
    reasoning?: boolean;
    limit?: number;
  }): Promise<ModelsDevCanonicalModelDto[]> => {
    const params = new URLSearchParams();
    if (opts?.q?.trim()) params.set('q', opts.q.trim());
    if (opts?.toolCall) params.set('tool_call', 'true');
    if (opts?.vision) params.set('vision', 'true');
    if (opts?.reasoning) params.set('reasoning', 'true');
    if (opts?.limit !== undefined) params.set('limit', String(opts.limit));
    const qs = params.toString();
    return pluginFetch<ModelsDevCanonicalModelDto[]>(
      PLUGIN_IDS.LLM_ROUTER,
      `/catalog/models${qs ? `?${qs}` : ''}`,
    );
  },

  refreshLlmCatalog: (baseUrl?: string): Promise<ModelsDevCatalogStatusDto> =>
    pluginFetch<ModelsDevCatalogStatusDto>(PLUGIN_IDS.LLM_ROUTER, '/catalog/refresh', {
      method: 'POST',
      body: JSON.stringify(baseUrl ? { base_url: baseUrl } : {}),
    }),

  configureLlmProvider: (
    req: ConfigureLlmProviderRequest,
  ): Promise<ConfigureLlmProviderResponse> =>
    pluginFetch<ConfigureLlmProviderResponse>(PLUGIN_IDS.LLM_ROUTER, '/configure', {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  deleteLlmProviderKey: (
    providerId: string,
  ): Promise<{ provider_id: string; removed: boolean; key_source: string }> =>
    pluginFetch<{ provider_id: string; removed: boolean; key_source: string }>(
      PLUGIN_IDS.LLM_ROUTER,
      `/providers/${encodeURIComponent(providerId)}/key`,
      { method: 'DELETE' },
    ),

  testLlmConnection: (req: TestLlmRequest): Promise<TestLlmResponse> =>
    pluginFetch<TestLlmResponse>(PLUGIN_IDS.LLM_ROUTER, '/test', {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  getTelemetrySummary: (): Promise<TelemetrySummaryDto> =>
    pluginFetch<TelemetrySummaryDto>(PLUGIN_IDS.OBSERVABILITY, '/summary'),

  listAuditEntries: (opts?: {
    kind?: string;
    session_id?: string;
    limit?: number;
  }): Promise<AuditEntryDto[]> => {
    const params = new URLSearchParams();
    if (opts?.kind) params.set('kind', opts.kind);
    if (opts?.session_id) params.set('session_id', opts.session_id);
    if (opts?.limit) params.set('limit', String(opts.limit));
    const qs = params.toString();
    return pluginFetch<AuditEntryDto[]>(PLUGIN_IDS.OBSERVABILITY, `/audit${qs ? `?${qs}` : ''}`);
  },

  getCapabilities: async (): Promise<CapabilitiesStatusDto> => {
    const [lsp, tools, browser, cua] = await Promise.all([
      pluginFetch<{
        active?: boolean;
        language?: string | null;
        command?: string | null;
        detected_languages?: string[];
      }>(PLUGIN_IDS.LSP, '/status').catch(() => null),
      pluginFetch<{ sandbox_backend?: string; docker_available?: boolean }>(
        PLUGIN_IDS.TOOLS_WORKSPACE,
        '/status',
      ).catch(() => null),
      pluginFetch<{ connected?: boolean }>(PLUGIN_IDS.BROWSER, '/status').catch(() => null),
      pluginFetch<{ mounted?: boolean }>(PLUGIN_IDS.CUA, '/status').catch(() => null),
    ]);
    const dynamic_providers: string[] = [];
    if (lsp?.active) dynamic_providers.push('lsp');
    if (browser?.connected) dynamic_providers.push('browser');
    if (cua?.mounted) dynamic_providers.push('cua');
    return {
      lsp_active: Boolean(lsp?.active),
      lsp_language: lsp?.language ?? null,
      lsp_command: lsp?.command ?? null,
      detected_languages: lsp?.detected_languages ?? [],
      docker_available: Boolean(tools?.docker_available),
      sandbox_backend: tools?.sandbox_backend ?? 'local',
      browser_mounted: Boolean(browser?.connected),
      cua_mounted: Boolean(cua?.mounted),
      vector_index_enabled: true,
      dynamic_providers,
    };
  },

  listSettings: async (): Promise<SettingsNamespaceDto[]> => {
    const assembly = await hostApiClient.getUiAssembly();
    return assembly.settings_sections.map((s) => ({
      namespace: s.plugin_id,
      title: s.plugin_name,
      description: s.description,
      json_schema: s.schema ?? {},
      current_value: s.value,
    }));
  },

  updateSettings: async (
    namespace: string,
    value: Record<string, unknown>,
  ): Promise<Record<string, unknown>> => {
    const res = await hostApiClient.updatePluginConfig(namespace, { config: value });
    return res.config;
  },
};
