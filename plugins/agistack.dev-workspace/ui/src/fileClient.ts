import { createWorkspaceClient } from './workspaceClient';
import { useWorkspaceStore } from './activeWorkspace';

import type { DirectoryListResponse } from '@agistack/dev-workspace-contracts/generated/DirectoryListResponse';
import type { FileContentResponse } from '@agistack/dev-workspace-contracts/generated/FileContentResponse';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

export function createFileClient(sdk: PluginUiSdk) {
  const { routes } = sdk;
  return {
    ...createWorkspaceClient(sdk, useWorkspaceStore),
    routes,
    listDirectory(path?: string, showHidden = false, folderRoot?: string, sessionId?: string | null) {
      const params = new URLSearchParams();
      if (sessionId) params.set('session_id', sessionId);
      if (folderRoot) params.set('folder_root', folderRoot);
      if (path && path !== folderRoot) params.set('path', path);
      if (showHidden) params.set('show_hidden', 'true');
      return routes.fetch<DirectoryListResponse>(`/fs/list${params.size ? `?${params}` : ''}`);
    },

    readWorkspaceFileContent(path: string, folderRoot?: string, sessionId?: string | null) {
      const params = new URLSearchParams({ path });
      if (sessionId) params.set('session_id', sessionId);
      if (folderRoot) params.set('folder_root', folderRoot);
      return routes.fetch<FileContentResponse>(`/files/content?${params}`);
    },
  };
}
