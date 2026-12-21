import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { SlotHost } from '@/slots/SlotRegistry';
import { usePackageBindings } from './composition';

const noWorkflows = async () => 0;

export function McpView({ sdk, Panel }: {
  sdk: PluginUiSdk; Panel: typeof import('@agistack/mcp-ui').McpSettingsPanel;
}) {
  const { workspace, workflows } = usePackageBindings();
  const rescan = workspace?.useWorkspaceRescan();
  const countWorkflows = workflows?.useWorkflowCount() ?? noWorkflows;
  return (
    <Panel
      sdk={sdk}
      resources={<SlotHost name="workspace.resources" props={{ rescan, countWorkflows }} />}
    />
  );
}
