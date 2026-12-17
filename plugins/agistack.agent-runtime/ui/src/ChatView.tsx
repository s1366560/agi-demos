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
      onOpenModelsSettings={(error) => host.onOpenSettings(error ? 'network' : 'models')}
      onOpenFile={host.onOpenFile}
      onOpenChanges={host.onOpenChanges}
      sidebarOpen={host.sidebarOpen}
      onToggleSidebar={host.onToggleSidebar}
      rightbarOpen={host.rightbarOpen}
      onToggleRightbar={host.onToggleRightbar}
      onToggleBottom={host.onToggleBottom}
    />
  );
}
