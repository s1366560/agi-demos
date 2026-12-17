import React, { Suspense } from 'react';

import {
  type ClientPluginViewComponent,
  type HostViewContext,
  type PluginUiSdk,
} from '@/host/PluginUiSdk';
import { ClientView } from '@/plugins/packages/ClientView';
import { PluginSdkProvider } from '@agistack/plugin-ui-sdk';
import { useClientModule } from './useClientModule';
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
}

/** Scoped native ESM imports preserve browser MIME checks and relative chunk resolution. */
export function ExternalClientModuleHost({
  fullViewId,
  title,
  moduleUrl,
  sdk,
  host,
  moduleLoader,
}: ExternalClientModuleHostProps): React.JSX.Element {
  const localId = fullViewId.slice(sdk.pluginId.length + 1);
  const loaded = useClientModule(sdk.pluginId, moduleUrl, localId, moduleLoader, 'views');
  const Component = loaded?.component as ClientPluginViewComponent | undefined;
  const error = loaded?.error?.message;

  if (error) {
    return (
      <div className="workspace-body">
        <div className="card" data-testid={`external-module-error-${fullViewId}`}>
          <div className="card-title">{title}</div>
          <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
            Failed to load external client module <code>{fullViewId}</code>: {error}
            <button className="btn sm" onClick={loaded?.retry}>Retry</button>
          </div>
        </div>
      </div>
    );
  }

  if (!Component) {
    return (
      <div className="workspace-body">
        <div
          className="card"
          data-testid={`external-module-loading-${fullViewId}`}
          style={{ fontSize: 12, color: 'var(--text-muted)' }}
        >
          Loading plugin view <code>{fullViewId}</code>...
        </div>
      </div>
    );
  }

  return (
    <Suspense
      fallback={
        <div className="workspace-body">
          <div className="card" style={{ fontSize: 12, color: 'var(--text-muted)' }}>
            Loading plugin view <code>{fullViewId}</code>...
          </div>
        </div>
      }
    >
      <div data-plugin={sdk.pluginId} style={{ display: 'contents' }}>
        <PluginSdkProvider sdk={sdk}>
          <ClientView Component={Component} id={fullViewId} sdk={sdk} host={host}
            module={loaded?.exports} config={loaded?.config} />
        </PluginSdkProvider>
      </div>
    </Suspense>
  );
}
