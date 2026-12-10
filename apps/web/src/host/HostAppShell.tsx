import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Activity,
  Box,
  Boxes,
  Braces,
  Brain,
  CalendarClock,
  Command,
  FileDiff,
  FileText,
  GitBranch,
  MessageSquare,
  PanelLeft,
  Plug,
  Radio,
  Settings,
  Shield,
  Terminal,
} from 'lucide-react';

import { CommandPalette, type CommandAction } from '@/components/CommandPalette';
import { PluginsPanel } from '@/components/PluginsPanel';
import { DeclarativeViewRenderer } from '@/host/DeclarativeViewRenderer';
import { HostEventRouteInspector } from '@/host/HostEventRouteInspector';
import { HostSecurityAdminPanel } from '@/host/HostSecurityAdminPanel';
import {
  clientPluginRegistry,
  createPluginUiSdk,
  type HostViewContext,
} from '@/host/PluginUiSdk';
import { SandboxIframeHost } from '@/host/SandboxIframeHost';
import { UnifiedSettingsAssembler } from '@/host/UnifiedSettingsAssembler';
import { useHostSessionBridge } from '@/host/useHostSessionBridge';
import { syncPluginUiSlots } from '@/plugins/clientPluginHost';
import { apiClient } from '@/services/apiClient';
import { SlotEntryBoundary, SlotHost, useSlotRegistry } from '@/slots/SlotRegistry';

import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiAssemblyViewDto } from '@/generated/UiAssemblyViewDto';

type HostSystemView = 'host:plugins' | 'host:settings' | 'host:security' | 'host:inspector';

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

/**
 * Pure Host UI Assembler Shell (Zero Business Domain Imports).
 *
 * Strictly owns the 5 Host responsibilities:
 * 1. Plugin lifecycle management (`host:plugins`)
 * 2. Dynamic UI & Settings assembly from `/api/v1/ui/assembly` (`host:settings`,
 *    dynamic plugin nav views, sidebar widgets, slots, and command palette)
 * 3. Event-driven inter-plugin communication (`host:inspector` + `PluginUiSdk.events`)
 * 4. Isolated dynamic route registration & inspection (`/api/v1/p/{plugin_id}/*`)
 * 5. Security, tenants, users, RBAC, and audit (`host:security`)
 */
