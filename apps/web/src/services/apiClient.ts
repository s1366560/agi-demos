import type { AddMcpServerRequest } from '@/generated/AddMcpServerRequest';
import type { ApprovePlanRequest } from '@/generated/ApprovePlanRequest';
import type { AttachmentMetaDto } from '@/generated/AttachmentMetaDto';
import type { AuditEntryDto } from '@/generated/AuditEntryDto';
import type { CapabilitiesStatusDto } from '@/generated/CapabilitiesStatusDto';
import type { ClientWireCommand } from '@/generated/ClientWireCommand';
import type { ConnectExecdRequest } from '@/generated/ConnectExecdRequest';
import type { CreateMemoryRequest } from '@/generated/CreateMemoryRequest';
import type { CreateSessionRequest } from '@/generated/CreateSessionRequest';
import type { CreateSessionResponse } from '@/generated/CreateSessionResponse';
import type { CreateTerminalRequest } from '@/generated/CreateTerminalRequest';
import type { CreateWorktreeRequest } from '@/generated/CreateWorktreeRequest';
import type { DeliverableDto } from '@/generated/DeliverableDto';
import type { DistillSessionResponse } from '@/generated/DistillSessionResponse';
import type { ExecutionModeDto } from '@/generated/ExecutionModeDto';
import type { ForkSessionRequest } from '@/generated/ForkSessionRequest';
import type { GraphSliceDto } from '@/generated/GraphSliceDto';
import type { HealthResponse } from '@/generated/HealthResponse';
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
import type { ServerWireFrame } from '@/generated/ServerWireFrame';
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
import type { TelemetrySummaryDto } from '@/generated/TelemetrySummaryDto';
import type { TerminalClientFrame } from '@/generated/TerminalClientFrame';
import type { TerminalServerFrame } from '@/generated/TerminalServerFrame';
import type { TerminalSessionDto } from '@/generated/TerminalSessionDto';
import type { TestLlmRequest } from '@/generated/TestLlmRequest';
import type { TestLlmResponse } from '@/generated/TestLlmResponse';
import type { TodoItemDto } from '@/generated/TodoItemDto';
import type { ToggleSkillRequest } from '@/generated/ToggleSkillRequest';
import type { UploadAttachmentRequest } from '@/generated/UploadAttachmentRequest';
import type { WorkflowRunDto } from '@/generated/WorkflowRunDto';
import type { WorkflowSummaryDto } from '@/generated/WorkflowSummaryDto';
import type { WorkspaceChangeDto } from '@/generated/WorkspaceChangeDto';
import type { WorkspaceFileEntryDto } from '@/generated/WorkspaceFileEntryDto';
import type { WorkspaceInfoDto } from '@/generated/WorkspaceInfoDto';
import type { WorkspaceReloadResponse } from '@/generated/WorkspaceReloadResponse';
import type { WorktreeDto } from '@/generated/WorktreeDto';

const API_BASE = '/api/v1';

async function requestJson<T>(url: string, init?: RequestInit): Promise<T> {
  const res = await fetch(url, {
    ...init,
    headers: {
      'Content-Type': 'application/json',
      ...(init?.headers ?? {}),
    },
  });
  if (!res.ok) {
    const text = await res.text().catch(() => '');
    throw new Error(`HTTP ${res.status}: ${text || res.statusText}`);
  }
  return (await res.json()) as T;
}

