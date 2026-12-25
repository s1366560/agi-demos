import React, { Suspense, useLayoutEffect, useMemo, useRef } from 'react';
import { Boxes, LogOut, PanelLeft, Settings } from 'lucide-react';
import { PluginSdkProvider } from '@agistack/plugin-ui-sdk';
import { ResizeHandle } from '@agistack/ui-primitives';

import { BackgroundFailure } from './notifications/NotificationCenter';
import { groupCanvasViews } from '@/host/layout/navGroups';
import { ViewIcon } from '@/host/layout/ViewIcon';
import { localizeViewTitle } from '@/host/layout/viewLabels';
import { signOut } from '@/host/rightbar/panelLeases';
import { useI18n } from '@/i18n/localeRuntime';
import { SlotEntryBoundary, SlotHost } from '@/slots/SlotRegistry';
import type { HostViewContext, PluginUiSdk } from '@/host/PluginUiSdk';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiAssemblyViewDto } from '@/generated/UiAssemblyViewDto';
import type { activePackageWidgets } from '@/plugins/packages';

const FOCUSABLE_SELECTOR =
  'button:not([disabled]), a[href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

export interface NavSidebarProps {
  assembly: UiAssemblyDto;
  canvasViews: readonly UiAssemblyViewDto[];
  activeViewId: string;
  settingsOpen: boolean;
  rightIsFullscreen: boolean;
  showLeftDrawer: boolean;
  isOnline: boolean;
  profile: string;
  sidebarWidgets: ReturnType<typeof activePackageWidgets>;
  hostContext: HostViewContext;
  makeSdk: (pluginId: string) => PluginUiSdk;
  onCollapse: () => void;
  onRestoreFocus?: () => void;
  onSelectView: (viewId: string) => void;
  onOpenSettings: () => void;
  onDragLeft: (delta: number) => void;
}

