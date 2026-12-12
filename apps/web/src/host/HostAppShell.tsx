import React, { Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Boxes,
  ChevronDown,
  ChevronRight,
  Command,
  PanelLeft,
  PanelRight,
  Settings,
} from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { CommandPalette, type CommandAction } from '@/components/CommandPalette';
import { HostCanvasRenderer, ResizeHandle, ViewIcon } from '@/host/HostCanvasRenderer';
import {
  clampLeftWidth,
  clampRightWidth,
  computeLayoutColumns,
  SIDEBAR_DEFAULT,
} from '@/host/layout/columns';
import {
  clientPluginRegistry,
  createPluginUiSdk,
  type HostRuntimeBridgeApi,
  type HostViewContext,
  type PluginUiSdk,
} from '@/host/PluginUiSdk';
import { useRightbarStore } from '@/host/rightbar/dockStore';
import { RightSidebarHost } from '@/host/rightbar/RightSidebarHost';
import { SettingsModal, type SettingsCategoryId } from '@/host/SettingsModal';
import { syncPluginUiSlots } from '@/host/syncPluginUiSlots';
import { useI18n } from '@/i18n/localeRuntime';
import { hostApiClient, subscribeHostEvents } from '@/services/hostApiClient';
import { SlotEntryBoundary, SlotHost, useSlotRegistry } from '@/slots/SlotRegistry';

