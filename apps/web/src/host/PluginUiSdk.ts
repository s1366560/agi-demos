import type React from 'react';

import {
  hostApiClient,
  pluginAssetUrl,
  pluginFetch,
  pluginRouteUrl,
  pluginWsUrl,
  subscribeHostEvents,
} from '@/services/hostApiClient';
import { validateEventTopicPattern } from '@/services/hostEventStream';

import type { EventStreamFrameDto } from '@/generated/EventStreamFrameDto';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblySettingsSectionDto } from '@/generated/UiAssemblySettingsSectionDto';

/**
 * Strictly scoped Host SDK passed into every frontend plugin view (both
 * `client_module` React views and `sandbox_iframe` postMessage bridges).
 *
 * Plugins NEVER access raw Host credentials or call arbitrary unowned endpoints;
 * all HTTP traffic is strictly scoped to `/api/v1/p/{pluginId}/*`, all settings
 * are scoped to `/api/v1/plugins/{pluginId}/config`, and cross-plugin IPC flows
 * strictly through the Host Event Bus.
 */
export interface PluginUiSdk {
  readonly pluginId: string;
  readonly routes: {
    url: (relativePath: string) => string;
    wsUrl?: (relativePath: string) => string;
    fetch: <T = unknown>(relativePath: string, init?: RequestInit) => Promise<T>;
  };
  readonly assets: {
    url: (assetPath: string) => string;
  };
  readonly events: {
    publish: (topic: string, payload: Record<string, unknown>) => Promise<{ delivered: number }>;
    subscribe: (topic: string, listener: (event: EventStreamFrameDto) => void) => () => void;
  };
  readonly settings: {
    get: () => Promise<Record<string, unknown>>;
    update: (config: Record<string, unknown>) => Promise<Record<string, unknown>>;
  };
  readonly ui: {
    navigate: (viewId: string) => void;
    notify: (message: string) => void;
  };
  readonly auth: {
    getPrincipal: () => PrincipalDto | null;
  };
}

/**
 * Generic low-frequency runtime status bridge passed by the Host shell to active
 * `ClientPluginProvider` components. Contains zero business-domain concepts.
 */
export interface HostRuntimeBridgeApi {
  readonly isViewActive?: () => boolean;
  readonly onMenuCommand?: (callback: (command: string) => void) => () => void;
  readonly setConnectionStatus: (connected: boolean) => void;
  readonly setRuntimeError: (error: string | null) => void;
  readonly setActiveScopeKey: (scopeKey: string | null) => void;
  readonly notify: (message: string) => void;
  readonly navigate: (viewId: string) => void;
}

export interface ClientPluginProviderProps {
  readonly sdk: PluginUiSdk;
  readonly hostRuntime: HostRuntimeBridgeApi;
  readonly children: React.ReactNode;
}

export interface ClientPluginProviderEntry {
  readonly pluginId: string;
  readonly order: number;
  readonly provider: React.ComponentType<ClientPluginProviderProps>;
}

/**
 * Pure Host UI chrome context passed into assembled plugin views, sidebar
 * widgets, and rightbar tabs. Contains strictly Host platform actions and
 * zero business-plugin domain callbacks.
 */
export interface HostViewContext {
  principal: PrincipalDto | null;
  sidebarOpen: boolean;
  rightbarOpen: boolean;
  onToggleSidebar: () => void;
  onToggleRightbar: () => void;
  onOpenFile: (path: string, line?: number) => void;
  onOpenChanges: (path?: string) => void;
  onOpenSettings: (category?: string, target?: PluginSettingsTarget) => void;
  onOpenCommandPalette: () => void;
  onCloseView?: () => void;
  onNavigateView: (viewId: string) => void;
  onNotify: (message: string) => void;
  onAssemblyChanged: () => Promise<void>;
}

export interface RightbarTabRegistration {
  pluginId: string;
  kind: string;
  titleKey: string;
  descriptionKey?: string;
  icon: string;
  order: number;
  multiple?: boolean;
  component: React.ComponentType<{
    sdk: PluginUiSdk;
    host: HostViewContext;
    params?: Record<string, unknown>;
    revision: number;
  }>;
}

export interface ClientPluginViewProps {
  sdk: PluginUiSdk;
  host: HostViewContext;
}

export type ClientPluginViewComponent = React.ComponentType<ClientPluginViewProps>;

export interface SidebarWidgetEntry {
  pluginId: string;
  id: string;
  order: number;
  component: ClientPluginViewComponent;
}

export interface PluginSettingsActionProps {
  sdk: PluginUiSdk;
  value: Record<string, unknown>;
}

export type PluginSettingsActionComponent = React.ComponentType<PluginSettingsActionProps>;

