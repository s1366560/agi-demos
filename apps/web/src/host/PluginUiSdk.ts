import type React from 'react';

import { apiClient, pluginAssetUrl, pluginFetch, pluginRouteUrl } from '@/services/apiClient';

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
    fetch: <T = unknown>(relativePath: string, init?: RequestInit) => Promise<T>;
  };
  readonly assets: {
    url: (assetPath: string) => string;
  };
  readonly events: {
    publish: (topic: string, payload: Record<string, unknown>) => Promise<{ delivered: number }>;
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
        const res = await apiClient.publishEvent({ topic, payload });
        return { delivered: res.delivered };
      },
    },
    settings: {
      get: async () => {
        const assembly = await apiClient.getUiAssembly();
        const section = assembly.settings_sections.find((s) => s.plugin_id === pluginId);
        return (section?.value as Record<string, unknown> | undefined) ?? {};
      },
      update: async (config) => {
        const res = await apiClient.updatePluginConfig(pluginId, { config });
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
 * Decoupled client-side view, sidebar widget, rightbar tab, settings view, and
 * settings action registry mapping Schema v2 plugin/view IDs to self-contained
 * React components.
 *
 * `HostAppShell` and `UnifiedSettingsAssembler` have ZERO static imports of
 * business feature panels or plugin IDs; they resolve active UI strictly from
 * `/api/v1/ui/assembly` + this registry.
 */
class ClientPluginRegistry {
  private readonly views = new Map<string, ClientPluginViewComponent>();
  private readonly sidebarWidgets = new Map<string, SidebarWidgetEntry>();
  private readonly rightbarTabs = new Map<string, RightbarTabRegistration>();
  private readonly settingsActions = new Map<string, PluginSettingsActionComponent>();
  private readonly settingsViews = new Map<string, PluginSettingsViewComponent>();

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
