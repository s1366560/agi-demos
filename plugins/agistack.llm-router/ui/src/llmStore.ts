import { create } from 'zustand';
import { denied } from './llm/access';

import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { ConfigureLlmProviderResponse } from '@agistack/llm-router-contracts/generated/ConfigureLlmProviderResponse';
import type { LlmRouterStatusDto } from '@agistack/llm-router-contracts/generated/LlmRouterStatusDto';

type Routes = PluginUiSdk['routes'];

export interface LlmStoreState {
  status: LlmRouterStatusDto | null;
  loading: boolean;
  unavailable: boolean;
  revision: number;

  fetchStatus: (routes: Routes) => Promise<LlmRouterStatusDto | null>;
  applyConfigureResult: (res: ConfigureLlmProviderResponse) => void;
  notifyChanged: (routes: Routes) => Promise<LlmRouterStatusDto | null>;
  reset: () => void;
}

const initialState = {
  status: null as LlmRouterStatusDto | null,
  loading: false,
  unavailable: false,
  revision: 0,
};

let inflightFetch: Promise<LlmRouterStatusDto | null> | null = null;

export const useLlmStore = create<LlmStoreState>((set, get) => ({
  ...initialState,

  fetchStatus: async (routes) => {
    if (inflightFetch) return inflightFetch;
    set({ loading: true });
    const request = routes.fetch<LlmRouterStatusDto>('/status')
      .then((status) => {
        if (inflightFetch === request) set({ status, loading: false, unavailable: false });
        return status;
      })
      .catch((error) => {
        if (inflightFetch === request) {
          const status = denied(error) ? null : get().status;
          set({ loading: false, status, unavailable: status === null });
        }
        return null;
      })
      .finally(() => {
        if (inflightFetch === request) inflightFetch = null;
      });
    inflightFetch = request;
    return request;
  },

  applyConfigureResult: (res) => {
    inflightFetch = null;
    set((s) => {
      const prev = s.status;
      return {
        unavailable: false,
        loading: false,
        revision: s.revision + 1,
        status: {
          can_configure: prev?.can_configure,
          provider: res.provider_id,
          provider_name: res.provider_name,
          logo_url: prev && prev.provider === res.provider_id ? prev.logo_url : null,
          model: res.model_id,
          model_name: res.model_name,
          base_url: res.base_url,
          llm_intelligence: res.llm_intelligence,
          context_limit: prev && prev.model === res.model_id ? prev.context_limit : 0,
          output_limit: prev && prev.model === res.model_id ? prev.output_limit : 0,
          supports_vision: prev && prev.model === res.model_id ? prev.supports_vision : false,
          supports_tools:
            prev && prev.model === res.model_id ? prev.supports_tools : res.llm_intelligence,
          supports_reasoning:
            prev && prev.model === res.model_id ? prev.supports_reasoning : false,
          configured_providers: prev?.configured_providers ?? [],
          catalog_source: prev?.catalog_source ?? 'builtin',
          catalog_synced_at_ms: prev?.catalog_synced_at_ms ?? null,
        },
      };
    });
  },

  notifyChanged: async (routes) => {
    inflightFetch = null;
    set((s) => ({ revision: s.revision + 1 }));
    return get().fetchStatus(routes);
  },

  reset: () => {
    inflightFetch = null;
    set(initialState);
  },
}));
