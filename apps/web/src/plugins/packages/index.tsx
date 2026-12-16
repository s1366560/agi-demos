import { PlanProvider } from '@agistack/plan-todo-ui/provider';
import { DeliverablesProvider } from '@agistack/deliverables-ui/provider';
import React from 'react';
import { AgentProvider } from './AgentProvider';
import { LlmProvider } from '@agistack/llm-router-ui/provider';
import { AgentSettings } from '@agistack/agent-runtime-ui/preferences';

import {
  clientPluginRegistry,
  type ClientPluginViewProps,
} from '@/host/PluginUiSdk';
import { BotHeaderAction } from '@agistack/bot-ui/header';

import { SessionSidebar } from './SessionSidebar';
import { WorkspaceProvider } from './WorkspaceProvider';
import { WorkflowProvider } from '@agistack/workflows-ui/provider';
import { SkillsProvider } from '@agistack/skills-rules-ui/provider';
import { McpProvider } from '@agistack/mcp-ui/provider';

const LazyBotWorkspace = React.lazy(() => import('@agistack/bot-ui'));
const AgentChatPluginView = React.lazy(() => import('@agistack/agent-runtime-ui'));
const LazyChangesDeliverablesPanel = React.lazy(() =>
  import('@agistack/deliverables-ui').then((mod) => ({
    default: mod.ChangesDeliverablesPanel,
  })),
);
const LazyTerminalWorkspacesPanel = React.lazy(() =>
  import('@agistack/dev-workspace-ui/terminal').then((mod) => ({
    default: mod.TerminalWorkspacesPanel,
  })),
);
const LazyTeamBoardPanel = React.lazy(() =>
  import('@agistack/subagent-team-ui').then((mod) => ({ default: mod.TeamBoardView })),
);
const LazyMemoryGraphPanel = React.lazy(() =>
  import('@agistack/memory-graph-ui').then((mod) => ({ default: mod.MemoryGraphPanel })),
);
const LazyWorkflowPanel = React.lazy(() => import('@agistack/workflows-ui').then(m => ({ default: m.WorkflowPanel })));
const LazySchedulesPanel = React.lazy(() =>
  import('@agistack/orchestration-ui').then((mod) => ({ default: mod.SchedulesPanel })),
);
const LazyMcpSettingsPanel = React.lazy(() =>
  import('./McpView').then((mod) => ({ default: mod.McpView })),
);
const LazyObservabilityPanel = React.lazy(() =>
  import('@agistack/observability-ui').then((mod) => ({
    default: mod.ObservabilityPanel,
  })),
);

const LazyFilesExplorerTab = React.lazy(() =>
  import('@agistack/dev-workspace-ui/files').then((mod) => ({
    default: mod.FilesExplorerTab,
  })),
);
const LazyChangesReviewTab = React.lazy(() =>
  import('@agistack/deliverables-ui').then((mod) => ({
    default: mod.ChangesReviewTab,
  })),
);
const LazyTerminalDockTab = React.lazy(() =>
  import('@agistack/dev-workspace-ui/terminal').then((mod) => ({
    default: mod.TerminalDockTab,
  })),
);
const LazyPlanPreviewTab = React.lazy(() =>
  import('@agistack/plan-todo-ui').then((mod) => ({
    default: mod.PlanPreviewTab,
  })),
);
const LazyWorkspaceFoldersSettingsCard = React.lazy(() => import('@agistack/dev-workspace-ui'));
const LazyDirectoryPicker = React.lazy(() =>
  import('@agistack/dev-workspace-ui/picker').then((mod) => ({
    default: mod.MillerDirectoryModal,
  })),
);
const LazyLlmModelsSettingsPanel = React.lazy(() =>
  import('@agistack/llm-router-ui').then((mod) => ({
    default: mod.LlmModelsSettingsPanel,
  })),
);

function panel(Content: React.ComponentType<ClientPluginViewProps>) {
  return function Panel(props: ClientPluginViewProps) {
    return <div className="workspace-body"><Content {...props} /></div>;
  };
}

let registered = false;

/**
 * Registers all packaged zero-privilege frontend plugin providers, lazy views,
 * sidebar widgets, right sidebar tabs, and settings actions into `clientPluginRegistry`.
 * None of these are mounted unless the corresponding backend plugin is enabled
 * and emitted in `/api/v1/ui/assembly`.
 */
