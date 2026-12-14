import React, { useState } from 'react';
import { useShallow } from 'zustand/react/shallow';

import {
  clientPluginRegistry,
  type ClientPluginViewProps,
  type PluginSettingsActionProps,
} from '@/host/PluginUiSdk';
import { useRightbarStore } from '@/host/rightbar/dockStore';
import {
  AgentRuntimeProvider,
  useAgentRuntime,
} from '@/plugins/agent-runtime/AgentRuntimeContext';
import { useSessionStore } from '@/plugins/agent-runtime/sessionStore';
import { BotHeaderAction } from '@/plugins/bot/BotHeaderAction';

import { WorkspaceProvider, useWorkspaceRuntime } from '@/plugins/dev-workspace/WorkspaceProvider';
import { WorkflowProvider } from '@/plugins/workflows/WorkflowProvider';
import { SkillsProvider } from '@/plugins/skills-rules/SkillsProvider';
import { McpProvider } from '@/plugins/mcp/McpProvider';

const LazyBotWorkspace = React.lazy(() => import('@/plugins/bot/BotWorkspace'));
const LazyChatWorkbench = React.lazy(() =>
  import('@/components/ChatWorkbench').then((mod) => ({ default: mod.ChatWorkbench })),
);
const LazyChangesDeliverablesPanel = React.lazy(() =>
  import('@/components/ChangesDeliverablesPanel').then((mod) => ({
    default: mod.ChangesDeliverablesPanel,
  })),
);
const LazyTerminalWorkspacesPanel = React.lazy(() =>
  import('@/components/TerminalWorkspacesPanel').then((mod) => ({
    default: mod.TerminalWorkspacesPanel,
  })),
);
const LazyTeamBoardPanel = React.lazy(() =>
  import('@/components/TeamBoardPanel').then((mod) => ({ default: mod.TeamBoardPanel })),
);
const LazyMemoryGraphPanel = React.lazy(() =>
  import('@/components/MemoryGraphPanel').then((mod) => ({ default: mod.MemoryGraphPanel })),
);
const LazySchedulesPanel = React.lazy(() =>
  import('@/components/SchedulesPanel').then((mod) => ({ default: mod.SchedulesPanel })),
);
const LazyMcpSettingsPanel = React.lazy(() =>
  import('@/components/McpSettingsPanel').then((mod) => ({ default: mod.McpSettingsPanel })),
);
const LazyObservabilityPanel = React.lazy(() =>
  import('@/components/ObservabilityPanel').then((mod) => ({
    default: mod.ObservabilityPanel,
  })),
);
const LazyWorkspaceTreeSidebar = React.lazy(() =>
  import('@/components/workspace/WorkspaceTreeSidebar').then((mod) => ({
    default: mod.WorkspaceTreeSidebar,
  })),
);
const LazyFilesExplorerTab = React.lazy(() =>
  import('@/components/rightbar/FilesExplorerTab').then((mod) => ({
    default: mod.FilesExplorerTab,
  })),
);
const LazyChangesReviewTab = React.lazy(() =>
  import('@/components/rightbar/ChangesReviewTab').then((mod) => ({
    default: mod.ChangesReviewTab,
  })),
);
const LazyTerminalDockTab = React.lazy(() =>
  import('@/components/rightbar/TerminalDockTab').then((mod) => ({
    default: mod.TerminalDockTab,
  })),
);
const LazyPlanPreviewTab = React.lazy(() =>
  import('@/components/rightbar/PlanPreviewTab').then((mod) => ({
    default: mod.PlanPreviewTab,
  })),
);
const LazyWorkspaceFoldersSettingsCard = React.lazy(() =>
  import('@/components/workspace/WorkspaceFoldersSettingsCard').then((mod) => ({
    default: mod.WorkspaceFoldersSettingsCard,
  })),
);
const LazyLlmModelsSettingsPanel = React.lazy(() =>
  import('@/components/LlmModelsSettingsPanel').then((mod) => ({
    default: mod.LlmModelsSettingsPanel,
  })),
);

