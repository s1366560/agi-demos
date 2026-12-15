import { useMemo } from 'react';
import { WorkspaceProvider as WorkspaceRuntime } from '@agistack/dev-workspace-ui/runtime';
import type { ClientPluginProviderProps } from '@agistack/plugin-ui-sdk';
import { useWorkspaceStore } from './workspaceStore';

export { useWorkspaceRuntime } from '@agistack/dev-workspace-ui/runtime';

export function WorkspaceProvider(props: ClientPluginProviderProps) {
  const bridge = window.agistackDesktop;
  const desktop = useMemo(() => bridge && ({
    onWorkspacePicked: bridge.onWorkspacePicked,
    onFoldersAdded: bridge.onFoldersAdded,
  }), [bridge]);
  return <WorkspaceRuntime {...props} store={useWorkspaceStore} desktop={desktop} />;
}
