import { cleanup, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { usePluginSdk, type HostViewContext } from '@agistack/plugin-ui-sdk';
import { clientPluginRegistry, createPluginUiSdk, disposePluginUiSdk } from '../PluginUiSdk';
import { useRightbarStore } from './dockStore';
import { RightSidebarHost } from './RightSidebarHost';

afterEach(() => {
  cleanup();
  useRightbarStore.getState().reset();
  localStorage.removeItem('agistack.rightbar.v1.example');
});

it('keeps the persisted tab dormant while disabled and injects its current SDK on reactivation', () => {
  const id = 'demo.dock';
  const sdk = createPluginUiSdk(id, { getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn() });
  const makeSdk = vi.fn(() => sdk);
  const host: HostViewContext = {
    principal: null, sidebarOpen: false, rightbarOpen: true, onToggleRightbar: vi.fn(),
    onToggleSidebar: vi.fn(), onOpenFile: vi.fn(), onOpenChanges: vi.fn(), onOpenSettings: vi.fn(),
    onOpenCommandPalette: vi.fn(), onNavigateView: vi.fn(), onNotify: vi.fn(), onAssemblyChanged: vi.fn(),
  };
  const unregister = clientPluginRegistry.registerRightbarTab({
    pluginId: id, kind: 'example', titleKey: 'rightbar.tab.files', icon: 'files', order: 1,
    component: () => <div>Active tab {usePluginSdk().pluginId}</div>,
  });
  const dock = (activePlugins: string[]) => <RightSidebarHost
    sessionId="example" activePlugins={activePlugins} host={host} makeSdk={makeSdk} />;
  try {
    useRightbarStore.getState().openTab('example', { kind: 'example', title: 'Example' });
    const ui = render(dock([]));
    expect(makeSdk).not.toHaveBeenCalled();
    ui.rerender(dock([id]));
    expect(screen.getByText('Active tab demo.dock')).toBeVisible();
    ui.rerender(dock([]));
    expect(screen.queryByText('Active tab demo.dock')).toBeNull();
    ui.rerender(dock([id]));
    expect(screen.getByText('Active tab demo.dock')).toBeVisible();
    expect(host.onNotify).not.toHaveBeenCalled();
  } finally {
    unregister();
    disposePluginUiSdk(sdk);
  }
});
