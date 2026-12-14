import { normalizeWorkspaceInfo } from '@/components/workspace/workspaceUtils';
import { useWorkspaceStore } from '@/plugins/dev-workspace/workspaceStore';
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
  if (sdk && sdk.pluginId !== PLUGIN_IDS.DEV_WORKSPACE) {
    throw new Error('Dev Workspace SDK required');
  }
  const routes = resolvePluginRoutes(PLUGIN_IDS.DEV_WORKSPACE, sdk);
  function mutate(path: string, method: string, req?: object) {
    const { epoch, workspaceInfo } = useWorkspaceStore.getState();
    const expected = workspaceInfo?.revision;
    const current = () => epoch === useWorkspaceStore.getState().epoch;
    const target = method === 'DELETE' && expected != null ? path + '&revision=' + expected : path;
    return routes.fetch<WorkspaceInfoDto>(target, {
      method, ...(req && { body: JSON.stringify({ revision: expected, ...req }) }),
    }).then((next) => {
      if (!current()) throw new Error('Workspace provider changed');
      useWorkspaceStore.getState().setWorkspaceInfo(next);
      return next;
    }).catch(async (err) => {
      if (!current()) throw err;
      const fresh = await routes.fetch<WorkspaceInfoDto>('/workspace').catch(() => null);
      if (current() && fresh) useWorkspaceStore.getState().setWorkspaceInfo(fresh);
      throw err;
    });
  }
  return {
    routes,
    async getWorkspaceInfo() {
      const { epoch } = useWorkspaceStore.getState();
      const next = await routes.fetch<WorkspaceInfoDto>('/workspace');
      if (epoch !== useWorkspaceStore.getState().epoch) throw new Error('Workspace provider changed');
      return next;
    },

    async switchWorkspace(req: SwitchWorkspaceRequest): Promise<SwitchWorkspaceResponse> {
      const raw = await mutate('/workspace/switch', 'POST', req);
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
      mutate('/workspace/folders', 'POST', req),

    removeWorkspaceFolder(path: string, workspaceRoot?: string) {
      const params = new URLSearchParams({ path });
      if (workspaceRoot) params.set('workspace_root', workspaceRoot);
      return mutate(`/workspace/folders?${params}`, 'DELETE');
    },

    updateWorkspaceFolders: (req: UpdateWorkspaceFoldersRequest) =>
      mutate('/workspace/folders', 'PUT', req),

    removeRecent(path: string) {
      return mutate(`/workspace/recent?${new URLSearchParams({ path })}`, 'DELETE');
    },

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
export const workspaceClient = createWorkspaceClient();

export function resolveWorkspaceClient(sdk?: PluginUiSdk) {
  return sdk ? createWorkspaceClient(sdk) : workspaceClient;
}
