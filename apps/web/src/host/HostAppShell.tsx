import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Activity,
  Box,
  Boxes,
  Braces,
  Brain,
  CalendarClock,
  ChevronDown,
  ChevronRight,
  Command,
  FileDiff,
  FileText,
  GitBranch,
  MessageSquare,
  PanelLeft,
  PanelRight,
  Plug,
  Settings,
  Terminal,
} from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { CommandPalette, type CommandAction } from '@/components/CommandPalette';
import { PluginsPanel } from '@/components/PluginsPanel';
import { DeclarativeViewRenderer } from '@/host/DeclarativeViewRenderer';
import { HostEventRouteInspector } from '@/host/HostEventRouteInspector';
import { HostSecurityAdminPanel } from '@/host/HostSecurityAdminPanel';
import {
  clampLeftWidth,
  clampRightWidth,
  computeLayoutColumns,
  SIDEBAR_DEFAULT,
} from '@/host/layout/columns';
import {
  clientPluginRegistry,
  createPluginUiSdk,
  type HostViewContext,
} from '@/host/PluginUiSdk';
import { useRightbarStore } from '@/host/rightbar/dockStore';
import { RightSidebarHost } from '@/host/rightbar/RightSidebarHost';
import { SandboxIframeHost } from '@/host/SandboxIframeHost';
import { SettingsModal, type SettingsCategoryId } from '@/host/SettingsModal';
import { UnifiedSettingsAssembler } from '@/host/UnifiedSettingsAssembler';
import { useHostSessionBridge } from '@/host/useHostSessionBridge';
import { useI18n } from '@/i18n/localeRuntime';
import { syncPluginUiSlots } from '@/plugins/clientPluginHost';
import { apiClient } from '@/services/apiClient';
import { SlotEntryBoundary, SlotHost, useSlotRegistry } from '@/slots/SlotRegistry';

import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiAssemblyViewDto } from '@/generated/UiAssemblyViewDto';

const ICON_MAP: Record<string, React.ComponentType<{ size?: number }>> = {
  'message-square': MessageSquare,
  'file-diff': FileDiff,
  terminal: Terminal,
  'git-branch': GitBranch,
  brain: Brain,
  'calendar-clock': CalendarClock,
  plug: Plug,
  activity: Activity,
  braces: Braces,
  'file-text': FileText,
};

function ViewIcon({ name }: { name: string }): React.JSX.Element {
  const Icon = ICON_MAP[name] ?? Box;
  return <Icon size={15} />;
}

function readStoredNumber(key: string, fallback: number): number {
  try {
    if (typeof localStorage === 'undefined') return fallback;
    const raw = localStorage.getItem(key);
    const parsed = raw ? Number(raw) : Number.NaN;
    return Number.isFinite(parsed) ? parsed : fallback;
  } catch {
    return fallback;
  }
}

interface ResizeHandleProps {
  side: 'left' | 'right';
  label: string;
  onDragDelta: (deltaX: number) => void;
}

function ResizeHandle({ side, label, onDragDelta }: ResizeHandleProps): React.JSX.Element {
  const startXRef = useRef<number | null>(null);

  return (
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label={label}
      tabIndex={0}
      className={`layout-drag-handle handle-${side}`}
      onPointerDown={(e) => {
        startXRef.current = e.clientX;
        e.currentTarget.setPointerCapture(e.pointerId);
      }}
      onPointerMove={(e) => {
        if (startXRef.current === null) return;
        const delta = e.clientX - startXRef.current;
        startXRef.current = e.clientX;
        onDragDelta(side === 'left' ? delta : -delta);
      }}
      onPointerUp={(e) => {
        startXRef.current = null;
        if (e.currentTarget.hasPointerCapture(e.pointerId)) {
          e.currentTarget.releasePointerCapture(e.pointerId);
        }
      }}
      onKeyDown={(e) => {
        if (e.key === 'ArrowLeft') {
          e.preventDefault();
          onDragDelta(side === 'left' ? -16 : 16);
        } else if (e.key === 'ArrowRight') {
          e.preventDefault();
          onDragDelta(side === 'left' ? 16 : -16);
        }
      }}
    />
  );
}

