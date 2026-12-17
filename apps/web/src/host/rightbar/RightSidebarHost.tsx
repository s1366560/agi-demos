import { resolveTab, usePackageBindings } from '@/plugins/packages/composition';
import React, { Suspense, useEffect, useMemo, useRef, useState } from 'react';
import {
  Columns2,
  FileCode2,
  FileDiff,
  FileText,
  Maximize2,
  Minimize2,
  PanelRightClose,
  Plus,
  Terminal,
  X,
} from 'lucide-react';
import { PluginSdkProvider } from '@agistack/plugin-ui-sdk';
import { useShallow } from 'zustand/react/shallow';

import {
  clientPluginRegistry,
  type HostViewContext,
  type PluginUiSdk,
} from '@/host/PluginUiSdk';
import { useRightbarStore, type RightbarTab } from '@/host/rightbar/dockStore';
import { useI18n, type I18nKey } from '@/i18n/localeRuntime';
import { SlotEntryBoundary, SlotHost } from '@/slots/SlotRegistry';

export interface RightSidebarHostProps {
  sessionId: string;
  activePlugins: string[];
  host: HostViewContext;
  makeSdk: (pluginId: string) => PluginUiSdk;
}

const TAB_ICON_MAP: Record<string, React.ComponentType<{ size?: number }>> = {
  files: FileCode2,
  changes: FileDiff,
  terminal: Terminal,
  plan: FileText,
  guide: Plus,
};

function TabIcon({ name }: { name: string }): React.JSX.Element {
  const Icon = TAB_ICON_MAP[name] ?? FileCode2;
  return <Icon size={13} />;
}

