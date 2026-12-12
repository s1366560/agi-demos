import React, { useState } from 'react';
import { useShallow } from 'zustand/react/shallow';

import { ChangesDeliverablesPanel } from '@/components/ChangesDeliverablesPanel';
import { ChatWorkbench } from '@/components/ChatWorkbench';
import { LlmModelsSettingsPanel } from '@/components/LlmModelsSettingsPanel';
import { McpSettingsPanel } from '@/components/McpSettingsPanel';
import { MemoryGraphPanel } from '@/components/MemoryGraphPanel';
import { ObservabilityPanel } from '@/components/ObservabilityPanel';
import { ChangesReviewTab } from '@/components/rightbar/ChangesReviewTab';
import { FilesExplorerTab } from '@/components/rightbar/FilesExplorerTab';
import { PlanPreviewTab } from '@/components/rightbar/PlanPreviewTab';
import { TerminalDockTab } from '@/components/rightbar/TerminalDockTab';
import { SchedulesPanel } from '@/components/SchedulesPanel';
import { TeamBoardPanel } from '@/components/TeamBoardPanel';
import { TerminalWorkspacesPanel } from '@/components/TerminalWorkspacesPanel';
import { WorkspaceTreeSidebar } from '@/components/workspace/WorkspaceTreeSidebar';
import {
  clientPluginRegistry,
  type ClientPluginViewProps,
  type PluginSettingsActionProps,
} from '@/host/PluginUiSdk';
import { useRightbarStore } from '@/host/rightbar/dockStore';
import { useAgentRuntimeBridge } from '@/plugins/useAgentRuntimeBridge';
import { useSessionStore } from '@/stores/sessionStore';

function AgentChatPluginView({ host }: ClientPluginViewProps): React.JSX.Element {
  return (
    <ChatWorkbench
      onSend={(msg, attachments) => void host.onSendMessage(msg, attachments)}
      onSteer={(msg) => void host.onSteer(msg)}
      onCancel={() => void host.onCancel()}
      onFork={() => void host.onFork()}
      onResolveApproval={(callId, decision, text) =>
        void host.onResolveApproval(callId, decision, text)
      }
      onChangePermissionPreset={(preset) => void host.onChangePermissionPreset(preset)}
      onChangeExecutionMode={(mode) => void host.onChangeExecutionMode(mode)}
      onApprovePlan={(approve, feedback) => void host.onApprovePlan(approve, feedback)}
      onSelectSession={(sid) => void host.onSelectSession(sid)}
      onReloadWorkspace={() => void host.onReloadWorkspace()}
      onOpenCommandPalette={host.onOpenCommandPalette}
      onOpenModelsSettings={() => host.onOpenSettings('models')}
      onOpenFile={host.onOpenFile}
      onOpenChanges={host.onOpenChanges}
      onOpenPlanSidebar={() => {
        const sid = host.activeSessionId ?? 'default';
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

function DeliverablesChangesPluginView(): React.JSX.Element {
  return (
    <div className="workspace-body">
      <ChangesDeliverablesPanel />
    </div>
  );
}

function DevWorkspaceTerminalPluginView(): React.JSX.Element {
  return (
    <div className="workspace-body">
      <TerminalWorkspacesPanel />
    </div>
  );
}

function SubagentTeamPluginView(): React.JSX.Element {
  const activeSnapshot = useSessionStore(
    useShallow((s) => (s.activeSessionId ? s.snapshotsBySession[s.activeSessionId] : undefined)),
  );
  return (
    <div className="workspace-body">
      <TeamBoardPanel tasks={activeSnapshot?.team_tasks ?? []} />
    </div>
  );
}

function MemoryGraphPluginView(): React.JSX.Element {
  return (
    <div className="workspace-body">
      <MemoryGraphPanel />
    </div>
  );
}

function OrchestrationSchedulesPluginView(): React.JSX.Element {
  return (
    <div className="workspace-body">
      <SchedulesPanel />
    </div>
  );
}

function McpServersPluginView(): React.JSX.Element {
  return (
    <div className="workspace-body">
      <McpSettingsPanel />
    </div>
  );
}

function ObservabilityPluginView(): React.JSX.Element {
  return (
    <div className="workspace-body">
      <ObservabilityPanel />
    </div>
  );
}

function WorkspaceSessionsSidebarWidget({ host }: ClientPluginViewProps): React.JSX.Element {
  return <WorkspaceTreeSidebar host={host} />;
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
 * Registers all packaged zero-privilege frontend plugin views, sidebar
 * widgets, right sidebar tabs, and settings actions into `clientPluginRegistry`.
 * None of these are mounted unless the corresponding backend plugin is enabled
 * and emitted in `/api/v1/ui/assembly`.
 */
export function registerPackagedClientPlugins(): void {
  if (registered) return;
  registered = true;

  clientPluginRegistry.registerSessionBridge(useAgentRuntimeBridge);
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
  clientPluginRegistry.registerView('agistack.observability:telemetry', ObservabilityPluginView);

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
    component: ({ host, params, revision }) => (
      <FilesExplorerTab host={host} params={params} revision={revision} />
    ),
  });

  clientPluginRegistry.registerRightbarTab({
    pluginId: 'agistack.deliverables',
    kind: 'changes',
    titleKey: 'rightbar.tab.changes',
    icon: 'changes',
    order: 20,
    component: ({ host, params, revision }) => (
      <ChangesReviewTab host={host} params={params} revision={revision} />
    ),
  });

  clientPluginRegistry.registerRightbarTab({
    pluginId: 'agistack.dev-workspace',
    kind: 'terminal',
    titleKey: 'rightbar.tab.terminal',
    icon: 'terminal',
    order: 30,
    multiple: true,
    component: () => <TerminalDockTab />,
  });

  clientPluginRegistry.registerRightbarTab({
    pluginId: 'agistack.plan-todo',
    kind: 'plan',
    titleKey: 'rightbar.tab.plan',
    icon: 'plan',
    order: 40,
    component: ({ host }) => <PlanPreviewTab host={host} />,
  });

  clientPluginRegistry.registerSettingsAction('agistack.llm-router', LlmRouterSettingsAction);
  clientPluginRegistry.registerSettingsView(
    'agistack.llm-router:models-config',
    LlmModelsSettingsPanel,
  );
}
