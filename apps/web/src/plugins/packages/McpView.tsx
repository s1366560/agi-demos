import { usePackageBindings } from './composition';
import { McpSettingsPanel } from '@agistack/mcp-ui';
import { SkillsPanel } from '@agistack/skills-rules-ui';
import { useWorkflowCount } from '@agistack/workflows-ui/provider';
import { useWorkspaceRescan } from '@agistack/dev-workspace-ui/runtime';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

export function McpView({ sdk, Panel = McpSettingsPanel }: { sdk: PluginUiSdk; Panel?: typeof McpSettingsPanel }) {
  const useRescan = usePackageBindings().workspace?.useWorkspaceRescan ?? useWorkspaceRescan;
  const rescan = useRescan();
  const countWorkflows = useWorkflowCount();
  return <Panel sdk={sdk}
    resources={<SkillsPanel rescan={rescan} countWorkflows={countWorkflows} />}
  />;
}
