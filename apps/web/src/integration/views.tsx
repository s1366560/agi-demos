import type { ComponentProps } from 'react';
import { ChatWorkbench as Chat } from '@agistack/agent-runtime-ui';
import { WorkspaceTreeSidebar as Sidebar } from '@agistack/dev-workspace-ui/sidebar';
import { useSessionNavigation } from '@agistack/agent-runtime-ui/navigation';
import { LlmProvider } from '@agistack/llm-router-ui/provider';
import { SkillsProvider } from '@agistack/skills-rules-ui/provider';
import { WorkflowProvider } from '@agistack/workflows-ui/provider';
import { WorkflowPanel } from '@agistack/workflows-ui';
import { SchedulesPanel as Schedules } from '@agistack/orchestration-ui';
import type { ClientPluginViewProps } from '@agistack/plugin-ui-sdk';
import { AgentBindings } from '@/plugins/packages/AgentProvider';
import { McpSettingsPanel as Panel } from '@agistack/mcp-ui';
import { McpView } from '@/plugins/packages/McpView';
import { WorkspaceProvider } from '@/plugins/packages/WorkspaceProvider';
import { host, testSdk } from './render';

export function ChatWorkbench(props: Omit<ComponentProps<typeof Chat>, 'sdk'>) {
  return <AgentBindings><Chat {...props} sdk={testSdk('agent-runtime')} /></AgentBindings>;
}

export function WorkspaceTreeSidebar({ sdk, host }: ClientPluginViewProps) {
  return <Sidebar host={host} navigation={useSessionNavigation(sdk)} />;
}

export function McpSettingsPanel() {
  return <LlmProvider sdk={testSdk('llm-router')} hostRuntime={host}>
    <SkillsProvider sdk={testSdk('skills-rules')} hostRuntime={host}>
      <WorkflowProvider sdk={testSdk('workflows')} hostRuntime={host}>
        <WorkspaceProvider sdk={testSdk('dev-workspace')} hostRuntime={host}>
          <McpView Panel={Panel} sdk={testSdk('mcp')} />
        </WorkspaceProvider>
      </WorkflowProvider>
    </SkillsProvider>
  </LlmProvider>;
}

export function SchedulesPanel() {
  return <WorkflowProvider sdk={testSdk('workflows')} hostRuntime={host}>
    <Schedules sdk={testSdk('orchestration')}><WorkflowPanel /></Schedules>
  </WorkflowProvider>;
}
