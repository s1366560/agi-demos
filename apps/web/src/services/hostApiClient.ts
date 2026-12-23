import { subscribeHostEvents } from '@/services/hostEventStream';
import {
  API_BASE,
  getHostAuthToken,
  isAllowedPluginAssetUrl,
  pluginAssetUrl,
  pluginFetch,
  pluginRouteUrl,
  pluginWsUrl,
  requestJson,
  requestJsonWithHeaders,
  requestWsTicket,
} from '@/services/httpBase';

export {
  getHostAuthToken,
  isAllowedPluginAssetUrl,
  pluginAssetUrl,
  pluginFetch,
  pluginRouteUrl,
  pluginWsUrl,
  subscribeHostEvents,
};

import type { AddTrustedPublisherRequest } from '@/generated/AddTrustedPublisherRequest';
import type { ApiKeySummaryDto } from '@/generated/ApiKeySummaryDto';
import type { AssignMembershipRequest } from '@/generated/AssignMembershipRequest';
import type { AuthLoginRequest } from '@/generated/AuthLoginRequest';
import type { AuthLoginResponse } from '@/generated/AuthLoginResponse';
import type { BootstrapStateDto } from '@/generated/BootstrapStateDto';
import type { CompatibilityExemptionDto } from '@/generated/CompatibilityExemptionDto';
import type { CreateTenantRequest } from '@/generated/CreateTenantRequest';
import type { CreateUserRequest } from '@/generated/CreateUserRequest';
import type { EventAuditDto } from '@/generated/EventAuditDto';
import type { EventCatalogDto } from '@/generated/EventCatalogDto';
import type { HealthResponse } from '@/generated/HealthResponse';
import type { InstallPlanDto } from '@/generated/InstallPlanDto';
import type { MarketIndexConfigDto } from '@/generated/MarketIndexConfigDto';
import type { MarketIndexRefreshResultDto } from '@/generated/MarketIndexRefreshResultDto';
import type { MarketPackSummaryDto } from '@/generated/MarketPackSummaryDto';
import type { MarketSearchResponseDto } from '@/generated/MarketSearchResponseDto';
import type { MarketVersionDto } from '@/generated/MarketVersionDto';
import type { MembershipDto } from '@/generated/MembershipDto';
import type { MintApiKeyRequest } from '@/generated/MintApiKeyRequest';
import type { MintApiKeyResponse } from '@/generated/MintApiKeyResponse';
import type { PermissionCatalogDto } from '@/generated/PermissionCatalogDto';
import type { PluginBatchInstallRequest } from '@/generated/PluginBatchInstallRequest';
import type { PluginBatchInstallResponseDto } from '@/generated/PluginBatchInstallResponseDto';
import type { PluginBatchUpdateRequest } from '@/generated/PluginBatchUpdateRequest';
import type { PluginConfigPatchRequest } from '@/generated/PluginConfigPatchRequest';
import type { PluginConfigUpdateRequest } from '@/generated/PluginConfigUpdateRequest';
import type { PluginConfigUpdateResponse } from '@/generated/PluginConfigUpdateResponse';
import type { PluginDiagnosticsDto } from '@/generated/PluginDiagnosticsDto';
import type { PluginInspectDto } from '@/generated/PluginInspectDto';
import type { PluginInspectRequest } from '@/generated/PluginInspectRequest';
import type { PluginInstallRequestDto } from '@/generated/PluginInstallRequestDto';
import type { PluginLogEntryDto } from '@/generated/PluginLogEntryDto';
import type { PluginOverviewDto } from '@/generated/PluginOverviewDto';
import type { PluginTaskDto } from '@/generated/PluginTaskDto';
import type { PluginToggleRequest } from '@/generated/PluginToggleRequest';
import type { PluginToggleResponse } from '@/generated/PluginToggleResponse';
import type { PluginUpdateCandidateDto } from '@/generated/PluginUpdateCandidateDto';
import type { PluginUpdatePreviewRequest } from '@/generated/PluginUpdatePreviewRequest';
import type { PluginUpdateRequestDto } from '@/generated/PluginUpdateRequestDto';
import type { PluginUpdateReviewDto } from '@/generated/PluginUpdateReviewDto';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { PublishEventRequest } from '@/generated/PublishEventRequest';
import type { RegisteredRouteDto } from '@/generated/RegisteredRouteDto';
import type { SecurityAuditDto } from '@/generated/SecurityAuditDto';
import type { SetExemptionRequest } from '@/generated/SetExemptionRequest';
import type { TenantDto } from '@/generated/TenantDto';
import type { TrustedPublisherDto } from '@/generated/TrustedPublisherDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UpdatePluginPermissionsRequest } from '@/generated/UpdatePluginPermissionsRequest';
import type { UpdatePluginPermissionsResponse } from '@/generated/UpdatePluginPermissionsResponse';
import type { UserDto } from '@/generated/UserDto';
import type { WsTicketResponse } from '@/generated/WsTicketResponse';