function AgentChatPluginView({ sdk, host }: ClientPluginViewProps): React.JSX.Element {
  const agentRuntime = useAgentRuntime();
  const workspace = useWorkspaceRuntime();
  return (
    <LazyChatWorkbench
      sdk={sdk}
      onSend={(msg, attachments) => void agentRuntime.handleSendMessage(msg, attachments)}
      onSteer={(msg) => void agentRuntime.handleSteer(msg)}
      onCancel={() => void agentRuntime.handleCancel()}
      onFork={() => void agentRuntime.handleFork()}
      onResolveApproval={(callId, decision, text) =>
        void agentRuntime.handleResolveApproval(callId, decision, text)
      }
      onChangePermissionPreset={(preset) =>
        void agentRuntime.handleChangePermissionPreset(preset)
      }
      onChangeExecutionMode={(mode) => void agentRuntime.handleChangeExecutionMode(mode)}
      onApprovePlan={(approve, feedback) =>
        void agentRuntime.handleApprovePlan(approve, feedback)
      }
      onSelectSession={(sid) => void agentRuntime.selectAndHydrate(sid)}
      onReloadWorkspace={workspace?.reload}
      onOpenCommandPalette={host.onOpenCommandPalette}
      onOpenModelsSettings={(error) => host.onOpenSettings('models', error ? {
        viewId: 'agistack.llm-router:models-config',
        tab: 'network',
        params: {
          diagnosticId: error.diagnostic_id,
          ...(error.provider && error.provider !== 'unknown' ? { provider: error.provider } : {}),
        },
      } : undefined)}
      onOpenFile={host.onOpenFile}
      onOpenChanges={host.onOpenChanges}
      onOpenPlanSidebar={() => {
        const sid = useSessionStore.getState().activeSessionId ?? 'default';
        useRightbarStore.getState().openTab(sid, {
          id: 'tab:plan',
          kind: 'plan',
          title: 'Plan',
          closable: true,
        });
      }}
      sidebarOpen={host.sidebarOpen}
      onToggleSidebar={host.onToggleSidebar}
      rightbarOpen={host.rightbarOpen}
      onToggleRightbar={host.onToggleRightbar}
    />
  );
}

function DeliverablesChangesPluginView({ sdk }: ClientPluginViewProps): React.JSX.Element {
  return (
    <div className="workspace-body">
      <LazyChangesDeliverablesPanel sdk={sdk} />
    </div>
  );
}

function DevWorkspaceTerminalPluginView({ sdk }: ClientPluginViewProps): React.JSX.Element {
  return (
    <div className="workspace-body">
      <LazyTerminalWorkspacesPanel sdk={sdk} />
    </div>
  );
}

function SubagentTeamPluginView(): React.JSX.Element {
  const activeSnapshot = useSessionStore(
    useShallow((s) => (s.activeSessionId ? s.snapshotsBySession[s.activeSessionId] : undefined)),
  );
  return (
    <div className="workspace-body">
      <LazyTeamBoardPanel tasks={activeSnapshot?.team_tasks ?? []} />
    </div>
  );
}

function MemoryGraphPluginView({ sdk }: ClientPluginViewProps): React.JSX.Element {
  return (
    <div className="workspace-body">
      <LazyMemoryGraphPanel sdk={sdk} />
    </div>
  );
}

function OrchestrationSchedulesPluginView({ sdk }: ClientPluginViewProps): React.JSX.Element {
  return (
    <div className="workspace-body">
      <LazySchedulesPanel sdk={sdk} />
    </div>
  );
}

function McpServersPluginView({ sdk }: ClientPluginViewProps): React.JSX.Element {
  return (
    <div className="workspace-body">
      <LazyMcpSettingsPanel sdk={sdk} />
    </div>
  );
}

function ObservabilityPluginView({ sdk }: ClientPluginViewProps): React.JSX.Element {
  return (
    <div className="workspace-body">
      <LazyObservabilityPanel sdk={sdk} />
    </div>
  );
}

function WorkspaceSessionsSidebarWidget({
  sdk,
  host,
}: ClientPluginViewProps): React.JSX.Element {
  return <LazyWorkspaceTreeSidebar sdk={sdk} host={host} />;
}

