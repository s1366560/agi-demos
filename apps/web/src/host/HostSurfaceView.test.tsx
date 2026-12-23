import { act, cleanup, render, renderHook, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { App } from '@/App';
import { HostAppShell } from '@/host/HostAppShell';
import { HostSurfaceView } from '@/host/HostSurfaceView';
import { clientPluginRegistry, type PluginUiSdk } from '@/host/PluginUiSdk';
import { isSurfaceView } from '@/host/StandaloneView';
import { usePaletteActions } from '@/host/usePaletteActions';
import { hostApiClient, subscribeHostEvents } from '@/services/hostApiClient';
import { SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';
import type { EventStreamFrameDto } from '@/generated/EventStreamFrameDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiAssemblyViewDto } from '@/generated/UiAssemblyViewDto';

vi.mock('@/services/hostApiClient', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/services/hostApiClient')>();
  return {
    ...actual,
    subscribeHostEvents: vi.fn(() => () => {}),
  };
});

const VALID_REV = 'b'.repeat(64);
const MODULE_URL = `/api/v1/plugins/demo.surface/assets/ui/bar.mjs?rev=${VALID_REV}`;

const workspaceView: UiAssemblyViewDto = {
  plugin_id: 'demo.alpha',
  plugin_name: 'Alpha',
  full_view_id: 'demo.alpha:main',
  view: {
    id: 'main',
    title: 'Alpha Main',
    description: '',
    icon: 'box',
    nav_group: 'workspace',
    order: 10,
    chrome: 'standard',
    renderer: 'client_module',
    entry: null,
    declarative_spec: null,
  },
  asset_url: null,
  module_url: null,
};

const surfaceView: UiAssemblyViewDto = {
  plugin_id: 'demo.surface',
  plugin_name: 'Demo Surface',
  full_view_id: 'demo.surface:bar',
  view: {
    id: 'bar',
    title: 'Floating Bar',
    description: 'Chromeless bar surface',
    icon: 'sparkles',
    nav_group: 'surface',
    order: 1,
    chrome: 'fullscreen',
    renderer: 'client_module',
    entry: 'ui/bar.mjs',
    declarative_spec: null,
  },
  asset_url: null,
  module_url: MODULE_URL,
};

function makeAssembly(includeSurface: boolean): UiAssemblyDto {
  return {
    active_plugins: includeSurface ? ['demo.alpha', 'demo.surface'] : ['demo.alpha'],
    views: includeSurface ? [surfaceView, workspaceView] : [workspaceView],
    commands: [],
    slots: [],
    settings_sections: [],
    host_access: {
      can_inspect_plugins: false,
      can_manage_plugins: false,
      can_manage_grants: false,
      can_admin_tenants: false,
      can_create_tenants: false,
      can_manage_users: false,
      can_inspect_events: true,
      can_publish_events: false,
      can_inspect_routes: false,
      can_manage_network_policy: false,
    },
  };
}

function bootGraphResponse(pluginId: string, sandbox = true): Response {
  return Response.json({
    plugins: [
      {
        plugin_id: pluginId,
        rev: VALID_REV,
        config: {},
        sandbox,
        external_imports: [],
        entries: [`/api/v1/plugins/${pluginId}/modules/${VALID_REV}/ui/bar.mjs`],
      },
    ],
  });
}

describe('HostSurfaceView', () => {
  const origFetch = globalThis.fetch;
  const disposers: Array<() => void> = [];

  afterEach(() => {
    cleanup();
    for (const dispose of disposers.splice(0)) dispose();
    globalThis.fetch = origFetch;
    window.location.hash = '';
    vi.restoreAllMocks();
    vi.mocked(subscribeHostEvents).mockReset();
    vi.mocked(subscribeHostEvents).mockImplementation(() => () => {});
  });

  it('mounts_only_authorized_surface_view_and_blanks_on_plugin_disable_sse', async () => {
    let sseListener: ((frame: EventStreamFrameDto) => void) | null = null;
    vi.mocked(subscribeHostEvents).mockImplementation((_topics, listener) => {
      sseListener = listener;
      return () => {
        sseListener = null;
      };
    });

    vi.spyOn(hostApiClient, 'getHealth').mockResolvedValue({
      status: 'ok',
      profile: 'desktop',
      version: '0.2.0',
      active_capabilities: [],
      active_plugins: ['demo.alpha', 'demo.surface'],
    });
    vi.spyOn(hostApiClient, 'getPrincipal').mockResolvedValue({
      tenant_id: 'default',
      user_id: 'desktop-user',
      auth_method: 'ipc',
      email: '',
      role: 'admin',
      permissions: ['*'],
    });
    const getAssembly = vi
      .spyOn(hostApiClient, 'getUiAssembly')
      .mockResolvedValueOnce(makeAssembly(true))
      .mockResolvedValue(makeAssembly(false));

    globalThis.fetch = vi.fn().mockResolvedValue(bootGraphResponse('demo.surface')) as unknown as typeof fetch;

    const loader = vi.fn().mockResolvedValue({
      default: ({ sdk }: { sdk: { pluginId: string } }) => (
        <div data-testid="surface-bar-content">Surface Mounted: {sdk.pluginId}</div>
      ),
    });

    const hideBar = vi.fn().mockRejectedValue(new Error('bar closed'));
    vi.stubGlobal('agistackSurfaceBar', {
      resize: vi.fn().mockResolvedValue(true),
      hide: hideBar,
      focusMain: vi.fn().mockResolvedValue(true),
    });
    disposers.push(() => vi.unstubAllGlobals());

    render(<HostSurfaceView pluginId="demo.surface" viewId="bar" moduleLoader={loader} />);

    expect(await screen.findByTestId('surface-bar-content')).toHaveTextContent(
      'Surface Mounted: demo.surface',
    );
    expect(screen.queryByTestId('host-app-shell')).toBeNull();
    expect(sseListener).not.toBeNull();

    // Spoofed deactivation from a non-host plugin or another tenant MUST be ignored
    act(() => {
      sseListener?.({
        seq: 1,
        event_id: 'evt-spoof-1',
        trace_id: 'trace-spoof-1',
        timestamp_ms: 1700000000000,
        tenant_id: 'default',
        topic: 'host.plugin.deactivated',
        source_plugin: 'evil.plugin',
        payload: { plugin_id: 'demo.surface' },
      });
      sseListener?.({
        seq: 2,
        event_id: 'evt-spoof-2',
        trace_id: 'trace-spoof-2',
        timestamp_ms: 1700000000001,
        tenant_id: 'other-tenant',
        topic: 'host.plugin.deactivated',
        source_plugin: 'host',
        payload: { plugin_id: 'demo.surface' },
      });
    });
    expect(screen.getByTestId('surface-bar-content')).toBeInTheDocument();
    expect(getAssembly).toHaveBeenCalledTimes(1);
    expect(hideBar).not.toHaveBeenCalled();

    // Authentic host deactivation for matching tenant immediately unmounts, blanks, and catches rejected hide()
    act(() => {
      sseListener?.({
        seq: 3,
        event_id: 'evt-1',
        trace_id: 'trace-1',
        timestamp_ms: 1700000000002,
        tenant_id: 'default',
        topic: 'host.plugin.deactivated',
        source_plugin: 'host',
        payload: { plugin_id: 'demo.surface' },
      });
    });

    await waitFor(() => {
      expect(screen.queryByTestId('surface-bar-content')).toBeNull();
      expect(screen.getByTestId('host-surface-empty')).toBeInTheDocument();
    });
    expect(getAssembly).toHaveBeenCalledTimes(2);
    expect(hideBar).toHaveBeenCalledTimes(1);

    // App routes #/surface/<plugin_id>/<view_id> to HostSurfaceView without mounting HostAppShell
    cleanup();
    window.location.hash = '#/surface/demo.alpha/main';
    vi.mocked(hostApiClient.getUiAssembly).mockResolvedValue(makeAssembly(true));
    render(<App />);
    // demo.alpha:main is a workspace view (not nav_group: 'surface'), so it must NOT mount!
    expect(await screen.findByTestId('host-surface-empty')).toBeInTheDocument();
    expect(screen.queryByTestId('host-app-shell')).toBeNull();
  });

  it('isSurfaceView_excluded_from_HostAppShell_canvasViews', async () => {
    expect(isSurfaceView(surfaceView)).toBe(true);
    expect(isSurfaceView(workspaceView)).toBe(false);
    expect(
      isSurfaceView({
        ...surfaceView,
        view: { ...surfaceView.view, renderer: 'sandbox_iframe' },
      }),
    ).toBe(false);
    expect(
      isSurfaceView({
        ...surfaceView,
        view: { ...surfaceView.view, nav_group: 'standalone' },
      }),
    ).toBe(false);

    vi.spyOn(hostApiClient, 'getHealth').mockResolvedValue({
      status: 'ok',
      profile: 'desktop',
      version: '0.2.0',
      active_capabilities: [],
      active_plugins: ['demo.alpha', 'demo.surface'],
    });
    vi.spyOn(hostApiClient, 'getPrincipal').mockResolvedValue({
      tenant_id: 'default',
      user_id: 'desktop-user',
      auth_method: 'ipc',
      email: '',
      role: 'member',
      permissions: [],
    });
    vi.spyOn(hostApiClient, 'getUiAssembly').mockResolvedValue(makeAssembly(true));

    disposers.push(
      clientPluginRegistry.registerView('demo.alpha:main', () => (
        <div data-testid="alpha-canvas">Alpha Canvas Active</div>
      )),
    );

    render(
      <SlotRegistryProvider registry={new SlotRegistry()}>
        <HostAppShell />
      </SlotRegistryProvider>,
    );

    expect(await screen.findByTestId('alpha-canvas')).toBeVisible();
    // Surface view must NOT appear in HostAppShell sidebar nav or canvas
    expect(screen.queryByText('Floating Bar')).toBeNull();
    expect(screen.queryByTestId('nav-demo.surface:bar')).toBeNull();
  });

  it('usePaletteActions_excludes_surface_views', () => {
    const assembly = makeAssembly(true);
    const { result } = renderHook(() =>
      usePaletteActions({
        assembly,
        canvasViews: [workspaceView],
        sections: [],
        recentSessions: [],
        availableRightbar: false,
        makeSdk: () => ({}) as PluginUiSdk,
        onSelectSession: vi.fn(),
        onSelectView: vi.fn(),
        onOpenSettings: vi.fn(),
        onToggleRightbar: vi.fn(),
        onNotify: vi.fn(),
      }),
    );

    const viewIds = result.current.filter((a) => a.id.startsWith('view:')).map((a) => a.id);
    expect(viewIds).toEqual(['view:demo.alpha:main']);
    expect(viewIds).not.toContain('view:demo.surface:bar');
  });

  it('fails_closed_when_surface_boot_graph_entry_lacks_sandbox_isolation', async () => {
    vi.spyOn(hostApiClient, 'getHealth').mockResolvedValue({
      status: 'ok',
      profile: 'desktop',
      version: '0.2.0',
      active_capabilities: [],
      active_plugins: ['demo.alpha', 'demo.surface'],
    });
    vi.spyOn(hostApiClient, 'getPrincipal').mockResolvedValue({
      tenant_id: 'default',
      user_id: 'desktop-user',
      auth_method: 'ipc',
      email: '',
      role: 'admin',
      permissions: ['*'],
    });
    vi.spyOn(hostApiClient, 'getUiAssembly').mockResolvedValue(makeAssembly(true));
    globalThis.fetch = vi
      .fn()
      .mockResolvedValue(bootGraphResponse('demo.surface', false)) as unknown as typeof fetch;

    const loader = vi.fn().mockResolvedValue({
      default: () => <div data-testid="surface-bar-content">Should not mount</div>,
    });

    render(<HostSurfaceView pluginId="demo.surface" viewId="bar" moduleLoader={loader} />);

    expect(await screen.findByTestId('plugin-ui-paused')).toBeInTheDocument();
    expect(screen.queryByTestId('surface-bar-content')).toBeNull();
    expect(loader).not.toHaveBeenCalled();
  });
});
