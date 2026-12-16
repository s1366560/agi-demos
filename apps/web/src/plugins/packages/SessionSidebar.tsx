import { lazy } from 'react';
import { SessionNavigator, useSessionNavigation } from '@agistack/agent-runtime-ui/navigation';
import { useWorkspaceRuntime } from '@agistack/dev-workspace-ui/runtime';
import type { ClientPluginViewProps } from '@agistack/plugin-ui-sdk';

const Tree = lazy(() => import('@agistack/dev-workspace-ui/sidebar').then(m => ({ default: m.WorkspaceTreeSidebar })));

export function SessionSidebar({ sdk, host }: ClientPluginViewProps) {
  const workspace = useWorkspaceRuntime();
  const navigation = useSessionNavigation(sdk);
  return workspace ? <Tree navigation={navigation} host={host} /> : <SessionNavigator
    sdk={sdk} actions={navigation} openChat={() => host.onNavigateView('agistack.agent-runtime:chat')} />;
}