export function RightSidebarHost({
  sessionId,
  activePlugins,
  host,
  makeSdk,
}: RightSidebarHostProps): React.JSX.Element | null {
  const bindings = usePackageBindings();
  const { t } = useI18n();
  const containerRef = useRef<HTMLElement | null>(null);
  const [canSplitByWidth, setCanSplitByWidth] = useState(true);

  const {
    dock,
    setExpanded,
    toggleFullscreen,
    toggleSplit,
    selectTab,
    openTab,
    closeTab,
  } = useRightbarStore(
    useShallow((s) => ({
      dock: s.getSessionDock(sessionId),
      setExpanded: s.setExpanded,
      toggleFullscreen: s.toggleFullscreen,
      toggleSplit: s.toggleSplit,
      selectTab: s.selectTab,
      openTab: s.openTab,
      closeTab: s.closeTab,
    })),
  );

  useEffect(() => {
    const el = containerRef.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver((entries) => {
      const width = entries[0]?.contentRect.width ?? 0;
      setCanSplitByWidth(width >= 560);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [dock.expanded]);

  const registeredTabs = useMemo(
    () => clientPluginRegistry.getActiveRightbarTabs(activePlugins),
    [activePlugins],
  );

  if (!dock.expanded) return null;

  const primaryTab = dock.tabs.find((tab) => tab.id === dock.activeTabId) ?? dock.tabs[0];
  const secondaryTab =
    dock.split && canSplitByWidth && dock.secondaryTabId
      ? (dock.tabs.find((tab) => tab.id === dock.secondaryTabId) ?? null)
      : null;

  const resolveTabLabel = (tab: RightbarTab): string => {
    if (tab.kind === 'files' && tab.title === 'Files') return t('rightbar.tab.files');
    if (tab.kind === 'changes' && tab.title === 'Changes') return t('rightbar.tab.changes');
    if (tab.kind === 'terminal' && tab.title === 'Terminal') return t('rightbar.tab.terminal');
    if (tab.kind === 'plan' && tab.title === 'Plan') return t('rightbar.tab.plan');
    if (tab.kind === 'guide') return t('rightbar.tab.guide');
    return tab.title;
  };

  const builtInTabBody = (tab: RightbarTab | undefined): React.ReactNode => {
    if (!tab || tab.kind === 'guide') {
      return (
        <div className="rightbar-guide" data-testid="rightbar-guide">
          <div className="rightbar-guide-header">
            <h3>{t('rightbar.guideTitle')}</h3>
            <p>{t('rightbar.guideSubtitle')}</p>
          </div>
          <div className="rightbar-guide-grid">
            {registeredTabs.map((reg) => (
              <button
                key={reg.kind}
                type="button"
                className="rightbar-guide-card"
                onClick={() =>
                  openTab(sessionId, {
                    id: reg.multiple ? undefined : `tab:${reg.kind}`,
                    kind: reg.kind,
                    title: t(reg.titleKey as I18nKey),
                    multiple: reg.multiple,
                    closable: reg.kind !== 'files',
                  })
                }
              >
                <span className="rightbar-guide-icon">
                  <TabIcon name={reg.icon} />
                </span>
                <span className="rightbar-guide-text">
                  <strong>{t(reg.titleKey as I18nKey)}</strong>
                  {reg.descriptionKey && <span>{t(reg.descriptionKey as I18nKey)}</span>}
                </span>
              </button>
            ))}
          </div>
        </div>
      );
    }

    const reg = registeredTabs.find(entry => entry.kind === tab.kind);
    if (!reg) {
      return (
        <div className="rightbar-empty">
          <p>{t('rightbar.files.empty')}</p>
        </div>
      );
    }

    const TabComp = resolveTab(reg, bindings);
    const sdk = makeSdk(reg.pluginId);
    return (
      <SlotEntryBoundary
        key={tab.id}
        entryId={`rightbar:${tab.id}`}
        onAbdicate={() => host.onNotify(`Right sidebar tab '${tab.kind}' encountered an error.`)}
        fallback={
          <div className="rightbar-empty">
            <strong>{t('shell.viewIsolated')}</strong>
          </div>
        }
      >
        <Suspense
          fallback={
            <div className="rightbar-empty">
              <p>{t('common.loading')}</p>
            </div>
          }
        >
          <div data-plugin={reg.pluginId} style={{ display: 'contents' }}>
            <PluginSdkProvider sdk={sdk} sessionId={sessionId === 'default' ? null : sessionId}>
              <TabComp sdk={sdk} host={host} params={tab.params} revision={tab.revision} />
            </PluginSdkProvider>
          </div>
        </Suspense>
      </SlotEntryBoundary>
    );
  };

  const renderTabBody = (tab: RightbarTab | undefined) => (
    <SlotHost name="rightbar.tab.body" matchKey={tab?.kind ?? 'guide'}
      props={{ tab, sessionId: sessionId === 'default' ? null : sessionId }}>
      {builtInTabBody(tab)}
    </SlotHost>
  );

  return (
    <aside
      ref={containerRef}
      className={`rightbar-shell ${dock.fullscreen ? 'fullscreen' : ''}`}
      data-testid="right-sidebar-host"
      aria-label="Workspace tools sidebar"
    >
      <div className="rightbar-tabstrip" role="tablist">
        <div className="rightbar-tabs-scroll">
          {dock.tabs.map((tab) => {
            const isActive = tab.id === primaryTab?.id;
            const isSecondary = secondaryTab?.id === tab.id;
            return (
              <div
                key={tab.id}
                role="tab"
                aria-selected={isActive}
                className={`rightbar-tab ${isActive ? 'active' : ''} ${isSecondary ? 'secondary' : ''}`}
                data-testid={`rightbar-tab-${tab.kind}`}
                onClick={(e) =>
                  selectTab(sessionId, tab.id, e.altKey && dock.split ? 'secondary' : 'primary')
                }
              >
                <button
                  type="button"
                  className="rightbar-tab-btn"
                  onClick={(e) => {
                    e.stopPropagation();
                    selectTab(sessionId, tab.id, e.altKey && dock.split ? 'secondary' : 'primary');
                  }}
                  title={resolveTabLabel(tab)}
                >
                  <TabIcon name={tab.kind} />
                  <span className="rightbar-tab-label">{resolveTabLabel(tab)}</span>
                </button>
                {tab.closable && (
                  <button
                    type="button"
                    className="rightbar-tab-close"
                    aria-label={`${t('common.close')} ${resolveTabLabel(tab)}`}
                    onClick={(e) => {
                      e.stopPropagation();
                      closeTab(sessionId, tab.id);
                    }}
                  >
                    <X size={11} />
                  </button>
                )}
              </div>
            );
          })}
        </div>

        <div className="rightbar-chrome">
          <button
            type="button"
            className="btn ghost icon-only rightbar-add-btn"
            aria-label={t('rightbar.newTab')}
            title={t('rightbar.newTab')}
            onClick={() =>
              openTab(sessionId, {
                id: 'tab:guide',
                kind: 'guide',
                title: t('rightbar.tab.guide'),
                closable: true,
              })
            }
          >
            <Plus size={13} />
          </button>
          {canSplitByWidth && (
            <button
              type="button"
              className={`btn ghost icon-only ${dock.split ? 'active-chrome' : ''}`}
              aria-label={dock.split ? t('rightbar.unsplitPane') : t('rightbar.splitPane')}
              title={dock.split ? t('rightbar.unsplitPane') : t('rightbar.splitPane')}
              onClick={() => toggleSplit(sessionId)}
              data-testid="rightbar-split-btn"
            >
              <Columns2 size={14} />
            </button>
          )}
          <button
            type="button"
            className={`btn ghost icon-only ${dock.fullscreen ? 'active-chrome' : ''}`}
            aria-label={t('rightbar.fullscreen')}
            title={t('rightbar.fullscreen')}
            onClick={() => toggleFullscreen(sessionId)}
            data-testid="rightbar-fullscreen-btn"
          >
            {dock.fullscreen ? <Minimize2 size={14} /> : <Maximize2 size={14} />}
          </button>
          <button
            type="button"
            className="btn ghost icon-only"
            aria-label={t('rightbar.collapse')}
            title={t('rightbar.collapse')}
            onClick={() => setExpanded(sessionId, false)}
            data-testid="rightbar-collapse-btn"
          >
            <PanelRightClose size={14} />
          </button>
        </div>
      </div>

      <div className={`rightbar-body ${secondaryTab ? 'split' : 'single'}`}>
        <div className="rightbar-pane" data-testid="rightbar-primary-pane">
          {renderTabBody(primaryTab)}
        </div>
        {secondaryTab && (
          <div className="rightbar-pane rightbar-pane-secondary" data-testid="rightbar-secondary-pane">
            <div className="rightbar-secondary-bar">
              <span className="mono">{resolveTabLabel(secondaryTab)}</span>
              <button
                type="button"
                className="btn ghost icon-only"
                aria-label={t('rightbar.unsplitPane')}
                onClick={() => toggleSplit(sessionId)}
              >
                <X size={12} />
              </button>
            </div>
            <div className="rightbar-secondary-content">{renderTabBody(secondaryTab)}</div>
          </div>
        )}
      </div>
    </aside>
  );
}
