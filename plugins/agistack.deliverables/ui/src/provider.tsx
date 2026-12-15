import { createContext, useCallback, useContext, useMemo, useRef, useState, type ReactNode } from 'react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { DeliverableDto } from '@agistack/deliverables-contracts/generated/DeliverableDto';

const Context = createContext({
  active: false,
  id: null as string | null,
  items: [] as DeliverableDto[],
  refreshDeliverables: async (_id: string) => {},
});
export const useDeliverables = () => useContext(Context);

export function DeliverablesProvider({ sdk, children }: { sdk: PluginUiSdk; children: ReactNode }) {
  const [state, setState] = useState<{ id: string | null; items: DeliverableDto[] }>({ id: null, items: [] });
  const generation = useRef(0);
  const refreshDeliverables = useCallback(async (id: string) => {
    const seq = ++generation.current;
    const path = '/sessions/' + encodeURIComponent(id) + '/deliverables';
    const items = await sdk.routes.fetch<DeliverableDto[]>(path).catch(() => []);
    if (seq === generation.current && sdk.scope.getSnapshot().sessionId === id) setState({ id, items });
  }, [sdk]);
  return <Context.Provider value={{ ...state, active: true, refreshDeliverables }}>{children}</Context.Provider>;
}

export function useDeliverablesHydration() {
  const { active, refreshDeliverables } = useDeliverables();
  return useMemo(() => new Map(active ? [['present_deliverable', refreshDeliverables]] : []),
    [active, refreshDeliverables]);
}