export type ConfigSnapshot = PluginConfigUpdateResponse & { patchRevision?: number };

async function requestConfig(pluginId: string, init: RequestInit, expectedProfile?: number): Promise<ConfigSnapshot> {
  const query = init.method ? '' : '?versioned=true';
  const { data, headers } = await requestJsonWithHeaders<PluginConfigUpdateResponse>(
    `${API_BASE}/plugins/${encodeURIComponent(pluginId)}/config${query}`, init,
  );
  const patchRevision = readPatchRevision(headers);
  if (expectedProfile != null && patchRevision !== expectedProfile + 1) throw new Error('Unconfirmed profile revision');
  return { ...configSnapshot(pluginId, data), patchRevision };
}

function readPatchRevision(headers: Headers): number | undefined {
  const header = headers?.get?.('x-agistack-patch-revision');
  if (header == null) return undefined;
  const patchRevision = Number(header);
  if (!/^\d+$/.test(header) || !Number.isSafeInteger(patchRevision)) throw new Error('Invalid profile revision');
  return patchRevision;
}

function configSnapshot(pluginId: string, value: PluginConfigUpdateResponse): PluginConfigUpdateResponse {
  if (value?.plugin_id !== pluginId || !Number.isSafeInteger(value.revision)
    || value.revision < 1 || !value.config || typeof value.config !== 'object'
    || Array.isArray(value.config) || (value.applied != null && typeof value.applied !== 'boolean')) {
    throw new Error(`Invalid plugin config payload for '${pluginId}'`);
  }
  return value;
}

/**
 * Pure 5-Responsibility Host Platform APIs:
 * - Health & UI Assembly (`/health`, `/api/v1/ui/assembly`)
 * - Auth, Tenants, Users, API Keys, RBAC & Audit (`/api/v1/auth/*`, `/api/v1/tenants/*`, `/api/v1/users`, `/api/v1/permissions/*`)
 * - Event Management & Dynamic Route Registry (`/api/v1/events/*`, `/api/v1/routes`)
 * - Plugin Lifecycle, Permissions, Config, Market Hub & Diagnostics (`/api/v1/plugins/*`)
 */
