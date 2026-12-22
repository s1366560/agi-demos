import '@testing-library/jest-dom/vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import { hostApiClient } from '@/services/hostApiClient';
import { SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';
import { HostAppShell } from './HostAppShell';
import { clientPluginRegistry } from './PluginUiSdk';
import { leaseCoordinator } from './leaseCoordinator';
import { PluginStatusBanners } from './PluginStatusBanners';

describe('PluginStatusBanners', () => {
  const origFetch = globalThis.fetch;

  afterEach(() => {
    cleanup();
    leaseCoordinator.reset();
    globalThis.fetch = origFetch;
    vi.restoreAllMocks();
  });

  it('renders a single calm role=status banner during leaseCoordinator wake recovery instead of stacked alerts', async () => {
    let resolveBatch!: (resp: Response) => void;
    globalThis.fetch = vi.fn(
      () =>
        new Promise<Response>((resolve) => {
          resolveBatch = resolve;
        }),
    ) as unknown as typeof fetch;

    const unreg = leaseCoordinator.register({
      leaseId: 'lease-wake',
      onRenewed: vi.fn(),
      onTransientError: vi.fn(),
    });

    const items = [
      { id: 'agistack.alpha', loaded: { error: new Error('Session UI unavailable'), retry: vi.fn() } },
      { id: 'agistack.beta', loaded: { error: new Error('Session UI unavailable'), retry: vi.fn() } },
    ];

    render(<PluginStatusBanners unavailable={items} refreshAssembly={vi.fn(async () => {})} />);
    expect(screen.getAllByRole('alert')).toHaveLength(1);

    act(() => {
      leaseCoordinator.triggerWakeRecovery();
    });

    expect(screen.queryByRole('alert')).toBeNull();
    expect(screen.getByRole('status')).toHaveTextContent('Reconnecting workspace...');

    await act(async () => {
      resolveBatch(Response.json({ results: [{ lease_id: 'lease-wake', status: 200 }] }));
      await Promise.resolve();
    });

    expect(screen.queryByRole('status')).toBeNull();
    expect(screen.getAllByRole('alert')).toHaveLength(1);
    unreg();
  });

  it('keeps the clear per-plugin alert banner when exactly one plugin is unavailable', () => {
    const retrySingle = vi.fn();
    const refreshAssembly = vi.fn(async () => {});
    render(
      <PluginStatusBanners
        unavailable={[
          {
            id: 'agistack.dev-workspace',
            loaded: { error: new Error('Module timeout'), retry: retrySingle },
          },
        ]}
        refreshAssembly={refreshAssembly}
      />,
    );

    const alerts = screen.getAllByRole('alert');
    expect(alerts).toHaveLength(1);
    expect(alerts[0]).toHaveTextContent('agistack.dev-workspace');
    expect(alerts[0]).toHaveTextContent('Module timeout');

    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(retrySingle).toHaveBeenCalledTimes(1);
    expect(refreshAssembly).not.toHaveBeenCalled();
  });

  it('collapses multiple unavailable plugins into one unified role=alert banner with a single Retry all button', () => {
    const retryA = vi.fn();
    const retryB = vi.fn();
    const refreshAssembly = vi.fn(async () => {});

    const unavailable = [
      { id: 'agistack.agent-runtime', loaded: { error: new Error('Session UI unavailable'), retry: retryA } },
      { id: 'agistack.dev-workspace', loaded: { error: new Error('Session UI unavailable'), retry: retryB } },
      { id: 'agistack.memory-graph', denied: true },
    ];

    render(<PluginStatusBanners unavailable={unavailable} refreshAssembly={refreshAssembly} />);

    const alerts = screen.getAllByRole('alert');
    expect(alerts).toHaveLength(1);
    expect(alerts[0]).toHaveTextContent('3 plugins unavailable');
    expect(alerts[0]).toHaveTextContent('agistack.agent-runtime');
    expect(alerts[0]).toHaveTextContent('agistack.dev-workspace');
    expect(alerts[0]).toHaveTextContent('agistack.memory-graph');

    fireEvent.click(screen.getByRole('button', { name: 'Retry all' }));
    expect(retryA).toHaveBeenCalledTimes(1);
    expect(retryB).toHaveBeenCalledTimes(1);
    expect(refreshAssembly).toHaveBeenCalledTimes(1);
  });

  function mountShell(assembly: UiAssemblyDto) {
    const principal: PrincipalDto = {
      user_id: 'usr-admin',
      email: 'admin@agistack.local',
      tenant_id: 'default',
      role: 'owner',
      permissions: ['*'],
      auth_method: 'local',
    };
    vi.spyOn(hostApiClient, 'getHealth').mockResolvedValue({
      status: 'ok',
      profile: 'desktop',
      version: '0.2.0',
      active_capabilities: [],
      active_plugins: assembly.active_plugins,
    });
    vi.spyOn(hostApiClient, 'getPrincipal').mockResolvedValue(principal);
    vi.spyOn(hostApiClient, 'getUiAssembly').mockResolvedValue(assembly);

    render(
      <SlotRegistryProvider registry={new SlotRegistry()}>
        <HostAppShell />
      </SlotRegistryProvider>,
    );
  }

  it('keeps background plugin failures in notifications when the active view is usable', async () => {
    const unregister = clientPluginRegistry.registerView('demo.alpha:main', () => <div>Editor</div>);
    try {
      mountShell({
        active_plugins: ['demo.alpha', 'agistack.plan-todo'],
        views: [{
          plugin_id: 'demo.alpha', plugin_name: 'Demo', full_view_id: 'demo.alpha:main',
          asset_url: null, module_url: null,
          view: { id: 'main', title: 'Demo', description: '', icon: 'box', nav_group: 'work',
            order: 1, chrome: 'standard', renderer: 'client_module', entry: null, declarative_spec: null },
        }],
        slots: [], commands: [], settings_sections: [],
      });
      expect(await screen.findByText('Editor')).toBeVisible();
      const bell = await screen.findByRole('button', { name: /Notifications, items/ });
      expect(document.querySelector('.main-workspace > .host-banner-strip')).toBeNull();
      fireEvent.click(bell);
      expect(screen.getByRole('dialog', { name: 'Notifications' })).toBeVisible();
      fireEvent.click(screen.getByText('1 plugin unavailable'));
      expect(screen.getByRole('button', { name: 'Retry Plan' })).toBeVisible();
    } finally {
      unregister();
    }
  });

  it('renders a single collapsed role=alert when unavailable plugins leave no canvas', async () => {
    mountShell({
      active_plugins: ['agistack.agent-runtime', 'agistack.dev-workspace', 'agistack.llm-router'],
      views: [], slots: [], commands: [], settings_sections: [],
    });

    await waitFor(() => {
      expect(screen.getByTestId('unavailable-plugins-banner')).toBeInTheDocument();
    });
    const alerts = screen.getAllByRole('alert');
    expect(alerts).toHaveLength(1);
    expect(alerts[0]).toHaveTextContent('3 plugins unavailable');
    expect(screen.getByRole('button', { name: 'Retry all' })).toBeInTheDocument();
  });
});
