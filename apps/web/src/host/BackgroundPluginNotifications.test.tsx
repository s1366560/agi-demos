import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import { hostApiClient } from '@/services/hostApiClient';
import { SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';
import { HostAppShell } from './HostAppShell';
import { clientPluginRegistry } from './PluginUiSdk';
import { leaseCoordinator } from './leaseCoordinator';

describe('Background plugin notifications', () => {
  const origFetch = globalThis.fetch;

  afterEach(() => {
    cleanup();
    leaseCoordinator.reset();
    globalThis.fetch = origFetch;
    vi.restoreAllMocks();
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
        session_plugins: ['agistack.plan-todo'],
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
});
