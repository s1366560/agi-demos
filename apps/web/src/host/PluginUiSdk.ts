import type {
  ClientPluginProviderEntry, ClientPluginViewComponent, HeaderActionComponent, PluginSettingsActionComponent,
  PluginSettingsViewComponent, PluginUiSdk, SidebarWidgetEntry,
} from '@agistack/plugin-ui-sdk';
import { pendingClient } from './notifications/pending';
import { scopedNavigation, type NavigationReader } from './rightbar/assembly';
import { createUiServices } from '@/plugins/packages/uiServices';
import { pluginRouteEventSource, pluginRouteStream } from '@/services/pluginRouteStream';
import { subscribePluginEvents, validateEventTopicPattern } from '@/services/hostEventStream';
import { hostApiClient, pluginAssetUrl, pluginFetch, pluginRouteUrl, pluginWsUrl, subscribeHostEvents } from '@/services/hostApiClient';
import { pluginFetchWithHeaders, requestBlob } from '@/services/httpBase';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import type { PrincipalDto } from '@/generated/PrincipalDto';

export type * from '@agistack/plugin-ui-sdk';

const lifetimes = new WeakMap<PluginUiSdk, AbortController>();
const readers = new WeakMap<PluginUiSdk, () => PluginUiSdk['settings']>();

/** Share Host lifetime and service ports, never the CAS base of another view's draft. */
export function forSettingsEditor(sdk: PluginUiSdk): PluginUiSdk {
  const settings = readers.get(sdk);
  return settings ? { ...sdk, settings: settings() } : sdk;
}

/** The shell owns the lifetime of all subscriptions and streams it issued. */
export function disposePluginUiSdk(sdk: PluginUiSdk) {
  lifetimes.get(sdk)?.abort();
  lifetimes.delete(sdk);
}

