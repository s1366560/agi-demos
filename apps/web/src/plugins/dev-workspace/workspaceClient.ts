import { normalizeWorkspaceInfo } from '@/components/workspace/workspaceUtils';
import { resolvePluginRoutes } from '@/plugins/pluginRoutesFallback';
import { PLUGIN_IDS } from '@/services/httpBase';

import type { AddWorkspaceFolderRequest } from '@/generated/AddWorkspaceFolderRequest';
import type { DirectoryListResponse } from '@/generated/DirectoryListResponse';
import type { FileContentResponse } from '@/generated/FileContentResponse';
import type { SwitchWorkspaceRequest } from '@/generated/SwitchWorkspaceRequest';
import type { SwitchWorkspaceResponse } from '@/generated/SwitchWorkspaceResponse';
import type { UpdateWorkspaceFoldersRequest } from '@/generated/UpdateWorkspaceFoldersRequest';
import type { WorkspaceInfoDto } from '@/generated/WorkspaceInfoDto';
import type { PluginUiSdk } from '@/host/PluginUiSdk';

function createWorkspaceClient(sdk?: PluginUiSdk) {
  const routes = resolvePluginRoutes(PLUGIN_IDS.DEV_WORKSPACE, sdk);
  return {
    getWorkspaceInfo: () => routes.fetch<WorkspaceInfoDto>('/workspace'),

    async switchWorkspace(req: SwitchWorkspaceRequest): Promise<SwitchWorkspaceResponse> {
      const raw = await routes.fetch<WorkspaceInfoDto>('/workspace/switch', {
        method: 'POST',
        body: JSON.stringify(req),
      });
      return {
        skills_count: 0,
        workflows_count: 0,
        rules_count: 0,
        lsp_active: false,
        lsp_language: null,
        ...raw,
        ...normalizeWorkspaceInfo(raw),
      };
    },

    addWorkspaceFolder: (req: AddWorkspaceFolderRequest) =>
      routes.fetch<WorkspaceInfoDto>('/workspace/folders', {
        method: 'POST',
        body: JSON.stringify(req),
      }),

    removeWorkspaceFolder(path: string, workspaceRoot?: string) {
      const params = new URLSearchParams({ path });
      if (workspaceRoot) params.set('workspace_root', workspaceRoot);
      return routes.fetch<WorkspaceInfoDto>(`/workspace/folders?${params}`, { method: 'DELETE' });
    },

    updateWorkspaceFolders: (req: UpdateWorkspaceFoldersRequest) =>
      routes.fetch<WorkspaceInfoDto>('/workspace/folders', {
        method: 'PUT',
        body: JSON.stringify(req),
      }),

    listDirectory(path?: string, showHidden = false) {
      const params = new URLSearchParams();
      if (path) params.set('path', path);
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
export const workspaceClient = createWorkspaceClient();

export function resolveWorkspaceClient(sdk?: PluginUiSdk) {
  return sdk ? createWorkspaceClient(sdk) : workspaceClient;
}
