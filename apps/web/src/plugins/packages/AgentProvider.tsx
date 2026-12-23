import { Suspense } from 'react';
import type { ClientPluginProviderProps } from '@agistack/plugin-ui-sdk';
import type { AgentPorts } from '@agistack/agent-runtime-ui/ports';
import { BackgroundFailure } from '@/host/notifications/NotificationCenter';
import { GeneralSettingsContribution } from '@/host/settings/GeneralSettingsContributions';
import { SlotEntryBoundary } from '@/slots/SlotRegistry';
import { usePackageBindings } from './composition';

export const ModelSelector: AgentPorts['ModelSelector'] = props => {
  const { modelSelector: Selector, embedded } = usePackageBindings();
  if (!Selector || !embedded) return null;
  return <SlotEntryBoundary key={embedded.sdk.execution?.id} entryId={embedded.sdk.pluginId}
    renderFailure={reset => <BackgroundFailure source={embedded.sdk.pluginId} retry={reset} />}>
    <Suspense fallback={null}>
      <Selector sdk={embedded.sdk} {...props} />
    </Suspense>
  </SlotEntryBoundary>;
};

export function AgentProvider({sdk,children}: ClientPluginProviderProps) {
  const {chat} = usePackageBindings();
  if (!chat) return children;
  const section = <div style={{height:260}}>
    <chat.Frame sdk={sdk} channel={{kind:'agent-preferences',state:chat.timeline(),
      request(method,[value],gesture) {
        if (method==='preferences' && gesture) chat.preferences(value);
      }}}/>
  </div>;
  return <GeneralSettingsContribution section={section}>{children}</GeneralSettingsContribution>;
}
