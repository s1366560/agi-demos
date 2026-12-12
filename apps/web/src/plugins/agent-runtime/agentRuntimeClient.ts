import { PLUGIN_IDS, pluginFetch } from '@/services/httpBase';

import type { ApprovePlanRequest } from '@/generated/ApprovePlanRequest';
import type { AttachmentMetaDto } from '@/generated/AttachmentMetaDto';
import type { CreateSessionRequest } from '@/generated/CreateSessionRequest';
import type { CreateSessionResponse } from '@/generated/CreateSessionResponse';
import type { DeliverableDto } from '@/generated/DeliverableDto';
import type { ExecutionModeDto } from '@/generated/ExecutionModeDto';
import type { ForkSessionRequest } from '@/generated/ForkSessionRequest';
import type { PendingApprovalDto } from '@/generated/PendingApprovalDto';
import type { PermissionPresetDto } from '@/generated/PermissionPresetDto';
import type { PlanDocumentDto } from '@/generated/PlanDocumentDto';
import type { PresetSummaryDto } from '@/generated/PresetSummaryDto';
import type { ProjectRuleDto } from '@/generated/ProjectRuleDto';
import type { RenameSessionRequest } from '@/generated/RenameSessionRequest';
import type { ResolveApprovalRequest } from '@/generated/ResolveApprovalRequest';
import type { SendMessageResponse } from '@/generated/SendMessageResponse';
import type { SessionEventDto } from '@/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@/generated/SessionSnapshotDto';
import type { SessionSummaryDto } from '@/generated/SessionSummaryDto';
import type { SkillSummaryDto } from '@/generated/SkillSummaryDto';
import type { TodoItemDto } from '@/generated/TodoItemDto';
import type { UpdateSessionMetaRequest } from '@/generated/UpdateSessionMetaRequest';
import type { WorkflowSummaryDto } from '@/generated/WorkflowSummaryDto';
import type { WorkspaceInfoDto } from '@/generated/WorkspaceInfoDto';
import type { WorkspaceReloadResponse } from '@/generated/WorkspaceReloadResponse';
import type { PluginUiSdk } from '@/host/PluginUiSdk';

type RawSessionHeader = Partial<SessionSummaryDto> & Pick<SessionSummaryDto, 'session_id'>;

export interface AgentRuntimeClient {
  listPresets: () => Promise<PresetSummaryDto[]>;
  getPermissionPreset: () => Promise<PermissionPresetDto>;
  setPermissionPreset: (req: PermissionPresetDto) => Promise<PermissionPresetDto>;
  listSessionSummaries: () => Promise<SessionSummaryDto[]>;
  createSession: (req?: Partial<CreateSessionRequest>) => Promise<CreateSessionResponse>;
  getSnapshot: (sessionId: string) => Promise<SessionSnapshotDto>;
  getEvents: (sessionId: string) => Promise<SessionEventDto[]>;
  renameSession: (
    sessionId: string,
    req: RenameSessionRequest,
  ) => Promise<{ session_id: string; title: string; updated: boolean }>;
  updateSessionMeta: (
    sessionId: string,
    req: Partial<UpdateSessionMetaRequest>,
  ) => Promise<{ session_id: string; updated: boolean }>;
  deleteSession: (sessionId: string) => Promise<{ session_id: string; deleted: boolean }>;
  forkSession: (
    sessionId: string,
    req?: ForkSessionRequest,
  ) => Promise<CreateSessionResponse>;
  listApprovals: (sessionId: string) => Promise<PendingApprovalDto[]>;
  resolveApproval: (
    sessionId: string,
    callId: string,
    req: ResolveApprovalRequest,
  ) => Promise<SendMessageResponse>;
  listSessionAttachments: (sessionId: string) => Promise<AttachmentMetaDto[]>;
  getSessionMode: (sessionId: string) => Promise<ExecutionModeDto>;
  setSessionMode: (sessionId: string, req: ExecutionModeDto) => Promise<ExecutionModeDto>;
  getSessionPlan: (sessionId: string) => Promise<PlanDocumentDto | null>;
  approveSessionPlan: (
    sessionId: string,
    req: ApprovePlanRequest,
  ) => Promise<{ plan: PlanDocumentDto; turn: SendMessageResponse }>;
  listSessionTodos: (sessionId: string) => Promise<TodoItemDto[]>;
  listSessionDeliverables: (sessionId: string) => Promise<DeliverableDto[]>;
  getWorkspaceInfo: () => Promise<WorkspaceInfoDto>;
  reloadWorkspaceExtensions: () => Promise<WorkspaceReloadResponse>;
}

/**
 * Typed HTTP client owned by the `agistack.agent-runtime` frontend plugin.
 * Self-owned routes flow through `sdk.routes.fetch`, while optional sibling
 * plugin integrations flow through explicit scoped `pluginFetch(...)` calls
 * that degrade gracefully when sibling plugins are disabled.
 */
