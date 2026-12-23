import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import { hostApiClient } from '@/services/hostApiClient';
import { SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';
import { HostAppShell } from './HostAppShell';

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

describe('plugin availability in the desktop shell', () => {
  it('shows one bell and keeps background failures out of the workspace', async () => {
    const principal: PrincipalDto = {
      user_id: 'usr-admin',
      email: 'admin@agistack.local',
      tenant_id: 'default',
      role: 'owner',
      permissions: ['*'],
      auth_method: 'local',
    };
    const assembly: UiAssemblyDto = {
      active_plugins: ['agistack.agent-runtime', 'agistack.dev-workspace', 'agistack.llm-router'],
      views: [],
      slots: [],
      commands: [],
      settings_sections: [],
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

    const bell = await screen.findByRole('button', { name: /Notifications, items/ });
    expect(document.querySelector('.host-banner-strip, [data-testid="workspace-attention-pill"]')).toBeNull();
    expect(screen.queryByText(/plugins unavailable/)).toBeNull();
    fireEvent.click(bell);
    const dialog = await screen.findByRole('dialog', { name: 'Notifications' });
    fireEvent.click(within(dialog).getByText('3 plugins unavailable'));
    expect(dialog).not.toHaveTextContent(/agistack\./);
    expect(within(dialog).getByRole('button', { name: 'Retry all' })).toBeVisible();
  });
});
