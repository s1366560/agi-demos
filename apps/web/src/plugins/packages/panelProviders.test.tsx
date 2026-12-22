import { createContext, useContext, type ReactNode } from 'react';
import { act, cleanup, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { createPluginUiSdk } from '@/host/PluginUiSdk';
import { workspaceGuest } from '@/host/frame/workspaceGuest';
import type { GuestEnvironment } from '@/host/frame/channel';

afterEach(cleanup);

it('binds the panel to its own module inside the guest and waits for the initial workspace read', async () => {
  const sdk = createPluginUiSdk('agistack.dev-workspace', { navigate: vi.fn(), notify: vi.fn(), getPrincipal: () => null });
  const Provider = vi.fn(({ children }: { children: ReactNode }) => children);
  const context = createContext<unknown>(null);
  const files = {};
  const createFileClient = vi.fn(() => files);
  let ready!: () => void;
  const pending = new Promise<void>(resolve => { ready = resolve; });
  const workspace = { ensure: () => pending, store:{subscribe:()=>vi.fn()} };
  const bindings = {
    MountedWorkspaceProvider: Provider, WorkspacePortsProvider: context.Provider, createFileClient,
    workspaceScope: { subscribe: vi.fn(), getSnapshot: vi.fn() },
    useWorkspaceRuntime: () => workspace, useAgentWorkspace: ()=>({}), useWorkspaceRescan: vi.fn(), WorkspaceTreeSidebar: vi.fn(),
  };
  function Body() {
    const ports = useContext(context) as { files: unknown } | null;
    expect(ports?.files).toBe(files);
    return <span>leased panel</span>;
  }
  const extension = (version:number) => workspaceGuest({
    sdk, boot:{name:'FilesTabSlot'}, getState:()=>({role:'panel'}),
    module:{FilesTabSlot:Body,agistackUi:{ports:{version,bindings}}},
  } as unknown as GuestEnvironment);
  const Panel = extension(1).Component!;
  render(<Panel/>);
  expect(screen.queryByText('leased panel')).toBeNull();
  await act(async () => ready());
  expect(screen.getByText('leased panel')).toBeVisible();
  expect(Provider.mock.calls[0][0]).toMatchObject({sdk,panel:true});
  expect(createFileClient).toHaveBeenCalledWith(sdk);
  expect(Provider.mock.calls[0][0]).not.toHaveProperty('desktop');
  expect(()=>extension(2)).toThrow('Unsupported workspace');
});
