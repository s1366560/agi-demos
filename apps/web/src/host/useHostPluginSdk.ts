import { useCallback, useLayoutEffect, useMemo, useRef } from 'react';
import { createPluginUiSdk, disposePluginUiSdk, type PluginUiSdk } from './PluginUiSdk';
import type { ScopeSources } from '@/plugins/packages/uiServices';
import type { PrincipalDto } from '@/generated/PrincipalDto';

/** One SDK lifetime per active instance, shared across providers, slots and editors. */
export function useHostPluginSdk(
  active: string[], principal: PrincipalDto | null, navigate: (view: string) => void,
  notify: (message: string) => void, refresh: () => Promise<void>,
  versions?: Record<string, string>, sources?: ScopeSources,
  readNavigation?: import('./rightbar/assembly').NavigationReader,
) {
  const state = useRef({ active, principal, navigate, notify, refresh });
  state.current = { active, principal, navigate, notify, refresh };
  // Old subscriptions and cached permissions must not survive a change in authority.
  const authority = JSON.stringify([principal?.tenant_id, principal?.project_id, principal?.user_id,
    principal?.role, principal?.permissions.slice().sort()]);
  const cache = useMemo(() => new Map<string, PluginUiSdk>(), [authority, sources]);

  const keyFor = useCallback((id: string) => JSON.stringify([id, versions?.[id]]), [versions]);
  useLayoutEffect(() => {
    for (const [id, sdk] of cache) {
      if (active.includes(sdk.pluginId) && keyFor(sdk.pluginId) === id) continue;
      disposePluginUiSdk(sdk);
      cache.delete(id);
    }
  }, [active, cache, keyFor]);

  const generation = useRef(0);
  const live = useRef<typeof cache | null>(null);
  useLayoutEffect(() => {
    const previous = live.current;
    live.current = cache;
    if (previous && previous !== cache) {
      previous.forEach(disposePluginUiSdk);
      previous.clear();
    }
    const mount = ++generation.current;
    return () => {
      // Handle StrictMode replay without retiring a cache which was immediately remounted.
      queueMicrotask(() => {
        if (mount !== generation.current) return;
        cache.forEach(disposePluginUiSdk);
        cache.clear();
      });
    };
  }, [cache]);

  return useCallback((pluginId: string) => {
    const existing = cache.get(keyFor(pluginId));
    if (existing) return existing;
    const sdk = createPluginUiSdk(pluginId, {
      sources, readNavigation, generation: versions?.[pluginId],
      getPrincipal: () => state.current.principal,
      getActivePlugins: () => state.current.active,
      navigate: view => state.current.navigate(view),
      notify: message => state.current.notify(message),
      onSettingsUpdated: () => void state.current.refresh(),
    });
    cache.set(keyFor(pluginId), sdk);
    return sdk;
  }, [cache, keyFor, versions, sources, readNavigation]);
}