export function createPluginUiSdk(
  pluginId: string,
  opts: {
    readNavigation?: NavigationReader;
    getPrincipal: () => PrincipalDto | null;
    getActivePlugins?: () => readonly string[];
    getMessages?: () => import('@/plugins/packages/translations').PackageMessages | undefined;
    generation?: string;
    lease?: UiLeaseDto;
    pageLease?: boolean;
    pendingOwner?: boolean;
    notificationGeneration?: string;
    sources?: import('@/plugins/packages/uiServices').ScopeSources;
    navigate: (viewId: string) => void;
    notify: (message: string) => void;
    notices?: import('./notifications/store').NotificationStore;
    onSettingsUpdated?: () => void;
  },
): PluginUiSdk {
  const lifetime = new AbortController();
  const lease = opts.lease;
  const bound = lease?.graph.plugins.find(row => row.plugin_id === pluginId);
  if (lease && (lease.plugin_id !== pluginId || lease.generation !== opts.generation || !bound)) {
    throw Error('UI execution mismatch');
  }
  const bind = (signal?: AbortSignal | null) =>
    signal ? AbortSignal.any([lifetime.signal, signal]) : lifetime.signal;
  const track = (dispose: () => void) => {
    let closed = false;
    const stop = () => {
      if (closed) return;
      closed = true;
      lifetime.signal.removeEventListener('abort', stop);
      dispose();
    };
    lifetime.signal.addEventListener('abort', stop, { once: true });
    return stop;
  };
  const owner = () => {
    const principal = opts.getPrincipal();
    return JSON.stringify([principal?.tenant_id, principal?.user_id, principal?.project_id]);
  };
  const checkOwner = (expected: string) => {
    lifetime.signal.throwIfAborted();
    if (owner() !== expected) throw new Error('Settings account changed');
  };
  function newReader(): PluginUiSdk['settings'] {
    let base: { revision: number; patchRevision?: number; owner: string } | undefined;
    let generation = 0;
    let writing = false;
    let verify = false;
    return {
      get: async () => {
        lifetime.signal.throwIfAborted();
        if (writing) throw new Error('Settings update in progress');
        const principal = owner();
        const read = ++generation;
        const result = await hostApiClient.getPluginConfigVersioned(pluginId, lifetime.signal);
        checkOwner(principal);
        if (read !== generation) throw new Error('Superseded settings read');
        base = { revision: result.revision, patchRevision: result.patchRevision, owner: principal };
        verify = false;
        return result.config;
      },
      update: async config => {
        const principal = base?.owner ?? owner();
        checkOwner(principal);
        if (writing || verify) throw new Error('Reload settings before updating');
        ++generation;
        writing = true;
        try {
          const snapshot = base ?? await hostApiClient.getPluginConfigVersioned(pluginId, lifetime.signal);
          checkOwner(principal);
          if (snapshot.patchRevision == null) throw new Error('Missing profile revision');
          const result = await hostApiClient.updatePluginConfig(pluginId, {
            config, expected_revision: snapshot.revision, expected_patch_revision: snapshot.patchRevision,
          });
          checkOwner(principal);
          base = { revision: result.revision, patchRevision: result.patchRevision, owner: principal };
          opts.onSettingsUpdated?.();
          return result.config;
        } catch (error) {
          verify = true;
          throw error;
        } finally { writing = false; }
      },
    };
  }
  const { scope, commands, ui } = createUiServices(pluginId, opts, lifetime.signal);
  const scopedUrl = (url: string) => {
    lifetime.signal.throwIfAborted();
    if (!opts.generation) return url;
    const target = new URL(url,location.origin);
    target.searchParams.set('__agistack_generation', opts.generation);
    // Only page providers support direct media and WS lease preconditions.
    if (lease && opts.pageLease) target.searchParams.set('__agistack_lease',lease.lease_id);
    else target.searchParams.delete('__agistack_lease');
    return target.pathname + target.search;
  };
  const request = (init?: RequestInit) => {
    const signal = bind(init?.signal);
    if (!opts.generation) return { ...init, signal };
    const headers = new Headers(init?.headers);
    headers.set('x-agistack-plugin-generation', opts.generation);
    if (lease) headers.set('x-agistack-ui-lease', lease.lease_id);
    else headers.delete('x-agistack-ui-lease');
    return { ...init, signal, headers };
  };
  // A UI lease pins an artifact and has its own transport generation. Only a
  // lease for the live artifact carries a notification declaration.
  const policy = lease?.assembly?.notification_policies?.[pluginId];
  const generation = lease ? (policy ? opts.notificationGeneration : undefined) : opts.generation;
  const publication = opts.notices?.connectPlugin(pluginId, generation, lifetime.signal);
  const sdk: PluginUiSdk = {
    pluginId, scope, commands,
    execution: lease && Object.freeze({id: lease.lease_id, generation: lease.generation}),
    rightbar: opts.readNavigation && scopedNavigation(pluginId, () => scope.getSnapshot().sessionId,
      lifetime.signal, opts.readNavigation),
    routes: {
      stream: (path, body, options) => pluginRouteStream(pluginId, path, body, bind(options?.signal), opts.generation, lease?.lease_id),
      eventSource: (path, options) =>
        pluginRouteEventSource(
          pluginId,
          path,
          { signal: bind(options?.signal), lastEventId: options?.lastEventId },
          opts.generation,
          lease?.lease_id,
        ),
      url: (relativePath) => scopedUrl(pluginRouteUrl(pluginId, relativePath)),
      fetchBlob: async (relativePath, signal) => requestBlob(scopedUrl(pluginRouteUrl(pluginId, relativePath)),bind(signal)),
      wsUrl: (relativePath) => scopedUrl(pluginWsUrl(pluginId, relativePath)),
      fetch: <T = unknown>(relativePath: string, init?: RequestInit) =>
        pluginFetch<T>(pluginId, relativePath, request(init)),
      fetchWithHeaders: <T = unknown>(relativePath: string, init?: RequestInit) =>
        pluginFetchWithHeaders<T>(pluginId, relativePath, request(init)),
    },
    assets: {
      url: (assetPath) => {
        lifetime.signal.throwIfAborted();
        const url = pluginAssetUrl(pluginId, assetPath);
        return lease && bound ? url.replace('/assets/', '/leases/' + lease.lease_id + '/modules/' + bound.rev + '/') : url;
      },
    },
    events: {
      publish: async (topic, payload) => {
        lifetime.signal.throwIfAborted();
        const validTopic = validateEventTopicPattern(topic);
        if (validTopic.includes('*')) {
          throw new Error(`Wildcard topic is not allowed for events.publish: '${topic}'`);
        }
        if (!opts.generation) throw new Error('Plugin activation is unavailable');
        const res = await hostApiClient.publishPluginEvent(pluginId, opts.generation,
          { topic: validTopic, payload }, lifetime.signal, ...(lease ? [lease.lease_id] as const : []));
        lifetime.signal.throwIfAborted();
        return { delivered: res.delivered };
      },
      subscribe: (topic, listener) => {
        const validTopic = validateEventTopicPattern(topic);
        if (lifetime.signal.aborted) return () => {};
        const principal = opts.getPrincipal();
        const perms = principal?.permissions ?? [];
        if (perms.includes('host:events:inspect') || perms.includes('*')) {
          return track(subscribeHostEvents([validTopic], listener));
        }
        if (!principal || !perms.includes(`${pluginId}:read`) || validTopic.startsWith('wire.')) {
          return () => {};
        }
        const account = owner();
        return track(subscribePluginEvents(pluginId, validTopic, (frame) => {
          if (owner() === account && frame.tenant_id === principal.tenant_id) listener(frame);
        }));
      },
    },
    settings: newReader(),
    ui: {
      ...ui,
      navigate: view => { if (!lifetime.signal.aborted) opts.navigate(view); },
      notify: message => publication?.notify(message),
      ...publication,
      ...(opts.pendingOwner === false ? {} : pendingClient(opts.notices, pluginId, generation, lifetime.signal)),
    },
    auth: {
      getPrincipal: () => lifetime.signal.aborted ? null : opts.getPrincipal(),
    },
  };
  lifetimes.set(sdk, lifetime);
  readers.set(sdk, newReader);
  return sdk;
}