import type { HealthResponse } from '@/generated/HealthResponse';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiAssemblyViewDto } from '@/generated/UiAssemblyViewDto';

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
  const [health, setHealth] = useState<HealthResponse | null>(null);
  const [assembly, setAssembly] = useState<UiAssemblyDto>({
    active_plugins: [],
    views: [],
    slots: [],
    commands: [],
    settings_sections: [],
  });
  const [principal, setPrincipal] = useState<PrincipalDto | null>(null);
  const [runtimeConnected, setRuntimeConnected] = useState<boolean | null>(null);
  const [runtimeError, setRuntimeError] = useState<string | null>(null);
  const [activeScopeKey, setActiveScopeKey] = useState<string | null>(null);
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
      const next = await hostApiClient.getUiAssembly();
      applyAssembly(next, false);
    } catch {
      // Host starting or offline
    }
  }, [applyAssembly]);

  // Direct pure-Host bootstrap via hostApiClient.
  useEffect(() => {
    let cancelled = false;
    void (async () => {
      const [h, me, asm] = await Promise.all([
        hostApiClient.getHealth().catch(() => null),
        hostApiClient.getPrincipal().catch(() => null),
        hostApiClient.getUiAssembly().catch(() => null),
      ]);
      if (cancelled) return;
      if (h) setHealth(h);
      if (me) setPrincipal(me);
      if (asm) applyAssembly(asm, true);
    })();
    return () => {
      cancelled = true;
    };
  }, [applyAssembly]);

  const canInspectHostEvents = Boolean(
    principal &&
      (principal.permissions.includes('*') ||
        principal.permissions.includes('host:events:inspect')),
  );

  // Live plugin hot-mount/toggle/uninstall sync via multiplexed Host SSE stream.
  useEffect(() => {
    if (!canInspectHostEvents) return;
    return subscribeHostEvents(['host.plugin.activated', 'host.plugin.deactivated'], () => {
      void refreshAssembly();
    });
  }, [canInspectHostEvents, refreshAssembly]);

  // Desktop native menu commands owned by the Host shell.
  useEffect(() => {
    const unsub = window.agistackDesktop?.onMenuCommand?.((cmd) => {
      if (cmd === 'command-palette') {
        setPaletteOpen(true);
      } else if (cmd === 'open-settings') {
        openSettings('general');
      }
    });
    return () => {
      unsub?.();
    };
  }, [openSettings]);

  const activeProviders = useMemo(
    () => clientPluginRegistry.getActiveProviders(assembly.active_plugins),
    [assembly.active_plugins],
  );

  useEffect(() => {
    if (activeProviders.length === 0) {
      setRuntimeConnected(null);
      setRuntimeError(null);
      setActiveScopeKey(null);
    }
  }, [activeProviders.length]);

  const hostRuntime: HostRuntimeBridgeApi = useMemo(
    () => ({
      setConnectionStatus: setRuntimeConnected,
      setRuntimeError,
      setActiveScopeKey,
      notify: showNotice,
      navigate: setActiveViewId,
    }),
    [showNotice],
  );

  const sessionKey = activeScopeKey ?? 'default';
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
      onAssemblyChanged: refreshAssembly,
    }),
    [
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
          void hostApiClient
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

  const principalRef = useRef<PrincipalDto | null>(null);
  principalRef.current = principal;
  const refreshAssemblyRef = useRef(refreshAssembly);
  refreshAssemblyRef.current = refreshAssembly;
  const showNoticeRef = useRef(showNotice);
  showNoticeRef.current = showNotice;
  const sdkCacheRef = useRef<Map<string, PluginUiSdk>>(new Map());

  const makeSdk = useCallback((pluginId: string): PluginUiSdk => {
    const existing = sdkCacheRef.current.get(pluginId);
    if (existing) return existing;
    const created = createPluginUiSdk(pluginId, {
      getPrincipal: () => principalRef.current,
      navigate: (viewId) => setActiveViewId(viewId),
      notify: (msg) => showNoticeRef.current(msg),
      onSettingsUpdated: () => void refreshAssemblyRef.current(),
    });
    sdkCacheRef.current.set(pluginId, created);
    return created;
  }, []);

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

  const isFullscreenPluginView = activePluginView?.view.chrome === 'fullscreen';

  const rightIsFullscreen =
    rightbarDock.expanded && (rightbarDock.fullscreen || columns.rightAutoFullscreen);
  const showLeftTrack = columns.leftTrack > 0;
  const showLeftDrawer = columns.leftDrawer && sidebarOpen;
  const showLeftSidebar = showLeftTrack || showLeftDrawer;
  const showRightColumn = columns.rightTrack > 0 || rightIsFullscreen;
  const showCenterColumn = !rightIsFullscreen;
  const isOnline =
    activeProviders.length > 0 && runtimeConnected !== null ? runtimeConnected : Boolean(health);

  const gridTemplateColumns = rightIsFullscreen
    ? '1fr'
    : [
        showLeftTrack ? `${columns.leftTrack}px` : null,
        `minmax(${columns.centerMin}px, 1fr)`,
        showRightColumn ? `${columns.rightTrack}px` : null,
      ]
        .filter(Boolean)
        .join(' ');

  const shellContent = (
    <div
      className={`app-shell-v2 ${sidebarOpen ? '' : 'sidebar-collapsed'} ${columns.leftDrawer ? 'left-overlay-mode' : ''}`}
      style={{ gridTemplateColumns }}
      data-testid="host-app-shell"
    >
      {showLeftDrawer && (
        <div
          className="sidebar-drawer-backdrop"
          data-testid="sidebar-drawer-backdrop"
          aria-hidden="true"
          onClick={() => setSidebarOpen(false)}
        />
      )}
      {showLeftSidebar && (
        <aside className="sidebar sidebar-v2" data-testid="host-sidebar">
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
                  <Suspense
                    fallback={
                      <div style={{ padding: 12, fontSize: 12, color: 'var(--text-muted)' }}>
                        {t('common.loading')}
                      </div>
                    }
                  >
                    <WidgetComp sdk={makeSdk(widget.pluginId)} host={hostContext} />
                  </Suspense>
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
                <span className={`status-dot ${isOnline ? 'ok' : 'warn'}`} />
                <span>
                  {isOnline ? t('shell.online') : t('shell.offline')} ·{' '}
                  {t('shell.activePlugins', { count: assembly.active_plugins.length })}
                </span>
              </span>
              <span className="mono">{health?.profile ?? 'local'}</span>
            </div>
          </div>

          {!showLeftDrawer && (
            <ResizeHandle side="left" label="Resize left sidebar" onDragDelta={handleDragLeft} />
          )}
        </aside>
      )}

      {showCenterColumn && (
        <main className="main-workspace">
          {!isFullscreenPluginView && (
            <header className="workspace-header" data-testid="host-workspace-header">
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

          {runtimeError && (
            <div className="host-banner-strip">
              <span className="pill err">{runtimeError}</span>
              <button
                type="button"
                className="btn ghost sm"
                onClick={() => setRuntimeError(null)}
              >
                {t('common.dismiss')}
              </button>
            </div>
          )}

          <HostCanvasRenderer
            activeViewId={activeViewId}
            activePluginView={activePluginView}
            assembly={assembly}
            principal={principal}
            hostContext={hostContext}
            makeSdk={makeSdk}
            onNavigateView={setActiveViewId}
            onNotify={showNotice}
            onRefreshAssembly={refreshAssembly}
          />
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
        profile={health?.profile ?? 'local'}
        onClose={() => setSettingsOpen(false)}
        onNavigateView={setActiveViewId}
        onNotify={showNotice}
        onRefreshAssembly={refreshAssembly}
      />
    </div>
  );

  return (
    <>
      {activeProviders.reduceRight<React.ReactNode>((acc, entry) => {
        const Provider = entry.provider;
        return (
          <SlotEntryBoundary
            key={`provider:${entry.pluginId}`}
            entryId={`provider:${entry.pluginId}`}
            onAbdicate={() => showNotice(`Plugin provider '${entry.pluginId}' was isolated.`)}
            fallback={acc}
          >
            <Provider sdk={makeSdk(entry.pluginId)} hostRuntime={hostRuntime}>
              {acc}
            </Provider>
          </SlotEntryBoundary>
        );
      }, shellContent)}
    </>
  );
}