export const apiClient = {
  getHealth: (): Promise<HealthResponse> => requestJson<HealthResponse>('/health'),

  listPresets: (): Promise<PresetSummaryDto[]> =>
    requestJson<PresetSummaryDto[]>(`${API_BASE}/presets`),

  getPermissionPreset: (): Promise<PermissionPresetDto> =>
    requestJson<PermissionPresetDto>(`${API_BASE}/permissions`),

  setPermissionPreset: (req: PermissionPresetDto): Promise<PermissionPresetDto> =>
    requestJson<PermissionPresetDto>(`${API_BASE}/permissions`, {
      method: 'PUT',
      body: JSON.stringify(req),
    }),

  listSessions: (): Promise<string[]> => requestJson<string[]>(`${API_BASE}/sessions`),

  searchSessions: (q: string, limit = 20): Promise<SessionSearchHitDto[]> => {
    const params = new URLSearchParams({ q, limit: String(limit) });
    return requestJson<SessionSearchHitDto[]>(`${API_BASE}/sessions/search?${params.toString()}`);
  },

  createSession: (
    req: CreateSessionRequest = { title: null, preset_id: null },
  ): Promise<CreateSessionResponse> =>
    requestJson<CreateSessionResponse>(`${API_BASE}/sessions`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  getSnapshot: (sessionId: string): Promise<SessionSnapshotDto> =>
    requestJson<SessionSnapshotDto>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/snapshot`,
    ),

  getEvents: (sessionId: string): Promise<SessionEventDto[]> =>
    requestJson<SessionEventDto[]>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/events`,
    ),

  getSessionLineage: (sessionId: string): Promise<SessionLineageDto> =>
    requestJson<SessionLineageDto>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/lineage`,
    ),

  exportSessionUrl: (sessionId: string, format: 'md' | 'jsonl'): string =>
    `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/export?format=${format}`,

  getSessionMode: (sessionId: string): Promise<ExecutionModeDto> =>
    requestJson<ExecutionModeDto>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/mode`,
    ),

  setSessionMode: (sessionId: string, req: ExecutionModeDto): Promise<ExecutionModeDto> =>
    requestJson<ExecutionModeDto>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/mode`,
      { method: 'PUT', body: JSON.stringify(req) },
    ),

  getSessionPlan: (sessionId: string): Promise<PlanDocumentDto | null> =>
    requestJson<PlanDocumentDto | null>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/plan`,
    ),

  approveSessionPlan: (
    sessionId: string,
    req: ApprovePlanRequest,
  ): Promise<{ plan: PlanDocumentDto; turn: SendMessageResponse }> =>
    requestJson<{ plan: PlanDocumentDto; turn: SendMessageResponse }>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/plan/approve`,
      { method: 'POST', body: JSON.stringify(req) },
    ),

  listSessionTodos: (sessionId: string): Promise<TodoItemDto[]> =>
    requestJson<TodoItemDto[]>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/todos`,
    ),

  listSessionDeliverables: (sessionId: string): Promise<DeliverableDto[]> =>
    requestJson<DeliverableDto[]>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/deliverables`,
    ),

  listSessionAttachments: (sessionId: string): Promise<AttachmentMetaDto[]> =>
    requestJson<AttachmentMetaDto[]>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/attachments`,
    ),

  uploadAttachment: (req: UploadAttachmentRequest): Promise<AttachmentMetaDto> =>
    requestJson<AttachmentMetaDto>(`${API_BASE}/attachments`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  listApprovals: (sessionId: string): Promise<PendingApprovalDto[]> =>
    requestJson<PendingApprovalDto[]>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/approvals`,
    ),

  resolveApproval: (
    sessionId: string,
    callId: string,
    req: ResolveApprovalRequest,
  ): Promise<SendMessageResponse> =>
    requestJson<SendMessageResponse>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/approvals/${encodeURIComponent(callId)}`,
      { method: 'POST', body: JSON.stringify(req) },
    ),

  sendMessage: (sessionId: string, req: SendMessageRequest): Promise<SendMessageResponse> =>
    requestJson<SendMessageResponse>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/messages`,
      { method: 'POST', body: JSON.stringify(req) },
    ),

  steerSession: (sessionId: string, req: SteerRequest): Promise<{ ok: boolean }> =>
    requestJson<{ ok: boolean }>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/steer`,
      { method: 'POST', body: JSON.stringify(req) },
    ),

  cancelSession: (sessionId: string): Promise<{ cancelled: boolean }> =>
    requestJson<{ cancelled: boolean }>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/cancel`,
      { method: 'POST' },
    ),

  forkSession: (
    sessionId: string,
    req: ForkSessionRequest = { child_session_id: null },
  ): Promise<CreateSessionResponse> =>
    requestJson<CreateSessionResponse>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/fork`,
      { method: 'POST', body: JSON.stringify(req) },
    ),

  listSkills: (): Promise<SkillSummaryDto[]> =>
    requestJson<SkillSummaryDto[]>(`${API_BASE}/skills`),

  toggleSkill: (name: string, req: ToggleSkillRequest): Promise<SkillSummaryDto> =>
    requestJson<SkillSummaryDto>(`${API_BASE}/skills/${encodeURIComponent(name)}`, {
      method: 'PUT',
      body: JSON.stringify(req),
    }),

  listWorkspaceChanges: (): Promise<WorkspaceChangeDto[]> =>
    requestJson<WorkspaceChangeDto[]>(`${API_BASE}/workspace/changes`),

  revertWorkspaceFile: (req: RevertFileRequest): Promise<{ path: string; reverted: boolean }> =>
    requestJson<{ path: string; reverted: boolean }>(`${API_BASE}/workspace/revert`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  connectExecdWorkspace: (req: ConnectExecdRequest): Promise<McpServerSummaryDto> =>
    requestJson<McpServerSummaryDto>(`${API_BASE}/workspaces/connect-execd`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  listWorktrees: (): Promise<WorktreeDto[]> =>
    requestJson<WorktreeDto[]>(`${API_BASE}/workspaces/worktrees`),

  createWorktree: (req: CreateWorktreeRequest): Promise<WorktreeDto> =>
    requestJson<WorktreeDto>(`${API_BASE}/workspaces/worktrees`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  listTerminals: (): Promise<TerminalSessionDto[]> =>
    requestJson<TerminalSessionDto[]>(`${API_BASE}/terminals`),

  createTerminal: (
    req: CreateTerminalRequest = { cwd: null, cols: 100, rows: 28 },
  ): Promise<TerminalSessionDto> =>
    requestJson<TerminalSessionDto>(`${API_BASE}/terminals`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  closeTerminal: (terminalId: string): Promise<{ terminal_id: string; closed: boolean }> =>
    requestJson<{ terminal_id: string; closed: boolean }>(
      `${API_BASE}/terminals/${encodeURIComponent(terminalId)}`,
      { method: 'DELETE' },
    ),

  listWorkflows: (): Promise<WorkflowSummaryDto[]> =>
    requestJson<WorkflowSummaryDto[]>(`${API_BASE}/workflows`),

  registerWorkflow: (req: RegisterWorkflowRequest): Promise<WorkflowSummaryDto> =>
    requestJson<WorkflowSummaryDto>(`${API_BASE}/workflows`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  runWorkflow: (id: string, req: RunWorkflowRequest): Promise<WorkflowRunDto> =>
    requestJson<WorkflowRunDto>(`${API_BASE}/workflows/${encodeURIComponent(id)}/run`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  listMemories: (projectId = 'default', q?: string): Promise<MemoryItemDto[]> => {
    const params = new URLSearchParams({ project_id: projectId });
    if (q && q.trim()) params.set('q', q.trim());
    return requestJson<MemoryItemDto[]>(`${API_BASE}/memories?${params.toString()}`);
  },

  createMemory: (req: CreateMemoryRequest): Promise<MemoryItemDto> =>
    requestJson<MemoryItemDto>(`${API_BASE}/memories`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  deleteMemory: (id: string): Promise<{ deleted: boolean }> =>
    requestJson<{ deleted: boolean }>(`${API_BASE}/memories/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),

  getGraphSlice: (projectId = 'default'): Promise<GraphSliceDto> =>
    requestJson<GraphSliceDto>(
      `${API_BASE}/graph?project_id=${encodeURIComponent(projectId)}`,
    ),

  listSchedules: (scopeId = 'default'): Promise<ScheduleDto[]> =>
    requestJson<ScheduleDto[]>(
      `${API_BASE}/schedules?scope_id=${encodeURIComponent(scopeId)}`,
    ),

  createSchedule: (payload: Record<string, unknown>, scopeId = 'default'): Promise<ScheduleDto> =>
    requestJson<ScheduleDto>(
      `${API_BASE}/schedules?scope_id=${encodeURIComponent(scopeId)}`,
      { method: 'POST', body: JSON.stringify(payload) },
    ),

  cancelSchedule: (id: string, scopeId = 'default'): Promise<{ cancelled: boolean }> =>
    requestJson<{ cancelled: boolean }>(
      `${API_BASE}/schedules/${encodeURIComponent(id)}?scope_id=${encodeURIComponent(scopeId)}`,
      { method: 'DELETE' },
    ),

  listMcpServers: (): Promise<McpServerSummaryDto[]> =>
    requestJson<McpServerSummaryDto[]>(`${API_BASE}/mcp/servers`),

  addMcpServer: (req: AddMcpServerRequest): Promise<McpServerSummaryDto> =>
    requestJson<McpServerSummaryDto>(`${API_BASE}/mcp/servers`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  deleteMcpServer: (name: string): Promise<{ removed: boolean; name: string }> =>
    requestJson<{ removed: boolean; name: string }>(
      `${API_BASE}/mcp/servers/${encodeURIComponent(name)}`,
      { method: 'DELETE' },
    ),

  reloadMcpServer: (name: string): Promise<{ reloaded: boolean; name: string; tool_count: number }> =>
    requestJson<{ reloaded: boolean; name: string; tool_count: number }>(
      `${API_BASE}/mcp/servers/${encodeURIComponent(name)}/reload`,
      { method: 'POST' },
    ),

  listSettings: (): Promise<SettingsNamespaceDto[]> =>
    requestJson<SettingsNamespaceDto[]>(`${API_BASE}/settings`),

  updateSettings: (
    namespace: string,
    value: Record<string, unknown>,
  ): Promise<Record<string, unknown>> =>
    requestJson<Record<string, unknown>>(
      `${API_BASE}/settings/${encodeURIComponent(namespace)}`,
      { method: 'PUT', body: JSON.stringify(value) },
    ),

  listSessionSummaries: (): Promise<SessionSummaryDto[]> =>
    requestJson<SessionSummaryDto[]>(`${API_BASE}/sessions/meta`),

  renameSession: (
    sessionId: string,
    req: RenameSessionRequest,
  ): Promise<{ session_id: string; title: string; updated: boolean }> =>
    requestJson<{ session_id: string; title: string; updated: boolean }>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}`,
      { method: 'PATCH', body: JSON.stringify(req) },
    ),

  deleteSession: (sessionId: string): Promise<{ session_id: string; deleted: boolean }> =>
    requestJson<{ session_id: string; deleted: boolean }>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}`,
      { method: 'DELETE' },
    ),

  searchWorkspaceFiles: (q: string, limit = 20): Promise<WorkspaceFileEntryDto[]> => {
    const params = new URLSearchParams({ q, limit: String(limit) });
    return requestJson<WorkspaceFileEntryDto[]>(
      `${API_BASE}/workspace/files?${params.toString()}`,
    );
  },

  listProjectRules: (): Promise<ProjectRuleDto[]> =>
    requestJson<ProjectRuleDto[]>(`${API_BASE}/workspace/rules`),

  reloadWorkspaceExtensions: (): Promise<WorkspaceReloadResponse> =>
    requestJson<WorkspaceReloadResponse>(`${API_BASE}/workspace/reload`, { method: 'POST' }),

  listWorkflowRuns: (): Promise<WorkflowRunDto[]> =>
    requestJson<WorkflowRunDto[]>(`${API_BASE}/workflows/runs`),

  testLlmConnection: (req: TestLlmRequest): Promise<TestLlmResponse> =>
    requestJson<TestLlmResponse>(`${API_BASE}/llm/test`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  getCapabilities: (): Promise<CapabilitiesStatusDto> =>
    requestJson<CapabilitiesStatusDto>(`${API_BASE}/capabilities`),

  getWorkspaceInfo: (): Promise<WorkspaceInfoDto> =>
    requestJson<WorkspaceInfoDto>(`${API_BASE}/workspace/info`),

  switchWorkspace: (req: SwitchWorkspaceRequest): Promise<SwitchWorkspaceResponse> =>
    requestJson<SwitchWorkspaceResponse>(`${API_BASE}/workspace/switch`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  distillSession: (sessionId: string): Promise<DistillSessionResponse> =>
    requestJson<DistillSessionResponse>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/distill`,
      { method: 'POST' },
    ),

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
    return requestJson<AuditEntryDto[]>(`${API_BASE}/audit${qs ? `?${qs}` : ''}`);
  },

  getTelemetrySummary: (): Promise<TelemetrySummaryDto> =>
    requestJson<TelemetrySummaryDto>(`${API_BASE}/telemetry/summary`),
};

export class AgiStackWsClient {
  private ws: WebSocket | null = null;
  private closed = false;
  private reconnectDelayMs = 500;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private readonly pending: ClientWireCommand[] = [];
  private readonly onFrame: (frame: ServerWireFrame) => void;
  private readonly onStatus: (connected: boolean) => void;

  constructor(
    onFrame: (frame: ServerWireFrame) => void,
    onStatus: (connected: boolean) => void,
  ) {
    this.onFrame = onFrame;
    this.onStatus = onStatus;
  }

  connect(): void {
    this.closed = false;
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const url = `${proto}//${window.location.host}${API_BASE}/ws`;
    const ws = new WebSocket(url);
    this.ws = ws;

    ws.onopen = () => {
      this.reconnectDelayMs = 500;
      this.onStatus(true);
      while (this.pending.length > 0) {
        const next = this.pending.shift();
        if (next) ws.send(JSON.stringify(next));
      }
    };

    ws.onmessage = (ev) => {
      if (typeof ev.data !== 'string') return;
      try {
        const parsed = JSON.parse(ev.data) as ServerWireFrame;
        this.onFrame(parsed);
      } catch {
        // Ignore malformed non-JSON frame
      }
    };

    ws.onclose = () => {
      this.onStatus(false);
      this.ws = null;
      if (!this.closed) {
        this.reconnectTimer = setTimeout(() => this.connect(), this.reconnectDelayMs);
        this.reconnectDelayMs = Math.min(this.reconnectDelayMs * 2, 10_000);
      }
    };

    ws.onerror = () => {
      ws.close();
    };
  }

  send(command: ClientWireCommand): void {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify(command));
    } else {
      this.pending.push(command);
    }
  }

  close(): void {
    this.closed = true;
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    this.ws?.close();
    this.ws = null;
  }
}

export class AgiStackTerminalWsClient {
  private ws: WebSocket | null = null;
  private readonly terminalId: string;
  private readonly onFrame: (frame: TerminalServerFrame) => void;
  private readonly onStatus: (connected: boolean) => void;

  constructor(
    terminalId: string,
    onFrame: (frame: TerminalServerFrame) => void,
    onStatus: (connected: boolean) => void,
  ) {
    this.terminalId = terminalId;
    this.onFrame = onFrame;
    this.onStatus = onStatus;
  }

  connect(): void {
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const url = `${proto}//${window.location.host}${API_BASE}/terminals/${encodeURIComponent(this.terminalId)}/ws`;
    const ws = new WebSocket(url);
    this.ws = ws;
    ws.onopen = () => this.onStatus(true);
    ws.onclose = () => this.onStatus(false);
    ws.onmessage = (ev) => {
      if (typeof ev.data !== 'string') return;
      try {
        const parsed = JSON.parse(ev.data) as TerminalServerFrame;
        this.onFrame(parsed);
      } catch {
        // Ignore malformed frame
      }
    };
  }

  send(frame: TerminalClientFrame): void {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify(frame));
    }
  }

  close(): void {
    this.ws?.close();
    this.ws = null;
  }
}
