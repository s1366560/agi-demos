import { createContext, useContext, useLayoutEffect, useMemo, useRef, type ReactNode } from 'react';
import { PluginSdkProvider, SessionProviderHost, usePluginSdk } from '@agistack/plugin-ui-sdk';
import type { ClientUiContributions, HostRuntimeBridgeApi, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import type { usePackageComposition } from '@/plugins/packages/composition';
import { SlotEntryBoundary } from '@/slots/SlotRegistry';
import { disposePluginUiSdk } from './PluginUiSdk';
import { BackgroundFailure } from './notifications/NotificationCenter';
import type { SdkFactory } from './rightbar/panelLeases';

type Item = ReturnType<typeof usePackageComposition>['sessionEntries'][number];
type Version = {lease?:UiLeaseDto; sdk:PluginUiSdk; session:string|null};
const Context = createContext<ReadonlyMap<string,Version>>(new Map());
export function useSessionPackage(id:string) {
  return useContext(Context).get(id);
}

function Controller({ provider:Provider, runtime }: {
  provider:NonNullable<ClientUiContributions['sessionProvider']>; runtime:HostRuntimeBridgeApi;
}) {
  const sdk = usePluginSdk();
  return <Provider sdk={sdk} hostRuntime={runtime}>{null}</Provider>;
}

/** The provider runs next to its consumers. Rotating its lease must never
 * recreate unrelated providers, active sockets, the composer or the session. */
export function SessionPackage({item, makeSdk, session, runtime, children}: {
  item:Item; makeSdk:SdkFactory; session:string|null; runtime:HostRuntimeBridgeApi; children:ReactNode;
}) {
  const outer = useContext(Context);
  const {id,lease} = item;
  const sdkFactory = useRef(makeSdk);
  sdkFactory.current = makeSdk;
  const adapter = (item.loaded?.exports as {agistackUi?:ClientUiContributions} | undefined)?.agistackUi;
  const provider = item.bound && (item.controller ?? adapter?.sessionProvider);
  const version = useMemo(() => provider && (!session || lease)
    ? {sdk:sdkFactory.current(id,lease), session, lease} : undefined, [id,provider,lease,session]);
  const mounted = useRef<Version | undefined>(undefined);
  useLayoutEffect(() => {
    if (!version?.lease) return;
    mounted.current = version;
    return () => {
      mounted.current = undefined;
      // StrictMode immediately reattaches the same instance.
      queueMicrotask(() => { if (mounted.current !== version) disposePluginUiSdk(version.sdk); });
    };
  }, [version]);
  const entries = useMemo(() => version ? new Map(outer).set(id,version) : outer,[version,id,outer]);
  const controller = version && provider && (
    <SlotEntryBoundary key={version.lease?.lease_id ?? 'draft'} entryId={'session:'+id}
      renderFailure={reset => <BackgroundFailure source={id} retry={reset} />}>
      <PluginSdkProvider sdk={version.sdk} sessionId={session}>
        <Controller provider={provider} runtime={runtime}/>
      </PluginSdkProvider>
    </SlotEntryBoundary>
  );
  return <Context.Provider value={entries}>
    <SessionProviderHost provider={controller}>{children}</SessionProviderHost>
  </Context.Provider>;
}