/** A transient, untrusted navigation hint delivered only to the named settings view. */
export interface PluginSettingsTarget {
  viewId: string;
  tab: string;
  params?: Readonly<Record<string, string>>;
}

export interface PluginSettingsViewProps {
  initialTarget?: PluginSettingsTarget;
  onClose?: () => void;
  registerCloseGuard?: (guard: () => boolean) => () => void;
  sdk: PluginUiSdk;
  section: UiAssemblySettingsSectionDto;
  onSave: (pluginId: string, nextValue: Record<string, unknown>) => Promise<void>;
  onRefreshAssembly: () => Promise<void>;
}

type HeaderActionComponent = React.ComponentType<{ sdk: PluginUiSdk; open: () => void }>;

export type PluginSettingsViewComponent = React.ComponentType<PluginSettingsViewProps>;

export function createPluginUiSdk(
  pluginId: string,
  opts: {
    getPrincipal: () => PrincipalDto | null;
    navigate: (viewId: string) => void;
    notify: (message: string) => void;
    onSettingsUpdated?: () => void;
  },
): PluginUiSdk {
  let revision: number | undefined;
  const owner = () => {
    const principal = opts.getPrincipal();
    return JSON.stringify([principal?.tenant_id, principal?.user_id]);
  };
  let settingsOwner: string | undefined;
  const checkOwner = (expected: string) => {
    if (owner() !== expected) throw new Error('Settings account changed');
  };
  return {
    pluginId,
    routes: {
      url: (relativePath) => pluginRouteUrl(pluginId, relativePath),
      wsUrl: (relativePath) => pluginWsUrl(pluginId, relativePath),
      fetch: <T = unknown>(relativePath: string, init?: RequestInit) =>
        pluginFetch<T>(pluginId, relativePath, init),
    },
    assets: {
      url: (assetPath) => pluginAssetUrl(pluginId, assetPath),
    },
    events: {
      publish: async (topic, payload) => {
        const validTopic = validateEventTopicPattern(topic);
        if (validTopic.includes('*')) {
          throw new Error(`Wildcard topic is not allowed for events.publish: '${topic}'`);
        }
        const res = await hostApiClient.publishEvent({ topic: validTopic, payload });
        return { delivered: res.delivered };
      },
      subscribe: (topic, listener) => {
        const validTopic = validateEventTopicPattern(topic);
        const principal = opts.getPrincipal();
        if (
          principal !== null &&
          !principal.permissions.includes('*') &&
          !principal.permissions.includes('host:events:inspect')
        ) {
          return () => {};
        }
        return subscribeHostEvents([validTopic], listener);
      },
    },
    settings: {
      get: async () => {
        const principal = owner();
        const snapshot = await hostApiClient.getPluginConfigVersioned(pluginId);
        checkOwner(principal);
        settingsOwner = principal;
        revision = snapshot.revision;
        return snapshot.config;
      },
      update: async (config) => {
        const principal = settingsOwner ?? owner();
        const expected = revision ?? (await hostApiClient.getPluginConfigVersioned(pluginId)).revision;
        checkOwner(principal);
        const res = await hostApiClient.updatePluginConfig(pluginId, { config, expected_revision: expected });
        checkOwner(principal);
        settingsOwner = principal;
        revision = res.revision;
        opts.onSettingsUpdated?.();
        return res.config;
      },
    },
    ui: {
      navigate: opts.navigate,
      notify: opts.notify,
    },
    auth: {
      getPrincipal: opts.getPrincipal,
    },
  };
}

/**
 * Decoupled client-side view, sidebar widget, rightbar tab, settings view,
 * settings action, and plugin provider registry mapping Schema v2 plugin/view
 * IDs to self-contained React components.
 */
class ClientPluginRegistry {
  private readonly headerActions = new Map<string, HeaderActionComponent>();
  private readonly views = new Map<string, ClientPluginViewComponent>();
  private readonly sidebarWidgets = new Map<string, SidebarWidgetEntry>();
  private readonly rightbarTabs = new Map<string, RightbarTabRegistration>();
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

  registerRightbarTab(entry: RightbarTabRegistration): () => void {
    this.rightbarTabs.set(entry.kind, entry);
    return () => {
      if (this.rightbarTabs.get(entry.kind) === entry) {
        this.rightbarTabs.delete(entry.kind);
      }
    };
  }

  getRightbarTab(kind: string): RightbarTabRegistration | undefined {
    return this.rightbarTabs.get(kind);
  }

  getActiveRightbarTabs(activePlugins: string[]): RightbarTabRegistration[] {
    const activeSet = new Set(activePlugins);
    return Array.from(this.rightbarTabs.values())
      .filter((entry) => activeSet.has(entry.pluginId))
      .sort((a, b) => a.order - b.order || a.kind.localeCompare(b.kind));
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
