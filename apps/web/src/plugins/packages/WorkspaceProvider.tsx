import { usePackageBindings } from './composition';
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
  const bindings = usePackageBindings();
  const useCommands = bindings.mcp?.useMcpCommands ?? useMcpCommands;
  const mcp = useCommands();
  const Ports = bindings.workspace?.WorkspacePortsProvider ?? WorkspacePortsProvider;
  const createFiles = bindings.workspace?.createFileClient ?? createFileClient;
  const desktop = window.agistackDesktop;
  const ports = useMemo<WorkspacePorts>(() => ({
    mcp, files: files ?? createFiles(sdk),
    terminal: (id, receive, status) => new AgiStackTerminalWsClient(id, receive, status, sdk.routes.wsUrl),
    pickWorkspace: desktop?.pickWorkspace,
    pickWorkspaceFolders: desktop?.pickWorkspaceFolders,
    openPathInApp: desktop?.openPathInApp,
    openFolder: (session, folderRoot, title) => useRightbarStore.getState().openTab(session, {
      id: 'tab:files', kind: 'files', title, closable: false, params: { folderRoot },
    }),
  }), [sdk, mcp, files, desktop, createFiles]);
  return <Ports value={ports}>{children}</Ports>;
}

export function WorkspaceProvider(props: ClientPluginProviderProps) {
  const Provider = usePackageBindings().workspace?.MountedWorkspaceProvider ?? MountedWorkspaceProvider;
  const bridge = window.agistackDesktop;
  const desktop = useMemo(() => bridge && ({
    onWorkspacePicked: bridge.onWorkspacePicked,
    onFoldersAdded: bridge.onFoldersAdded,
  }), [bridge]);
  return <Provider {...props} desktop={desktop}>
    <WorkspaceBindings sdk={props.sdk}>{props.children}</WorkspaceBindings>
  </Provider>;
}
