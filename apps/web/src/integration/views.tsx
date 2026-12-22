import { useMemo, type ComponentProps } from 'react';
import { ChatWorkbench as Chat } from '@agistack/agent-runtime-ui';
import { WorkspaceTreeSidebar as Sidebar } from '@agistack/dev-workspace-ui/sidebar';
import { useSessionNavigation } from '@agistack/agent-runtime-ui/navigation';
import { LlmProvider } from '@agistack/llm-router-ui/provider';
import { SkillsPanel } from '@agistack/skills-rules-ui';
import { SkillsProvider } from '@agistack/skills-rules-ui/provider';
import { WorkflowProvider } from '@agistack/workflows-ui/provider';
import { WorkflowPanel } from '@agistack/workflows-ui';
import { SchedulesPanel as Schedules } from '@agistack/orchestration-ui';
import type { ClientPluginViewProps } from '@agistack/plugin-ui-sdk';
import { AgentBindings } from '@/integration/AgentFixtures';
import { McpSettingsPanel as Panel } from '@agistack/mcp-ui';
import { McpView } from '@/plugins/packages/McpView';
import { WorkspaceProvider } from './WorkspaceFixtures';
import { SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';
import { host, testSdk } from './render';

export function ChatWorkbench(props: Omit<ComponentProps<typeof Chat>, 'sdk'>) {
  return <AgentBindings><Chat {...props} sdk={testSdk('agent-runtime')} /></AgentBindings>;
}

export function WorkspaceTreeSidebar({ sdk, host }: ClientPluginViewProps) {
  return <Sidebar host={host} navigation={useSessionNavigation(sdk)} />;
}

// The guest frame has no access to host outlets. Keep the source fixture
// from mounting a second resources slot without the host rescan callback.
function McpGuestPanel(props: ComponentProps<typeof Panel>) {
  return <Panel {...props} resources={false} />;
}

export function McpSettingsPanel() {
  const registry = useMemo(() => {
    const reg = new SlotRegistry();
    reg.register<{ rescan?: () => Promise<void>; countWorkflows: () => Promise<number> }>(
      'workspace.resources',
      {
        id: 'agistack.skills-rules:skills',
        pluginId: 'agistack.skills-rules',
        render: (slotProps) => (
          <SkillsPanel rescan={slotProps.rescan} countWorkflows={slotProps.countWorkflows} />
        ),
      },
    );
    return reg;
  }, []);
  return <SlotRegistryProvider registry={registry}>
    <LlmProvider sdk={testSdk('llm-router')} hostRuntime={host}>
      <SkillsProvider sdk={testSdk('skills-rules')} hostRuntime={host}>
        <WorkflowProvider sdk={testSdk('workflows')} hostRuntime={host}>
          <WorkspaceProvider sdk={testSdk('dev-workspace')} hostRuntime={host}>
            <McpView Panel={McpGuestPanel} sdk={testSdk('mcp')} />
          </WorkspaceProvider>
        </WorkflowProvider>
      </SkillsProvider>
    </LlmProvider>
  </SlotRegistryProvider>;
}

export function SchedulesPanel() {
  return <WorkflowProvider sdk={testSdk('workflows')} hostRuntime={host}>
    <Schedules sdk={testSdk('orchestration')}><WorkflowPanel /></Schedules>
  </WorkflowProvider>;
}
