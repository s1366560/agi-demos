import type React from 'react';
import { useEffect, useState } from 'react';

import {
  hostApiClient,
  pluginAssetUrl,
  pluginFetch,
  pluginRouteUrl,
  subscribeHostEvents,
} from '@/services/hostApiClient';

import type { EventStreamFrameDto } from '@/generated/EventStreamFrameDto';
import type { HealthResponse } from '@/generated/HealthResponse';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiAssemblySettingsSectionDto } from '@/generated/UiAssemblySettingsSectionDto';
import type { UpdateSessionMetaRequest } from '@/generated/UpdateSessionMetaRequest';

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

export interface HostSessionBridgeArgs {
  onNotify: (msg: string) => void;
  onNavigateView: (viewId: string) => void;
  onOpenCommandPalette: () => void;
  onOpenSettings?: () => void;
  onBootstrapHost: () => Promise<UiAssemblyDto | null>;
}

export interface HostSessionBridgeState {
  health: HealthResponse | null;
  wsConnected: boolean;
  activeSessionId: string | null;
  lastError: string | null;
  clearError: () => void;
  handleNewSession: (workspaceRoot?: string) => Promise<void>;
  selectAndHydrate: (sessionId: string) => Promise<void>;
  handleRenameSession: (sessionId: string, title: string) => Promise<void>;
  handleUpdateSessionMeta: (
    sessionId: string,
    update: Partial<UpdateSessionMetaRequest>,
  ) => Promise<void>;
  handleDeleteSession: (sessionId: string) => Promise<void>;
  handleSendMessage: (message: string, attachmentIds?: string[]) => Promise<void>;
  handleSteer: (message: string) => Promise<void>;
  handleCancel: () => Promise<void>;
  handleFork: () => Promise<void>;
  handleResolveApproval: (callId: string, decision: string, text?: string) => Promise<void>;
  handleChangePermissionPreset: (preset: string) => Promise<void>;
  handleChangeExecutionMode: (mode: 'execute' | 'plan') => Promise<void>;
  handleApprovePlan: (approve: boolean, feedback?: string) => Promise<void>;
  handleReloadWorkspace: () => Promise<void>;
}

export type SessionBridgeHook = (args: HostSessionBridgeArgs) => HostSessionBridgeState;

const noopAsync = async (): Promise<void> => {};

/**
 * Default pure-Host session bridge used when no agent-runtime frontend plugin
 * has registered a bridge hook. Bootstraps `/health`, `/auth/me`, and
 * `/ui/assembly` via `hostApiClient` with zero business store coupling.
 */
export function useNoopSessionBridge({
  onBootstrapHost,
}: HostSessionBridgeArgs): HostSessionBridgeState {
  const [health, setHealth] = useState<HealthResponse | null>(null);

  useEffect(() => {
    void (async () => {
      const [h] = await Promise.all([
        hostApiClient.getHealth().catch(() => null),
        onBootstrapHost().catch(() => null),
      ]);
      if (h) setHealth(h);
    })();
  }, [onBootstrapHost]);

  return {
    health,
    wsConnected: Boolean(health),
    activeSessionId: null,
    lastError: null,
    clearError: () => {},
    handleNewSession: noopAsync,
    selectAndHydrate: noopAsync,
    handleRenameSession: noopAsync,
    handleUpdateSessionMeta: noopAsync,
    handleDeleteSession: noopAsync,
    handleSendMessage: noopAsync,
    handleSteer: noopAsync,
    handleCancel: noopAsync,
    handleFork: noopAsync,
    handleResolveApproval: noopAsync,
    handleChangePermissionPreset: noopAsync,
    handleChangeExecutionMode: noopAsync,
    handleApprovePlan: noopAsync,
    handleReloadWorkspace: noopAsync,
  };
}

export interface HostViewContext {
  activeSessionId: string | null;
  principal: PrincipalDto | null;
  sidebarOpen: boolean;
  rightbarOpen: boolean;
  onToggleSidebar: () => void;
  onToggleRightbar: () => void;
  onOpenFile: (path: string, line?: number) => void;
  onOpenChanges: (path?: string) => void;
  onOpenSettings: (category?: string) => void;
  onOpenCommandPalette: () => void;
  onNavigateView: (viewId: string) => void;
  onNotify: (message: string) => void;
  onNewSession: (workspaceRoot?: string) => Promise<void>;
  onSelectSession: (sessionId: string) => Promise<void>;
  onRenameSession: (sessionId: string, title: string) => Promise<void>;
  onUpdateSessionMeta: (
    sessionId: string,
    update: { title?: string; workspace_root?: string; pinned?: boolean; archived?: boolean },
  ) => Promise<void>;
  onDeleteSession: (sessionId: string) => Promise<void>;
  onSendMessage: (message: string, attachmentIds?: string[]) => Promise<void>;
  onSteer: (message: string) => Promise<void>;
  onCancel: () => Promise<void>;
  onFork: () => Promise<void>;
  onResolveApproval: (callId: string, decision: string, text?: string) => Promise<void>;
  onChangePermissionPreset: (preset: string) => Promise<void>;
  onChangeExecutionMode: (mode: 'execute' | 'plan') => Promise<void>;
  onApprovePlan: (approve: boolean, feedback?: string) => Promise<void>;
  onReloadWorkspace: () => Promise<void>;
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

export interface PluginSettingsViewProps {
  sdk: PluginUiSdk;
  section: UiAssemblySettingsSectionDto;
  onSave: (pluginId: string, nextValue: Record<string, unknown>) => Promise<void>;
  onRefreshAssembly: () => Promise<void>;
}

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
  return {
    pluginId,
    routes: {
      url: (relativePath) => pluginRouteUrl(pluginId, relativePath),
      fetch: <T = unknown>(relativePath: string, init?: RequestInit) =>
        pluginFetch<T>(pluginId, relativePath, init),
    },
    assets: {
      url: (assetPath) => pluginAssetUrl(pluginId, assetPath),
    },
    events: {
      publish: async (topic, payload) => {
        const res = await hostApiClient.publishEvent({ topic, payload });
        return { delivered: res.delivered };
      },
      subscribe: (topic, listener) => subscribeHostEvents([topic], listener),
    },
    settings: {
      get: async () => {
        const assembly = await hostApiClient.getUiAssembly();
        const section = assembly.settings_sections.find((s) => s.plugin_id === pluginId);
        return (section?.value as Record<string, unknown> | undefined) ?? {};
      },
      update: async (config) => {
        const res = await hostApiClient.updatePluginConfig(pluginId, { config });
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
 * settings action, and optional session bridge registry mapping Schema v2
 * plugin/view IDs to self-contained React components.
 */
class ClientPluginRegistry {
  private readonly views = new Map<string, ClientPluginViewComponent>();
  private readonly sidebarWidgets = new Map<string, SidebarWidgetEntry>();
  private readonly rightbarTabs = new Map<string, RightbarTabRegistration>();
  private readonly settingsActions = new Map<string, PluginSettingsActionComponent>();
  private readonly settingsViews = new Map<string, PluginSettingsViewComponent>();
  private sessionBridge: SessionBridgeHook | null = null;

  registerSessionBridge(hook: SessionBridgeHook): () => void {
    this.sessionBridge = hook;
    return () => {
      if (this.sessionBridge === hook) {
        this.sessionBridge = null;
      }
    };
  }

  getSessionBridge(): SessionBridgeHook | null {
    return this.sessionBridge;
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
