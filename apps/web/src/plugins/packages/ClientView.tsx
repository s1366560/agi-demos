import { lazy } from 'react';
import type { ClientPluginViewComponent, ClientPluginViewProps } from '@agistack/plugin-ui-sdk';
import { SlotHost } from '@/slots/SlotRegistry';
import { PackageRecovery } from './RecoveryProvider';
import { usePackageBindings } from './composition';

const McpView = lazy(() => import('./McpView').then(m => ({ default: m.McpView })));

const PLUGIN_CHILD_SLOT: Readonly<Record<string, string>> = {
  'agistack.orchestration': 'orchestration.workflows',
};

const WORKSPACE_BODY_VIEWS = new Set([
  'agistack.dev-workspace:terminal',
  'agistack.memory-graph:memory',
  'agistack.subagent-team:team',
]);

/** Bind shell-owned ports to the already authorized ESM component. */
export function ClientView({ Component, id, ...props }: ClientPluginViewProps & {
  Component: ClientPluginViewComponent; id: string; config?: unknown;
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
  const childSlot = PLUGIN_CHILD_SLOT[props.sdk.pluginId];
  if (childSlot) {
    return (
      <div className="workspace-body">
        <Component {...props} {...{ children: <SlotHost name={childSlot} props={{}} /> }} />
      </div>
    );
  }
  if (WORKSPACE_BODY_VIEWS.has(id)) {
    return <div className="workspace-body"><Component {...props} /></div>;
  }
  return <Component {...props} />;
}
