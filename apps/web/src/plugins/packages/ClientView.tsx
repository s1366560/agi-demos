import { lazy } from 'react';
import type { ClientPluginViewComponent, ClientPluginViewProps } from '@agistack/plugin-ui-sdk';
import { PackageRecovery } from './RecoveryProvider';

const WorkflowPanel = lazy(() => import('@agistack/workflows-ui').then(m => ({ default: m.WorkflowPanel })));
const McpView = lazy(() => import('./McpView').then(m => ({ default: m.McpView })));

/** Bind shell-owned ports to the already authorized ESM component. */
export function ClientView({ Component, id, module, ...props }: ClientPluginViewProps & {
  Component: ClientPluginViewComponent; id: string; module?: object; config?: unknown;
}) {
  switch (id) {
    case 'agistack.bot:workspace': {
      const recovery = (module as typeof import('@agistack/bot-ui'))?.RecoveryProvider;
      return <PackageRecovery sdk={props.sdk} Provider={recovery}>
        <Component {...props} {...{ pickWorkspace: window.agistackDesktop?.pickWorkspace }} />
      </PackageRecovery>;
    }
    case 'agistack.mcp:mcp':
      return <div className="workspace-body"><McpView sdk={props.sdk}
        Panel={Component as typeof import('@agistack/mcp-ui').McpSettingsPanel} /></div>;
    case 'agistack.orchestration:schedules':
      return <div className="workspace-body"><Component {...props} {...{ children: <WorkflowPanel /> }} /></div>;
    case 'agistack.dev-workspace:terminal':
    case 'agistack.memory-graph:memory':
    case 'agistack.subagent-team:team':
      return <div className="workspace-body"><Component {...props} /></div>;
    default:
      return <Component {...props} />;
  }
}
