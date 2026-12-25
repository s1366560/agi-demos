import { useCallback, useLayoutEffect, useMemo, useRef } from 'react';
import { createPluginUiSdk, disposePluginUiSdk, type PluginUiSdk } from './PluginUiSdk';
import type { PackageMessages } from '@/plugins/packages/translations';
import type { ScopeSources } from '@/plugins/packages/uiServices';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import type { PrincipalDto } from '@/generated/PrincipalDto';

/** One SDK lifetime per active instance, shared across providers, slots and editors. */
export function useHostPluginSdk(
  active: string[], principal: PrincipalDto | null, navigate: (view: string) => void,
  notify: (message: string) => void, refresh: () => Promise<void>,
  versions?: Record<string, string>, sources?: ScopeSources,
  readNavigation?: import('./rightbar/assembly').NavigationReader,
  pages?: ReadonlyMap<string,UiLeaseDto>, messages?: PackageMessages,
  notices?: import('./notifications/store').NotificationStore,
  viewPages?: ReadonlyMap<string, UiLeaseDto>,
) {
  const state = useRef({ active, principal, navigate, notify, refresh, messages });
  state.current = { active, principal, navigate, notify, refresh, messages };
  // Old subscriptions and cached permissions must not survive a change in authority.
  const authority = JSON.stringify([principal?.tenant_id, principal?.project_id, principal?.user_id,
    principal?.role, principal?.permissions.slice().sort()]);
  const cache = useMemo(() => new Map<string, PluginUiSdk>(), [authority, sources, notices]);

  const keyFor = useCallback((id: string, page: UiLeaseDto | null | undefined = pages?.get(id)) => {
    return JSON.stringify([id, page?.generation ?? versions?.[id], page?.lease_id]);
  }, [versions, pages]);
  useLayoutEffect(() => {
    const views = new Set(Array.from(viewPages?.values() ?? [], view => keyFor(view.plugin_id, view)));
    for (const [id, sdk] of cache) {
      if (active.includes(sdk.pluginId) && (keyFor(sdk.pluginId) === id || views.has(id) || keyFor(sdk.pluginId, null) === id)) continue;
      disposePluginUiSdk(sdk);
      cache.delete(id);
    }
  }, [active, cache, keyFor, viewPages]);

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

  return useCallback((pluginId: string, target?: UiLeaseDto | string | null) => {
    const surface = target && typeof target === 'object' ? target : undefined;
    const page = target === null ? undefined
      : (typeof target === 'string' ? viewPages?.get(target) : undefined) ?? pages?.get(pluginId);
    const key = keyFor(pluginId, target === null ? null : page);
    const existing = !surface && cache.get(key);
    if (existing) return existing;
    const lease = surface ?? page;
    const sdk = createPluginUiSdk(pluginId, {
      // A panel of a streaming package may open its own PTY. Use that
      // panel's lease, never the page's generation or the current release.
      sources, readNavigation, lease,
      pageLease: !!lease && target !== null && (!!pages?.has(pluginId) || (typeof target === 'string' && !!viewPages?.has(target))),
      pendingOwner: !surface,
      notificationGeneration: versions?.[pluginId],
      generation: lease?.generation ?? versions?.[pluginId],
      getPrincipal: () => state.current.principal,
      getActivePlugins: () => state.current.active,
      getMessages: () => state.current.messages,
      navigate: view => state.current.navigate(view),
      notify: message => state.current.notify(message),
      notices,
      onSettingsUpdated: () => void state.current.refresh(),
    });
    if (!surface) cache.set(key, sdk);
    return sdk;
  }, [cache, keyFor, versions, sources, readNavigation, pages, notices, viewPages]);
}
