import type { AttachmentMetaDto } from '@agistack/plugin-contracts/generated/AttachmentMetaDto';
import type { CreateSessionRequest } from '@agistack/plugin-contracts/generated/CreateSessionRequest';
import type { CreateSessionResponse } from '@agistack/plugin-contracts/generated/CreateSessionResponse';
import type { ForkSessionRequest } from '@agistack/plugin-contracts/generated/ForkSessionRequest';
import type { PendingApprovalDto } from '@agistack/plugin-contracts/generated/PendingApprovalDto';
import type { PermissionPresetDto } from '@agistack/plugin-contracts/generated/PermissionPresetDto';
import type { PresetSummaryDto } from '@agistack/plugin-contracts/generated/PresetSummaryDto';
import type { RenameSessionRequest } from '@agistack/plugin-contracts/generated/RenameSessionRequest';
import type { ResolveApprovalRequest } from '@agistack/plugin-contracts/generated/ResolveApprovalRequest';
import type { SendMessageResponse } from '@agistack/plugin-contracts/generated/SendMessageResponse';
import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@agistack/plugin-contracts/generated/SessionSnapshotDto';
import type { SessionSummaryDto } from '@agistack/plugin-contracts/generated/SessionSummaryDto';
import type { UpdateSessionMetaRequest } from '@agistack/plugin-contracts/generated/UpdateSessionMetaRequest';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

export const DEFAULT_EVENTS_PAGE_LIMIT = 200;

export interface SessionEventsPageOptions {
  readonly beforeSeq?: number;
  readonly limit?: number;
}

export interface SessionEventsPage {
  readonly events: SessionEventDto[];
  readonly hasMore: boolean;
  readonly oldestSeq: number | null;
}

type RawSessionHeader = Partial<SessionSummaryDto> & Pick<SessionSummaryDto, 'session_id'>;

function readHeaderCaseInsensitive(headers: Headers | undefined, name: string): string | null {
  if (!headers || typeof headers.get !== 'function') return null;
  const direct = headers.get(name);
  if (direct !== null && direct !== undefined) return direct;
  return headers.get(name.toLowerCase()) ?? headers.get(name.toUpperCase()) ?? null;
}

function parseNonNegativeSeqHeader(raw: string | null): number | null {
  if (raw === null || raw === undefined) return null;
  const trimmed = raw.trim();
  if (!/^\d+$/.test(trimmed)) return null;
  const parsed = Number(trimmed);
  return Number.isSafeInteger(parsed) && parsed >= 0 ? parsed : null;
}

function computeMinEventSeq(events: readonly SessionEventDto[]): number | null {
  if (events.length === 0) return null;
  let minSeq = events[0].seq;
  for (let i = 1; i < events.length; i += 1) {
    if (events[i].seq < minSeq) minSeq = events[i].seq;
  }
  return Number.isSafeInteger(minSeq) && minSeq >= 0 ? minSeq : null;
}

export interface AgentRuntimeClient {
  listPresets: () => Promise<PresetSummaryDto[]>;
  getPermissionPreset: () => Promise<PermissionPresetDto>;
  setPermissionPreset: (req: PermissionPresetDto) => Promise<PermissionPresetDto>;
  listSessionSummaries: () => Promise<SessionSummaryDto[]>;
  createSession: (req?: Partial<CreateSessionRequest>) => Promise<CreateSessionResponse>;
  getSnapshot: (sessionId: string) => Promise<SessionSnapshotDto>;
  getEvents: (sessionId: string) => Promise<SessionEventDto[]>;
  getEventsPage: (
    sessionId: string,
    opts?: SessionEventsPageOptions,
  ) => Promise<SessionEventsPage>;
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
}

/** Typed client for routes owned by the Agent Runtime. */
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
        agent_preset_available: r.agent_preset_available,
        workspace_root: r.workspace_root ?? null,
        workspace_binding: r.workspace_binding,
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
          session_id: req.session_id,
          workspace_binding: req.workspace_binding,
          title: req.title ?? null,
          preset_id: req.preset_id ?? null,
          workspace_root: req.workspace_root ?? null,
        } satisfies CreateSessionRequest),
      }),

    getSnapshot: (sessionId) =>
      sdk.routes.fetch<SessionSnapshotDto>(`/sessions/${encodeURIComponent(sessionId)}`),

    getEvents: (sessionId) =>
      sdk.routes.fetch<SessionEventDto[]>(`/sessions/${encodeURIComponent(sessionId)}/events`),

    getEventsPage: async (sessionId, opts) => {
      const params = new URLSearchParams();
      if (
        opts?.beforeSeq !== undefined &&
        Number.isSafeInteger(opts.beforeSeq) &&
        opts.beforeSeq >= 0
      ) {
        params.set('before_seq', String(opts.beforeSeq));
      }
      if (opts?.limit !== undefined && Number.isSafeInteger(opts.limit) && opts.limit > 0) {
        params.set('limit', String(opts.limit));
      }
      const qs = params.toString();
      const path = `/sessions/${encodeURIComponent(sessionId)}/events${qs ? `?${qs}` : ''}`;

      let events: SessionEventDto[];
      let headers: Headers | undefined;
      if (sdk.routes.fetchWithHeaders) {
        const res = await sdk.routes.fetchWithHeaders<SessionEventDto[]>(path);
        events = Array.isArray(res.data) ? res.data : [];
        headers = res.headers;
      } else {
        const data = await sdk.routes.fetch<SessionEventDto[]>(path);
        events = Array.isArray(data) ? data : [];
      }

      const headerOldest = parseNonNegativeSeqHeader(
        readHeaderCaseInsensitive(headers, 'X-Oldest-Seq'),
      );
      const oldestSeq = headerOldest ?? computeMinEventSeq(events);
      const rawHasMore = readHeaderCaseInsensitive(headers, 'X-Has-More');
      const headerHasMore = rawHasMore?.trim().toLowerCase() === 'true';
      const hasMore = headerHasMore && events.length > 0 && oldestSeq !== null && oldestSeq > 0;

      return { events, hasMore, oldestSeq };
    },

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
  };
}
