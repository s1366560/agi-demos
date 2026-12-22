import { lazy } from 'react';
import type { ClientPluginViewComponent, ClientPluginViewProps } from '@agistack/plugin-ui-sdk';

const McpView = lazy(() => import('./McpView').then(m => ({ default: m.McpView })));

const WORKSPACE_BODY_VIEWS = new Set([
  'agistack.dev-workspace:terminal',
  'agistack.memory-graph:memory',
  'agistack.subagent-team:team',
  'agistack.orchestration:schedules',
]);

/** Bind shell-owned ports to the already authorized ESM component. */
export function ClientView({ Component, id, ...props }: ClientPluginViewProps & {
  Component: ClientPluginViewComponent; id: string; config?: unknown;
}) {
  if (id === 'agistack.mcp:mcp') {
    return <div className="workspace-body"><McpView sdk={props.sdk}
      Panel={Component as typeof import('@agistack/mcp-ui').McpSettingsPanel} /></div>;
  }
  if (WORKSPACE_BODY_VIEWS.has(id)) {
    return <div className="workspace-body"><Component {...props} /></div>;
  }
  return <Component {...props} />;
}
