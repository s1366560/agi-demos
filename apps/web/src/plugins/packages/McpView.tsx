import { useCallback, useSyncExternalStore } from 'react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { SlotHost, useSlotRegistry } from '@/slots/SlotRegistry';
import { usePackageBindings } from './composition';

export function McpView({ sdk, Panel }: {
  sdk: PluginUiSdk; Panel: typeof import('@agistack/mcp-ui').McpSettingsPanel;
}) {
  const { workspace, workflowSdk } = usePackageBindings();
  const registry = useSlotRegistry();
  const subscribeResources = useCallback(
    (cb: () => void) => registry.subscribeSlot('workspace.resources', cb),
    [registry],
  );
  const hasResources = useSyncExternalStore(
    subscribeResources,
    () => (registry.getBucket('workspace.resources')?.entries.length ?? 0) > 0,
  );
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
    {hasResources && (
      <div
        data-testid="mcp-resources-slot"
        style={{
          display: 'flex',
          flexDirection: 'column',
          flex: '0 0 auto',
          height: 'clamp(320px, 52vh, 540px)',
          minWidth: 0,
          overflowY: 'auto',
        }}
      >
        <SlotHost name="workspace.resources" props={{ rescan, countWorkflows }} />
      </div>
    )}
    <div data-testid="mcp-panel-host" style={{ display:'flex', flex:'1 0 360px', flexDirection:'column', minWidth:0 }}>
      <Panel sdk={sdk} />
    </div>
  </div>;
}
