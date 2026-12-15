import { useEffect, useState } from 'react';
import React from 'react';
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
  config?: unknown;
  styles?: string[];
  error?: Error;
}

export function useClientModule(id: string, url: string, name?: string, load?: ModuleLoader) {
  const key = JSON.stringify([id, url, name]);
  const [state, set] = useState<Loaded>();
  const current = state?.key === key ? state : undefined;
  usePluginStyles(id, current?.styles);
  useEffect(() => {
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
        const { exports, config, moduleUrl } = await loadClientEntry(id, url, load, controller.signal);
        const module = exports as Record<string, unknown>;
        const component = name ? module[name] : module.default ?? module.View;
        if (typeof component !== 'function' &&
            !(component && typeof component === 'object' && '$$typeof' in component)) {
          throw Error(`Missing React component export '${name ?? 'default or View'}'`);
        }
        const styles = pluginStyles(moduleUrl, exports);
        if (!controller.signal.aborted) set(previous => ({
          key, component, config,
          styles: previous?.key === key && previous.styles?.join() === styles.join() ? previous.styles : styles,
        }));
      } catch (error) {
        if (!controller.signal.aborted) set({ key, error: error instanceof Error ? error : Error('Module failed') });
      } finally {
        busy = false;
        if (!controller.signal.aborted) {
          timer = window.setTimeout(() => {
            if (!document.hidden) void refresh();
          }, Math.max(0, 90_000 - (Date.now() - last)));
        }
      }
    };
    const renew = () => {
      if (!document.hidden && Date.now() - last >= 90_000) void refresh();
    };
    void refresh();
    document.addEventListener('visibilitychange', renew);
    return () => {
      controller.abort();
      unsubscribe();
      window.clearTimeout(timer);
      document.removeEventListener('visibilitychange', renew);
    };
  }, [key, id, url, name, load]);
  return current;
}
