import { useLayoutEffect } from 'react';
import type { ClientUiContributions, PluginUiSdk } from '@agistack/plugin-ui-sdk';

type Refresh = ReadonlyMap<string,(session:string)=>Promise<void>>;

// An isolated provider owns the hooks and all response data. Only the
// invalidated tool and session flow from the host to this private document.
export function guestHydration(ui:ClientUiContributions | undefined, name:string | undefined, sdk:PluginUiSdk) {
  const bindings = ui?.ports?.version === 1 && ui.ports.bindings;
  const useHydration = name && bindings && Object.hasOwn(bindings,name)
    ? bindings[name] as (()=>Refresh) : undefined;
  let current:Refresh | undefined;
  let pending:{tool:string;session:string} | undefined;
  function hydrate(tool:string,session:string) {
    if (!useHydration || sdk.scope.getSnapshot().sessionId !== session) return;
    if (!current) {
      pending = {tool,session};
      return;
    }
    void current.get(tool)?.(session);
  }
  function Hydration() {
    const active = useHydration?.();
    useLayoutEffect(()=>{
      current = active;
      const last = pending;
      pending = undefined;
      if (last && current) hydrate(last.tool,last.session);
      return () => { current = undefined; };
    },[active]);
    return null;
  }
  return {Hydration,hydrate};
}
