import { usePackageBindings } from './composition';
import { lazy } from 'react';
import { SessionNavigator, useSessionNavigation } from '@agistack/agent-runtime-ui/navigation';
import { useWorkspaceRuntime } from '@agistack/dev-workspace-ui/runtime';
import type { ClientPluginViewProps } from '@agistack/plugin-ui-sdk';

const Tree = lazy(() => import('@agistack/dev-workspace-ui/sidebar').then(m => ({ default: m.WorkspaceTreeSidebar })));

export function SessionSidebar({ sdk, host }: ClientPluginViewProps) {
  const bindings = usePackageBindings();
  const useWorkspace = bindings.workspace?.useWorkspaceRuntime ?? useWorkspaceRuntime;
  const useNavigation = bindings.agent?.useSessionNavigation ?? useSessionNavigation;
  const Navigator = bindings.agent?.SessionNavigator ?? SessionNavigator;
  const WorkspaceTree = bindings.workspace?.WorkspaceTreeSidebar ?? Tree;
  const workspace = useWorkspace();
  const navigation = useNavigation(sdk);
  return workspace ? <div data-plugin="agistack.dev-workspace" style={{ display: 'contents' }}>
    <WorkspaceTree navigation={navigation} host={host} />
  </div> : <Navigator
    sdk={sdk} actions={navigation} openChat={() => host.onNavigateView('agistack.agent-runtime:chat')} />;
}
