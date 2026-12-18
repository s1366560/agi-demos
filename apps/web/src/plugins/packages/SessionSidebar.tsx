import type { ClientPluginViewProps } from '@agistack/plugin-ui-sdk';
import { usePackageBindings } from './composition';

export function SessionSidebar({ sdk, host }: ClientPluginViewProps) {
  // The workspace provider encloses this widget whenever its package is available.
  const { agent, workspace } = usePackageBindings();
  if (!agent) return null;
  const navigation = agent.useSessionNavigation(sdk);
  const runtime = workspace?.useWorkspaceRuntime();
  return workspace && runtime ? <div data-plugin="agistack.dev-workspace" style={{ display: 'contents' }}>
    <workspace.WorkspaceTreeSidebar navigation={navigation} host={host} />
  </div> : <agent.SessionNavigator
    sdk={sdk} actions={navigation} openChat={() => host.onNavigateView('agistack.agent-runtime:chat')} />;
}
