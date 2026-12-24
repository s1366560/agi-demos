import type React from 'react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';

import {
  ExternalClientModuleHost,
  type ExternalModuleLoader,
} from '@/host/ExternalClientModuleHost';
import { HostBootstrap, type HostSession } from '@/host/HostBootstrap';
import type { HostViewContext } from '@/host/PluginUiSdk';
import { isSurfaceView } from '@/host/StandaloneView';
import { useAssemblyRecovery } from '@/host/useAssemblyRecovery';
import { useHostPluginSdk } from '@/host/useHostPluginSdk';
import { hostApiClient, subscribeHostEvents } from '@/services/hostApiClient';
import { SlotEntryBoundary } from '@/slots/SlotRegistry';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';

const SAFE_SEGMENT_RE = /^[A-Za-z0-9._-]+$/;
const DEACTIVATION_TOPICS = new Set([
  'host.plugin.deactivated',
  'host.plugin.disabled',
  'host.plugin.uninstalled',
]);

export interface ParsedSurfaceRoute {
  readonly pluginId: string;
  readonly viewId: string;
}

export function parseSurfaceRoute(hash: string): ParsedSurfaceRoute | null {
  const trimmed = hash.trim();
  const match = /^#\/surface\/([^/?#]+)\/([^/?#]+)$/.exec(trimmed);
  if (!match) return null;
  let pluginId: string;
  let viewId: string;
  try {
    pluginId = decodeURIComponent(match[1]);
    viewId = decodeURIComponent(match[2]);
  } catch {
    return null;
  }
  if (
    !SAFE_SEGMENT_RE.test(pluginId) ||
    !SAFE_SEGMENT_RE.test(viewId) ||
    pluginId === '.' ||
    pluginId === '..' ||
    viewId === '.' ||
    viewId === '..'
  ) {
    return null;
  }
  return { pluginId, viewId };
}

export interface HostSurfaceViewProps {
  readonly pluginId: string;
  readonly viewId: string;
  readonly moduleLoader?: ExternalModuleLoader;
}

const noop = (): void => {};

export function HostSurfaceView({
  pluginId,
  viewId,
  moduleLoader,
}: HostSurfaceViewProps): React.JSX.Element {
  return (
    <HostBootstrap>
      {(session) => (
        <MountedSurfaceView
          {...session}
          pluginId={pluginId}
          viewId={viewId}
          moduleLoader={moduleLoader}
        />
      )}
    </HostBootstrap>
  );
}

function MountedSurfaceView({
  principal,
  initialAssembly,
  pluginId,
  viewId,
  moduleLoader,
}: HostSession & HostSurfaceViewProps): React.JSX.Element {
  const [assembly, setAssembly] = useState<UiAssemblyDto>(initialAssembly);
  const assemblyRef = useRef(assembly);
  assemblyRef.current = assembly;
  const generationRef = useRef(0);
  const wasMountedRef = useRef(false);

  useEffect(() => {
    return () => {
      generationRef.current += 1;
    };
  }, []);

  const refreshAssembly = useCallback(async (): Promise<void> => {
    const version = ++generationRef.current;
    try {
      const next = await hostApiClient.getUiAssembly();
      if (version !== generationRef.current) return;
      assemblyRef.current = next;
      setAssembly(next);
    } catch {
      // Fail closed on next poll/event; do not crash chromeless surface.
    }
  }, []);

  const canInspectHostEvents =
    assembly.host_access?.can_inspect_events ??
    principal?.permissions.some((p) => p === '*' || p === 'host:events:inspect') ??
    false;

  useAssemblyRecovery(canInspectHostEvents, refreshAssembly);

  useEffect(() => {
    if (!canInspectHostEvents) return;
    return subscribeHostEvents(['host.plugin.*'], (frame) => {
      if (frame.source_plugin !== 'host') return;
      if (frame.tenant_id && principal?.tenant_id && frame.tenant_id !== principal.tenant_id) {
        return;
      }
      if (
        DEACTIVATION_TOPICS.has(frame.topic) &&
        frame.payload?.plugin_id === pluginId
      ) {
        const prev = assemblyRef.current;
        const next: UiAssemblyDto = {
          ...prev,
          active_plugins: prev.active_plugins.filter((id) => id !== pluginId),
          views: prev.views.filter((v) => v.plugin_id !== pluginId),
        };
        assemblyRef.current = next;
        setAssembly(next);
      }
      void refreshAssembly();
    });
  }, [canInspectHostEvents, pluginId, principal?.tenant_id, refreshAssembly]);

  const fullViewId = `${pluginId}:${viewId}`;
  const surfaceView = useMemo(
    () =>
      assembly.active_plugins.includes(pluginId)
        ? assembly.views.find(
            (v) =>
              v.plugin_id === pluginId &&
              v.view.id === viewId &&
              v.full_view_id === fullViewId &&
              isSurfaceView(v) &&
              Boolean(v.module_url),
          )
        : undefined,
    [assembly.active_plugins, assembly.views, fullViewId, pluginId, viewId],
  );

  useEffect(() => {
    if (surfaceView) {
      wasMountedRef.current = true;
    } else if (wasMountedRef.current) {
      wasMountedRef.current = false;
      void Promise.resolve(window.agistackSurfaceBar?.hide?.()).catch(() => undefined);
    }
  }, [surfaceView]);

  const focusMainWindow = useCallback((): void => {
    void Promise.resolve(window.agistackSurfaceBar?.focusMain?.()).catch(() => undefined);
  }, []);

  const makeSdk = useHostPluginSdk(
    assembly.active_plugins,
    principal,
    focusMainWindow,
    noop,
    refreshAssembly,
    assembly.plugin_generations,
  );

  const hostContext: HostViewContext = useMemo(
    () => ({
      principal,
      sidebarOpen: false,
      rightbarOpen: false,
      onToggleSidebar: noop,
      onOpenFile: noop,
      onOpenChanges: noop,
      onOpenSettings: focusMainWindow,
      onOpenCommandPalette: noop,
      onNavigateView: focusMainWindow,
      onNotify: noop,
      onAssemblyChanged: refreshAssembly,
      onCloseView: () => {
        void Promise.resolve(window.agistackSurfaceBar?.hide?.()).catch(() => undefined);
      },
    }),
    [focusMainWindow, principal, refreshAssembly],
  );

  if (!surfaceView || !surfaceView.module_url) {
    return <main className="host-surface-root host-surface-empty" data-testid="host-surface-empty" />;
  }

  const sdk = makeSdk(surfaceView.plugin_id);
  const boundaryKey = `${surfaceView.full_view_id}:${surfaceView.module_url}:${assembly.plugin_generations?.[surfaceView.plugin_id] ?? ''}`;

  return (
    <main
      className="host-surface-root"
      data-testid="host-surface-view"
      style={{ display: 'flex', width: '100%', height: '100%' }}
    >
      <SlotEntryBoundary
        key={boundaryKey}
        entryId={surfaceView.full_view_id}
        renderFailure={() => (
          <div className="host-surface-empty" data-testid="host-surface-crashed" />
        )}
      >
        <ExternalClientModuleHost
          fullViewId={surfaceView.full_view_id}
          title={surfaceView.view.title}
          moduleUrl={surfaceView.module_url}
          sdk={sdk}
          host={hostContext}
          moduleLoader={moduleLoader}
          assembly={assembly}
        />
      </SlotEntryBoundary>
    </main>
  );
}