export function NavSidebar({
  assembly,
  canvasViews,
  activeViewId,
  settingsOpen,
  rightIsFullscreen,
  showLeftDrawer,
  isOnline,
  profile,
  sidebarWidgets,
  hostContext,
  makeSdk,
  onCollapse,
  onRestoreFocus,
  onSelectView,
  onOpenSettings,
  onDragLeft,
}: NavSidebarProps): React.JSX.Element {
  const { t } = useI18n();
  const asideRef = useRef<HTMLElement>(null);
  const collapseBtnRef = useRef<HTMLButtonElement>(null);
  const restoreRef = useRef(onRestoreFocus);
  restoreRef.current = onRestoreFocus;
  const navSections = useMemo(() => groupCanvasViews(canvasViews), [canvasViews]);

  useLayoutEffect(() => {
    if (!showLeftDrawer) return;
    const container = asideRef.current;
    if (!container) return;
    const previous =
      document.activeElement instanceof HTMLElement && document.activeElement !== document.body
        ? document.activeElement
        : null;
    if (!container.contains(document.activeElement)) {
      collapseBtnRef.current?.focus();
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Tab') return;
      const focusables = Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR));
      if (focusables.length === 0) return;
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      const current = document.activeElement;
      if (event.shiftKey) {
        if (current === first || !container.contains(current)) {
          event.preventDefault();
          last.focus();
        }
      } else if (current === last || !container.contains(current)) {
        event.preventDefault();
        first.focus();
      }
    };
    container.addEventListener('keydown', onKeyDown);
    return () => {
      container.removeEventListener('keydown', onKeyDown);
      queueMicrotask(() => {
        if (asideRef.current?.contains(document.activeElement)) return;
        if (previous && previous.isConnected && !previous.closest('[inert]')) {
          previous.focus();
          return;
        }
        restoreRef.current?.();
      });
    };
  }, [showLeftDrawer]);

  const handleSelectView = (viewId: string) => {
    onSelectView(viewId);
    if (showLeftDrawer) onCollapse();
  };
  const handleOpenSettings = () => {
    onOpenSettings();
    if (showLeftDrawer) onCollapse();
  };

  return (
    <aside
      ref={asideRef}
      className="sidebar sidebar-v2"
      data-testid="host-sidebar"
      aria-label={t('shell.primarySidebar')}
      role={showLeftDrawer ? 'dialog' : undefined}
      aria-modal={showLeftDrawer ? true : undefined}
      inert={rightIsFullscreen}
    >
      <div className="brand-header">
        <div className="brand-identity">
          <button
            ref={collapseBtnRef}
            type="button"
            className="btn ghost icon-only"
            onClick={onCollapse}
            aria-label={t('shell.collapseSidebar')}
            title={t('shell.collapseSidebar')}
          >
            <PanelLeft size={16} />
          </button>
          <span className="brand-title">{t('shell.brand')}</span>
        </div>
        <SlotHost name="sidebar.header" props={{}} />
      </div>

      <nav className="nav-group" aria-label={t('shell.pluginViewsNav')}>
        {navSections.map((section) => (
          <div key={section.id} className="nav-section" data-nav-group={section.id}>
            <span className="nav-section-label">{t(section.labelKey)}</span>
            {section.views.map((v) => (
              <button
                key={v.full_view_id}
                type="button"
                data-testid={`nav-view-${v.full_view_id}`}
                className={`nav-btn ${activeViewId === v.full_view_id ? 'active' : ''}`}
                aria-current={activeViewId === v.full_view_id ? 'page' : undefined}
                onClick={() => handleSelectView(v.full_view_id)}
              >
                <ViewIcon name={v.view.icon} />
                <span className="nav-btn-label">
                  {localizeViewTitle(t, v.full_view_id, v.view.title)}
                </span>
              </button>
            ))}
          </div>
        ))}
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
                  <PluginSdkProvider sdk={sdk}>
                    <WidgetComp sdk={sdk} host={{ ...hostContext, onNotify: sdk.ui.notify }} />
                  </PluginSdkProvider>
                </div>
              </Suspense>
            </SlotEntryBoundary>
          );
        })}
      </div>

      <div className="sidebar-footer-v2">
        <SlotHost name="sidebar.footer" props={{}} />
        <div className="sidebar-footer-actions">
          {assembly.host_access?.can_inspect_plugins && (
            <button
              type="button"
              data-testid="nav-host:plugins"
              className={`nav-btn compact ${activeViewId === 'host:plugins' ? 'active' : ''}`}
              onClick={() => handleSelectView('host:plugins')}
            >
              <Boxes size={14} />
              <span>{t('shell.plugins')}</span>
            </button>
          )}
          <button
            type="button"
            data-testid="nav-host:settings"
            className={`nav-btn compact ${settingsOpen ? 'active' : ''}`}
            onClick={handleOpenSettings}
          >
            <Settings size={14} />
            <span>{t('shell.settings')}</span>
          </button>
        </div>
        <div className="sidebar-footer-meta">
          {profile === 'cloud' && (
            <button
              className="btn ghost icon-only"
              type="button"
              data-testid="host-sign-out"
              aria-label={t('auth.signOut')}
              title={t('auth.signOut')}
              onClick={() => void signOut().catch(() => {})}
            >
              <LogOut size={14} />
            </button>
          )}
          <span className="sidebar-status-inline">
            <span className={`status-dot ${isOnline ? 'ok' : 'warn'}`} />
            <span>
              {isOnline ? t('shell.online') : t('shell.offline')} ·{' '}
              {t('shell.activePlugins', { count: assembly.active_plugins.length })}
            </span>
          </span>
          <span className="mono">{profile}</span>
        </div>
      </div>

      {!showLeftDrawer && (
        <ResizeHandle side="left" label={t('shell.resizeSidebar')} onDragDelta={onDragLeft} />
      )}
    </aside>
  );
}
