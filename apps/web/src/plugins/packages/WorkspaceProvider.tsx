import { usePackageBindings } from './composition';
import { activeSession } from '@agistack/agent-runtime-ui/scope';
import { useMemo, useSyncExternalStore, type ReactNode } from 'react';
import { useMcpCommands } from '@agistack/mcp-ui/provider';
import {
  createFileClient, WorkspacePortsProvider, MountedWorkspaceProvider,
  type WorkspacePorts,
} from '@agistack/dev-workspace-ui/runtime';
import type { ClientPluginProviderProps, PluginUiSdk } from '@agistack/plugin-ui-sdk';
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
  const source = bindings.agent?.activeSession ?? activeSession;
  const summary = useSyncExternalStore(source.subscribe, () => source.getWorkspaceSummary?.());
  const client = useMemo(() => files ?? createFiles(sdk), [files,createFiles,sdk]);
  const ports = useMemo<WorkspacePorts>(() => ({
    mcp, files: client,
    sessionWorkspace: summary && {
      session_id: summary.session_id, workspace_root: summary.workspace_root,
      workspace_binding: structuredClone(summary.workspace_binding),
    },
    terminal: (id, receive, status, sessionId) => new AgiStackTerminalWsClient(id, receive, status, sdk.routes.wsUrl, sessionId),
    pickWorkspace: desktop?.pickWorkspace,
    pickWorkspaceFolders: desktop?.pickWorkspaceFolders,
    openPathInApp: desktop?.openPathInApp,
    openFolder: (session, folderRoot, title) => {
      if ((sdk.scope.getSnapshot().sessionId ?? 'default') !== session) return;
      sdk.rightbar?.openResource({
        entryId: sdk.pluginId + ':files', contentId: 'guide', title, params: { folderRoot },
      });
    },
  }), [sdk, mcp, client, desktop, summary]);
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