/**
 * Pure Host UI Assembler Shell (Zero Business Domain Imports).
 *
 * Strictly owns the 5 Host responsibilities:
 * 1. Plugin lifecycle management (`host:plugins`)
 * 2. Dynamic UI & Settings assembly from `/api/v1/ui/assembly` (`SettingsModal` +
 *    dynamic plugin nav views, sidebar widgets, rightbar tabs, slots, and command palette)
 * 3. Event-driven inter-plugin communication (`HostEventRouteInspector` + `PluginUiSdk.events`)
 * 4. Isolated dynamic route registration & inspection (`/api/v1/p/{plugin_id}/*`)
 * 5. Security, tenants, users, RBAC, and audit (`HostSecurityAdminPanel`)
 */
export function HostAppShell(): React.JSX.Element {
  const { t } = useI18n();
  const slotRegistry = useSlotRegistry();
  const [assembly, setAssembly] = useState<UiAssemblyDto>({
    active_plugins: [],
    views: [],
    slots: [],
    commands: [],
    settings_sections: [],
  });
  const [principal, setPrincipal] = useState<PrincipalDto | null>(null);
  const [activeViewId, setActiveViewId] = useState<string>('host:plugins');
  const [sidebarOpen, setSidebarOpen] = useState(true);
  const [moreViewsOpen, setMoreViewsOpen] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [settingsCategory, setSettingsCategory] = useState<SettingsCategoryId>('general');
  const [notice, setNotice] = useState<string | null>(null);

  const [viewportWidth, setViewportWidth] = useState<number>(() =>
    typeof window !== 'undefined' && window.innerWidth > 0 ? window.innerWidth : 1440,
  );
  const [leftWidth, setLeftWidth] = useState<number>(() =>
    clampLeftWidth(readStoredNumber('agistack.layout.leftWidth', SIDEBAR_DEFAULT)),
  );
  const [rightWidth, setRightWidth] = useState<number>(() =>
    clampRightWidth(readStoredNumber('agistack.layout.rightWidth', 460), 1440),
  );

  useEffect(() => {
    if (typeof window === 'undefined') return;
    const onResize = (): void => {
      if (window.innerWidth > 0) setViewportWidth(window.innerWidth);
    };
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, []);

  const showNotice = useCallback((msg: string) => {
    setNotice(msg);
  }, []);

  const openSettings = useCallback((cat?: string) => {
    const valid: SettingsCategoryId[] = [
      'general',
      'models',
      'agent-loop',
      'workspace',
      'skills-mcp',
      'security',
      'inspector',
      'extensions',
    ];
    const resolved = valid.includes(cat as SettingsCategoryId)
      ? (cat as SettingsCategoryId)
      : 'general';
    setSettingsCategory(resolved);
    setSettingsOpen(true);
  }, []);

  const applyAssembly = useCallback(
    (next: UiAssemblyDto, isInitialLoad: boolean) => {
      setAssembly(next);
      syncPluginUiSlots(
        slotRegistry,
        next.slots.map((s) => ({
          slot: s.slot,
          id: s.id,
          title: s.title,
          description: s.description,
          order: s.order,
          badge: s.badge,
          action_tab: s.action_view,
        })),
        (targetView) => setActiveViewId(targetView ?? 'host:plugins'),
      );
      setActiveViewId((current) => {
        if (isInitialLoad && next.views.length > 0) {
          return next.views[0].full_view_id;
        }
        if (current.startsWith('host:')) {
          return current;
        }
        const stillExists = next.views.some((v) => v.full_view_id === current);
        return stillExists ? current : (next.views[0]?.full_view_id ?? 'host:plugins');
      });
    },
    [slotRegistry],
  );

  const refreshAssembly = useCallback(async (): Promise<void> => {
    try {
      const next = await apiClient.getUiAssembly();
      applyAssembly(next, false);
    } catch {
      // Host starting or offline
    }
  }, [applyAssembly]);

  const bootstrapHost = useCallback(async (): Promise<UiAssemblyDto | null> => {
    const [me, asm] = await Promise.all([
      apiClient.getPrincipal().catch(() => null),
      apiClient.getUiAssembly().catch(() => null),
    ]);
    if (me) setPrincipal(me);
    if (asm) applyAssembly(asm, true);
    return asm;
  }, [applyAssembly]);

  const bridge = useHostSessionBridge({
    onNotify: showNotice,
    onNavigateView: setActiveViewId,
    onOpenCommandPalette: useCallback(() => setPaletteOpen(true), []),
    onOpenSettings: useCallback(() => openSettings('general'), [openSettings]),
    onBootstrapHost: bootstrapHost,
  });

  const sessionKey = bridge.activeSessionId ?? 'default';
  const { rightbarDock, toggleRightbar, openFilePreview, openChangesReview } = useRightbarStore(
    useShallow((s) => ({
      rightbarDock: s.getSessionDock(sessionKey),
      toggleRightbar: s.toggleExpanded,
      openFilePreview: s.openFilePreview,
      openChangesReview: s.openChangesReview,
    })),
  );

  const handleToggleRightbar = useCallback(() => {
    toggleRightbar(sessionKey);
  }, [sessionKey, toggleRightbar]);

  const handleOpenFile = useCallback(
    (path: string, line?: number) => {
      openFilePreview(sessionKey, path, line);
    },
    [openFilePreview, sessionKey],
  );

  const handleOpenChanges = useCallback(
    (path?: string) => {
      openChangesReview(sessionKey, path);
    },
    [openChangesReview, sessionKey],
  );

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent): void => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setPaletteOpen((v) => !v);
      } else if ((e.metaKey || e.ctrlKey) && e.key === ',') {
        e.preventDefault();
        setSettingsOpen((v) => !v);
      } else if ((e.metaKey || e.ctrlKey) && e.altKey && e.key.toLowerCase() === 'b') {
        e.preventDefault();
        toggleRightbar(sessionKey);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [sessionKey, toggleRightbar]);

  const toggleSidebar = useCallback(() => setSidebarOpen((v) => !v), []);
  const openPalette = useCallback(() => setPaletteOpen(true), []);

  const handleDragLeft = useCallback((delta: number) => {
    setLeftWidth((prev) => {
      const next = clampLeftWidth(prev + delta);
      try {
        localStorage.setItem('agistack.layout.leftWidth', String(next));
      } catch {
        // Ignore storage error
      }
      return next;
    });
  }, []);

  const handleDragRight = useCallback(
    (delta: number) => {
      setRightWidth((prev) => {
        const next = clampRightWidth(prev + delta, viewportWidth);
        try {
          localStorage.setItem('agistack.layout.rightWidth', String(next));
        } catch {
          // Ignore storage error
        }
        return next;
      });
    },
    [viewportWidth],
  );

  const hostContext: HostViewContext = useMemo(
    () => ({
      activeSessionId: bridge.activeSessionId,
      principal,
      sidebarOpen,
      rightbarOpen: rightbarDock.expanded,
      onToggleSidebar: toggleSidebar,
      onToggleRightbar: handleToggleRightbar,
      onOpenFile: handleOpenFile,
      onOpenChanges: handleOpenChanges,
      onOpenSettings: openSettings,
      onOpenCommandPalette: openPalette,
      onNavigateView: setActiveViewId,
      onNotify: showNotice,
      onNewSession: bridge.handleNewSession,
      onSelectSession: bridge.selectAndHydrate,
      onRenameSession: bridge.handleRenameSession,
      onUpdateSessionMeta: bridge.handleUpdateSessionMeta,
      onDeleteSession: bridge.handleDeleteSession,
      onSendMessage: bridge.handleSendMessage,
      onSteer: bridge.handleSteer,
      onCancel: bridge.handleCancel,
      onFork: bridge.handleFork,
      onResolveApproval: bridge.handleResolveApproval,
      onChangePermissionPreset: bridge.handleChangePermissionPreset,
      onChangeExecutionMode: bridge.handleChangeExecutionMode,
      onApprovePlan: bridge.handleApprovePlan,
      onReloadWorkspace: bridge.handleReloadWorkspace,
      onAssemblyChanged: refreshAssembly,
    }),
    [
      bridge,
      handleOpenChanges,
      handleOpenFile,
      handleToggleRightbar,
      openPalette,
      openSettings,
      principal,
      refreshAssembly,
      rightbarDock.expanded,
      showNotice,
      sidebarOpen,
      toggleSidebar,
    ],
  );

  const paletteActions = useMemo<CommandAction[]>(() => {
    const items: CommandAction[] = assembly.commands.map((c) => ({
      id: `plugin:${c.plugin_id}:${c.command.id}`,
      group: c.plugin_id || 'Plugins',
      label: c.command.title,
      keywords: c.command.keywords.join(' '),
      run: () => {
        if (c.command.view_id) {
          const target = c.command.view_id.includes(':')
            ? c.command.view_id
            : `${c.plugin_id}:${c.command.view_id}`;
          setActiveViewId(target);
        }
        if (c.command.event_topic) {
          void apiClient
            .publishEvent({ topic: c.command.event_topic, payload: {} })
            .catch((err) => showNotice(String(err)));
        }
      },
    }));
    items.push(
      {
        id: 'host:rightbar',
        group: 'Host Platform',
        label: t('shell.openRightSidebar'),
        keywords: 'rightbar files diff terminal split sidebar',
        run: () => toggleRightbar(sessionKey),
      },
      {
        id: 'host:plugins',
        group: 'Host Platform',
        label: 'Open Plugin Hub',
        keywords: 'plugins market wasm mcp native',
        run: () => setActiveViewId('host:plugins'),
      },
      {
        id: 'host:settings',
        group: 'Host Platform',
        label: 'Open Unified Settings',
        keywords: 'settings config schema secrets theme language',
        run: () => openSettings('general'),
      },
      {
        id: 'host:security',
        group: 'Host Platform',
        label: 'Open Security, Tenants & RBAC',
        keywords: 'security tenants users roles api keys audit',
        run: () => openSettings('security'),
      },
      {
        id: 'host:inspector',
        group: 'Host Platform',
        label: 'Open Event Bus & Route Inspector',
        keywords: 'events bus routes inspector',
        run: () => openSettings('inspector'),
      },
    );
    return items;
  }, [assembly.commands, openSettings, sessionKey, showNotice, t, toggleRightbar]);

  const activePluginView: UiAssemblyViewDto | undefined = useMemo(
    () => assembly.views.find((v) => v.full_view_id === activeViewId),
    [activeViewId, assembly.views],
  );

  const sidebarWidgets = useMemo(
    () => clientPluginRegistry.getActiveSidebarWidgets(assembly.active_plugins),
    [assembly.active_plugins],
  );

  const makeSdk = useCallback(
    (pluginId: string) =>
      createPluginUiSdk(pluginId, {
        getPrincipal: () => principal,
        navigate: setActiveViewId,
        notify: showNotice,
        onSettingsUpdated: () => void refreshAssembly(),
      }),
    [principal, refreshAssembly, showNotice],
  );

  const columns = useMemo(
    () =>
      computeLayoutColumns({
        viewportWidth,
        leftOpen: sidebarOpen,
        leftPreferredWidth: leftWidth,
        rightOpen: rightbarDock.expanded,
        rightPreferredWidth: rightWidth,
        rightFullscreen: rightbarDock.fullscreen,
      }),
    [
      viewportWidth,
      sidebarOpen,
      leftWidth,
      rightbarDock.expanded,
      rightWidth,
      rightbarDock.fullscreen,
    ],
  );

  const hasManyViews = assembly.views.length > 4;
  const primaryViews = hasManyViews ? assembly.views.slice(0, 1) : assembly.views;
  const secondaryViews = hasManyViews ? assembly.views.slice(1) : [];

  const renderActiveCanvas = (): React.ReactNode => {
    if (activeViewId === 'host:plugins') {
      return (
        <div className="workspace-body">
          <PluginsPanel
            onOpenPlugins={(targetView) => setActiveViewId(targetView ?? 'host:plugins')}
            onAssemblyChanged={refreshAssembly}
          />
        </div>
      );
    }
    if (activeViewId === 'host:settings') {
      return (
        <div className="workspace-body">
          <UnifiedSettingsAssembler
            sections={assembly.settings_sections}
            principal={principal}
            onNavigateView={setActiveViewId}
            onNotify={showNotice}
            onRefreshAssembly={refreshAssembly}
          />
        </div>
      );
    }
    if (activeViewId === 'host:security') {
      return (
        <div className="workspace-body">
          <HostSecurityAdminPanel />
        </div>
      );
    }
    if (activeViewId === 'host:inspector') {
      return (
        <div className="workspace-body">
          <HostEventRouteInspector />
        </div>
      );
    }

    if (!activePluginView) {
      return (
        <div className="workspace-body">
          <div className="card" style={{ color: 'var(--text-muted)', fontSize: 13 }}>
            {t('shell.noActiveView')}
          </div>
        </div>
      );
    }

    const sdk = makeSdk(activePluginView.plugin_id);

    const content = (() => {
      if (activePluginView.view.renderer === 'sandbox_iframe' && activePluginView.asset_url) {
        return (
          <div className="workspace-body">
            <SandboxIframeHost
              pluginId={activePluginView.plugin_id}
              title={activePluginView.view.title}
              assetUrl={activePluginView.asset_url}
              sdk={sdk}
            />
          </div>
        );
      }
      if (activePluginView.view.renderer === 'declarative') {
        return (
          <div className="workspace-body">
            <DeclarativeViewRenderer
              pluginId={activePluginView.plugin_id}
              title={activePluginView.view.title}
              description={activePluginView.view.description}
              spec={activePluginView.view.declarative_spec}
              sdk={sdk}
            />
          </div>
        );
      }
      const ClientComp = clientPluginRegistry.getView(activePluginView.full_view_id);
      if (ClientComp) {
        return <ClientComp sdk={sdk} host={hostContext} />;
      }
      return (
        <div className="workspace-body">
          <div className="card">
            <div className="card-title">{activePluginView.view.title}</div>
            <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              Client view module <code>{activePluginView.full_view_id}</code> is not registered in
              this browser bundle.
            </div>
          </div>
        </div>
      );
    })();

    return (
      <SlotEntryBoundary
        key={activePluginView.full_view_id}
        entryId={activePluginView.full_view_id}
        onAbdicate={() =>
          showNotice(`Plugin view '${activePluginView.full_view_id}' crashed and was isolated.`)
        }
        fallback={
          <div className="workspace-body">
            <div className="card" data-testid="plugin-view-crashed">
              <div className="card-title">{t('shell.viewIsolated')}</div>
              <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
                View <code>{activePluginView.full_view_id}</code> threw an error and was isolated by
                the Host error boundary.
              </div>
            </div>
          </div>
        }
      >
        {content}
      </SlotEntryBoundary>
    );
  };

  const isFullscreenPluginView =
    activePluginView?.full_view_id === 'agistack.agent-runtime:chat' &&
    activePluginView.view.renderer === 'client_module';

  const rightIsFullscreen =
    rightbarDock.expanded && (rightbarDock.fullscreen || columns.rightAutoFullscreen);
  const showLeftTrack = columns.leftTrack > 0;
  const showLeftDrawer = columns.leftDrawer && sidebarOpen;
  const showLeftSidebar = showLeftTrack || showLeftDrawer;
  const showRightColumn = columns.rightTrack > 0 || rightIsFullscreen;
  const showCenterColumn = !rightIsFullscreen;

  const gridTemplateColumns = rightIsFullscreen
    ? '1fr'
    : [
        showLeftTrack ? `${columns.leftTrack}px` : null,
        `minmax(${columns.centerMin}px, 1fr)`,
        showRightColumn ? `${columns.rightTrack}px` : null,
      ]
        .filter(Boolean)
        .join(' ');

  return (
    <div
      className={`app-shell-v2 ${sidebarOpen ? '' : 'sidebar-collapsed'} ${columns.leftDrawer ? 'left-overlay-mode' : ''}`}
      style={{ gridTemplateColumns }}
      data-testid="host-app-shell"
    >
      {showLeftDrawer && (
        <div
          className="sidebar-drawer-backdrop"
          aria-hidden="true"
          onClick={() => setSidebarOpen(false)}
        />
      )}
      {showLeftSidebar && (
        <aside className="sidebar sidebar-v2">
          <div className="brand-header">
            <div className="brand-identity">
              <button
                type="button"
                className="btn ghost icon-only"
                onClick={() => setSidebarOpen(false)}
                aria-label={t('shell.collapseSidebar')}
                title={t('shell.collapseSidebar')}
              >
                <PanelLeft size={16} />
              </button>
              <span className="brand-title">{t('shell.brand')}</span>
            </div>
            <SlotHost name="sidebar.header" props={{}} />
          </div>

          <nav className="nav-group" aria-label="Assembled plugin views">
            {primaryViews.map((v) => (
              <button
                key={v.full_view_id}
                type="button"
                data-testid={`nav-view-${v.full_view_id}`}
                className={`nav-btn ${activeViewId === v.full_view_id ? 'active' : ''}`}
                onClick={() => setActiveViewId(v.full_view_id)}
              >
                <ViewIcon name={v.view.icon} />
                <span className="nav-btn-label">{v.view.title}</span>
              </button>
            ))}

            {secondaryViews.length > 0 && (
              <div className="more-views-block">
                <button
                  type="button"
                  className="more-views-toggle"
                  aria-expanded={moreViewsOpen}
                  onClick={() => setMoreViewsOpen((v) => !v)}
                >
                  {moreViewsOpen ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
                  <span>{t('shell.moreViews')}</span>
                </button>
                {moreViewsOpen &&
                  secondaryViews.map((v) => (
                    <button
                      key={v.full_view_id}
                      type="button"
                      data-testid={`nav-view-${v.full_view_id}`}
                      className={`nav-btn ${activeViewId === v.full_view_id ? 'active' : ''}`}
                      onClick={() => setActiveViewId(v.full_view_id)}
                    >
                      <ViewIcon name={v.view.icon} />
                      <span className="nav-btn-label">{v.view.title}</span>
                    </button>
                  ))}
              </div>
            )}
          </nav>

          <div className="sidebar-widgets-region">
            {sidebarWidgets.map((widget) => {
              const WidgetComp = widget.component;
              const widgetKey = `${widget.pluginId}:${widget.id}`;
              return (
                <SlotEntryBoundary
                  key={widgetKey}
                  entryId={widgetKey}
                  onAbdicate={() => showNotice(`Sidebar widget '${widgetKey}' was isolated.`)}
                >
                  <WidgetComp sdk={makeSdk(widget.pluginId)} host={hostContext} />
                </SlotEntryBoundary>
              );
            })}
          </div>

          <div className="sidebar-footer-v2">
            <div className="sidebar-footer-actions">
              <button
                type="button"
                data-testid="nav-host:plugins"
                className={`nav-btn compact ${activeViewId === 'host:plugins' ? 'active' : ''}`}
                onClick={() => setActiveViewId('host:plugins')}
              >
                <Boxes size={14} />
                <span>{t('shell.plugins')}</span>
              </button>
              <button
                type="button"
                data-testid="nav-host:settings"
                className={`nav-btn compact ${settingsOpen ? 'active' : ''}`}
                onClick={() => openSettings('general')}
              >
                <Settings size={14} />
                <span>{t('shell.settings')}</span>
              </button>
            </div>
            <div className="sidebar-footer-meta">
              <span className="sidebar-status-inline">
                <span className={`status-dot ${bridge.wsConnected ? 'ok' : 'warn'}`} />
                <span>
                  {bridge.wsConnected ? t('shell.online') : t('shell.offline')} ·{' '}
                  {t('shell.activePlugins', { count: assembly.active_plugins.length })}
                </span>
              </span>
              <span className="mono">{bridge.health?.profile ?? 'local'}</span>
            </div>
          </div>

          <ResizeHandle
            side="left"
            label="Resize left sidebar"
            onDragDelta={handleDragLeft}
          />
        </aside>
      )}

      {showCenterColumn && (
        <main className="main-workspace">
          {!isFullscreenPluginView && (
            <header className="workspace-header">
              <div className="workspace-header-left">
                {!sidebarOpen && (
                  <button
                    type="button"
                    className="btn ghost icon-only"
                    onClick={() => setSidebarOpen(true)}
                    aria-label={t('shell.openSidebar')}
                    title={t('shell.openSidebar')}
                  >
                    <PanelLeft size={16} />
                  </button>
                )}
                <span className="workspace-header-title">
                  {activePluginView
                    ? activePluginView.view.title
                    : activeViewId.replace('host:', 'Host · ')}
                </span>
              </div>
              <div className="workspace-header-right">
                <button
                  type="button"
                  className="btn ghost sm"
                  onClick={() => setPaletteOpen(true)}
                  title="Cmd/Ctrl+K"
                >
                  <Command size={13} />
                  <span>{t('shell.commandPalette')}</span>
                </button>
                <button
                  type="button"
                  className={`btn ghost icon-only ${rightbarDock.expanded ? 'active-chrome' : ''}`}
                  onClick={handleToggleRightbar}
                  aria-label={t('shell.openRightSidebar')}
                  title={`${t('shell.openRightSidebar')} (Cmd/Ctrl+Alt+B)`}
                >
                  <PanelRight size={15} />
                </button>
              </div>
            </header>
          )}

          {notice && (
            <div className="host-banner-strip">
              <span className="pill ok">{notice}</span>
              <button
                type="button"
                className="btn ghost sm"
                onClick={() => setNotice(null)}
              >
                {t('common.dismiss')}
              </button>
            </div>
          )}

          {bridge.lastError && (
            <div className="host-banner-strip">
              <span className="pill err">{bridge.lastError}</span>
              <button type="button" className="btn ghost sm" onClick={bridge.clearError}>
                {t('common.dismiss')}
              </button>
            </div>
          )}

          {renderActiveCanvas()}
        </main>
      )}

      {showRightColumn && (
        <div className={`rightbar-column-wrap ${rightIsFullscreen ? 'fullscreen' : ''}`}>
          {!rightIsFullscreen && (
            <ResizeHandle
              side="right"
              label="Resize right sidebar"
              onDragDelta={handleDragRight}
            />
          )}
          <RightSidebarHost
            sessionId={sessionKey}
            activePlugins={assembly.active_plugins}
            host={hostContext}
            makeSdk={makeSdk}
          />
        </div>
      )}

      <CommandPalette
        open={paletteOpen}
        onClose={() => setPaletteOpen(false)}
        actions={paletteActions}
      />

      <SettingsModal
        open={settingsOpen}
        initialCategory={settingsCategory}
        sections={assembly.settings_sections}
        principal={principal}
        profile={bridge.health?.profile ?? 'local'}
        onClose={() => setSettingsOpen(false)}
        onNavigateView={setActiveViewId}
        onNotify={showNotice}
        onRefreshAssembly={refreshAssembly}
      />
    </div>
  );
}
