import React, { Suspense, useMemo } from 'react';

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
import { UnavailableView } from './notifications/NotificationCenter';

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
  pageUpdates?: readonly string[];
  navigation?: PluginNavigation;
  onConfigure?: (plugin: InstalledPluginDto) => void;
  principal: PrincipalDto | null;
  hostContext: HostViewContext;
  makeSdk: (pluginId: string, fullViewId?: string) => PluginUiSdk;
  onNavigateView: (viewId: string) => void;
  onNotify: (msg: string) => void;
  onRefreshAssembly: () => Promise<void>;
}

export function HostCanvasRenderer({
  activeViewId,
  activePluginView,
  assembly,
  profile, pageUpdates, navigation, onConfigure,
  hostContext,
  makeSdk,
  onRefreshAssembly,
}: HostCanvasRendererProps): React.JSX.Element {
  const { t } = useI18n();
  const { pages, viewPages, pageOwners } = usePackageBindings();
  const isModuleView = activePluginView?.view.renderer === 'client_module' && !!activePluginView.view.entry;
  const lease = viewPages?.get(activeViewId)
    ?? (isModuleView || pageOwners?.has(activePluginView?.plugin_id ?? '') ? pages?.get(activePluginView?.plugin_id ?? '') : undefined);

  const owner = activePluginView?.plugin_id;
  const clientHost = useMemo(() => owner
    ? {...hostContext, onNotify: makeSdk(owner, activeViewId).ui.notify} : hostContext, [hostContext, owner, activeViewId, makeSdk]);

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
        renderFailure={retry => <UnavailableView retry={retry} />}
      >
        <Suspense fallback={loadingFallback}>
          <div className="workspace-body">
            <LazyPluginsPanel
              profile={profile}
              pageUpdates={pageUpdates}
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
          {assembly.host_access?.can_inspect_plugins
            ? t('shell.noActiveView')
            : t('shell.noActiveViewMember')}
        </div>
      </div>
    );
  }

  const sdk = makeSdk(activePluginView.plugin_id, activeViewId);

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
        <PluginSdkProvider sdk={sdk}><ClientComp sdk={sdk} host={clientHost} /></PluginSdkProvider>
      </div>;
    }
    if (activePluginView.module_url) {
      return (
        <ExternalClientModuleHost
          assembly={assembly}
          fullViewId={activePluginView.full_view_id}
          title={activePluginView.view.title}
          moduleUrl={lease?.entry ?? activePluginView.module_url}
          lease={lease}
          sdk={sdk}
          host={clientHost}
        />
      );
    }
    return <UnavailableView retry={onRefreshAssembly} close={hostContext.onCloseView} />;
  })();

  return (
    <SlotEntryBoundary
      key={JSON.stringify([activeViewId, lease?.entry ?? activePluginView.module_url,
        lease?.generation ?? assembly.plugin_generations?.[activePluginView.plugin_id]])}
      entryId={activePluginView.full_view_id}
      renderFailure={retry => <div data-testid="plugin-view-crashed" style={{ display:'contents' }}>
        <UnavailableView retry={retry} close={hostContext.onCloseView} />
      </div>}
    >
      <Suspense fallback={loadingFallback}>{content}</Suspense>
    </SlotEntryBoundary>
  );
}
