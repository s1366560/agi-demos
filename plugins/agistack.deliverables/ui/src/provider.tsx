import { usePageIssue, type PageIssue } from './feedback';
import { createContext, useCallback, useContext, useMemo, useRef, useState, type ReactNode } from 'react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { DeliverableDto } from '@agistack/deliverables-contracts/generated/DeliverableDto';
import type { DeliverablePage } from '@agistack/deliverables-contracts/generated/DeliverablePage';

const Context = createContext({
  active: false,
  failed:false,
  report: (_issue:PageIssue|undefined) => {},
  id: null as string | null,
  items: [] as DeliverableDto[],
  refreshDeliverables: async (_id: string) => {},
});
export const useDeliverables = () => useContext(Context);

export function DeliverablesProvider({ sdk, children }: { sdk: PluginUiSdk; children: ReactNode }) {
  const report = usePageIssue(sdk);
  const [state, setState] = useState<{ id: string | null; items: DeliverableDto[]; failed:boolean }>(
    { id: null, items: [], failed:false });
  const generation = useRef(0);
  const refreshDeliverables = useCallback(async (id: string) => {
    const seq = ++generation.current;
    const path = '/sessions/' + encodeURIComponent(id) + '/deliverables';
    const items: DeliverableDto[] = [];
    const current = () => seq === generation.current && sdk.scope.getSnapshot().sessionId === id;
    try {
      let cursor = 0;
      do {
        const page = await sdk.routes.fetch<DeliverablePage | DeliverableDto[]>(
          path + '?limit=32' + (cursor ? '&cursor=' + cursor : ''),
        );
        if (!current()) return;
        if (Array.isArray(page)) {
          items.push(...page);
          break;
        }
        items.push(...page.items);
        if (page.next_cursor === null) break;
        if (page.next_cursor <= cursor) throw new Error('Invalid deliverables cursor');
        cursor = page.next_cursor;
      } while (current());
      // Reverse after joining pages so the newest submission is always
      // first, even when several cards share a timestamp.
      if (current()) setState({ id, items: items.reverse(), failed:false });
    } catch {
      // Never leave another session's history visible after access changes.
      if (current()) setState({ id, items: [], failed:true });
    }
  }, [sdk]);
  return <Context.Provider value={{ ...state, active: true, report, refreshDeliverables }}>{children}</Context.Provider>;
}

export function useDeliverablesHydration() {
  const { active, refreshDeliverables } = useDeliverables();
  return useMemo(() => new Map(active ? [['present_deliverable', refreshDeliverables]] : []),
    [active, refreshDeliverables]);
}
