import type { ReactNode } from 'react';
import {
  PluginSdkProvider,
  SessionProviderHost,
  type ClientPluginProviderEntry,
  type HostRuntimeBridgeApi,
  type PluginUiSdk,
} from '@agistack/plugin-ui-sdk';
import { SlotEntryBoundary } from '@/slots/SlotRegistry';
import { BackgroundFailure } from '@/host/notifications/NotificationCenter';
import { usePackageBindings } from './composition';

export function BackgroundProviders({
  makeSdk,
  runtimes,
  children,
}: {
  makeSdk: (id: string) => PluginUiSdk;
  runtimes: ReadonlyMap<string, HostRuntimeBridgeApi>;
  children: ReactNode;
}) {
  const bindings = usePackageBindings();
  function controller(id: string, Provider?: ClientPluginProviderEntry['provider']) {
    const runtime = runtimes.get(id);
    if (!Provider || !runtime) return null;
    const sdk = makeSdk(id);
    return (
      <SlotEntryBoundary
        entryId={id}
        key={sdk.execution?.id ?? id}
        renderFailure={(reset) => <BackgroundFailure source={id} retry={reset} />}
      >
        <PluginSdkProvider sdk={sdk}>
          <Provider sdk={sdk} hostRuntime={runtime}>
            {null}
          </Provider>
        </PluginSdkProvider>
      </SlotEntryBoundary>
    );
  }
  // Fixed outlets keep the chat composer mounted while optional reads start,
  // change package generation, fail or lose their authorization.
  return (
    <SessionProviderHost provider={controller('agistack.orchestration', bindings.schedules?.SchedulesProvider)}>
      <SessionProviderHost provider={controller('agistack.subagent-team', bindings.team?.TeamProvider)}>
        {children}
      </SessionProviderHost>
    </SessionProviderHost>
  );
}