function LlmRouterSettingsAction({ sdk, value }: PluginSettingsActionProps): React.JSX.Element {
  const [probing, setProbing] = useState(false);
  const [result, setResult] = useState<string | null>(null);

  const handleTest = async (): Promise<void> => {
    setProbing(true);
    setResult(null);
    try {
      const res = await sdk.routes.fetch<{ ok: boolean; latency_ms: number; message: string }>(
        '/test',
        {
          method: 'POST',
          body: JSON.stringify({
            provider: String(value.provider ?? 'local'),
            model: String(value.model ?? ''),
            base_url: value.base_url ? String(value.base_url) : null,
            api_key: value.api_key ? String(value.api_key) : null,
          }),
        },
      );
      setResult(`${res.ok ? 'OK' : 'ERR'} (${res.latency_ms}ms): ${res.message}`);
    } catch (err) {
      setResult(`Error: ${String(err)}`);
    } finally {
      setProbing(false);
    }
  };

  return (
    <>
      <button
        type="button"
        className="btn ghost sm"
        disabled={probing}
        onClick={() => void handleTest()}
      >
        {probing ? 'Testing...' : 'Test Connection'}
      </button>
      {result && (
        <span className="pill mono" style={{ fontSize: 11 }}>
          {result}
        </span>
      )}
    </>
  );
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
  clientPluginRegistry.registerView('agistack.bot:workspace', LazyBotWorkspace);

  clientPluginRegistry.registerProvider({
    pluginId: 'agistack.dev-workspace',
    order: 5,
    provider: WorkspaceProvider,
  });
  clientPluginRegistry.registerProvider({
    pluginId: 'agistack.mcp',
    order: 6,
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
    pluginId: 'agistack.agent-runtime',
    order: 10,
    provider: AgentRuntimeProvider,
  });

  clientPluginRegistry.registerView('agistack.agent-runtime:chat', AgentChatPluginView);
  clientPluginRegistry.registerView('agistack.deliverables:changes', DeliverablesChangesPluginView);
  clientPluginRegistry.registerView(
    'agistack.dev-workspace:terminal',
    DevWorkspaceTerminalPluginView,
  );
  clientPluginRegistry.registerView('agistack.subagent-team:team', SubagentTeamPluginView);
  clientPluginRegistry.registerView('agistack.memory-graph:memory', MemoryGraphPluginView);
  clientPluginRegistry.registerView(
    'agistack.orchestration:schedules',
    OrchestrationSchedulesPluginView,
  );
  clientPluginRegistry.registerView('agistack.mcp:mcp', McpServersPluginView);
  clientPluginRegistry.registerView(
    'agistack.observability:observability',
    ObservabilityPluginView,
  );

  clientPluginRegistry.registerSidebarWidget({
    pluginId: 'agistack.agent-runtime',
    id: 'workspace-sessions',
    order: 10,
    component: WorkspaceSessionsSidebarWidget,
  });

  clientPluginRegistry.registerRightbarTab({
    pluginId: 'agistack.dev-workspace',
    kind: 'files',
    titleKey: 'rightbar.tab.files',
    icon: 'files',
    order: 10,
    component: ({ sdk, host, params, revision }) => (
      <LazyFilesExplorerTab sdk={sdk} host={host} params={params} revision={revision} />
    ),
  });

  clientPluginRegistry.registerRightbarTab({
    pluginId: 'agistack.deliverables',
    kind: 'changes',
    titleKey: 'rightbar.tab.changes',
    icon: 'changes',
    order: 20,
    component: ({ sdk, host, params, revision }) => (
      <LazyChangesReviewTab sdk={sdk} host={host} params={params} revision={revision} />
    ),
  });

  clientPluginRegistry.registerRightbarTab({
    pluginId: 'agistack.dev-workspace',
    kind: 'terminal',
    titleKey: 'rightbar.tab.terminal',
    icon: 'terminal',
    order: 30,
    multiple: true,
    component: ({ sdk }) => <LazyTerminalDockTab sdk={sdk} />,
  });

  clientPluginRegistry.registerRightbarTab({
    pluginId: 'agistack.plan-todo',
    kind: 'plan',
    titleKey: 'rightbar.tab.plan',
    icon: 'plan',
    order: 40,
    component: ({ host }) => <LazyPlanPreviewTab host={host} />,
  });

  clientPluginRegistry.registerSettingsView(
    'agistack.dev-workspace:workspace-folders',
    ({ sdk }) => <LazyWorkspaceFoldersSettingsCard sdk={sdk} onNotify={sdk.ui.notify} />,
  );
  clientPluginRegistry.registerSettingsAction('agistack.llm-router', LlmRouterSettingsAction);
  clientPluginRegistry.registerSettingsView(
    'agistack.llm-router:models-config',
    LazyLlmModelsSettingsPanel,
  );
}
