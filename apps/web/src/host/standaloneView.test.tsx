import React from 'react';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, it, expect, vi } from 'vitest';
import { HostAppShell } from './HostAppShell';
import { clientPluginRegistry } from './PluginUiSdk';
import { hostApiClient } from '@/services/hostApiClient';
import { SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';

const baseAssembly: UiAssemblyDto = {
  active_plugins: ['demo.alpha'],
  views: [{
    plugin_id: 'demo.alpha', plugin_name: 'Alpha', full_view_id: 'demo.alpha:main',
    view: { id: 'main', title: 'Alpha', description: '', icon: 'box', nav_group: 'workspace',
      order: 10, chrome: 'standard', renderer: 'client_module', entry: null, declarative_spec: null },
    asset_url: null, module_url: null,
  }],
  commands: [], slots: [], settings_sections: [],
};

const disposers: (() => void)[] = [];
afterEach(() => {
  for (const dispose of disposers.splice(0)) dispose();
  vi.restoreAllMocks();
});

it('opens standalone header actions over a live canvas, closes on unload and preserves drafts', async () => {
  vi.spyOn(hostApiClient, 'getHealth').mockRejectedValue(new Error('offline'));
  vi.spyOn(hostApiClient, 'getPrincipal').mockResolvedValue({
    tenant_id: 'example', user_id: 'user', auth_method: 'ipc', email: '', role: 'member', permissions: [],
  });
  let nativeCommand: (cmd: string) => void = () => {};
  const onCommand = vi.fn();
  vi.stubGlobal('agistackDesktop', {
    onMenuCommand: (cb: typeof nativeCommand) => { nativeCommand = cb; return () => { nativeCommand = () => {}; }; },
  });
  disposers.push(() => vi.unstubAllGlobals());
  disposers.push(clientPluginRegistry.registerProvider({
    pluginId: 'demo.alpha', order: 1,
    provider: ({ hostRuntime, children }) => {
      React.useEffect(() => hostRuntime.onMenuCommand?.(onCommand), [hostRuntime]);
      return <>{children}</>;
    },
  }));
  const workspace = {
    ...baseAssembly.views[0],
    plugin_id: 'demo.overlay',
    full_view_id: 'demo.overlay:workspace',
    view: { ...baseAssembly.views[0].view, id: 'workspace', title: 'Overlay', nav_group: 'standalone' },
  };
  vi.spyOn(hostApiClient, 'getUiAssembly').mockResolvedValueOnce({
    ...baseAssembly,
    active_plugins: [...baseAssembly.active_plugins, workspace.plugin_id],
    views: [workspace, ...baseAssembly.views],
    slots: [{
      plugin_id: workspace.plugin_id, id: 'open', title: 'Open overlay', slot: 'header.actions',
      badge: null, renderer: 'client_module', description: '', order: 1,
      action_view: workspace.full_view_id, action_event: null,
      scope: 'root', entry: null, export_name: null, match_key: null, module_url: null, asset_url: null,
    }],
  }).mockResolvedValue(baseAssembly);
  disposers.push(clientPluginRegistry.registerView('demo.alpha:main', () => <input aria-label="Draft" />));
  disposers.push(clientPluginRegistry.registerView(workspace.full_view_id, ({ host }) => (
    <>
      <button onClick={host.onCloseView}>Return</button>
      <button onClick={host.onAssemblyChanged}>Unload</button>
    </>
  )));
  render(<SlotRegistryProvider registry={new SlotRegistry()}><HostAppShell /></SlotRegistryProvider>);
  const input = await screen.findByLabelText('Draft');
  fireEvent.change(input, { target: { value: 'unfinished' } });
  const action = await screen.findByText('Open overlay');
  nativeCommand('new-session');
  expect(onCommand).toHaveBeenCalledTimes(1);
  fireEvent.click(action);
  nativeCommand('new-session');
  fireEvent.keyDown(window, { key: 'k', metaKey: true });
  expect(onCommand).toHaveBeenCalledTimes(1);
  expect(screen.getByRole('dialog')).toBeInTheDocument();
  expect(screen.getByTestId('host-app-shell')).toHaveAttribute('inert');
  const onCanvasDrop = vi.fn();
  window.addEventListener('drop', onCanvasDrop);
  fireEvent.drop(screen.getByRole('dialog'), { dataTransfer: { files: [new File(['a'], 'a.txt')] } });
  window.removeEventListener('drop', onCanvasDrop);
  expect(onCanvasDrop).not.toHaveBeenCalled();
  fireEvent.click(screen.getByText('Return'));
  expect(screen.queryByRole('dialog')).toBeNull();
  nativeCommand('new-session');
  expect(onCommand).toHaveBeenCalledTimes(2);
  expect(input).toHaveValue('unfinished');
  fireEvent.click(screen.getByTestId('nav-host:settings'));
  expect(screen.getByTestId('host-app-shell')).toHaveAttribute('inert');
  nativeCommand('new-session');
  expect(onCommand).toHaveBeenCalledTimes(2);
  fireEvent.click(screen.getByTestId('settings-close-btn'));
  expect(screen.getByTestId('host-app-shell')).not.toHaveAttribute('inert');
  expect(screen.getByDisplayValue('unfinished')).toBe(input);
  fireEvent.click(action);
  fireEvent.click(screen.getByText('Unload'));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(action).not.toBeInTheDocument();
  expect(screen.queryByText('Open overlay')).toBeNull();
  expect(screen.getByDisplayValue('unfinished')).toBe(input);
});

it('keeps an open leased standalone overlay mounted across live publication updates', async () => {
  const { StandaloneSurfaces } = await import('./StandaloneView');
  const { PackageBindings } = await import('@/plugins/packages/composition');
  const { createPluginUiSdk } = await import('./PluginUiSdk');
  const { NotificationCenter } = await import('./notifications/NotificationCenter');
  const { NotificationStore } = await import('./notifications/store');
  const pluginId = 'demo.overlay';
  const fullViewId = `${pluginId}:workspace`;
  const overlay = {
    ...baseAssembly.views[0],
    plugin_id: pluginId,
    full_view_id: fullViewId,
    view: { ...baseAssembly.views[0].view, id: 'workspace', title: 'Overlay', nav_group: 'standalone' },
  };
  const lease = {
    scope: 'page',
    plugin_id: pluginId,
    lease_id: '00000000-0000-4000-8000-000000000099',
    entry: `/api/v1/plugins/${pluginId}/leases/00000000-0000-4000-8000-000000000099/modules/${'a'.repeat(64)}/ui/main.mjs`,
    generation: 'gen-1',
    expires_at_ms: Date.now() + 60_000,
    graph: { plugins: [{ plugin_id: pluginId, rev: 'a'.repeat(64), sandbox: true, config: {}, external_imports: [], entries: [] }] },
    assembly: { ...baseAssembly, active_plugins: [pluginId], views: [overlay] },
  };
  disposers.push(clientPluginRegistry.registerView(fullViewId, () => <input aria-label="Overlay draft" />));
  const store = new NotificationStore();
  const makeSdk = (id: string) => createPluginUiSdk(id, { getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn() });
  const hostContext = {
    principal: null, sidebarOpen: true, rightbarOpen: false,
    onToggleSidebar: vi.fn(), onToggleRightbar: vi.fn(), onOpenFile: vi.fn(),
    onOpenChanges: vi.fn(), onOpenSettings: vi.fn(), onOpenCommandPalette: vi.fn(),
    onNavigateView: vi.fn(), onNotify: vi.fn(), onAssemblyChanged: vi.fn().mockResolvedValue(undefined),
  };
  const tree = (gen: string) => {
    const assembly: UiAssemblyDto = {
      ...baseAssembly, active_plugins: [pluginId], views: [overlay],
      plugin_generations: { [pluginId]: gen },
    };
    return (
      <NotificationCenter store={store} assembly={assembly} status={[]} owner="u" session={null}
        refresh={vi.fn().mockResolvedValue(undefined)} origin={null} onOpen={vi.fn()}>
        <PackageBindings value={{ viewPages: new Map([[fullViewId, lease]]) }}>
          <StandaloneSurfaces overlay={overlay} assembly={assembly} principal={null} hostContext={hostContext}
            makeSdk={makeSdk} onNavigateView={vi.fn()} onNotify={vi.fn()} onRefreshAssembly={vi.fn().mockResolvedValue(undefined)} />
        </PackageBindings>
      </NotificationCenter>
    );
  };
  const ui = render(tree('gen-1'));
  const dialog = screen.getByRole('dialog');
  const draft = screen.getByLabelText('Overlay draft');
  fireEvent.change(draft, { target: { value: 'keep-me' } });
  ui.rerender(tree('gen-2'));
  expect(screen.getByRole('dialog')).toBe(dialog);
  expect(screen.getByLabelText('Overlay draft')).toHaveValue('keep-me');
});
