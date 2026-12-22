import type { guestPage } from './guestPage';
import { Fragment, type ComponentType, type PropsWithChildren } from 'react';
import type { ClientUiContributions, HostRuntimeBridgeApi, PluginUiSdk } from '@agistack/plugin-ui-sdk';

/** Bind only the provider selected by the host. All provider state and
 * callbacks remain inside this document for the lifetime of the frame. */
export function guestProvider(ui:ClientUiContributions | undefined, name:string | undefined, sdk:PluginUiSdk, canOpen = false, page?:ReturnType<typeof guestPage>) {
  const listeners = new Set<()=>void>();
  const reconnect = () => listeners.forEach(listener=>listener());
  const bindings = ui?.ports?.version === 1 && ui.ports.bindings;
  if (ui?.provider || !name || !bindings || !Object.hasOwn(bindings,name)) {
    return {Provider:ui?.provider ?? Fragment,reconnect};
  }
  const hostRuntime: Pick<HostRuntimeBridgeApi,'notify'|'navigate'|'onReconnect'|'isViewAvailable'> = {
    notify:sdk.ui.notify, navigate:sdk.ui.navigate,
    isViewAvailable:id => canOpen && name === 'WorkflowProvider' && id === 'agistack.orchestration:schedules',
    onReconnect:listener=>{
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
  };
  const Binding = bindings[name] as ComponentType<PropsWithChildren<{sdk:PluginUiSdk;hostRuntime:typeof hostRuntime;page?:typeof page}>>;
  function Provider({children}:PropsWithChildren) {
    return <Binding sdk={sdk} hostRuntime={hostRuntime} page={page}>{children}</Binding>;
  }
  return {Provider,reconnect};
}
