import type React from 'react';
import type {
  EventStreamFrameDto,
  PrincipalDto,
  UiAssemblySettingsSectionDto,
} from '@agistack/plugin-contracts';

export interface PluginScope {
  readonly sessionId: string | null;
  readonly workspaceRevision?: number;
  /** Local invalidation stamp, including provider reloads without a server revision. */
  readonly workspaceGeneration?: number;
  /** Invalidate the capabilities panel when optional providers are enabled or revoked. */
  readonly capabilityGeneration?: number;
  readonly folderCount: number;
  readonly locale: string;
  /** Only projections owned by the current plugin, keyed by local projection ID. */
  readonly projections: Readonly<Record<string, unknown>>;
}

/** Children are private to this mounted component and disappear with it. */
export interface PluginChildSlots {
  defineSlot(name: string, mode: 'single' | 'list' | 'keyed' | 'chain' | 'hoc'): () => void;
  register<P>(name: string, contribution: {
    id: string;
    order?: number;
    matchKey?: string;
    render: (props: P, next?: (props?: P) => React.ReactNode, children?: React.ReactNode) => React.ReactNode;
  }): () => void;
}

export interface PluginSlotProps<P = Record<string, unknown>> {
  /** Mount popovers inside this contribution's isolated styles. */
  portalTarget?: HTMLElement;
  inject: (setup: (slots: PluginChildSlots) => void | (() => void)) => () => void;
  outlet: <T>(name: string, props: T, matchKey?: string) => React.ReactNode;
  sdk: PluginUiSdk;
  props: P;
  /** Bound by the host to the owning action_view, never to a foreign target. */
  open?: () => void;
  scope: 'root' | 'session' | 'session_maybe';
  sessionId: string | null;
  config: unknown;
  next?: (props?: P) => React.ReactNode;
  children?: React.ReactNode;
}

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
  /** Opaque execution identity for local state. Never a credential. */
  readonly execution?: Readonly<{ id: string; generation: string }>;
  readonly rightbar?: import('./rightbar').RightbarNavigation;
  readonly pluginId: string;
  readonly routes: {
    stream: <T = unknown>(relativePath: string, body: unknown, options?: { signal?: AbortSignal }) => AsyncIterable<T>;
    eventSource?: <T = unknown>(
      relativePath: string,
      options?: { signal?: AbortSignal; lastEventId?: string },
    ) => AsyncIterable<T>;
    url: (relativePath: string) => string;
    wsUrl?: (relativePath: string) => string;
    /** Authenticated media or export. Credentials never enter the URL. */
    fetchBlob?: (relativePath:string, signal?:AbortSignal) => Promise<Blob>;
    fetch: <T = unknown>(relativePath: string, init?: RequestInit) => Promise<T>;
    fetchWithHeaders?: <T = unknown>(
      relativePath: string,
      init?: RequestInit,
    ) => Promise<{ data: T; headers: Headers }>;
  };
  readonly scope: {
    getSnapshot: () => PluginScope;
    subscribe: (listener: () => void) => () => void;
  };
  readonly commands: {
    available: (command: string) => boolean;
    execute: <T = unknown>(command: string, args?: Record<string, unknown>) => Promise<T>;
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
    translate: (key: string, params?: Record<string, string | number>) => string;
    Markdown: React.ComponentType<{text: string; onOpenFile?: (path: string, line?: number) => void}>;
    navigate: (viewId: string) => void;
    notify: (message: string) => void;
    /** Upsert by opaque ID, scoped to the lifetime of this SDK. */
    publishNotice?: (notice: PluginNotice) => void;
    /** Removed issues leave no history. Resolved ones retain text only. */
    withdrawNotice?: (id: string, reason?: 'resolved' | 'removed') => void;
    /** Handle an explicit open_record gesture for an item read from the declared source. */
    onPendingNotice?: (open: (id: string, revision: number) => void | Promise<void>) => () => void;
    /** Invalidate the host's read-only source after a business record changes. */
    refreshPendingNotices?: () => void;
    /** Only suppress duplicate badges for these records on the current view and session. */
    showingPendingNotices?: (ids: readonly string[]) => void;
  };
  readonly auth: {
    getPrincipal: () => PrincipalDto | null;
  };
}

