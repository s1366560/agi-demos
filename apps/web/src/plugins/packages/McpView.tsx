import { useCallback } from 'react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { SlotHost } from '@/slots/SlotRegistry';
import { usePackageBindings } from './composition';

export function McpView({ sdk, Panel }: {
  sdk: PluginUiSdk; Panel: typeof import('@agistack/mcp-ui').McpSettingsPanel;
}) {
  const { workspace, workflowSdk } = usePackageBindings();
  const rescan = workspace?.useWorkspaceRescan();
  const countWorkflows = useCallback(async () => {
    if (!workflowSdk || workflowSdk.pluginId !== 'agistack.workflows') return 0;
    const rows = await workflowSdk.routes.fetch<unknown>('/workflows');
    if (!Array.isArray(rows)) throw Error('Invalid workflow list');
    return rows.length;
  },[workflowSdk]);
  // Resources use their owner's lease. Never send a host React node or
  // another plugin's functions into the isolated MCP document.
  return <div className="panel-stack" style={{ flex:'1 0 auto' }}>
    <SlotHost name="workspace.resources" props={{ rescan, countWorkflows }} />
    <div style={{ display:'flex', flex:'1 0 360px', flexDirection:'column' }}>
      <Panel sdk={sdk} />
    </div>
  </div>;
}
