import { PLUGIN_IDS, pluginFetch } from '@/services/httpBase';
import type { CapabilitiesStatusDto } from '@/generated/CapabilitiesStatusDto';

/**
 * Aggregates optional sibling plugin `/status` endpoints into `CapabilitiesStatusDto`,
 * degrading gracefully when individual plugins are disabled.
 */
export async function fetchCapabilitiesStatus(
  active: (id: string) => boolean,
  signal: AbortSignal,
): Promise<CapabilitiesStatusDto> {
  signal.throwIfAborted();
  const status = <T>(id: string, path: string) => active(id) ? pluginFetch<T>(id, path, { signal }).catch(() => null) : null;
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
    status<{ mounted?: boolean; connected?: boolean }>(PLUGIN_IDS.CUA, '/status'),
  ]);
  signal.throwIfAborted();
  const connectedCua = cua?.mounted === true && cua.connected === true;
  const dynamic_providers: string[] = [];
  if (lsp?.active) dynamic_providers.push('lsp');
  if (browser?.connected) dynamic_providers.push('browser');
  if (connectedCua) dynamic_providers.push('cua');
  return {
    lsp_active: Boolean(lsp?.active),
    lsp_language: lsp?.language ?? null,
    lsp_command: lsp?.command ?? null,
    detected_languages: lsp?.detected_languages ?? [],
    docker_available: Boolean(tools?.docker_available),
    sandbox_backend: tools?.sandbox_backend ?? 'local',
    browser_mounted: Boolean(browser?.connected),
    cua_mounted: connectedCua,
    vector_index_enabled: active(PLUGIN_IDS.MEMORY_GRAPH),
    dynamic_providers,
  };
}
