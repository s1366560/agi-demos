import { lazy } from 'react';
import type { ClientPluginViewComponent, ClientPluginViewProps } from '@agistack/plugin-ui-sdk';
import { PackageRecovery } from './RecoveryProvider';

import { usePackageBindings } from './composition';

export function WorkflowContribution() {
  const Panel = usePackageBindings().workflows?.WorkflowPanel;
  return Panel ? <Panel /> : null;
}

const McpView = lazy(() => import('./McpView').then(m => ({ default: m.McpView })));

/** Bind shell-owned ports to the already authorized ESM component. */
export function ClientView({ Component, id, ...props }: ClientPluginViewProps & {
  Component: ClientPluginViewComponent; id: string; config?: unknown;
}) {
  const { bot } = usePackageBindings();
  switch (id) {
    case 'agistack.bot:workspace': {
      const recovery = bot?.RecoveryProvider;
      return <PackageRecovery sdk={props.sdk} Provider={recovery} scoped={false}>
        <Component {...props} {...{ pickWorkspace: window.agistackDesktop?.pickWorkspace }} />
      </PackageRecovery>;
    }
    case 'agistack.mcp:mcp':
      return <div className="workspace-body"><McpView sdk={props.sdk}
        Panel={Component as typeof import('@agistack/mcp-ui').McpSettingsPanel} /></div>;
    case 'agistack.orchestration:schedules':
      return <div className="workspace-body"><Component {...props} {...{ children: <WorkflowContribution /> }} /></div>;
    case 'agistack.dev-workspace:terminal':
    case 'agistack.memory-graph:memory':
    case 'agistack.subagent-team:team':
      return <div className="workspace-body"><Component {...props} /></div>;
    default:
      return <Component {...props} />;
  }
}
