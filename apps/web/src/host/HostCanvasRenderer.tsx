import React, { Suspense } from 'react';

import { PluginSdkProvider } from '@agistack/plugin-ui-sdk';
import { usePackageBindings } from '@/plugins/packages/composition';
import type { PluginNavigation } from '@/components/PluginsPanel';
import { DeclarativeViewRenderer } from '@/host/DeclarativeViewRenderer';
import { ExternalClientModuleHost } from '@/host/ExternalClientModuleHost';
import {
  clientPluginRegistry,
  type HostViewContext,
  type PluginUiSdk,
} from '@/host/PluginUiSdk';
import { SandboxIframeHost } from '@/host/SandboxIframeHost';
import type { InstalledPluginDto } from '@/generated/InstalledPluginDto';
import { useI18n } from '@/i18n/localeRuntime';
import { SlotEntryBoundary } from '@/slots/SlotRegistry';

const LazyPluginsPanel = React.lazy(() =>
  import('@/components/PluginsPanel').then((mod) => ({ default: mod.PluginsPanel })),
);
import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiAssemblyViewDto } from '@/generated/UiAssemblyViewDto';

export interface HostCanvasRendererProps {
  activeViewId: string;
  activePluginView: UiAssemblyViewDto | undefined;
  assembly: UiAssemblyDto;
  profile?: string;
  navigation?: PluginNavigation;
  onConfigure?: (plugin: InstalledPluginDto) => void;
  principal: PrincipalDto | null;
  hostContext: HostViewContext;
  makeSdk: (pluginId: string) => PluginUiSdk;
  onNavigateView: (viewId: string) => void;
  onNotify: (msg: string) => void;
  onRefreshAssembly: () => Promise<void>;
}

export function HostCanvasRenderer({
  activeViewId,
  activePluginView,
  assembly,
  profile, navigation, onConfigure,
  hostContext,
  makeSdk,
  onNotify,
  onRefreshAssembly,
}: HostCanvasRendererProps): React.JSX.Element {
  const { t } = useI18n();
  const lease = usePackageBindings().pages?.get(activePluginView?.plugin_id ?? '');

  const loadingFallback = (
    <div className="workspace-body">
      <div className="card" style={{ color: 'var(--text-muted)', fontSize: 13 }}>
        {t('common.loading')}
      </div>
    </div>
  );

  if (activeViewId === 'host:plugins' && assembly.host_access?.can_inspect_plugins) {
    return (
      <SlotEntryBoundary
        key="host:plugins"
        entryId="host:plugins"
        onAbdicate={() => onNotify('Plugin Hub view encountered an error.')}
      >
        <Suspense fallback={loadingFallback}>
          <div className="workspace-body">
            <LazyPluginsPanel
              profile={profile}
              navigation={navigation}
              access={assembly.host_access}
              sections={assembly.settings_sections}
              onConfigure={onConfigure}
              onAssemblyChanged={onRefreshAssembly}
            />
          </div>
        </Suspense>
      </SlotEntryBoundary>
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
    const ClientComp = !activePluginView.module_url && !activePluginView.view.entry
      && clientPluginRegistry.getView(activePluginView.full_view_id);
    if (ClientComp) {
      return <div data-plugin={sdk.pluginId} style={{ display: 'contents' }}>
        <PluginSdkProvider sdk={sdk}><ClientComp sdk={sdk} host={hostContext} /></PluginSdkProvider>
      </div>;
    }
    if (activePluginView.module_url) {
      return (
        <ExternalClientModuleHost
          fullViewId={activePluginView.full_view_id}
          title={activePluginView.view.title}
          moduleUrl={lease?.entry ?? activePluginView.module_url}
          lease={lease}
          sdk={sdk}
          host={hostContext}
        />
      );
    }
    return (
      <div className="workspace-body">
        <div className="card">
          <div className="card-title">{activePluginView.view.title}</div>
          <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
            Client view module <code>{activePluginView.full_view_id}</code> is not registered in this
            browser bundle.
          </div>
        </div>
      </div>
    );
  })();

  return (
    <SlotEntryBoundary
      key={JSON.stringify([activeViewId, lease?.entry ?? activePluginView.module_url,
        lease?.generation ?? assembly.plugin_generations?.[activePluginView.plugin_id]])}
      entryId={activePluginView.full_view_id}
      onAbdicate={() =>
        onNotify(`Plugin view '${activePluginView.full_view_id}' crashed and was isolated.`)
      }
      fallback={
        <div className="workspace-body">
          {hostContext.onCloseView && (
            <button className="btn" onClick={hostContext.onCloseView}>{t('common.close')}</button>
          )}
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
      <Suspense fallback={loadingFallback}>{content}</Suspense>
    </SlotEntryBoundary>
  );
}