export function registerPackagedClientPlugins(): void {
  if (registered) return;
  registered = true;

  clientPluginRegistry.registerHeaderAction('agistack.bot:workspace', BotHeaderAction);
  clientPluginRegistry.registerView('agistack.bot:workspace', props => (
    <LazyBotWorkspace {...props} pickWorkspace={window.agistackDesktop?.pickWorkspace} />
  ));

  clientPluginRegistry.registerProvider({
    pluginId: 'agistack.dev-workspace',
    order: 5,
    provider: WorkspaceProvider,
  });
  clientPluginRegistry.registerProvider({
    pluginId: 'agistack.mcp',
    order: 4,
    provider: McpProvider,
  });
  clientPluginRegistry.registerProvider({
    pluginId: 'agistack.skills-rules',
    order: 7,
    provider: SkillsProvider,
  });
  clientPluginRegistry.registerProvider({
    pluginId: 'agistack.workflows',
    order: 8,
    provider: WorkflowProvider,
  });
  clientPluginRegistry.registerProvider({
    pluginId: 'agistack.plan-todo',
    order: 9,
    provider: PlanProvider,
  });
  clientPluginRegistry.registerProvider({
    pluginId: 'agistack.deliverables',
    order: 9,
    provider: DeliverablesProvider,
  });
  clientPluginRegistry.registerProvider({
    pluginId: 'agistack.llm-router',
    order: 9,
    provider: LlmProvider,
  });
  clientPluginRegistry.registerProvider({
    pluginId: 'agistack.agent-runtime',
    order: 10,
    provider: AgentProvider,
  });

  clientPluginRegistry.registerView('agistack.agent-runtime:chat', AgentChatPluginView);
  clientPluginRegistry.registerView('agistack.deliverables:changes', LazyChangesDeliverablesPanel);
  clientPluginRegistry.registerView(
    'agistack.dev-workspace:terminal',
    panel(LazyTerminalWorkspacesPanel),
  );
  clientPluginRegistry.registerView('agistack.subagent-team:team', panel(LazyTeamBoardPanel));
  clientPluginRegistry.registerView('agistack.memory-graph:memory', panel(LazyMemoryGraphPanel));
  clientPluginRegistry.registerView(
    'agistack.orchestration:schedules',
    panel(({ sdk }) => <LazySchedulesPanel sdk={sdk}><LazyWorkflowPanel /></LazySchedulesPanel>),
  );
  clientPluginRegistry.registerView('agistack.mcp:mcp', panel(LazyMcpSettingsPanel));
  clientPluginRegistry.registerView(
    'agistack.observability:observability',
    LazyObservabilityPanel,
  );

  clientPluginRegistry.registerSidebarWidget({
    pluginId: 'agistack.agent-runtime',
    id: 'workspace-sessions',
    order: 10,
    component: SessionSidebar,
  });

  clientPluginRegistry.registerRightbarTab({
    pluginId: 'agistack.dev-workspace',
    kind: 'files',
    titleKey: 'rightbar.tab.files',
    icon: 'files',
    order: 10,
    component: LazyFilesExplorerTab,
  });

  clientPluginRegistry.registerRightbarTab({
    pluginId: 'agistack.deliverables',
    kind: 'changes',
    titleKey: 'rightbar.tab.changes',
    icon: 'changes',
    order: 20,
    component: LazyChangesReviewTab,
  });

  clientPluginRegistry.registerRightbarTab({
    pluginId: 'agistack.dev-workspace',
    kind: 'terminal',
    titleKey: 'rightbar.tab.terminal',
    icon: 'terminal',
    order: 30,
    multiple: true,
    component: LazyTerminalDockTab,
  });

  clientPluginRegistry.registerRightbarTab({
    pluginId: 'agistack.plan-todo',
    kind: 'plan',
    titleKey: 'rightbar.tab.plan',
    icon: 'plan',
    order: 40,
    component: LazyPlanPreviewTab,
  });

  clientPluginRegistry.registerSettingsView(
    'agistack.dev-workspace:workspace-folders',
    ({ sdk }) => (
      <LazyWorkspaceFoldersSettingsCard
        sdk={sdk}
        DirectoryPicker={LazyDirectoryPicker}
        pickWorkspaceFolders={window.agistackDesktop?.pickWorkspaceFolders}
      />
    ),
  );
  clientPluginRegistry.registerSettingsView('agistack.agent-runtime:permissions-config', AgentSettings);
  clientPluginRegistry.registerSettingsView(
    'agistack.llm-router:models-config',
    LazyLlmModelsSettingsPanel,
  );
}
