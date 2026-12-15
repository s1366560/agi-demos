import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { normalizeWorkspaceInfo } from './workspaceUtils';
import type { WorkspaceStore } from './workspaceStore';
import type { AddWorkspaceFolderRequest } from '@agistack/dev-workspace-contracts/generated/AddWorkspaceFolderRequest';
import type { SwitchWorkspaceRequest } from '@agistack/dev-workspace-contracts/generated/SwitchWorkspaceRequest';
import type { SwitchWorkspaceResponse } from '@agistack/dev-workspace-contracts/generated/SwitchWorkspaceResponse';
import type { UpdateWorkspaceFoldersRequest } from '@agistack/dev-workspace-contracts/generated/UpdateWorkspaceFoldersRequest';
import type { WorkspaceInfoDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceInfoDto';

type WorkspaceSdk = Pick<PluginUiSdk, 'pluginId'> & {
  readonly routes: Pick<PluginUiSdk['routes'], 'fetch'>;
};

export const WORKSPACE_PLUGIN_ID = 'agistack.dev-workspace';

export function createWorkspaceClient(sdk: WorkspaceSdk, store: WorkspaceStore) {
  if (sdk.pluginId !== WORKSPACE_PLUGIN_ID) throw new Error('Dev Workspace SDK required');
  const { routes } = sdk;

  function mutate(path: string, method: string, req?: object) {
    const { epoch, workspaceInfo } = store.getState();
    const expected = workspaceInfo?.revision;
    const current = () => epoch === store.getState().epoch;
    const target = method === 'DELETE' && expected != null ? path + '&revision=' + expected : path;
    return routes.fetch<WorkspaceInfoDto>(target, {
      method, ...(req && { body: JSON.stringify({ revision: expected, ...req }) }),
    }).then((next) => {
      if (!current()) throw new Error('Workspace provider changed');
      store.getState().setWorkspaceInfo(next);
      return next;
    }).catch(async (err) => {
      if (!current()) throw err;
      const fresh = await routes.fetch<WorkspaceInfoDto>('/workspace').catch(() => null);
      if (current() && fresh) store.getState().setWorkspaceInfo(fresh);
      throw err;
    });
  }
  return {
    async getWorkspaceInfo() {
      const { epoch } = store.getState();
      const next = await routes.fetch<WorkspaceInfoDto>('/workspace');
      if (epoch !== store.getState().epoch) throw new Error('Workspace provider changed');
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
  };
}

export type WorkspaceClient = ReturnType<typeof createWorkspaceClient>;