/** A current issue owned by the publishing SDK. Only provide safe user-facing text.
 * Actions run locally and are discarded when the issue or SDK is retired. */
export interface PluginNotice {
  readonly kind?: 'notice' | 'action_required';
  readonly reason?: string;
  readonly id: string;
  readonly title: string;
  readonly detail?: string;
  /** Safe context for the group, such as the session creation time. */
  readonly context?: string;
  readonly sessionId?: string;
  readonly viewId?: string;
  readonly suppressWhenVisible?: boolean;
  /** A visible panel already presents the issue in place. Update when the panel is hidden. */
  readonly inline?: boolean;
  readonly action?: { readonly id?: string; readonly label: string; readonly run: () => void | Promise<void> };
}

/**
 * Generic low-frequency runtime status bridge passed by the Host shell to active
 * `ClientPluginProvider` components. Contains zero business-domain concepts.
 */
export interface HostRuntimeBridgeApi {
  readonly onReconnect?: (listener: () => void) => () => void;
  /** Checks the visible host catalog without attempting navigation. */
  readonly isViewAvailable?: (viewId: string) => boolean;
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
  notificationButton?: React.ReactNode;
  storageWarning?: React.ReactNode;
  principal: PrincipalDto | null;
  sidebarOpen: boolean;
  rightbarOpen: boolean;
  onToggleBottom?: () => void;
  onToggleSidebar: () => void;
  onToggleRightbar?: () => void;
  onOpenFile: (path: string, line?: number) => void;
  onOpenChanges: (path?: string) => void;
  onOpenSettings: (category?: string, target?: PluginSettingsTarget) => void;
  onOpenCommandPalette: () => void;
  onCloseView?: () => void;
  onNavigateView: (viewId: string) => void;
  onNotify: (message: string) => void;
  onAssemblyChanged: () => Promise<void>;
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
  /** Tracks an inline configuration issue after leaving this editor. Never pass a payload. */
  reportIssue?: (issue: 'read' | 'write', active: boolean) => void;
  canManageConfig?: boolean;
  onPatch?: (changes: Record<string, unknown>) => Promise<void>;
  onReloadConfig?: () => Promise<Record<string, unknown>>;
  initialTarget?: PluginSettingsTarget;
  onClose?: () => void;
  registerCloseGuard?: (guard: () => boolean) => () => void;
  sdk: PluginUiSdk;
  section: UiAssemblySettingsSectionDto;
  onSave: (pluginId: string, nextValue: Record<string, unknown>) => Promise<void>;
  onRefreshAssembly: () => Promise<void>;
}

export type HeaderActionComponent = React.ComponentType<{ sdk: PluginUiSdk; open: () => void }>;

export type PluginSettingsViewComponent = React.ComponentType<PluginSettingsViewProps>;

/** Named surfaces in a single ESM entry. Keys are local manifest view IDs. */
export interface ClientUiContributions {
  readonly sdkVersion: 1;
  readonly provider?: React.ComponentType<React.PropsWithChildren>;
  /** An independently mounted provider sharing private state with its session's slots. */
  readonly sessionProvider?: React.ComponentType<ClientPluginProviderProps>;
  /** Public integrations owned by this package. Resolve only on the authorized
   * entry for this page. Top-level module exports are not part of this API. */
  readonly ports?: {
    readonly version: 1;
    readonly bindings: Readonly<Record<string, unknown>>;
  };
  readonly translations?: Readonly<Record<string, Readonly<Record<string, string>>>>;
  readonly views?: Readonly<Record<string, ClientPluginViewComponent>>;
  readonly settings?: Readonly<Record<string, PluginSettingsViewComponent>>;
}
