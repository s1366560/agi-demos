import { McpSettingsPanel } from '@agistack/mcp-ui';
import { SkillsPanel } from '@agistack/skills-rules-ui';
import { useWorkflowCount } from '@agistack/workflows-ui/provider';
import { useWorkspaceRescan } from '@agistack/dev-workspace-ui/runtime';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { SettingsSections } from './SettingsSections';

export function McpView({ sdk }: { sdk: PluginUiSdk }) {
  const rescan = useWorkspaceRescan();
  const countWorkflows = useWorkflowCount();
  return <McpSettingsPanel sdk={sdk}
    resources={<SkillsPanel rescan={rescan} countWorkflows={countWorkflows} />}
    settings={onSaved => <SettingsSections onSaved={onSaved} />} />;
}
