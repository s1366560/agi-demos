import React, { Suspense } from 'react';

import {
  type ClientPluginViewComponent,
  type HostViewContext,
  type PluginUiSdk,
} from '@/host/PluginUiSdk';
import { ClientView } from '@/plugins/packages/ClientView';
import { PluginSdkProvider } from '@agistack/plugin-ui-sdk';
import { useClientModule } from './useClientModule';
import { useI18n } from '@/i18n/localeRuntime';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
export { isAllowedPluginModuleUrl } from './clientBootGraph';

export interface LoadedExternalModule {
  default?: ClientPluginViewComponent;
  View?: ClientPluginViewComponent;
}

export type ExternalModuleLoader = (url: string) => Promise<LoadedExternalModule>;

export interface ExternalClientModuleHostProps {
  fullViewId: string;
  title: string;
  moduleUrl: string;
  sdk: PluginUiSdk;
  host: HostViewContext;
  moduleLoader?: ExternalModuleLoader;
  lease?: UiLeaseDto;
}

/** Scoped native ESM imports preserve browser MIME checks and relative chunk resolution. */
export function ExternalClientModuleHost({
  fullViewId,
  title,
  moduleUrl,
  sdk,
  host,
  moduleLoader,
  lease,
}: ExternalClientModuleHostProps): React.JSX.Element {
  const localId = fullViewId.slice(sdk.pluginId.length + 1);
  // Canvas views share the document. Their stylesheet needs a live owner even
  // when there is no background provider loading this module.
  const loaded = useClientModule(sdk.pluginId, moduleUrl, localId, moduleLoader, 'views', lease?.generation, lease, false);
  const Component = loaded?.component as ClientPluginViewComponent | undefined;
  const { t } = useI18n();
  if (loaded?.error) {
    const reason = new Map([
      ['Blocked untrusted plugin module URL', 'notice.untrusted'],
      ['Plugin entry is stale or unauthorized', 'notice.unauthorized'],
      ['Expected a JavaScript module', 'notice.module'],
    ]).get(loaded.error.message);
    return <div className="workspace-body host-view-unavailable" data-testid={`external-module-error-${fullViewId}`}>
      <strong>{title}</strong>
      <span role="alert">{t(reason ?? 'notice.view')}</span>
      <button type="button" className="btn sm" onClick={loaded.retry}>{t('auth.retry')}</button>
      {host.onCloseView && <button type="button" className="btn sm" onClick={host.onCloseView}>{t('common.close')}</button>}
    </div>;
  }
  const loading = <div role="status" className="workspace-body host-view-unavailable"
    data-testid={`external-module-loading-${fullViewId}`}>{t('common.loading')}</div>;
  if (!Component) return loading;

  return (
    <Suspense fallback={loading}>
      <div data-plugin={sdk.pluginId} style={{ display: 'contents' }}>
        <PluginSdkProvider sdk={sdk}>
          <ClientView Component={Component} id={fullViewId} sdk={sdk} host={host}
            config={loaded?.config} />
        </PluginSdkProvider>
      </div>
    </Suspense>
  );
}
