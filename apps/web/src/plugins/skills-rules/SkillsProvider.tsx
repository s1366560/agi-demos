import { createContext, useCallback, useContext } from 'react';

import type { SkillSummaryDto } from '@/generated/SkillSummaryDto';
import type { ClientPluginProviderProps } from '@/host/PluginUiSdk';
import { resolvePluginRoutes, type PluginRoutesApi } from '@/plugins/pluginRoutesFallback';
import { PLUGIN_IDS } from '@/services/httpBase';

const Context = createContext<PluginRoutesApi | null>(null);
const standaloneRoutes = resolvePluginRoutes(PLUGIN_IDS.SKILLS_RULES);

export function useSkillRoutes(standalone = false) {
  return useContext(Context) ?? (standalone ? standaloneRoutes : null);
}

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
