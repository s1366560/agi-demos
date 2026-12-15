import { createContext, useCallback, useContext } from 'react';

import type { SkillSummaryDto } from '@agistack/skills-rules-contracts/generated/SkillSummaryDto';
import type { ClientPluginProviderProps, PluginUiSdk } from '@agistack/plugin-ui-sdk';

const Context = createContext<PluginUiSdk['routes'] | null>(null);
export const useSkillRoutes = () => useContext(Context);

export function useListSkills() {
  const routes = useSkillRoutes();
  return useCallback((sessionId: string | null) => {
    const query = sessionId ? '?' + new URLSearchParams({ session_id: sessionId }) : '';
    return routes?.fetch<SkillSummaryDto[]>('/skills' + query) ?? Promise.resolve([]);
  }, [routes]);
}

export function SkillsProvider({ sdk, children }: ClientPluginProviderProps) {
  return <Context.Provider value={sdk.routes}>{children}</Context.Provider>;
}
