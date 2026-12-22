import { lazy } from 'react';
import type { ClientPluginViewComponent, ClientPluginViewProps } from '@agistack/plugin-ui-sdk';
import { SlotHost } from '@/slots/SlotRegistry';
import { PackageRecovery } from './RecoveryProvider';
import { usePackageBindings } from './composition';

const McpView = lazy(() => import('./McpView').then(m => ({ default: m.McpView })));

const WORKSPACE_BODY_VIEWS = new Set([
  'agistack.dev-workspace:terminal',
  'agistack.memory-graph:memory',
  'agistack.orchestration:schedules',
  'agistack.subagent-team:team',
]);

/** Bind shell-owned ports to the already authorized ESM component. */
export function ClientView({ Component, id, version, ...props }: ClientPluginViewProps & {
  Component: ClientPluginViewComponent; id: string; config?: unknown; version?: string;
}) {
  const { bot } = usePackageBindings();
  if (id === 'agistack.bot:workspace') {
    const recovery = bot?.RecoveryProvider;
    return <PackageRecovery sdk={props.sdk} Provider={recovery} scoped={false}>
      <Component {...props} {...{ pickWorkspace: window.agistackDesktop?.pickWorkspace }} />
    </PackageRecovery>;
  }
  if (id === 'agistack.mcp:mcp') {
    return <div className="workspace-body"><McpView sdk={props.sdk}
      Panel={Component as typeof import('@agistack/mcp-ui').McpSettingsPanel} /></div>;
  }
  if (WORKSPACE_BODY_VIEWS.has(id)) {
    // Schedules owns this outlet since 0.3.6. Older signed builds and hosts
    // without graph versions expect the shell to supply it as a child.
    const legacy = id === 'agistack.orchestration:schedules' &&
      (version === undefined || /^0\.(?:2\.\d+|3\.[0-5])(?:[-+]|$)/.test(version))
      ? { children: <SlotHost name="orchestration.workflows" props={{}} /> } : undefined;
    return <div className="workspace-body"><Component {...props} {...legacy} /></div>;
  }
  return <Component {...props} />;
}
