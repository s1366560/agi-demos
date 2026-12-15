import { createWorkspaceClient } from '@agistack/dev-workspace-ui/runtime';
import { useWorkspaceStore } from './workspaceStore';
import { resolvePluginRoutes } from '@/plugins/pluginRoutesFallback';
import { PLUGIN_IDS } from '@/services/httpBase';

import type { DirectoryListResponse } from '@/generated/DirectoryListResponse';
import type { FileContentResponse } from '@/generated/FileContentResponse';
import type { PluginUiSdk } from '@/host/PluginUiSdk';

function createFileClient(sdk?: PluginUiSdk) {
  const routes = resolvePluginRoutes(PLUGIN_IDS.DEV_WORKSPACE, sdk);
  return {
    ...createWorkspaceClient(sdk ?? { pluginId: PLUGIN_IDS.DEV_WORKSPACE, routes }, useWorkspaceStore),
    routes,
    listDirectory(path?: string, showHidden = false, folderRoot?: string) {
      const params = new URLSearchParams();
      if (folderRoot) params.set('folder_root', folderRoot);
      if (path && path !== folderRoot) params.set('path', path);
      if (showHidden) params.set('show_hidden', 'true');
      return routes.fetch<DirectoryListResponse>(`/fs/list${params.size ? `?${params}` : ''}`);
    },

    readWorkspaceFileContent(path: string, folderRoot?: string) {
      const params = new URLSearchParams({ path });
      if (folderRoot) params.set('folder_root', folderRoot);
      return routes.fetch<FileContentResponse>(`/files/content?${params}`);
    },
  };
}

// Sibling views use the dev-workspace route namespace, never the Agent SDK's namespace.
export const workspaceClient = createFileClient();

export function resolveWorkspaceClient(sdk?: PluginUiSdk) {
  return sdk ? createFileClient(sdk) : workspaceClient;
}