/**
 * Decoupled client-side view, sidebar widget, settings view,
 * settings action, and plugin provider registry mapping Schema v2 plugin/view
 * IDs to self-contained React components.
 */
class ClientPluginRegistry {
  private readonly headerActions = new Map<string, HeaderActionComponent>();
  private readonly views = new Map<string, ClientPluginViewComponent>();
  private readonly sidebarWidgets = new Map<string, SidebarWidgetEntry>();
  private readonly settingsActions = new Map<string, PluginSettingsActionComponent>();
  private readonly settingsViews = new Map<string, PluginSettingsViewComponent>();
  private readonly providers = new Map<string, ClientPluginProviderEntry>();

  registerProvider(entry: ClientPluginProviderEntry): () => void {
    this.providers.set(entry.pluginId, entry);
    return () => {
      if (this.providers.get(entry.pluginId) === entry) {
        this.providers.delete(entry.pluginId);
      }
    };
  }

  getActiveProviders(activePlugins: string[]): ClientPluginProviderEntry[] {
    const activeSet = new Set(activePlugins);
    return Array.from(this.providers.values())
      .filter((entry) => activeSet.has(entry.pluginId))
      .sort((a, b) => a.order - b.order || a.pluginId.localeCompare(b.pluginId));
  }

  registerHeaderAction(viewId: string, component: HeaderActionComponent): () => void {
    this.headerActions.set(viewId, component);
    return () => {
      if (this.headerActions.get(viewId) === component) {
        this.headerActions.delete(viewId);
      }
    };
  }

  getHeaderAction(viewId: string): HeaderActionComponent | undefined {
    return this.headerActions.get(viewId);
  }

  registerView(fullViewId: string, component: ClientPluginViewComponent): () => void {
    this.views.set(fullViewId, component);
    return () => {
      if (this.views.get(fullViewId) === component) {
        this.views.delete(fullViewId);
      }
    };
  }

  getView(fullViewId: string): ClientPluginViewComponent | undefined {
    return this.views.get(fullViewId);
  }

  listRegisteredViewIds(): string[] {
    return Array.from(this.views.keys());
  }

  registerSidebarWidget(entry: SidebarWidgetEntry): () => void {
    const key = `${entry.pluginId}:${entry.id}`;
    this.sidebarWidgets.set(key, entry);
    return () => {
      if (this.sidebarWidgets.get(key) === entry) {
        this.sidebarWidgets.delete(key);
      }
    };
  }

  getActiveSidebarWidgets(activePlugins: string[]): SidebarWidgetEntry[] {
    const activeSet = new Set(activePlugins);
    return Array.from(this.sidebarWidgets.values())
      .filter((entry) => activeSet.has(entry.pluginId))
      .sort((a, b) => a.order - b.order || a.id.localeCompare(b.id));
  }

  registerSettingsAction(
    pluginId: string,
    component: PluginSettingsActionComponent,
  ): () => void {
    this.settingsActions.set(pluginId, component);
    return () => {
      if (this.settingsActions.get(pluginId) === component) {
        this.settingsActions.delete(pluginId);
      }
    };
  }

  getSettingsAction(pluginId: string): PluginSettingsActionComponent | undefined {
    return this.settingsActions.get(pluginId);
  }

  registerSettingsView(
    fullViewId: string,
    component: PluginSettingsViewComponent,
  ): () => void {
    this.settingsViews.set(fullViewId, component);
    return () => {
      if (this.settingsViews.get(fullViewId) === component) {
        this.settingsViews.delete(fullViewId);
      }
    };
  }

  getSettingsView(fullViewId: string): PluginSettingsViewComponent | undefined {
    return this.settingsViews.get(fullViewId);
  }
}

export const clientPluginRegistry = new ClientPluginRegistry();
