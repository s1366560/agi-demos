import { packageTranslations, type Messages } from '@/plugins/packages/translations';
import { useEffect, useState } from 'react';
import React from 'react';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import { pluginStyles, usePluginStyles } from './clientStyles';
import { loadClientEntry, type ModuleLoader } from './clientBootGraph';
import { onHostAuthTokenChange } from '@/services/httpBase';

declare global {
  interface Window {
    __AGISTACK_HOST__?: { readonly React: typeof React };
  }
}

interface Loaded {
  key: string;
  component?: unknown;
  exports?: object;
  version?: string;
  config?: unknown;
  styles?: string[];
  messages?: Messages;
  error?: Error;
}

type Surface = 'views' | 'settings' | 'adapter';

function selectComponent(module: Record<string, unknown>, name?: string, surface?: Surface) {
  const ui = module.agistackUi as import('@agistack/plugin-ui-sdk').ClientUiContributions | undefined;
  if (ui !== undefined && ui?.sdkVersion !== 1) throw Error('Incompatible plugin UI SDK');
  if (surface === 'adapter') {
    if (!ui) throw Error('Missing plugin UI SDK version');
    return;
  }
  if (surface && ui) {
    const entries = ui[surface];
    return entries && name && Object.hasOwn(entries, name) ? entries[name] : undefined;
  }
  if (surface === 'settings') return module.Settings ?? module.default ?? module.View;
  return !surface && name ? module[name] : module.default ?? module.View;
}

export function useClientModule(
  id: string, url: string | undefined, name?: string, load?: ModuleLoader, surface?: Surface, activation?: string,
  lease?: UiLeaseDto, isolated = true,
) {
  const [attempt, retry] = useState(0);
  const key = JSON.stringify([id, url, name, surface, activation, attempt]);
  const [state, set] = useState<Loaded>();
  const current = state?.key === key ? state : undefined;
  usePluginStyles(id, lease && isolated ? undefined : current?.styles);
  useEffect(() => {
    if (!url) return;
    const controller = new AbortController();
    if (!window.__AGISTACK_HOST__) {
      Object.defineProperty(window, '__AGISTACK_HOST__', { value: Object.freeze({ React }) });
    }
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
        const { exports, config, moduleUrl, version } = await loadClientEntry(id, url, load, controller.signal, lease);
        const module = exports as Record<string, unknown>;
        const component = selectComponent(module, name, surface);
        if (surface !== 'adapter' && typeof component !== 'function' &&
            !(component && typeof component === 'object' && '$$typeof' in component)) {
          throw Error(`Missing React component export '${name ?? 'default or View'}'`);
        }
        const styles = pluginStyles(moduleUrl, exports);
        const messages = await packageTranslations(id, version, exports);
        if (!controller.signal.aborted) set(previous => ({
          key, component, config, exports, messages, version,
          styles: previous?.key === key && previous.styles?.join() === styles.join() ? previous.styles : styles,
        }));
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
  }, [key, id, url, name, load, surface, lease]);
  return current && { ...current, retry: () => retry(count => count + 1) };
}
