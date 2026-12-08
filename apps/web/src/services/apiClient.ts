import type { AddMcpServerRequest } from '@/generated/AddMcpServerRequest';
import type { ClientWireCommand } from '@/generated/ClientWireCommand';
import type { CreateMemoryRequest } from '@/generated/CreateMemoryRequest';
import type { CreateSessionRequest } from '@/generated/CreateSessionRequest';
import type { CreateSessionResponse } from '@/generated/CreateSessionResponse';
import type { ForkSessionRequest } from '@/generated/ForkSessionRequest';
import type { GraphSliceDto } from '@/generated/GraphSliceDto';
import type { HealthResponse } from '@/generated/HealthResponse';
import type { McpServerSummaryDto } from '@/generated/McpServerSummaryDto';
import type { MemoryItemDto } from '@/generated/MemoryItemDto';
import type { PendingApprovalDto } from '@/generated/PendingApprovalDto';
import type { PermissionPresetDto } from '@/generated/PermissionPresetDto';
import type { PresetSummaryDto } from '@/generated/PresetSummaryDto';
import type { ResolveApprovalRequest } from '@/generated/ResolveApprovalRequest';
import type { ScheduleDto } from '@/generated/ScheduleDto';
import type { SendMessageRequest } from '@/generated/SendMessageRequest';
import type { SendMessageResponse } from '@/generated/SendMessageResponse';
import type { ServerWireFrame } from '@/generated/ServerWireFrame';
import type { SessionEventDto } from '@/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@/generated/SessionSnapshotDto';
import type { SettingsNamespaceDto } from '@/generated/SettingsNamespaceDto';
import type { SteerRequest } from '@/generated/SteerRequest';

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

  createSession: (req: CreateSessionRequest = { title: null, preset_id: null }): Promise<CreateSessionResponse> =>
    requestJson<CreateSessionResponse>(`${API_BASE}/sessions`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  getSnapshot: (sessionId: string): Promise<SessionSnapshotDto> =>
    requestJson<SessionSnapshotDto>(`${API_BASE}/sessions/${encodeURIComponent(sessionId)}/snapshot`),

  getEvents: (sessionId: string): Promise<SessionEventDto[]> =>
    requestJson<SessionEventDto[]>(`${API_BASE}/sessions/${encodeURIComponent(sessionId)}/events`),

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

  forkSession: (sessionId: string, req: ForkSessionRequest = { child_session_id: null }): Promise<CreateSessionResponse> =>
    requestJson<CreateSessionResponse>(
      `${API_BASE}/sessions/${encodeURIComponent(sessionId)}/fork`,
      { method: 'POST', body: JSON.stringify(req) },
    ),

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
