import { createContext, useContext } from 'react';

import type { ClientPluginProviderProps } from '@/host/PluginUiSdk';
import { resolvePluginRoutes, type PluginRoutesApi } from '@/plugins/pluginRoutesFallback';
import { PLUGIN_IDS } from '@/services/httpBase';

const Context = createContext<PluginRoutesApi | null>(null);
const standaloneRoutes = resolvePluginRoutes(PLUGIN_IDS.WORKFLOWS);

export function useWorkflowRoutes(standalone = false) {
  return useContext(Context) ?? (standalone ? standaloneRoutes : null);
}

export function WorkflowProvider({ sdk, children }: ClientPluginProviderProps) {
  return <Context.Provider value={sdk.routes}>{children}</Context.Provider>;
}
