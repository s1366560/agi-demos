import { createContext, useContext, useMemo, useSyncExternalStore, type ReactNode } from 'react';
import type { PluginUiSdk } from './types';

const Context = createContext<PluginUiSdk | null>(null);
const empty = Object.freeze({});

/** A root slot or an inactive session cannot inherit the active session projection. */
export function PluginSdkProvider({ sdk, sessionId, children }: {
  sdk: PluginUiSdk;
  sessionId?: string | null;
  children: ReactNode;
}) {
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
    return { ...sdk, scope: { ...sdk.scope, getSnapshot } };
  }, [sdk, sessionId]);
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
