import { createContext, useContext, useInsertionEffect, useMemo, useSyncExternalStore, type ReactNode } from 'react';
import type { PluginUiSdk } from './types';

const Context = createContext<PluginUiSdk | null>(null);
const empty = Object.freeze({});

/** A root slot or an inactive session cannot inherit the active session projection. */
export function PluginSdkProvider({ sdk, sessionId, children }: {
  sdk: PluginUiSdk;
  sessionId?: string | null;
  children: ReactNode;
}) {
  // The shared SDK follows the active session. A slot's late callbacks must
  // instead expire with that particular mount, even on a return to the same id.
  const mount = useMemo(() => ({ live: false }), [sdk, sessionId]);
  useInsertionEffect(() => {
    mount.live = true;
    return () => { mount.live = false; };
  }, [mount]);
  const value = useMemo(() => {
    if (sessionId === undefined) return sdk;
    let previous: ReturnType<typeof sdk.scope.getSnapshot> | undefined;
    let snapshot: ReturnType<typeof sdk.scope.getSnapshot>;
    const getSnapshot = () => {
      const current = sdk.scope.getSnapshot();
      if (current !== previous) {
        previous = current;
        snapshot = sessionId && sessionId === current.sessionId ? current :
          Object.freeze({ ...current, sessionId: null, projections: empty });
      }
      return snapshot;
    };
    const current = () => mount.live && sdk.scope.getSnapshot().sessionId === sessionId;
    const nav = sdk.rightbar;
    const rightbar: PluginUiSdk['rightbar'] = nav && {
      openResource: spec => current() ? nav.openResource(spec) : undefined,
      openTab: spec => current() ? nav.openTab(spec) : undefined,
      focusTab: id => { if (current()) nav.focusTab(id); },
      closeTab: id => { if (current()) nav.closeTab(id); },
      moveTab: (id, location) => { if (current()) nav.moveTab(id, location); },
      toggleRightbar: () => { if (current()) nav.toggleRightbar(); },
      toggleBottom: () => { if (current()) nav.toggleBottom(); },
    };
    const allowed = (name: string) =>
      name === 'plan.open' || name === 'workspace.openFile' ? current() : true;
    const commands: PluginUiSdk['commands'] = {
      available: name => allowed(name) && sdk.commands.available(name),
      execute: (name, args) => allowed(name)
        ? sdk.commands.execute(name, args)
        : Promise.reject(new Error('Inactive navigation scope')),
    };
    return { ...sdk, scope: { ...sdk.scope, getSnapshot }, rightbar, commands };
  }, [sdk, sessionId, mount]);
  return <Context.Provider value={value}>{children}</Context.Provider>;
}

export function usePluginSdk(): PluginUiSdk {
  const sdk = useContext(Context);
  if (!sdk) throw new Error('PluginSdkProvider is required');
  return sdk;
}

export function usePluginScope(provided?: PluginUiSdk) {
  const context = useContext(Context);
  const sdk = provided ?? context;
  if (!sdk) throw new Error('PluginSdkProvider is required');
  const { subscribe, getSnapshot } = sdk.scope;
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
}

export function usePluginProjection<T = unknown>(id: string): T | undefined {
  return usePluginScope().projections[id] as T | undefined;
}
