import type { ClientPluginViewProps } from '@agistack/plugin-ui-sdk';
import { useMemo } from 'react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { AttachmentUrlProvider } from '@agistack/ui-primitives';
import { protectedAttachments } from './media';
import { ChatWorkbench } from './ChatWorkbench';
import { useAgentRuntime } from './AgentRuntimeContext';
import { useAgentPorts } from './ports';

export function AgentChatPluginView({ sdk, host }: ClientPluginViewProps): React.JSX.Element {
  const agentRuntime = useAgentRuntime();
  const {workspace,media} = useAgentPorts();
  const error = useI18n().t('timeline.downloadFailed');
  const source = useMemo(() => media || (sdk.routes.fetchBlob && sdk.auth.getPrincipal()?.auth_method === 'jwt')
    ? protectedAttachments(sdk,error,media) : (id:string)=>sdk.routes.url('/attachments/'+encodeURIComponent(id)),[sdk,error,media]);
  return <AttachmentUrlProvider value={source}>
    <ChatWorkbench
      sdk={sdk}
      notificationButton={host.notificationButton}
      storageWarning={host.storageWarning}
      onSend={agentRuntime.handleSendMessage}
      onSteer={agentRuntime.handleSteer}
      onCancel={turn => void agentRuntime.handleCancel(turn)}
      onFork={(atSeq) => void agentRuntime.handleFork(atSeq)}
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
  </AttachmentUrlProvider>;
}