export const hostApiClient = {
  getHealth: (): Promise<HealthResponse> => requestJson<HealthResponse>('/health'),

  getUiAssembly: (): Promise<UiAssemblyDto> => requestJson<UiAssemblyDto>(`${API_BASE}/ui/assembly`),

  login: (req: AuthLoginRequest): Promise<AuthLoginResponse> =>
    requestJson<AuthLoginResponse>(`${API_BASE}/auth/login`, {
      signal: AbortSignal.timeout(30000),
      method: 'POST',
      cache: 'no-store',
      redirect: 'error',
      body: JSON.stringify(req),
    }),

  getPrincipal: (): Promise<PrincipalDto> => requestJson<PrincipalDto>(`${API_BASE}/auth/me`),

  mintWsTicket: (): Promise<WsTicketResponse> => requestWsTicket(),

  listApiKeys: (): Promise<ApiKeySummaryDto[]> =>
    requestJson<ApiKeySummaryDto[]>(`${API_BASE}/auth/api-keys`),

  mintApiKey: (req: MintApiKeyRequest): Promise<MintApiKeyResponse> =>
    requestJson<MintApiKeyResponse>(`${API_BASE}/auth/api-keys`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  revokeApiKey: (keyId: string): Promise<{ key_id: string; revoked: boolean }> =>
    requestJson<{ key_id: string; revoked: boolean }>(
      `${API_BASE}/auth/api-keys/${encodeURIComponent(keyId)}`,
      { method: 'DELETE' },
    ),

  listTenants: (): Promise<TenantDto[]> => requestJson<TenantDto[]>(`${API_BASE}/tenants`),

  createTenant: (req: CreateTenantRequest): Promise<TenantDto> =>
    requestJson<TenantDto>(`${API_BASE}/tenants`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  listTenantMembers: (tenantId: string): Promise<MembershipDto[]> =>
    requestJson<MembershipDto[]>(`${API_BASE}/tenants/${encodeURIComponent(tenantId)}/members`),

  assignTenantMembership: (
    tenantId: string,
    req: AssignMembershipRequest,
  ): Promise<MembershipDto> =>
    requestJson<MembershipDto>(`${API_BASE}/tenants/${encodeURIComponent(tenantId)}/members`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  listUsers: (): Promise<UserDto[]> => requestJson<UserDto[]>(`${API_BASE}/users`),

  createUser: (req: CreateUserRequest): Promise<UserDto> =>
    requestJson<UserDto>(`${API_BASE}/users`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  listPermissionCatalog: (): Promise<PermissionCatalogDto[]> =>
    requestJson<PermissionCatalogDto[]>(`${API_BASE}/permissions/catalog`),

  listSecurityAudit: (limit = 100): Promise<SecurityAuditDto[]> =>
    requestJson<SecurityAuditDto[]>(`${API_BASE}/permissions/audit?limit=${limit}`),

  listEventCatalog: (): Promise<EventCatalogDto[]> =>
    requestJson<EventCatalogDto[]>(`${API_BASE}/events/catalog`),

  listEventAudit: (limit = 100): Promise<EventAuditDto[]> =>
    requestJson<EventAuditDto[]>(`${API_BASE}/events/log?limit=${limit}`),

  publishPluginEvent: (id: string, generation: string, req: PublishEventRequest, signal: AbortSignal, lease?: string) =>
    requestJson<{ topic: string; delivered: number }>(`${API_BASE}/ui/plugins/${encodeURIComponent(id)}/events`, {
      method: 'POST', signal, headers: { 'x-agistack-plugin-generation': generation,
        ...(lease ? { 'x-agistack-ui-lease': lease } : {}) }, body: JSON.stringify(req),
    }),

  publishEvent: (req: PublishEventRequest): Promise<{ topic: string; delivered: number }> =>
    requestJson<{ topic: string; delivered: number }>(`${API_BASE}/events/publish`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  listRegisteredRoutes: (): Promise<RegisteredRouteDto[]> =>
    requestJson<RegisteredRouteDto[]>(`${API_BASE}/routes`),

  getPluginsOverview: async () => {
    const { data, headers } = await requestJsonWithHeaders<PluginOverviewDto>(
      `${API_BASE}/plugins`, { cache: 'no-store' },
    );
    return { ...data, patchRevision: readPatchRevision(headers) };
  },

  inspectPlugin: (req: PluginInspectRequest): Promise<PluginInspectDto> =>
    requestJson<PluginInspectDto>(`${API_BASE}/plugins/inspect`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  getBootstrapStatus: (signal?: AbortSignal): Promise<BootstrapStateDto> =>
    requestJson<BootstrapStateDto>(`${API_BASE}/plugins/bootstrap`, { cache: 'no-store', signal }),

  retryBootstrap: (): Promise<BootstrapStateDto> =>
    requestJson<BootstrapStateDto>(`${API_BASE}/plugins/bootstrap/retry`, {
      method: 'POST',
    }),

  listMarketPacks: (): Promise<MarketPackSummaryDto[]> =>
    requestJson<MarketPackSummaryDto[]>(`${API_BASE}/plugins/market/packs`, {
      cache: 'no-store',
    }),

  planMarketInstall: (specs: string[]): Promise<InstallPlanDto> =>
    requestJson<InstallPlanDto>(`${API_BASE}/plugins/market/plan`, {
      method: 'POST',
      body: JSON.stringify({ specs }),
    }),

  installPluginBatch: (req: PluginBatchInstallRequest): Promise<PluginBatchInstallResponseDto> =>
    requestJson<PluginBatchInstallResponseDto>(`${API_BASE}/plugins/install/batch`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  installPlugin: (req: PluginInstallRequestDto): Promise<PluginTaskDto> =>
    requestJson<PluginTaskDto>(`${API_BASE}/plugins/install`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  togglePlugin: (
    pluginId: string,
    req: Omit<PluginToggleRequest, 'cascade'> & { cascade?: boolean },
  ): Promise<PluginToggleResponse> =>
    requestJson<PluginToggleResponse>(
      `${API_BASE}/plugins/${encodeURIComponent(pluginId)}/toggle`,
      {
        method: 'POST',
        body: JSON.stringify({
          ...req,
          cascade: req.cascade ?? false,
        } satisfies PluginToggleRequest),
      },
    ),

  getPluginConfig: (pluginId: string): Promise<Record<string, unknown>> =>
    requestJson<Record<string, unknown>>(
      `${API_BASE}/plugins/${encodeURIComponent(pluginId)}/config`,
    ),

  getPluginConfigVersioned: (pluginId: string, signal?: AbortSignal) =>
    requestConfig(pluginId, { cache: 'no-store', signal }),

  updatePluginConfig: (pluginId: string, req: PluginConfigUpdateRequest) =>
    requestConfig(pluginId, { method: 'PUT', body: JSON.stringify(req) }, req.expected_patch_revision),

  patchPluginConfig: (pluginId: string, req: PluginConfigPatchRequest) =>
    requestConfig(pluginId, { method: 'PATCH', body: JSON.stringify(req) }, req.expected_patch_revision),

  updatePluginPermissions: (
    pluginId: string,
    req: UpdatePluginPermissionsRequest,
  ): Promise<UpdatePluginPermissionsResponse> =>
    requestJson<UpdatePluginPermissionsResponse>(
      `${API_BASE}/plugins/${encodeURIComponent(pluginId)}/permissions`,
      {
        method: 'PUT',
        body: JSON.stringify(req),
      },
    ),

  previewPluginRollback: (pluginId: string, revision: string, signal?: AbortSignal) =>
    requestJson<PluginUpdateReviewDto | null>(
      `${API_BASE}/plugins/${encodeURIComponent(pluginId)}/rollback/${encodeURIComponent(revision)}`,
      { method: 'GET', cache: 'no-store', signal },
    ),

  rollbackPlugin: (pluginId: string, revision: string, review?: PluginUpdateReviewDto): Promise<PluginTaskDto> =>
    requestJson<PluginTaskDto>(
      `${API_BASE}/plugins/${encodeURIComponent(pluginId)}/rollback/${encodeURIComponent(revision)}`,
      { method: 'POST', ...(review ? { body: JSON.stringify(review) } : {}) },
    ),

  updatePlugin: (pluginId: string, req?: PluginUpdateRequestDto): Promise<PluginTaskDto> =>
    requestJson<PluginTaskDto>(`${API_BASE}/plugins/${encodeURIComponent(pluginId)}/update`, {
      method: 'POST',
      ...(req ? { body: JSON.stringify(req) } : {}),
    }),

  checkPluginUpdates: (refresh = false): Promise<PluginUpdateCandidateDto[]> =>
    requestJson<PluginUpdateCandidateDto[]>(
      `${API_BASE}/plugins/updates${refresh ? '?refresh=true' : ''}`,
    ),

  previewPluginUpdates: (pluginIds: string[], signal?: AbortSignal): Promise<PluginUpdateReviewDto[]> =>
    requestJson<PluginUpdateReviewDto[]>(`${API_BASE}/plugins/updates/preview`, {
      method: 'POST', signal, body: JSON.stringify({ plugin_ids: pluginIds } satisfies PluginUpdatePreviewRequest),
    }),

  applyPluginUpdates: (
    selection?: string[] | Required<Pick<PluginBatchUpdateRequest, 'reviewed_updates'>>,
  ): Promise<PluginTaskDto[]> =>
    requestJson<PluginTaskDto[]>(`${API_BASE}/plugins/updates/apply`, {
      method: 'POST',
      ...(selection ? { body: JSON.stringify(Array.isArray(selection) ? { plugin_ids: selection } : selection) } : {}),
    }),

  listTrustedPublishers: (): Promise<TrustedPublisherDto[]> =>
    requestJson<TrustedPublisherDto[]>(`${API_BASE}/plugins/publishers`),

  addTrustedPublisher: (req: AddTrustedPublisherRequest): Promise<TrustedPublisherDto> =>
    requestJson<TrustedPublisherDto>(`${API_BASE}/plugins/publishers`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  removeTrustedPublisher: (keyId: string): Promise<{ key_id: string; removed: boolean }> =>
    requestJson<{ key_id: string; removed: boolean }>(
      `${API_BASE}/plugins/publishers/${encodeURIComponent(keyId)}`,
      { method: 'DELETE' },
    ),

  uninstallPlugin: (pluginId: string): Promise<PluginTaskDto> =>
    requestJson<PluginTaskDto>(`${API_BASE}/plugins/${encodeURIComponent(pluginId)}`, {
      method: 'DELETE',
    }),

  mintPluginAssetTicket: (pluginId: string, signal?: AbortSignal): Promise<void> =>
    requestJson<void>(
      `${API_BASE}/plugins/${encodeURIComponent(pluginId)}/asset-ticket`,
      {
        method: 'POST',
        credentials: 'same-origin',
        cache: 'no-store',
        redirect: 'error',
        signal,
      },
    ),

  listPluginTasks: (): Promise<PluginTaskDto[]> =>
    requestJson<PluginTaskDto[]>(`${API_BASE}/plugins/tasks`),

  cancelPluginTask: (taskId: string): Promise<PluginTaskDto> =>
    requestJson<PluginTaskDto>(
      `${API_BASE}/plugins/tasks/${encodeURIComponent(taskId)}/cancel`,
      { method: 'POST' },
    ),

  listMarketIndexes: (): Promise<MarketIndexConfigDto[]> =>
    requestJson<MarketIndexConfigDto[]>(`${API_BASE}/plugins/market/indexes`),

  replaceMarketIndexes: (indexes: MarketIndexConfigDto[]): Promise<MarketIndexConfigDto[]> =>
    requestJson<MarketIndexConfigDto[]>(`${API_BASE}/plugins/market/indexes`, {
      method: 'PUT',
      body: JSON.stringify(indexes),
    }),

  refreshMarketIndexes: (indexId?: string): Promise<MarketIndexRefreshResultDto[]> =>
    requestJson<MarketIndexRefreshResultDto[]>(`${API_BASE}/plugins/market/indexes/refresh`, {
      method: 'POST',
      body: JSON.stringify({ index_id: indexId }),
    }),

  searchPluginMarket: (opts?: {
    q?: string;
    category?: string;
    kind?: string;
    index_id?: string;
    sort?: string;
    installed_only?: boolean;
    updates_only?: boolean;
    refresh?: boolean;
    page?: number;
    page_size?: number;
  }): Promise<MarketSearchResponseDto> => {
    const params = new URLSearchParams();
    if (opts?.q) params.set('q', opts.q);
    if (opts?.category) params.set('category', opts.category);
    if (opts?.kind) params.set('kind', opts.kind);
    if (opts?.index_id) params.set('index_id', opts.index_id);
    if (opts?.sort) params.set('sort', opts.sort);
    if (opts?.installed_only) params.set('installed_only', 'true');
    if (opts?.updates_only) params.set('updates_only', 'true');
    if (opts?.refresh) params.set('refresh', 'true');
    if (opts?.page) params.set('page', String(opts.page));
    if (opts?.page_size) params.set('page_size', String(opts.page_size));
    const qs = params.toString();
    return requestJson<MarketSearchResponseDto>(
      `${API_BASE}/plugins/market/search${qs ? `?${qs}` : ''}`,
    );
  },

  listMarketVersions: (pluginId: string): Promise<MarketVersionDto[]> =>
    requestJson<MarketVersionDto[]>(
      `${API_BASE}/plugins/market/${encodeURIComponent(pluginId)}/versions`,
    ),

  listPluginExemptions: (): Promise<CompatibilityExemptionDto[]> =>
    requestJson<CompatibilityExemptionDto[]>(`${API_BASE}/plugins/exemptions`),

  setPluginExemption: (req: SetExemptionRequest): Promise<CompatibilityExemptionDto> =>
    requestJson<CompatibilityExemptionDto>(`${API_BASE}/plugins/exemptions`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  revokePluginExemption: (pluginId: string): Promise<{ plugin_id: string; revoked: boolean }> =>
    requestJson<{ plugin_id: string; revoked: boolean }>(
      `${API_BASE}/plugins/exemptions/${encodeURIComponent(pluginId)}`,
      { method: 'DELETE' },
    ),

  listPluginLogs: (opts?: {
    category?: string;
    level?: string;
    plugin_id?: string;
    limit?: number;
  }): Promise<PluginLogEntryDto[]> => {
    const params = new URLSearchParams();
    if (opts?.category) params.set('category', opts.category);
    if (opts?.level) params.set('level', opts.level);
    if (opts?.plugin_id) params.set('plugin_id', opts.plugin_id);
    if (opts?.limit) params.set('limit', String(opts.limit));
    const qs = params.toString();
    return requestJson<PluginLogEntryDto[]>(`${API_BASE}/plugins/logs${qs ? `?${qs}` : ''}`);
  },

  clearPluginLogs: (): Promise<{ cleared: boolean }> =>
    requestJson<{ cleared: boolean }>(`${API_BASE}/plugins/logs`, { method: 'DELETE' }),

  getPluginDiagnostics: (): Promise<PluginDiagnosticsDto> =>
    requestJson<PluginDiagnosticsDto>(`${API_BASE}/plugins/diagnostics`),

  replyClientSlotsInspect: (
    req: import('@/generated/ClientSlotsReplyRequest').ClientSlotsReplyRequest,
  ): Promise<{ accepted: boolean; request_id: string }> =>
    requestJson<{ accepted: boolean; request_id: string }>(`${API_BASE}/ui/client-slots/reply`, {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  listSessionPlugins: (sessionId: string) =>
    requestJson<{ session_id: string; plugins: import('@/generated/SessionPluginView').SessionPluginView[] }>(
      `${API_BASE}/ui/session-plugins/${encodeURIComponent(sessionId)}`,
    ),

  approveSessionPlugin: (
    sessionId: string,
    req: import('@/generated/SessionPluginDecisionRequest').SessionPluginDecisionRequest,
  ): Promise<Record<string, unknown>> =>
    requestJson<Record<string, unknown>>(
      `${API_BASE}/ui/session-plugins/${encodeURIComponent(sessionId)}/approve`,
      { method: 'POST', body: JSON.stringify(req) },
    ),

  denySessionPlugin: (
    sessionId: string,
    req: import('@/generated/SessionPluginDecisionRequest').SessionPluginDecisionRequest,
  ): Promise<Record<string, unknown>> =>
    requestJson<Record<string, unknown>>(
      `${API_BASE}/ui/session-plugins/${encodeURIComponent(sessionId)}/deny`,
      { method: 'POST', body: JSON.stringify(req) },
    ),

  reportSessionPluginRenderError: (
    sessionId: string,
    req: import('@/generated/SessionPluginRenderErrorRequest').SessionPluginRenderErrorRequest,
  ): Promise<{ recorded: boolean; session_id: string }> =>
    requestJson<{ recorded: boolean; session_id: string }>(
      `${API_BASE}/ui/session-plugins/${encodeURIComponent(sessionId)}/render-error`,
      { method: 'POST', body: JSON.stringify(req) },
    ),

  disposeSessionPlugins: (
    sessionId: string,
  ): Promise<{ session_id: string; disposed_count: number }> =>
    requestJson<{ session_id: string; disposed_count: number }>(
      `${API_BASE}/ui/session-plugins/${encodeURIComponent(sessionId)}/dispose`,
      { method: 'POST' },
    ),

  getGlobalNetworkPolicy: (): Promise<import('@/generated/GlobalNetworkPolicyDto').GlobalNetworkPolicyDto> =>
    requestJson<import('@/generated/GlobalNetworkPolicyDto').GlobalNetworkPolicyDto>(
      `${API_BASE}/security/network-policy`,
      { cache: 'no-store' },
    ),

  updateGlobalNetworkPolicy: (
    req: import('@/generated/UpdateGlobalNetworkPolicyRequest').UpdateGlobalNetworkPolicyRequest,
  ): Promise<import('@/generated/GlobalNetworkPolicyDto').GlobalNetworkPolicyDto> =>
    requestJson<import('@/generated/GlobalNetworkPolicyDto').GlobalNetworkPolicyDto>(
      `${API_BASE}/security/network-policy`,
      { method: 'PUT', body: JSON.stringify(req) },
    ),

  testGlobalNetworkPolicy: (
    req: import('@/generated/TestGlobalNetworkPolicyRequest').TestGlobalNetworkPolicyRequest,
  ): Promise<import('@/generated/TestGlobalNetworkPolicyResponse').TestGlobalNetworkPolicyResponse> =>
    requestJson<import('@/generated/TestGlobalNetworkPolicyResponse').TestGlobalNetworkPolicyResponse>(
      `${API_BASE}/security/network-policy/test`,
      { method: 'POST', body: JSON.stringify(req) },
    ),
};
