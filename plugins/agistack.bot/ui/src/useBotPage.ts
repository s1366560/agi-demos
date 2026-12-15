import { useCallback, useEffect, useRef, useState } from 'react';
import { errorText } from './client';

import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotMaterial } from '@agistack/bot-contracts/generated/BotMaterial';
import type { BotRun } from '@agistack/bot-contracts/generated/BotRun';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

export function useBotPage<T extends BotMaterial | BotEnvelope | BotRun>(sdk: PluginUiSdk, path: string, generation = 0) {
  const [entries, setEntries] = useState<T[]>([]);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [before, setBefore] = useState<number>();
  const http = useRef(sdk.routes);
  http.current = sdk.routes;
  const current = useRef<AbortController | null>(null);
  const load = useCallback(async (cursor?: number) => {
    if (!path) return;
    current.current?.abort();
    const controller = new AbortController();
    current.current = controller;
    setError('');
    setBusy(true);
    try {
      const url = cursor == null ? path : path + '&before=' + cursor;
      const page = await http.current.fetch<T[]>(url, { signal: controller.signal, cache:'no-store' });
      if (controller.signal.aborted) return;
      setEntries(prev => [...prev, ...page]);
      setBefore(page.length === 20 ? page.at(-1)?.seq : undefined);
    } catch (e) {
      if (!controller.signal.aborted) setError(errorText(e));
    } finally {
      if (!controller.signal.aborted) setBusy(false);
    }
  }, [path]);
  useEffect(() => {
    setEntries([]);
    setBefore(undefined);
    void load();
    return () => current.current?.abort();
  }, [load, generation]);
  return {
    entries, busy, error, more: before != null || !!error,
    next: () => void load(before),
    prepend: (item: T) => setEntries(prev => [item, ...prev]),
  };
}
