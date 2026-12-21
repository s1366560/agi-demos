import { createContext, useContext, type ReactNode } from 'react';
import { act, cleanup, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { createPluginUiSdk } from '@/host/PluginUiSdk';
import { PackageBindings } from './composition';
import { PanelProviders } from './PanelProviders';

afterEach(cleanup);

it.each(['agistack.dev-workspace', 'agistack.deliverables'])('mounts %s ports from the tab module with the tab SDK', async id => {
  const sdk = createPluginUiSdk(id, { navigate: vi.fn(), notify: vi.fn(), getPrincipal: () => null });
  const Provider = vi.fn(({ children }: { children: ReactNode }) => children);
  const context = createContext<unknown>(null);
  const files = {};
  const createFileClient = vi.fn(() => files);
  let ready!: () => void;
  const pending = new Promise<void>(resolve => { ready = resolve; });
  const workspace = { ensure: () => pending };
  const bindings = {
    MountedWorkspaceProvider: Provider, WorkspacePortsProvider: context.Provider, createFileClient,
    workspaceScope: { subscribe: vi.fn(), getSnapshot: vi.fn() },
    useWorkspaceRuntime: () => workspace, useAgentWorkspace: vi.fn(), useWorkspaceRescan: vi.fn(), WorkspaceTreeSidebar: vi.fn(),
    DeliverablesProvider: Provider, useDeliverablesHydration: vi.fn(),
  };
  const runtime = {
    setConnectionStatus: vi.fn(), setRuntimeError: vi.fn(), setActiveScopeKey: vi.fn(), notify: vi.fn(), navigate: vi.fn(),
  };
  function Body() {
    const ports = useContext(context) as { files: unknown } | null;
    if (id === 'agistack.dev-workspace') expect(ports?.files).toBe(files);
    return <span>leased panel</span>;
  }
  const tree = (version: number) => <PackageBindings value={{ runtimes: new Map([[id,runtime]]) }}>
    <PanelProviders sdk={sdk} loaded={{version:'0.3.0',exports:{ agistackUi: { ports:{ version, bindings } } }}}>
      <Body />
    </PanelProviders>
  </PackageBindings>;
  const view = render(tree(1));
  if (id === 'agistack.dev-workspace') expect(screen.queryByText('leased panel')).toBeNull();
  await act(async () => ready());
  expect(screen.getByText('leased panel')).toBeVisible();
  expect(Provider.mock.calls[0][0]).toMatchObject({sdk});
  if (id === 'agistack.dev-workspace') {
    expect(createFileClient).toHaveBeenCalledWith(sdk);
    expect(Provider.mock.calls[0][0]).not.toHaveProperty('desktop');
    expect(Provider.mock.calls[0][0]).toHaveProperty('panel', true);
  }
  view.rerender(tree(2));
  expect(screen.queryByText('leased panel')).toBeNull();
});
