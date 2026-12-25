import { cleanup, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { HostCanvasRenderer } from '@/host/HostCanvasRenderer';
import { createPluginUiSdk } from '@/host/PluginUiSdk';
import { localeRuntime } from '@/i18n/localeRuntime';
import { PackageBindings } from '@/plugins/packages/composition';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiAssemblyViewDto } from '@/generated/UiAssemblyViewDto';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';

const renderedModules = vi.hoisted(() => vi.fn());
vi.mock('@/host/ExternalClientModuleHost', () => ({
  ExternalClientModuleHost: (props: Record<string, unknown>) => {
    renderedModules(props);
    return <div data-testid="synthetic-external-module" data-view={String(props.fullViewId)} />;
  },
}));

function emptyAssembly(canInspectPlugins: boolean): UiAssemblyDto {
  return {
    active_plugins: [],
    views: [],
    commands: [],
    slots: [],
    settings_sections: [],
    host_access: {
      can_inspect_plugins: canInspectPlugins,
      can_manage_plugins: canInspectPlugins,
      can_manage_grants: canInspectPlugins,
      can_admin_tenants: true,
      can_create_tenants: canInspectPlugins,
      can_manage_users: true,
      can_inspect_events: true,
      can_publish_events: canInspectPlugins,
      can_inspect_routes: true,
      can_manage_network_policy: canInspectPlugins,
    },
  };
}

describe('HostCanvasRenderer empty state messaging', () => {
  beforeEach(() => {
    localeRuntime.setLocale('en');
    renderedModules.mockClear();
  });

  afterEach(() => {
    cleanup();
  });

  it('tells non-superadmin users to contact a platform administrator instead of directing them to an inaccessible Plugin Hub', () => {
    const makeSdk = (id: string) =>
      createPluginUiSdk(id, {
        getPrincipal: () => null,
        navigate: vi.fn(),
        notify: vi.fn(),
      });
    const hostContext = {
      principal: null,
      sidebarOpen: true,
      rightbarOpen: false,
      onToggleSidebar: vi.fn(),
      onToggleRightbar: vi.fn(),
      onOpenFile: vi.fn(),
      onOpenChanges: vi.fn(),
      onOpenSettings: vi.fn(),
      onOpenCommandPalette: vi.fn(),
      onNavigateView: vi.fn(),
      onNotify: vi.fn(),
      onAssemblyChanged: vi.fn().mockResolvedValue(undefined),
    };

    render(
      <HostCanvasRenderer
        activeViewId="host:plugins"
        activePluginView={undefined}
        assembly={emptyAssembly(false)}
        principal={null}
        hostContext={hostContext}
        makeSdk={makeSdk}
        onNavigateView={vi.fn()}
        onNotify={vi.fn()}
        onRefreshAssembly={vi.fn().mockResolvedValue(undefined)}
      />,
    );

    expect(screen.queryByText(/Plugin Hub/i)).toBeNull();
    expect(screen.getByText(/platform administrator/i)).toBeInTheDocument();
  });

  it('binds an on-demand view to its per-view lease and view-scoped SDK instead of another plugin lease', () => {
    const pluginId = 'vendor.reports';
    const activeViewId = `${pluginId}:detail`;
    const activeView: UiAssemblyViewDto = {
      plugin_id: pluginId,
      plugin_name: 'Vendor Reports',
      full_view_id: activeViewId,
      asset_url: null,
      module_url: `/api/v1/plugins/${pluginId}/assets/ui/detail.mjs?rev=${'a'.repeat(64)}`,
      view: {
        id: 'detail',
        title: 'Detail',
        description: '',
        icon: 'box',
        nav_group: 'insights',
        order: 1,
        chrome: 'standard',
        renderer: 'client_module',
        entry: 'ui/detail.mjs',
        declarative_spec: null,
      },
    };
    const rev = 'a'.repeat(64);
    const fallbackEntry = `/api/v1/plugins/${pluginId}/leases/00000000-0000-4000-8000-000000000001/modules/${rev}/ui/main.mjs`;
    const detailEntry = `/api/v1/plugins/${pluginId}/leases/00000000-0000-4000-8000-000000000002/modules/${rev}/ui/detail.mjs`;
    const fallbackLease: UiLeaseDto = {
      scope: 'page',
      plugin_id: pluginId,
      lease_id: '00000000-0000-4000-8000-000000000001',
      entry: fallbackEntry,
      generation: 'g1',
      expires_at_ms: Date.now() + 60_000,
      graph: { plugins: [{ plugin_id: pluginId, rev, sandbox: true, config: {}, external_imports: [], entries: [fallbackEntry] }] },
      assembly: emptyAssembly(false),
    };
    const detailLease: UiLeaseDto = {
      ...fallbackLease,
      lease_id: '00000000-0000-4000-8000-000000000002',
      entry: detailEntry,
      graph: { plugins: [{ plugin_id: pluginId, rev, sandbox: true, config: {}, external_imports: [], entries: [detailEntry] }] },
    };
    const makeSdk = vi.fn((id: string, fullViewId?: string) => {
      const lease = fullViewId === activeViewId ? detailLease : fallbackLease;
      return createPluginUiSdk(id, {
        lease,
        generation: lease.generation,
        pageLease: true,
        getPrincipal: () => null,
        navigate: vi.fn(),
        notify: vi.fn(),
      });
    });
    const hostContext = {
      principal: null,
      sidebarOpen: true,
      rightbarOpen: false,
      onToggleSidebar: vi.fn(),
      onToggleRightbar: vi.fn(),
      onOpenFile: vi.fn(),
      onOpenChanges: vi.fn(),
      onOpenSettings: vi.fn(),
      onOpenCommandPalette: vi.fn(),
      onNavigateView: vi.fn(),
      onNotify: vi.fn(),
      onAssemblyChanged: vi.fn().mockResolvedValue(undefined),
    };
    const assembly = {
      ...emptyAssembly(false),
      active_plugins: [pluginId],
      parallel_plugins: [pluginId],
      on_demand_views: [activeViewId],
      views: [activeView],
    };

    render(
      <PackageBindings
        value={{
          pages: new Map([[pluginId, fallbackLease]]),
          viewPages: new Map([[activeViewId, detailLease]]),
        }}
      >
        <HostCanvasRenderer
          activeViewId={activeViewId}
          activePluginView={activeView}
          assembly={assembly}
          principal={null}
          hostContext={hostContext}
          makeSdk={makeSdk}
          onNavigateView={vi.fn()}
          onNotify={vi.fn()}
          onRefreshAssembly={vi.fn().mockResolvedValue(undefined)}
        />
      </PackageBindings>,
    );

    expect(screen.getByTestId('synthetic-external-module')).toHaveAttribute('data-view', activeViewId);
    expect(makeSdk).toHaveBeenCalledWith(pluginId, activeViewId);
    const call = renderedModules.mock.calls.at(-1)?.[0] as {
      lease?: UiLeaseDto;
      moduleUrl?: string;
      sdk?: { execution?: { id?: string } };
    };
    expect(call.lease?.lease_id).toBe(detailLease.lease_id);
    expect(call.moduleUrl).toBe(detailLease.entry);
    expect(call.sdk?.execution?.id).toBe(detailLease.lease_id);
  });
});
