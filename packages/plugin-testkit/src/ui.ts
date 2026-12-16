import type { PluginScope, PluginUiSdk } from '@agistack/plugin-ui-sdk';

/** Local, network-free SDK. Missing capabilities fail instead of reaching a running Host. */
export function createTestUiSdk(pluginId: string, options: {
  scope?: Partial<PluginScope>;
  fetch?: (path: string, init?: RequestInit) => Promise<unknown>;
  fetchWithHeaders?: (path: string, init?: RequestInit) => Promise<{ data: unknown; headers: Headers }>;
  commands?: PluginUiSdk['commands'];
  ui?: Partial<PluginUiSdk['ui']>;
} = {}) {
  let snapshot: PluginScope = Object.freeze({
    sessionId: null, locale: 'en', folderCount: 0, projections: Object.freeze({}), ...options.scope,
  });
  const listeners = new Set<() => void>();
  type Listener = Parameters<PluginUiSdk['events']['subscribe']>[1];
  const topics = new Map<string, Set<Listener>>();
  const unavailable = (): never => { throw new Error('Test capability not provided'); };
  const sdk: PluginUiSdk = {
    pluginId,
    scope: {
      getSnapshot: () => snapshot,
      subscribe: fn => { listeners.add(fn); return () => { listeners.delete(fn); }; },
    },
    routes: {
      url: unavailable,
      fetch: async <T>(path: string, init?: RequestInit) =>
        options.fetch ? await options.fetch(path, init) as T : unavailable(),
      fetchWithHeaders: async <T>(path: string, init?: RequestInit) => {
        if (options.fetchWithHeaders) {
          return (await options.fetchWithHeaders(path, init)) as { data: T; headers: Headers };
        }
        if (options.fetch) {
          return { data: (await options.fetch(path, init)) as T, headers: new Headers() };
        }
        return unavailable();
      },
      stream: unavailable,
    },
    commands: options.commands ?? { available: () => false, execute: unavailable },
    ui: { navigate: unavailable, notify: unavailable, translate: key => key, Markdown: ({ text }) => text, ...options.ui },
    assets: { url: unavailable },
    events: {
      publish: unavailable,
      subscribe: (topic, fn) => {
        const subscriptions = topics.get(topic) ?? new Set<Listener>();
        topics.set(topic, subscriptions);
        subscriptions.add(fn);
        return () => {
          subscriptions.delete(fn);
          if (!subscriptions.size) topics.delete(topic);
        };
      },
    },
    auth: { getPrincipal: () => null },
    settings: { get: unavailable, update: unavailable },
  };
  return {
    sdk,
    get topics() { return Array.from(topics.keys()); },
    emit(topic: string, payload: Record<string, unknown>) {
      topics.get(topic)?.forEach(fn => fn({ topic, payload, source_plugin: pluginId, seq: 1,
        event_id: 'event', trace_id: 'trace', timestamp_ms: 1, tenant_id: 'tenant' }));
    },
    setScope(update: Partial<PluginScope>) {
      snapshot = Object.freeze({ ...snapshot, ...update });
      listeners.forEach(fn => fn());
    },
  };
}