export function createAgentRuntimeClient(sdk: PluginUiSdk): AgentRuntimeClient {
  return {
    listPresets: () => sdk.routes.fetch<PresetSummaryDto[]>('/presets'),

    getPermissionPreset: () => sdk.routes.fetch<PermissionPresetDto>('/permissions'),

    setPermissionPreset: (req) =>
      sdk.routes.fetch<PermissionPresetDto>('/permissions', {
        method: 'PUT',
        body: JSON.stringify(req),
      }),

    listSessionSummaries: async () => {
      const rows = await sdk.routes.fetch<RawSessionHeader[]>('/sessions');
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

    createSession: (req = {}) =>
      sdk.routes.fetch<CreateSessionResponse>('/sessions', {
        method: 'POST',
        body: JSON.stringify({
          title: req.title ?? null,
          preset_id: req.preset_id ?? null,
          workspace_root: req.workspace_root ?? null,
        } satisfies CreateSessionRequest),
      }),

    getSnapshot: (sessionId) =>
      sdk.routes.fetch<SessionSnapshotDto>(`/sessions/${encodeURIComponent(sessionId)}`),

    getEvents: (sessionId) =>
      sdk.routes.fetch<SessionEventDto[]>(`/sessions/${encodeURIComponent(sessionId)}/events`),

    renameSession: (sessionId, req) =>
      sdk.routes
        .fetch<{ updated: boolean }>(`/sessions/${encodeURIComponent(sessionId)}/title`, {
          method: 'PUT',
          body: JSON.stringify(req),
        })
        .then((res) => ({ session_id: sessionId, title: req.title, updated: res.updated })),

    updateSessionMeta: (sessionId, req) =>
      sdk.routes.fetch<{ session_id: string; updated: boolean }>(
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

    deleteSession: (sessionId) =>
      sdk.routes
        .fetch<{ id: string; deleted: boolean }>(`/sessions/${encodeURIComponent(sessionId)}`, {
          method: 'DELETE',
        })
        .then((res) => ({ session_id: res.id, deleted: res.deleted })),

    forkSession: (sessionId, req = { child_session_id: null }) =>
      sdk.routes.fetch<CreateSessionResponse>(`/sessions/${encodeURIComponent(sessionId)}/fork`, {
        method: 'POST',
        body: JSON.stringify(req),
      }),

    listApprovals: (sessionId) =>
      sdk.routes.fetch<PendingApprovalDto[]>(
        `/sessions/${encodeURIComponent(sessionId)}/approvals`,
      ),

    resolveApproval: (sessionId, callId, req) =>
      sdk.routes.fetch<SendMessageResponse>(
        `/sessions/${encodeURIComponent(sessionId)}/approvals/${encodeURIComponent(callId)}`,
        { method: 'POST', body: JSON.stringify(req) },
      ),

    listSessionAttachments: (sessionId) =>
      sdk.routes.fetch<AttachmentMetaDto[]>(
        `/sessions/${encodeURIComponent(sessionId)}/attachments`,
      ),

    getSessionMode: (sessionId) =>
      pluginFetch<ExecutionModeDto>(
        PLUGIN_IDS.PLAN_TODO,
        `/sessions/${encodeURIComponent(sessionId)}/mode`,
      ),

    setSessionMode: (sessionId, req) =>
      pluginFetch<ExecutionModeDto>(
        PLUGIN_IDS.PLAN_TODO,
        `/sessions/${encodeURIComponent(sessionId)}/mode`,
        { method: 'PUT', body: JSON.stringify(req) },
      ),

    getSessionPlan: (sessionId) =>
      pluginFetch<PlanDocumentDto | null>(
        PLUGIN_IDS.PLAN_TODO,
        `/sessions/${encodeURIComponent(sessionId)}/plan`,
      ),

    approveSessionPlan: (sessionId, req) =>
      pluginFetch<{ plan: PlanDocumentDto; turn: SendMessageResponse }>(
        PLUGIN_IDS.PLAN_TODO,
        `/sessions/${encodeURIComponent(sessionId)}/plan/approve`,
        { method: 'POST', body: JSON.stringify(req) },
      ),

    listSessionTodos: (sessionId) =>
      pluginFetch<TodoItemDto[]>(
        PLUGIN_IDS.PLAN_TODO,
        `/sessions/${encodeURIComponent(sessionId)}/todos`,
      ),

    listSessionDeliverables: (sessionId) =>
      pluginFetch<DeliverableDto[]>(
        PLUGIN_IDS.DELIVERABLES,
        `/sessions/${encodeURIComponent(sessionId)}/deliverables`,
      ),

    getWorkspaceInfo: () => pluginFetch<WorkspaceInfoDto>(PLUGIN_IDS.DEV_WORKSPACE, '/workspace'),

    reloadWorkspaceExtensions: async () => {
      await pluginFetch<{ root: string; notified: number }>(
        PLUGIN_IDS.DEV_WORKSPACE,
        '/workspace/reload',
        { method: 'POST' },
      );
      const [skills, rules, workflows] = await Promise.all([
        pluginFetch<SkillSummaryDto[]>(PLUGIN_IDS.SKILLS_RULES, '/skills').catch(() => []),
        pluginFetch<ProjectRuleDto[]>(PLUGIN_IDS.SKILLS_RULES, '/rules').catch(() => []),
        pluginFetch<WorkflowSummaryDto[]>(PLUGIN_IDS.WORKFLOWS, '/workflows').catch(() => []),
      ]);
      return {
        skills_count: skills.length,
        rules_count: rules.length,
        workflows_count: workflows.length,
      };
    },
  };
}
