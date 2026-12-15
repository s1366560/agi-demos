import { PLUGIN_IDS, pluginFetch, pluginRouteUrl } from '@/services/httpBase';

import type { CapabilitiesStatusDto } from '@/generated/CapabilitiesStatusDto';
import type { PluginUiSdk } from '@/host/PluginUiSdk';

export type PluginRoutesApi = Pick<PluginUiSdk['routes'], 'url' | 'fetch'>;

/**
 * Resolves the strictly scoped `routes` helper for a frontend plugin view.
 * Always prefers the Host-injected `sdk.routes` in production, falling back to
 * scoped `pluginFetch` / `pluginRouteUrl` only when a component is rendered
 * standalone in isolated unit tests without a Host shell.
 */
export function resolvePluginRoutes(pluginId: string, sdk?: PluginUiSdk): PluginRoutesApi {
  if (sdk) {
    return sdk.routes;
  }
  return {
    url: (relativePath) => pluginRouteUrl(pluginId, relativePath),
    fetch: <T = unknown>(relativePath: string, init?: RequestInit) =>
      pluginFetch<T>(pluginId, relativePath, init),
  };
}

/**
 * Aggregates optional sibling plugin `/status` endpoints into `CapabilitiesStatusDto`,
 * degrading gracefully when individual plugins are disabled.
 */
export async function fetchCapabilitiesStatus(active: (id: string) => boolean = () => true): Promise<CapabilitiesStatusDto> {
  const status = <T>(id: string, path: string) => active(id) ? pluginFetch<T>(id, path).catch(() => null) : null;
  const [lsp, tools, browser, cua] = await Promise.all([
    status<{
      active?: boolean;
      language?: string | null;
      command?: string | null;
      detected_languages?: string[];
    }>(PLUGIN_IDS.LSP, '/status'),
    status<{ sandbox_backend?: string; docker_available?: boolean }>(
      PLUGIN_IDS.TOOLS_WORKSPACE,
      '/status',
    ),
    status<{ connected?: boolean }>(PLUGIN_IDS.BROWSER, '/status'),
    status<{ mounted?: boolean }>(PLUGIN_IDS.CUA, '/status'),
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
}