export function HostAppShell(): React.JSX.Element {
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
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);

  const showNotice = useCallback((msg: string) => {
    setNotice(msg);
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
    onBootstrapHost: bootstrapHost,
  });

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent): void => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setPaletteOpen((v) => !v);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  const toggleSidebar = useCallback(() => setSidebarOpen((v) => !v), []);
  const openPalette = useCallback(() => setPaletteOpen(true), []);

  const hostContext: HostViewContext = useMemo(
    () => ({
      activeSessionId: bridge.activeSessionId,
      principal,
      sidebarOpen,
      onToggleSidebar: toggleSidebar,
      onOpenCommandPalette: openPalette,
      onNavigateView: setActiveViewId,
      onNotify: showNotice,
      onNewSession: bridge.handleNewSession,
      onSelectSession: bridge.selectAndHydrate,
      onRenameSession: bridge.handleRenameSession,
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
    [bridge, openPalette, principal, refreshAssembly, showNotice, sidebarOpen, toggleSidebar],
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
        keywords: 'settings config schema secrets',
        run: () => setActiveViewId('host:settings'),
      },
      {
        id: 'host:security',
        group: 'Host Platform',
        label: 'Open Security, Tenants & RBAC',
        keywords: 'security tenants users roles api keys audit',
        run: () => setActiveViewId('host:security'),
      },
      {
        id: 'host:inspector',
        group: 'Host Platform',
        label: 'Open Event Bus & Route Inspector',
        keywords: 'events bus routes inspector',
        run: () => setActiveViewId('host:inspector'),
      },
    );
    return items;
  }, [assembly.commands, showNotice]);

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
            No active view selected. Enable or install plugins in the Plugin Hub.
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
              <div className="card-title">Plugin View Isolated</div>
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

  const hostTabs: { id: HostSystemView; label: string; icon: React.ReactNode }[] = [
    { id: 'host:plugins', label: 'Plugins', icon: <Boxes size={15} /> },
    { id: 'host:settings', label: 'Settings', icon: <Settings size={15} /> },
    { id: 'host:security', label: 'Security', icon: <Shield size={15} /> },
    { id: 'host:inspector', label: 'Inspector', icon: <Radio size={15} /> },
  ];

  const isFullscreenPluginView =
    activePluginView?.full_view_id === 'agistack.agent-runtime:chat' &&
    activePluginView.view.renderer === 'client_module';

  return (
    <div
      className={`app-shell ${sidebarOpen ? '' : 'sidebar-collapsed'}`}
      data-testid="host-app-shell"
    >
      {sidebarOpen && (
        <aside className="sidebar">
          <div className="brand-header">
            <div className="brand-identity">
              <button
                type="button"
                className="btn ghost icon-only"
                onClick={() => setSidebarOpen(false)}
                aria-label="Collapse sidebar"
                title="Collapse sidebar"
              >
                <PanelLeft size={16} />
              </button>
              <span className="brand-title">AGI Stack</span>
            </div>
            <SlotHost name="sidebar.header" props={{}} />
          </div>

          <nav className="nav-group" aria-label="Assembled plugin views">
            {assembly.views.map((v) => (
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

            <div className="section-label">
              <span>Host Platform</span>
            </div>

            {hostTabs.map((t) => (
              <button
                key={t.id}
                type="button"
                data-testid={`nav-${t.id}`}
                className={`nav-btn ${activeViewId === t.id ? 'active' : ''}`}
                onClick={() => setActiveViewId(t.id)}
              >
                {t.icon}
                <span className="nav-btn-label">{t.label}</span>
              </button>
            ))}
          </nav>

          {sidebarWidgets.map((widget) => {
            const WidgetComp = widget.component;
            const widgetKey = `${widget.pluginId}:${widget.id}`;
            return (
              <SlotEntryBoundary
                key={widgetKey}
                entryId={widgetKey}
                onAbdicate={() =>
                  showNotice(`Sidebar widget '${widgetKey}' crashed and was isolated.`)
                }
              >
                <WidgetComp sdk={makeSdk(widget.pluginId)} host={hostContext} />
              </SlotEntryBoundary>
            );
          })}

          <div className="sidebar-footer">
            <SlotHost name="sidebar.footer" props={{ health: bridge.health }} />
            <span className="sidebar-footer-status">
              <span className={`status-dot ${bridge.wsConnected ? 'ok' : 'err'}`} />
              {bridge.health?.profile ?? (bridge.wsConnected ? 'live' : 'offline')}
            </span>
            <span className="mono">
              {assembly.active_plugins.length} plugins
            </span>
          </div>
        </aside>
      )}

      <main className="main-pane">
        {notice && (
          <div className="notice-strip" role="status">
            <span>{notice}</span>
            <button type="button" className="btn ghost sm" onClick={() => setNotice(null)}>
              Close
            </button>
          </div>
        )}

        {bridge.lastError && (
          <div className="error-strip" role="status">
            <span>{bridge.lastError}</span>
            <button type="button" className="btn sm" onClick={bridge.clearError}>
              Dismiss
            </button>
          </div>
        )}

        {!isFullscreenPluginView && (
          <header className="topbar">
            <div className="topbar-left">
              {!sidebarOpen && (
                <button
                  type="button"
                  className="btn ghost icon-only"
                  aria-label="Open sidebar"
                  onClick={() => setSidebarOpen(true)}
                >
                  <PanelLeft size={16} />
                </button>
              )}
              <span className="topbar-title">
                {activePluginView
                  ? activePluginView.view.title
                  : (hostTabs.find((t) => t.id === activeViewId)?.label ?? 'AGI Stack')}
              </span>
              {activePluginView && (
                <span className="pill mono">{activePluginView.plugin_id}</span>
              )}
              <span className="pill">{assembly.active_plugins.length} active plugins</span>
            </div>

            <div className="topbar-right">
              <SlotHost name="header.actions" props={{}} />
              <button
                type="button"
                className="btn ghost sm"
                onClick={() => setPaletteOpen(true)}
                title="Command Palette (Cmd/Ctrl+K)"
              >
                <Command size={12} />K
              </button>
            </div>
          </header>
        )}

        {renderActiveCanvas()}
      </main>

      <CommandPalette
        open={paletteOpen}
        onClose={() => setPaletteOpen(false)}
        actions={paletteActions}
      />
    </div>
  );
}
