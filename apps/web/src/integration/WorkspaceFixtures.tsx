import { usePackageBindings } from '@/plugins/packages/composition';
import { useMemo, useSyncExternalStore, type ReactNode } from 'react';
import type { createFileClient, WorkspacePorts } from '@agistack/dev-workspace-ui/runtime';
import type { ClientPluginProviderProps, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { AgiStackTerminalWsClient } from '@/services/httpBase';
import { mcpCommands } from '@/plugins/packages/McpCommands';

const noSession = () => () => {};

export function WorkspaceBindings({ sdk, children, files }: {
  sdk: PluginUiSdk;
  children: ReactNode;
  files?: ReturnType<typeof createFileClient>;
}) {
  const { workspace, agent, mcpSdk, pages } = usePackageBindings();
  if (!workspace || !('WorkspacePortsProvider' in workspace)) return children;
  const lease = pages?.get('agistack.mcp');
  const generation = useSyncExternalStore(mcpSdk?.scope.subscribe ?? noSession,
    () => mcpSdk?.scope.getSnapshot().capabilityGeneration);
  const mcp = useMemo(() => mcpCommands(sdk.pluginId, mcpSdk, lease), [sdk.pluginId, mcpSdk, lease, generation]);
  const { WorkspacePortsProvider: Ports, createFileClient: createFiles } = workspace;
  const desktop = window.agistackDesktop;
  const source = agent?.activeSession;
  const summary = useSyncExternalStore(source?.subscribe ?? noSession, () => source?.getWorkspaceSummary?.());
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
  const workspace = usePackageBindings().workspace;
  const Provider = workspace && 'MountedWorkspaceProvider' in workspace && workspace.MountedWorkspaceProvider;
  const bridge = window.agistackDesktop;
  const desktop = useMemo(() => bridge && ({
    onWorkspacePicked: bridge.onWorkspacePicked,
    onFoldersAdded: bridge.onFoldersAdded,
  }), [bridge]);
  if (!Provider) return props.children;
  return <Provider {...props} desktop={desktop}>
    <WorkspaceBindings sdk={props.sdk}>{props.children}</WorkspaceBindings>
  </Provider>;
}
