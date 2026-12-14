import { act, fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';

import { clientPluginRegistry, createPluginUiSdk } from '@/host/PluginUiSdk';
import { clearPluginUiSlots, syncPluginUiSlots } from '@/host/syncPluginUiSlots';
import { SlotHost, SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';

import type { UiAssemblySlotDto } from '@/generated/UiAssemblySlotDto';

function header(pluginId: string, target = pluginId) {
  const slot: UiAssemblySlotDto = {
    plugin_id: pluginId, id: 'open', slot: 'header.actions', title: pluginId, order: 1,
    description: '', badge: null, renderer: 'client_module',
    action_view: target + ':workspace', action_event: null,
  };
  return { ...slot, action_tab: slot.action_view };
}

describe('Header action isolation', () => {
  it('binds only the owner SDK, rejects foreign targets, and removes unloaded actions', () => {
    const registry = new SlotRegistry();
    const navigate = vi.fn();
    const sdkFor = vi.fn((pluginId: string) =>
      createPluginUiSdk(pluginId, { navigate, notify: vi.fn(), getPrincipal: () => null }),
    );
    const dispose = clientPluginRegistry.registerHeaderAction('demo.bot:workspace', ({ sdk, open }) =>
      <button onClick={open}>{sdk.pluginId} action</button>,
    );
    try {
      syncPluginUiSlots(registry, [
        header('demo.bot'), header('demo.other'), header('demo.foreign', 'demo.bot'),
      ], navigate, sdkFor);
      render(
        <SlotRegistryProvider registry={registry}>
          <SlotHost name="header.actions" props={{}} />
        </SlotRegistryProvider>,
      );
      expect(screen.getAllByRole('button')).toHaveLength(2);
      expect(sdkFor).toHaveBeenCalledWith('demo.bot');
      expect(sdkFor).not.toHaveBeenCalledWith('demo.foreign');
      fireEvent.click(screen.getByRole('button', { name: 'demo.bot action' }));
      expect(navigate).toHaveBeenCalledWith('demo.bot:workspace');
      act(() => syncPluginUiSlots(registry, [header('demo.other')], navigate, sdkFor));
      expect(screen.queryByText('demo.bot action')).toBeNull();
      expect(screen.getByRole('button', { name: 'demo.other' })).toBeVisible();
    } finally {
      dispose();
      act(() => clearPluginUiSlots(registry));
    }
  });

  it('keeps same-name contributions in different windows independent', () => {
    const a = new SlotRegistry();
    const b = new SlotRegistry();
    syncPluginUiSlots(a, [header('demo.bot')]);
    syncPluginUiSlots(b, [header('demo.bot')]);
    clearPluginUiSlots(b);
    expect(a.getBucket('header.actions')?.entries).toHaveLength(1);
    expect(b.getBucket('header.actions')?.entries).toHaveLength(0);
    clearPluginUiSlots(a);
  });
});
