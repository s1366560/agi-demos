import { useMemo, type ReactNode } from 'react';
import { useMcpCommands } from '@agistack/mcp-ui/provider';
import {
  createFileClient, WorkspacePortsProvider, MountedWorkspaceProvider,
  type WorkspacePorts,
} from '@agistack/dev-workspace-ui/runtime';
import type { ClientPluginProviderProps, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useRightbarStore } from '@/host/rightbar/dockStore';
import { AgiStackTerminalWsClient } from '@/services/httpBase';

export function WorkspaceBindings({ sdk, children, files }: {
  sdk: PluginUiSdk;
  children: ReactNode;
  files?: ReturnType<typeof createFileClient>;
}) {
  const mcp = useMcpCommands();
  const desktop = window.agistackDesktop;
  const ports = useMemo<WorkspacePorts>(() => ({
    mcp, files: files ?? createFileClient(sdk),
    terminal: (id, receive, status) => new AgiStackTerminalWsClient(id, receive, status, sdk.routes.wsUrl),
    pickWorkspace: desktop?.pickWorkspace,
    pickWorkspaceFolders: desktop?.pickWorkspaceFolders,
    openPathInApp: desktop?.openPathInApp,
    openFolder: (session, folderRoot, title) => useRightbarStore.getState().openTab(session, {
      id: 'tab:files', kind: 'files', title, closable: false, params: { folderRoot },
    }),
  }), [sdk, mcp, files, desktop]);
  return <WorkspacePortsProvider value={ports}>{children}</WorkspacePortsProvider>;
}

export function WorkspaceProvider(props: ClientPluginProviderProps) {
  const bridge = window.agistackDesktop;
  const desktop = useMemo(() => bridge && ({
    onWorkspacePicked: bridge.onWorkspacePicked,
    onFoldersAdded: bridge.onFoldersAdded,
  }), [bridge]);
  return <MountedWorkspaceProvider {...props} desktop={desktop}>
    <WorkspaceBindings sdk={props.sdk}>{props.children}</WorkspaceBindings>
  </MountedWorkspaceProvider>;
}
