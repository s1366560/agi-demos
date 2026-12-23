import { cleanup, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { HostCanvasRenderer } from '@/host/HostCanvasRenderer';
import { createPluginUiSdk } from '@/host/PluginUiSdk';
import { localeRuntime } from '@/i18n/localeRuntime';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';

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
});
