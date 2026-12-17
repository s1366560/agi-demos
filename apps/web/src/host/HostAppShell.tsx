import { PackageBindings, resolveProvider, usePackageComposition } from '@/plugins/packages/composition';
import { useAssemblyRecovery } from './useAssemblyRecovery';
import { RecoveryBanner } from './RecoveryBanner';
import { useHostPluginSdk } from './useHostPluginSdk';
import { useViewCommands } from './useViewCommands';
import React, { Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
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
import { FirstBootSetup } from '@/components/FirstBootSetupOverlay';
import type { PluginNavigation } from '@/components/PluginsPanel';
import { HostBootstrap, type HostSession } from '@/host/HostBootstrap';
import { HostCanvasRenderer } from '@/host/HostCanvasRenderer';
import { PluginSdkProvider } from '@agistack/plugin-ui-sdk';
import { ResizeHandle } from '@agistack/ui-primitives';
import { ViewIcon } from '@/host/layout/ViewIcon';
import { isStandalone, StandaloneView } from '@/host/StandaloneView';
import {
  clampLeftWidth,
  clampRightWidth,
  computeLayoutColumns,
  readStoredNumber,
  SIDEBAR_DEFAULT,
} from '@/host/layout/columns';
import {
  clientPluginRegistry,
  type HostRuntimeBridgeApi,
  type HostViewContext,
  type PluginSettingsTarget,
} from '@/host/PluginUiSdk';
import { useRightbarStore } from '@/host/rightbar/dockStore';
import { RightSidebarHost } from '@/host/rightbar/RightSidebarHost';
import { SettingsModal } from '@/host/SettingsModal';
import { clearPluginUiSlots, syncPluginUiSlots } from '@/host/syncPluginUiSlots';
import { CLIENT_SLOTS_TOPICS, useClientSlotsBridge } from '@/host/useClientSlotsBridge';
import { SESSION_DYNAMIC_PLUGIN_TOPICS, useSessionDynamicPlugins } from '@/host/useSessionDynamicPlugins';
import { useI18n } from '@/i18n/localeRuntime';
import { hostApiClient, subscribeHostEvents } from '@/services/hostApiClient';
import { SlotEntryBoundary, SlotHost, SlotSessionProvider, useSlotRegistry } from '@/slots/SlotRegistry';

import { canOpen, inactiveSection, targetOf } from '@/host/settings/catalog';
import type { InstalledPluginDto } from '@/generated/InstalledPluginDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiAssemblyViewDto } from '@/generated/UiAssemblyViewDto';


export function HostAppShell(): React.JSX.Element {
  return <HostBootstrap>{session => <MountedShell {...session} />}</HostBootstrap>;
}

function MountedShell({ health, principal, initialAssembly }: HostSession): React.JSX.Element {
  const { t } = useI18n();
  const slotRegistry = useSlotRegistry();
  const [assembly, setAssembly] = useState(initialAssembly);
  const [runtimeConnected, setRuntimeConnected] = useState<boolean | null>(null);
  const [runtimeError, setRuntimeError] = useState<string | null>(null);
  const [activeScopeKey, setActiveScopeKey] = useState<string | null>(null);
  // An empty profile opens the hub implicitly. Keep an explicit choice in place as plugins arrive.
  const [canvas, setCanvas] = useState(() => initialAssembly.views.find(v => !isStandalone(v))?.full_view_id);
  const activeViewId = canvas ?? 'host:plugins';
  const [pluginTab, setPluginTab] = useState<PluginNavigation['tab']>('installed');
  const [overlayId, setOverlayId] = useState<string>();
  const assemblyRef = useRef(assembly);
  const overlay = assembly.views.find((v) => v.full_view_id === overlayId && isStandalone(v));
  const closeOverlay = useCallback(() => setOverlayId(undefined), []);
  const [sidebarOpen, setSidebarOpen] = useState(true);
  const [moreViewsOpen, setMoreViewsOpen] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [settingsTarget, setSettingsTarget] = useState<PluginSettingsTarget>();
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [settingsCategory, setSettingsCategory] = useState('general');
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

  const [inactive, setInactive] = useState<ReturnType<typeof inactiveSection>>();
  const openSettings = useCallback((cat = 'general', target?: PluginSettingsTarget, plugin?: InstalledPluginDto) => {
    if (!target && (cat === 'skills-mcp' || cat === 'extensions')) {
      if (canOpen('host:plugins', assemblyRef.current.host_access)) {
        setOverlayId(undefined);
        setCanvas('host:plugins');
        return;
      }
    }
    setInactive(plugin ? inactiveSection(plugin) : undefined);
    setSettingsTarget(target);
    setSettingsCategory(cat);
    setPaletteOpen(false);
    setSettingsOpen(true);
  }, []);
  const configure = useCallback((plugin: InstalledPluginDto) => {
    const section = assemblyRef.current.settings_sections.find(s => s.plugin_id === plugin.id);
    if (!section && plugin.enabled) return;
    openSettings('plugin', { viewId: targetOf(section ?? inactiveSection(plugin)), tab: '' },
      section ? undefined : plugin);
  }, [openSettings]);

  const setActiveViewId = useCallback((id: string) => {
    if (['host:settings', 'host:network', 'host:security', 'host:inspector'].includes(id)) {
      openSettings(id === 'host:settings' ? 'general' : id.slice(5));
      return;
    }
    if (!canOpen(id, assemblyRef.current.host_access)) return;
    const view = assemblyRef.current.views.find((v) => v.full_view_id === id);
    const standalone = view && isStandalone(view);
    setOverlayId(standalone ? id : undefined);
    if (!standalone) setCanvas(id);
  }, [openSettings]);
  const selectPluginTab = (tab: PluginNavigation['tab']) => {
    setPluginTab(tab);
    setActiveViewId('host:plugins');
  };
  const applyAssembly = useCallback(
    (next: UiAssemblyDto) => {
      if (JSON.stringify(assemblyRef.current) === JSON.stringify(next)) {
        // Inactive edits advance the profile revision without changing any
        // active contribution. The plugin panel must reacquire its CAS base.
        const refreshed = { ...assemblyRef.current, settings_sections: next.settings_sections };
        assemblyRef.current = refreshed;
        setAssembly(refreshed);
        return;
      }
      setAssembly(next);
      assemblyRef.current = next;
      const canvas = next.views.filter((v) => !isStandalone(v));
      setOverlayId((id) =>
        next.views.some((v) => v.full_view_id === id && isStandalone(v)) ? id : undefined,
      );
      setCanvas((current) => {
        if ((current === 'host:plugins' && canOpen(current, next.host_access)) || canvas.some((v) => v.full_view_id === current)) {
          return current;
        }
        return canvas[0]?.full_view_id;
      });
    },
    [],
  );

  const [stale,setStale] = useState(false);
  const generation = useRef(0);
  const refreshAssembly = useCallback(async (): Promise<void> => {
    const version = ++generation.current;
    try {
      const next = await hostApiClient.getUiAssembly();
      if (version !== generation.current) return;
      applyAssembly(next);
      setStale(false);
    } catch {
      if (version === generation.current) setStale(true);
    }
  }, [applyAssembly]);

  const grants = JSON.stringify([principal?.role, principal?.permissions.slice().sort()]);
  const previousGrants = useRef(grants);
  useLayoutEffect(() => {
    if (previousGrants.current === grants) return;
    previousGrants.current = grants;
    // Discard drafts and stop exposing protected content before the new projection arrives.
    applyAssembly({ ...assemblyRef.current, settings_sections: [], host_access: undefined });
    setInactive(undefined);
    void refreshAssembly();
  }, [applyAssembly, grants, refreshAssembly]);

  const canInspectHostEvents = assembly.host_access?.can_inspect_events ?? principal?.permissions.some(
    permission => permission === '*' || permission === 'host:events:inspect',
  ) ?? false;
  useAssemblyRecovery(canInspectHostEvents, refreshAssembly);
  const handleClientSlotsFrame = useClientSlotsBridge(canInspectHostEvents, activeScopeKey, slotRegistry, true);
  const handleSessionPluginFrame = useSessionDynamicPlugins(
    canInspectHostEvents, activeScopeKey, slotRegistry, showNotice, refreshAssembly, true,
    health?.profile === 'desktop' ? principal?.tenant_id : undefined,
  );
  // Live plugin hot-mount/toggle/uninstall + client_slots + session plugins on 1 multiplexed SSE stream.
  useEffect(() => {
    if (!canInspectHostEvents) return;
    const topics = ['host.plugin.activated', 'host.plugin.deactivated', ...CLIENT_SLOTS_TOPICS, ...SESSION_DYNAMIC_PLUGIN_TOPICS];
    return subscribeHostEvents(topics, frame => {
      if (frame.topic !== 'host.plugin.activated' && frame.topic !== 'host.plugin.deactivated') {
        if (frame.tenant_id !== principal?.tenant_id) return;
        return frame.topic === 'host.ui.client_slots.request' ? handleClientSlotsFrame(frame) : handleSessionPluginFrame(frame);
      }
      if (frame.topic === 'host.plugin.deactivated' && frame.source_plugin === 'host') {
        const id = frame.payload.plugin_id;
        const prev = assemblyRef.current;
        const keep = (item: {plugin_id:string}) => item.plugin_id !== id;
        applyAssembly({...prev,active_plugins:prev.active_plugins.filter(p => p !== id),
          views:prev.views.filter(keep),slots:prev.slots.filter(keep),
          commands:prev.commands.filter(keep),settings_sections:prev.settings_sections.filter(keep)});
      }
      void refreshAssembly();
    });
  }, [applyAssembly, canInspectHostEvents, handleClientSlotsFrame, handleSessionPluginFrame, principal?.tenant_id, refreshAssembly]);

  const showPalette = useCallback(() => setPaletteOpen(true), []);
  const showSettings = useCallback(() => openSettings('general'), [openSettings]);
  const { register, isViewActive } = useViewCommands(
    assembly.views.find(v => v.full_view_id === activeViewId), overlay, showPalette, showSettings, settingsOpen,
  );

  const composition = usePackageComposition(assembly);
  const activeProviders = useMemo(
    () => clientPluginRegistry.getActiveProviders(composition.visible),
    [composition.visible],
  );

  useEffect(() => {
    if (activeProviders.length === 0) {
      setRuntimeConnected(null);
      setRuntimeError(null);
      setActiveScopeKey(null);
    }
  }, [activeProviders.length]);

  const runtimes = useMemo(() => new Map(activeProviders.map(({ pluginId }) => {
    const runtime: HostRuntimeBridgeApi = {
      setConnectionStatus: setRuntimeConnected,
      setRuntimeError,
      setActiveScopeKey,
      notify: showNotice,
      navigate: id => { if (isViewActive()) setActiveViewId(id); },
      isViewActive,
      onMenuCommand: callback => register(pluginId, callback),
    };
    return [pluginId, runtime] as const;
  })), [activeProviders, register, isViewActive, setActiveViewId, showNotice]);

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
    if (settingsOpen) return;
    const onKeyDown = (e: KeyboardEvent): void => {
      if (e.defaultPrevented || e.isComposing || (overlayId && e.key !== ',')) return;
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setPaletteOpen((v) => !v);
      } else if ((e.metaKey || e.ctrlKey) && e.key === ',') {
        e.preventDefault();
        openSettings();
      } else if ((e.metaKey || e.ctrlKey) && e.altKey && e.key.toLowerCase() === 'b') {
        e.preventDefault();
        toggleRightbar(sessionKey);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [sessionKey, toggleRightbar, overlayId, settingsOpen, openSettings]);

  const toggleSidebar = useCallback(() => setSidebarOpen((v) => !v), []);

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
      onOpenCommandPalette: showPalette,
      onNavigateView: setActiveViewId,
      onNotify: showNotice,
      onAssemblyChanged: refreshAssembly,
    }),
    [
      handleOpenChanges,
      handleOpenFile,
      handleToggleRightbar,
      showPalette,
      openSettings,
      setActiveViewId,
      principal,
      refreshAssembly,
      rightbarDock.expanded,
      showNotice,
      sidebarOpen,
      toggleSidebar,
    ],
  );

  const makeSdk = useHostPluginSdk(assembly.active_plugins, principal, setActiveViewId, showNotice,
    refreshAssembly, assembly.plugin_generations, composition.sources);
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
          if (target.startsWith(c.plugin_id + ':')) setActiveViewId(target);
        }
        if (c.command.event_topic) {
          void makeSdk(c.plugin_id).events.publish(c.command.event_topic, {})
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
      ...([
        ['plugins', t('settings.cat.plugins'), '插件 市场 plugins market wasm mcp native'],
        ['settings', t('settings.title'), '设置 配置 外观 语言 settings config schema secrets theme language'],
        ['network', t('settings.cat.network'), '网络安全 network security ssrf proxy allowlist blocklist policy'],
        ['security', t('settings.cat.security'), '用户 权限 security tenants users roles api keys audit'],
        ['inspector', t('settings.cat.inspector'), '事件 路由 events bus routes inspector'],
      ] as const).map(([id, label, keywords]) => ({
        id: 'host:' + id, label, keywords, group: 'Host Platform', run: () => setActiveViewId('host:' + id),
      })),
    );
    return items.filter(item => canOpen(item.id, assembly.host_access));
  }, [assembly.commands, assembly.host_access, makeSdk, setActiveViewId, sessionKey, showNotice, t, toggleRightbar]);

  const activePluginView: UiAssemblyViewDto | undefined = useMemo(
    () => assembly.views.find((v) => v.full_view_id === activeViewId),
    [activeViewId, assembly.views],
  );

  const sidebarWidgets = useMemo(
    () => clientPluginRegistry.getActiveSidebarWidgets(composition.visible),
    [composition.visible],
  );

  useLayoutEffect(() => {
    syncPluginUiSlots(
      slotRegistry,
      assembly.slots.filter(s => assembly.active_plugins.includes(s.plugin_id)),
      (targetView) => setActiveViewId(targetView ?? 'host:plugins'),
      makeSdk, undefined, assembly.plugin_generations,
    );
  }, [assembly.slots, assembly.active_plugins, assembly.plugin_generations, slotRegistry, setActiveViewId, makeSdk]);
  useLayoutEffect(() => () => clearPluginUiSlots(slotRegistry), [slotRegistry]);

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

  const canvasViews = assembly.views.filter((v) => !isStandalone(v));
  const hasManyViews = canvasViews.length > 4;
  const primaryViews = hasManyViews ? canvasViews.slice(0, 1) : canvasViews;
  const secondaryViews = hasManyViews ? canvasViews.slice(1) : [];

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

  const pending = composition.unavailable.find(item => item.id === activePluginView?.plugin_id);
  const shellContent = (
    <div
      inert={!!overlay || settingsOpen}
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
              const sdk = makeSdk(widget.pluginId);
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
                    <div data-plugin={widget.pluginId} style={{ display: 'contents' }}>
                      <PluginSdkProvider sdk={sdk}><WidgetComp sdk={sdk} host={hostContext} /></PluginSdkProvider>
                    </div>
                  </Suspense>
                </SlotEntryBoundary>
              );
            })}
          </div>

          <div className="sidebar-footer-v2">
            <SlotHost name="sidebar.footer" props={{}} />
            <div className="sidebar-footer-actions">
              {assembly.host_access?.can_inspect_plugins && <button
                type="button"
                data-testid="nav-host:plugins"
                className={`nav-btn compact ${activeViewId === 'host:plugins' ? 'active' : ''}`}
                onClick={() => setActiveViewId('host:plugins')}
              >
                <Boxes size={14} />
                <span>{t('shell.plugins')}</span>
              </button>}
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
                <SlotHost name="header.actions" props={{}} />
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

          <RecoveryBanner stale={stale} refresh={refreshAssembly} />
          {assembly.host_access?.can_inspect_plugins && <FirstBootSetup emptyCanvas={canvas == null}
            manage={assembly.host_access.can_manage_plugins} onOpen={selectPluginTab} onRefresh={refreshAssembly} />}
          {notice && (
            <div className="host-banner-strip">
              <span className="pill">{notice}</span>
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

          {composition.unavailable.map(({ id, loaded, denied }) => (loaded || denied) && (
            <div key={id} role="alert" className="host-banner-strip">
              <span className="pill err">{id} · {loaded?.error?.message ?? t('settings.unavailable')}</span>
              <button type="button" className="btn sm" onClick={loaded?.retry ?? refreshAssembly}>{t('auth.retry')}</button>
            </div>
          ))}
          {pending ? !pending.loaded && !pending.denied && <div role="status">{t('common.loading')}</div> : <HostCanvasRenderer
            navigation={{ tab: pluginTab, select: selectPluginTab }}
            onConfigure={configure}
            activeViewId={activeViewId}
            activePluginView={activePluginView}
            assembly={assembly}
            principal={principal}
            hostContext={hostContext}
            makeSdk={makeSdk}
            onNavigateView={setActiveViewId}
            onNotify={showNotice}
            onRefreshAssembly={refreshAssembly}
          />}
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
            activePlugins={composition.visible}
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
    </div>
  );

  const content = (
    <>
      {shellContent}
      <SettingsModal
        open={settingsOpen}
        inactiveSection={inactive}
        makeSdk={makeSdk}
        access={assembly.host_access}
        initialCategory={settingsCategory}
        initialTarget={settingsTarget}
        sections={assembly.settings_sections}
        generations={assembly.plugin_generations}
        principal={principal}
        profile={health?.profile ?? 'local'}
        onClose={() => {
          setSettingsOpen(false);
          setSettingsTarget(undefined);
          setInactive(undefined);
        }}
        onNavigateView={setActiveViewId}
        onNotify={showNotice}
        onRefreshAssembly={refreshAssembly}
      />
    </>
  );

  return (
    <PackageBindings value={composition.bindings}><SlotSessionProvider value={activeScopeKey}>
      {activeProviders.reduceRight<React.ReactNode>((acc, entry) => {
        const Provider = resolveProvider(entry, composition.bindings);
        return (
          <SlotEntryBoundary
            key={`provider:${entry.pluginId}:${assembly.plugin_generations?.[entry.pluginId] ?? ''}`}
            entryId={`provider:${entry.pluginId}`}
            onAbdicate={() => showNotice(`Plugin provider '${entry.pluginId}' was isolated.`)}
            fallback={acc}
          >
            <Provider sdk={makeSdk(entry.pluginId)} hostRuntime={runtimes.get(entry.pluginId)!}>
              {acc}
            </Provider>
          </SlotEntryBoundary>
        );
      }, content)}
      {overlay && (
        <StandaloneView
          key={overlay.full_view_id + ':' + assembly.plugin_generations?.[overlay.plugin_id]}
          activeViewId={overlay.full_view_id}
          activePluginView={overlay}
          assembly={assembly}
          principal={principal}
          hostContext={{ ...hostContext, onCloseView: closeOverlay }}
          makeSdk={makeSdk}
          onNavigateView={setActiveViewId}
          onNotify={showNotice}
          onRefreshAssembly={refreshAssembly}
        />
      )}
    </SlotSessionProvider></PackageBindings>
  );
}
