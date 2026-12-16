import type { ClientPluginViewProps } from '@agistack/plugin-ui-sdk';
import { ChatWorkbench } from './ChatWorkbench';
import { useAgentRuntime } from './AgentRuntimeContext';
import { useAgentPorts } from './ports';

export function AgentChatPluginView({ sdk, host }: ClientPluginViewProps): React.JSX.Element {
  const agentRuntime = useAgentRuntime();
  const workspace = useAgentPorts().workspace;
  return (
    <ChatWorkbench
      sdk={sdk}
      onSend={agentRuntime.handleSendMessage}
      onSteer={agentRuntime.handleSteer}
      onCancel={() => void agentRuntime.handleCancel()}
      onFork={() => void agentRuntime.handleFork()}
      onResolveApproval={(callId, decision, text) =>
        void agentRuntime.handleResolveApproval(callId, decision, text)
      }
      onOpenPermissionsSettings={() => host.onOpenSettings('agent-loop', {
        viewId: 'agistack.agent-runtime:permissions-config', tab: 'permissions',
      })}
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
      sidebarOpen={host.sidebarOpen}
      onToggleSidebar={host.onToggleSidebar}
      rightbarOpen={host.rightbarOpen}
      onToggleRightbar={host.onToggleRightbar}
    />
  );
}
