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
