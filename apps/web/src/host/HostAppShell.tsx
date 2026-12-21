import { PluginSurface } from './PluginSurface';
import { activePackageProviders, activePackageWidgets } from '@/plugins/packages';
import { PackageBindings, usePackageComposition } from '@/plugins/packages/composition';
import { SessionPackage } from './SessionPackage';
import { useAssemblyRecovery } from './useAssemblyRecovery';
import { RecoveryBanner, useIdentityPause } from './RecoveryBanner';
import {
  BackgroundFailure, NotificationButton, NotificationCenter, StorageWarning, TransientFeedback, UnavailableView,
} from './notifications/NotificationCenter';
import { NotificationStore } from './notifications/store';
import { BackgroundProviders } from '@/plugins/packages/BackgroundProviders';
import { PanelFeedback } from './notifications/panels';
import { useReconnect } from './notifications/useReconnect';
import { useFeedback } from './notifications/useFeedback';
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
  PanelBottom,
  LogOut,
  Settings,
} from 'lucide-react';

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
  computeLayoutColumns,
  needsPanelOverlay,
  readStoredNumber,
  SIDEBAR_DEFAULT,
} from '@/host/layout/columns';
import {
  type HostRuntimeBridgeApi,
  type HostViewContext,
  type PluginSettingsTarget,
} from '@/host/PluginUiSdk';
import { releaseDisabledLayouts, signOut } from './rightbar/panelLeases';
import { useRightbar } from './rightbar/useRightbar';
import { changesTab, fileResource } from '@/plugins/packages/navigation';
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
  const onReconnect = useReconnect(runtimeConnected);
  const [runtimeError, setRuntimeError] = useState<string | null>(null);
  const [activeScopeKey, setActiveScopeKey] = useState<string | null>(null);
  // Upgrades remove a view before mounting its replacement. Only render live
  // contributions, but keep the selection until the user navigates elsewhere.
  const [canvas, setCanvas] = useState(() => initialAssembly.views.find(v => !isStandalone(v))?.full_view_id);
  const canvasViews = assembly.views.filter(v => !isStandalone(v));
  const activeViewId = canvas && (canvas === 'host:plugins' && canOpen(canvas, assembly.host_access)
    || canvasViews.some(v => v.full_view_id === canvas))
    ? canvas : canvasViews[0]?.full_view_id ?? 'host:plugins';
  const [pluginTab, setPluginTab] = useState<PluginNavigation['tab']>('installed');
  const [overlayId, setOverlayId] = useState<string>();
  const assemblyRef = useRef(assembly);
  const closeOverlay = useCallback(() => setOverlayId(undefined), []);
  const [sidebarOpen, setSidebarOpen] = useState(true);
  const [moreViewsOpen, setMoreViewsOpen] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [settingsTarget, setSettingsTarget] = useState<PluginSettingsTarget>();
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [settingsCategory, setSettingsCategory] = useState('general');
  const [origin, setOrigin] = useState<HTMLElement | null>(null);
  const grants = JSON.stringify([principal?.tenant_id, principal?.project_id, principal?.user_id, principal?.role, principal?.permissions.slice().sort()]);
  const notices = useMemo(() => new NotificationStore(), [grants]);
  const [notice, showNotice] = useFeedback(grants);

  const [viewportWidth, setViewportWidth] = useState<number>(() =>
    typeof window !== 'undefined' && window.innerWidth > 0 ? window.innerWidth : 1440,
  );
  const [leftWidth, setLeftWidth] = useState<number>(() =>
    clampLeftWidth(readStoredNumber('agistack.layout.leftWidth', SIDEBAR_DEFAULT)),
  );
  useEffect(() => {
    if (typeof window === 'undefined') return;
    const onResize = (): void => {
      if (window.innerWidth > 0) setViewportWidth(window.innerWidth);
    };
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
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
      setOverlayId((id) =>
        next.views.some((v) => v.full_view_id === id && isStandalone(v)) ? id : undefined,
      );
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
      releaseDisabledLayouts(assemblyRef.current, next.active_plugins);
      applyAssembly(next);
      setStale(false);
    } catch {
      if (version === generation.current) setStale(true);
    }
  }, [applyAssembly]);

  const paused = useIdentityPause(refreshAssembly);
  const previousGrants = useRef(grants);
  useLayoutEffect(() => {
    if (previousGrants.current === grants) return;
    previousGrants.current = grants;
    setRuntimeError(null);
    setOrigin(null);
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
    health?.profile === 'desktop' ? principal?.tenant_id : undefined, notices,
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
        // Retiring an old generation does not unmount its leased panels.
        // The authorized assembly still removes genuinely disabled packages.
        if (typeof id === 'string' && prev.parallel_plugins?.includes(id)) {
          void refreshAssembly();
          return;
        }
        const keep = (item: {plugin_id:string}) => item.plugin_id !== id;
        applyAssembly({...prev,active_plugins:prev.active_plugins.filter(p => p !== id),
          views:prev.views.filter(keep),slots:prev.slots.filter(keep),
          commands:prev.commands.filter(keep),settings_sections:prev.settings_sections.filter(keep)});
      }
      void refreshAssembly();
    });
  }, [applyAssembly, canInspectHostEvents, handleClientSlotsFrame, handleSessionPluginFrame, principal?.tenant_id, refreshAssembly]);

  const principalKey = JSON.stringify([principal?.tenant_id, principal?.project_id, principal?.user_id, grants]);
  const composition = usePackageComposition(assembly, activeScopeKey, principalKey);
  // A header action can be ready before its page module. Keep the selection
  // pending until the view and its SDK can share the authorized page lease.
  const overlay = assembly.views.find(v => v.full_view_id === overlayId && isStandalone(v));
  const showPalette = useCallback(() => setPaletteOpen(true), []);
  const showSettings = useCallback(() => openSettings('general'), [openSettings]);
  const { register, isViewActive } = useViewCommands(
    assembly.views.find(v => v.full_view_id === activeViewId), overlay, showPalette, showSettings, settingsOpen,
  );

  const activeProviders = useMemo(
    () => activePackageProviders(composition.visible, composition.bindings),
    [composition.visible, composition.bindings],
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
      setConnectionStatus: setRuntimeConnected, onReconnect,
      setRuntimeError: error => setRuntimeError(old => error ? pluginId : old === pluginId ? null : old),
      setActiveScopeKey,
      notify: showNotice,
      navigate: id => { if (isViewActive()) setActiveViewId(id); },
      isViewAvailable: id => composition.visible.some(plugin =>
        assembly.views.some(view => view.plugin_id === plugin && view.full_view_id === id)),
      isViewActive,
      onMenuCommand: callback => register(pluginId, callback),
    };
    return [pluginId, runtime] as const;
  })), [activeProviders, assembly.views, composition.visible, onReconnect, register, isViewActive, setActiveViewId, showNotice]);

  const compact = needsPanelOverlay(viewportWidth, sidebarOpen, leftWidth);
  const dock = useRightbar(assembly, composition.visible, health?.profile ?? 'local', principal, activeScopeKey, compact,
    composition.bindings.messages);
  const { read, toggle: handleToggleRightbar, state: rightbarDock, available, toggleBottom } = dock;
  const handleOpenFile = useCallback((path: string, line?: number) => {
    const spec = fileResource(composition.sources.workspace, path, line, undefined, composition.sources.session);
    if (!spec || !read()?.nav.openResource(spec)) showNotice(t('shell.panelUnavailable'));
  }, [read, composition.sources.workspace, composition.sources.session, showNotice, t]);
  const handleOpenChanges = useCallback((path?: string) => {
    if (!read()?.nav.openTab(changesTab(path))) showNotice(t('shell.panelUnavailable'));
  }, [read, showNotice, t]);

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
      } else if (available && (e.metaKey || e.ctrlKey) && e.altKey && (e.code === 'KeyB' || e.key.toLowerCase() === 'b')) {
        e.preventDefault();
        handleToggleRightbar();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [available, handleToggleRightbar, overlayId, settingsOpen, openSettings]);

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

  const hostContext: HostViewContext = useMemo(
    () => ({
      principal,
      sidebarOpen,
      rightbarOpen: rightbarDock.expanded,
      notificationButton: <NotificationButton />,
      storageWarning: <StorageWarning />,
      onToggleBottom: toggleBottom,
      onToggleSidebar: toggleSidebar,
      onToggleRightbar: available ? handleToggleRightbar : undefined,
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
      handleToggleRightbar, available, toggleBottom,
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
    refreshAssembly, assembly.plugin_generations, composition.sources, read, composition.pages, composition.bindings.messages, notices);
  const {bindings,embedded} = composition;
  const ports = useMemo(() => ({ ...bindings, runtimes,
    embedded: embedded ? {sdk:makeSdk(embedded),hostRuntime:runtimes.get(embedded)!} : undefined,
  }),[bindings,embedded,makeSdk,runtimes]);
  const paletteActions = useMemo<CommandAction[]>(() => {
    const items: CommandAction[] = assembly.commands.map((c) => ({
      id: `plugin:${c.plugin_id}:${c.command.id}`,
      group: c.plugin_id || t('shell.plugins'),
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
            .catch(() => showNotice(t('notice.failed')));
        }
      },
    }));
    items.push({
      id: 'host:notifications', label: t('notice.title'), group: t('shell.hostPlatform'),
      keywords: 'notifications errors 通知 异常 错误',
      run: () => setOrigin(document.querySelector<HTMLElement>('.host-bell:not(.host-bell-legacy)')
        ?? document.querySelector<HTMLElement>('.host-bell') ?? document.body),
    });
    if (available) items.push({
      id: 'host:rightbar',
      group: t('shell.hostPlatform'),
      label: t('shell.openRightSidebar'),
      keywords: 'rightbar files diff terminal split sidebar',
      run: handleToggleRightbar,
    });
    items.push(
      ...([
        ['plugins', t('settings.cat.plugins'), '插件 市场 plugins market wasm mcp native'],
        ['settings', t('settings.title'), '设置 配置 外观 语言 settings config schema secrets theme language'],
        ['network', t('settings.cat.network'), '网络安全 network security ssrf proxy allowlist blocklist policy'],
        ['security', t('settings.cat.security'), '用户 权限 security tenants users roles api keys audit'],
        ['inspector', t('settings.cat.inspector'), '事件 路由 events bus routes inspector'],
      ] as const).map(([id, label, keywords]) => ({
        id: 'host:' + id, label, keywords, group: t('shell.hostPlatform'), run: () => setActiveViewId('host:' + id),
      })),
    );
    return items.filter(item => canOpen(item.id, assembly.host_access));
  }, [assembly.commands, assembly.host_access, makeSdk, setActiveViewId, available, showNotice, t, handleToggleRightbar]);

  const activePluginView: UiAssemblyViewDto | undefined = useMemo(
    () => assembly.views.find((v) => v.full_view_id === activeViewId),
    [activeViewId, assembly.views],
  );

  const sidebarWidgets = useMemo(
    () => activePackageWidgets(composition.visible),
    [composition.visible],
  );

  useLayoutEffect(() => {
    syncPluginUiSlots(
      slotRegistry,
      assembly.slots.filter(s => assembly.active_plugins.includes(s.plugin_id)),
      (targetView) => setActiveViewId(targetView ?? 'host:plugins'),
      makeSdk, undefined, assembly.plugin_generations, assembly.parallel_plugins, assembly.session_plugins,
    );
  }, [assembly.slots, assembly.active_plugins, assembly.plugin_generations, assembly.parallel_plugins, assembly.session_plugins, slotRegistry, setActiveViewId, makeSdk]);
  useLayoutEffect(() => () => clearPluginUiSlots(slotRegistry), [slotRegistry]);

  const columns = useMemo(
    () =>
      computeLayoutColumns({
        viewportWidth,
        leftOpen: sidebarOpen,
        leftPreferredWidth: leftWidth,
        rightOpen: rightbarDock.expanded,
        rightPreferredWidth: rightbarDock.width,
        rightFullscreen: rightbarDock.fullscreen,
      }),
    [
      viewportWidth,
      sidebarOpen,
      leftWidth,
      rightbarDock.expanded,
      rightbarDock.width,
      rightbarDock.fullscreen,
    ],
  );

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
  const isOnline =
    activeProviders.length > 0 && runtimeConnected !== null ? runtimeConnected : Boolean(health);

  const gridTemplateColumns = [
    showLeftTrack ? `${columns.leftTrack}px` : null,
    `minmax(${columns.centerMin}px, 1fr)`,
    columns.rightTrack > 0 ? `${columns.rightTrack}px` : null,
  ]
    .filter(Boolean)
    .join(' ');

  const unavailable = (id?: string) => {
    const item = composition.unavailable.find(row => row.id === id);
    return item && 'blockedBy' in item
      ? composition.unavailable.find(row => row.id === item.blockedBy) ?? item : item;
  };
  const pending = unavailable(activePluginView?.plugin_id);
  const blockedOverlay = unavailable(overlay?.plugin_id);
  const retry = (item: typeof pending) => item?.loaded?.retry ?? (item?.denied ? refreshAssembly : undefined);
  const owner = principal?.tenant_id && principal.user_id
    ? JSON.stringify([principal.tenant_id, principal.user_id, principal.project_id ?? 'default']) : '';
  const identity = paused && <RecoveryBanner />;
  const feedback = !paused && notice && <TransientFeedback message={notice} />;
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
        <aside className="sidebar sidebar-v2" data-testid="host-sidebar" inert={rightIsFullscreen}>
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
                  renderFailure={reset => <BackgroundFailure source={widget.pluginId} retry={reset} />}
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
              {health?.profile === 'cloud' && <button className="btn ghost icon-only" type="button"
                data-testid="host-sign-out" aria-label={t('auth.signOut')} title={t('auth.signOut')}
                onClick={() => void signOut().catch(() => {})}><LogOut size={14}/></button>}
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

      <main className="main-workspace" inert={rightIsFullscreen}>
        {/* A fullscreen page owns header.actions. Mount a replacement header
            only on failure, never transiently while that page is loading. */}
        {(!isFullscreenPluginView || !!retry(pending)) && (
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
                {activePluginView?.view.title ?? (activeViewId === 'host:plugins'
                  ? t('plugin.hub.title')
                  : activeViewId.replace('host:', 'Host · '))}
              </span>
            </div>
            <div className="workspace-header-right">
              <SlotHost name="header.actions" props={{}} />
              <NotificationButton />
              <button
                type="button"
                className="btn ghost sm workspace-command"
                onClick={() => setPaletteOpen(true)}
                aria-label={t('shell.commandPalette')}
                title="Cmd/Ctrl+K"
              >
                <Command size={13} />
                <span>{t('shell.commandPalette')}</span>
              </button>
              {toggleBottom && <button type="button" className="btn ghost icon-only" onClick={toggleBottom}
                title={t('shell.toggleBottom')} aria-label={t('shell.toggleBottom')}><PanelBottom size={15} /></button>}
              {available && <button
                type="button"
                className={`btn ghost icon-only ${rightbarDock.expanded ? 'active-chrome' : ''}`}
                onClick={handleToggleRightbar}
                aria-label={t('shell.openRightSidebar')}
                title={`${t('shell.openRightSidebar')} (Cmd/Ctrl+Alt+B)`}
              >
                <PanelRight size={15} />
              </button>}
            </div>
          </header>
        )}

        {!overlay && !settingsOpen && !rightIsFullscreen && identity}
        {assembly.host_access?.can_inspect_plugins && <FirstBootSetup emptyCanvas={canvasViews.length === 0}
          active={activeViewId === 'host:plugins'} manage={assembly.host_access.can_manage_plugins} onOpen={selectPluginTab} onRefresh={refreshAssembly} />}
        {pending ? <UnavailableView retry={retry(pending)} /> : <HostCanvasRenderer
          profile={health?.profile}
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
        <StorageWarning legacy />
        {!overlay && !settingsOpen && feedback}
        <div className="shell-bottom-track" style={{ height: rightIsFullscreen ? 0 : rightbarDock.bottomHeight }}>
          {dock.bottom}
        </div>
      </main>
      <div ref={dock.setRight} className={`rightbar-column-wrap${rightIsFullscreen ? ' fullscreen' : ''}`}
        style={{ display: showRightColumn ? 'flex' : 'none' }} />
      <div ref={dock.setOverlay} className="shell-overlay-track" />
      {dock.controller}
      {paused && rightIsFullscreen && !overlay && !settingsOpen &&
        <div className="host-pause-over-dock">{identity}</div>}

      <CommandPalette
        open={paletteOpen}
        onClose={() => setPaletteOpen(false)}
        actions={paletteActions}
      />
    </div>
  );

  const content = (
    <BackgroundProviders makeSdk={makeSdk} runtimes={runtimes}>
      {shellContent}
      <SettingsModal
        identity={identity}
        feedback={paused ? undefined : notice}
        open={settingsOpen}
        inactiveSection={inactive}
        makeSdk={makeSdk}
        access={assembly.host_access}
        initialCategory={settingsCategory}
        initialTarget={settingsTarget}
        sections={composition.sections}
        generations={composition.generations}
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
    </BackgroundProviders>
  );

  return (
    <NotificationCenter store={notices} assembly={assembly} status={composition.status} owner={owner}
      view={!settingsOpen && !rightIsFullscreen ? overlay?.full_view_id ?? activeViewId : undefined}
      overlaySource={overlay?.plugin_id} closeOverlay={closeOverlay}
      session={activeScopeKey} localIssue={overlay ? blockedOverlay?.id : pending?.id}
      runtime={runtimeError && assembly.active_plugins.includes(runtimeError) ? runtimeError : null}
      stale={stale} refresh={refreshAssembly} origin={origin} onOpen={setOrigin}>
    <PanelFeedback store={notices} assembly={assembly} openSettings={openSettings} select={selectPluginTab}>
    <PackageBindings value={ports}><PluginSurface><SlotSessionProvider value={activeScopeKey}>
      {activeProviders.reduceRight<React.ReactNode>((acc, entry) => {
        if (entry.pluginId === embedded) return acc;
        const session = composition.sessionEntries.find(row => row.id === entry.pluginId);
        if (session) return <SessionPackage key={entry.pluginId} item={session}
          makeSdk={makeSdk} session={activeScopeKey} runtime={runtimes.get(entry.pluginId)!}>{acc}</SessionPackage>;
        const Provider = entry.provider;
        if (!Provider) return acc;
        return (
          <SlotEntryBoundary
            key={`provider:${entry.pluginId}:${composition.generations?.[entry.pluginId] ?? ''}`}
            entryId={`provider:${entry.pluginId}`}
            renderFailure={reset => <><BackgroundFailure source={entry.pluginId} retry={reset} />{acc}</>}
          >
            <Provider sdk={makeSdk(entry.pluginId)} hostRuntime={runtimes.get(entry.pluginId)!}>
              {acc}
            </Provider>
          </SlotEntryBoundary>
        );
      }, content)}
      {overlay && (
        <StandaloneView
          key={overlay.full_view_id + ':' + (composition.pages.get(overlay.plugin_id)?.lease_id
            ?? composition.generations?.[overlay.plugin_id])}
          identity={!settingsOpen && identity}
          feedback={!settingsOpen && feedback}
          blocked={blockedOverlay && <UnavailableView retry={retry(blockedOverlay)} close={closeOverlay} />}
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
    </SlotSessionProvider></PluginSurface></PackageBindings>
    </PanelFeedback>
    </NotificationCenter>
  );
}
