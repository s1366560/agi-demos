import { packageTranslations, type Messages } from '@/plugins/packages/translations';
import { useEffect, useState } from 'react';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import { frameComponent } from './frame/ModuleFrame';
import { IncompatibleUi, loadClientEntry, type ModuleLoader } from './clientBootGraph';
import { onHostAuthTokenChange } from '@/services/httpBase';

interface Loaded {
  key: string;
  component?: unknown;
  exports?: object;
  version?: string;
  config?: unknown;
  messages?: Messages;
  error?: Error;
}

type Surface = 'views' | 'settings';

function selectComponent(module: Record<string, unknown>, name?: string, surface?: Surface) {
  const ui = module.agistackUi as import('@agistack/plugin-ui-sdk').ClientUiContributions | undefined;
  if (ui !== undefined && ui?.sdkVersion !== 1) throw Error('Incompatible plugin UI SDK');
  if (surface && ui) {
    const entries = ui[surface];
    return entries && name && Object.hasOwn(entries, name) ? entries[name] : undefined;
  }
  if (surface === 'settings') return module.Settings ?? module.default ?? module.View;
  return !surface && name ? module[name] : module.default ?? module.View;
}

export function useClientModule(
  id: string, url: string | undefined, name?: string, load?: ModuleLoader, surface?: Surface, activation?: string,
  lease?: UiLeaseDto, slot?: string, providerPort?: string,
) {
  const [attempt, retry] = useState(0);
  const key = JSON.stringify([id, url, name, surface, activation, attempt, slot, providerPort]);
  const [state, set] = useState<Loaded>();
  const current = state?.key === key ? state : undefined;
  useEffect(() => {
    if (!url) return;
    const controller = new AbortController();
    const invalid = () => {
      controller.abort();
      set({ key, error: Error('Account changed') });
    };
    const unsubscribe = onHostAuthTokenChange(invalid);
    let last = 0;
    let busy = false;
    let timer: number | undefined;
    const refresh = async () => {
      if (busy || controller.signal.aborted) return;
      busy = true;
      window.clearTimeout(timer);
      last = Date.now();
      try {
        const entry = await loadClientEntry(
          id, url, load, controller.signal, lease);
        const { exports, config, moduleUrl, version } = entry;
        if ('resources' in entry) {
          const component = frameComponent({
            resources:entry.resources, entry:new URL(moduleUrl,location.origin).href, name:name ?? 'default',
            surface:surface ?? 'slot', config, version, slot, providerPort,
          }, () => { if (!controller.signal.aborted) set({key,error:new IncompatibleUi()}); });
          if (!controller.signal.aborted) set(old => old?.key === key && old.component ? old :
            {key,component,config,version});
          return;
        }
        if (!exports) throw Error('Missing client provider');
        const module = exports as Record<string, unknown>;
        const component = selectComponent(module, name, surface);
        if (typeof component !== 'function' &&
            !(component && typeof component === 'object' && '$$typeof' in component)) {
          throw Error(`Missing React component export '${name ?? 'default or View'}'`);
        }
        const messages = await packageTranslations(id, version, exports);
        if (!controller.signal.aborted) set({key, component, config, exports, messages, version});
      } catch (error) {
        if (!controller.signal.aborted) set({ key, error: error instanceof Error ? error : Error('Module failed') });
      } finally {
        busy = false;
        if (!lease && !controller.signal.aborted) {
          timer = window.setTimeout(() => {
            if (!document.hidden) void refresh();
          }, Math.max(0, 90_000 - (Date.now() - last)));
        }
      }
    };
    const renew = () => {
      if (!lease && !document.hidden && Date.now() - last >= 90_000) void refresh();
    };
    void refresh();
    document.addEventListener('visibilitychange', renew);
    return () => {
      controller.abort();
      unsubscribe();
      window.clearTimeout(timer);
      document.removeEventListener('visibilitychange', renew);
    };
  }, [key, id, url, name, load, surface, lease, slot, providerPort]);
  return current && { ...current, retry: () => retry(count => count + 1) };
}
