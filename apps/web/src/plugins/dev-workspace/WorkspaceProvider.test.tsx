import { act, render, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { createPluginUiSdk } from '@/host/PluginUiSdk';
import { WorkspaceProvider } from '@/plugins/dev-workspace/WorkspaceProvider';
import { resolveWorkspaceClient } from '@/plugins/dev-workspace/workspaceClient';
import { useWorkspaceStore } from '@/plugins/dev-workspace/workspaceStore';
import { PLUGIN_IDS } from '@/services/httpBase';

function createHost() {
  return {
    getPrincipal: () => null, notify: vi.fn(), navigate: vi.fn(),
    setConnectionStatus: vi.fn(), setRuntimeError: vi.fn(), setActiveScopeKey: vi.fn(),
    isViewActive: vi.fn(() => true),
  };
}

function snapshot(revision: number, current_root = '/project') {
  return { revision, current_root, recent_workspaces: [], workspaces: [], folders: [] };
}

describe('Dev Workspace provider', () => {
  const desktop = window.agistackDesktop;
  afterEach(() => {
    window.agistackDesktop = desktop;
    vi.restoreAllMocks();
    useWorkspaceStore.getState().retire();
  });

  it('owns native commands without Agent and checks the active view and revision', async () => {
    const host = createHost();
    const sdk = createPluginUiSdk(PLUGIN_IDS.DEV_WORKSPACE, host);
    const off = vi.fn();
    const picked = vi.fn((_cb: (path: string) => void) => off);
    const added = vi.fn((_cb: (paths: string[]) => void) => off);
    window.agistackDesktop = {
      getInfo: vi.fn(), openExternal: vi.fn(), onWorkspacePicked: picked, onFoldersAdded: added,
    };
    vi.spyOn(sdk.events, 'subscribe').mockReturnValue(off);
    const fetchRoute = vi.spyOn(sdk.routes, 'fetch')
      .mockResolvedValueOnce(snapshot(2))
      .mockResolvedValueOnce(snapshot(3))
      .mockResolvedValueOnce(snapshot(4));
    const state = useWorkspaceStore.getState;
    const { unmount } = render(<WorkspaceProvider sdk={sdk} hostRuntime={host}>{null}</WorkspaceProvider>);
    await waitFor(() => expect(state().workspaceInfo?.revision).toEqual(2));
    host.isViewActive.mockReturnValue(false);
    picked.mock.calls[0]![0]('/other');
    added.mock.calls[0]![0](['/a', '/b']);
    expect(fetchRoute).toHaveBeenCalledTimes(1);
    host.isViewActive.mockReturnValue(true);
    act(() => added.mock.calls[0]![0](['/a', '/b']));
    await waitFor(() => expect(state().workspaceInfo?.revision).toEqual(4));
    const writes = fetchRoute.mock.calls.slice(1);
    expect(writes.map(([url]) => url)).toEqual(['/workspace/folders', '/workspace/folders']);
    expect(writes.map(([, init]) => JSON.parse(String(init?.body)))).toEqual([
      { path: '/a', workspace_root: '/project', make_primary: false, revision: 2 },
      { path: '/b', workspace_root: '/project', make_primary: false, revision: 3 },
    ]);
    state().setWorkspaceInfo(snapshot(3, '/old'));
    expect(state().workspaceInfo?.current_root).toBe('/project');
    unmount();
    expect(state().workspaceInfo).toBeNull();
    expect(off).toHaveBeenCalledTimes(3);
  });

  it('rejects the wrong SDK and late mutation results after retirement', async () => {
    const host = createHost();
    const agent = createPluginUiSdk(PLUGIN_IDS.AGENT_RUNTIME, host);
    expect(() => resolveWorkspaceClient(agent)).toThrow('Dev Workspace SDK required');
    const sdk = createPluginUiSdk(PLUGIN_IDS.DEV_WORKSPACE, host);
    vi.spyOn(sdk.routes, 'fetch').mockResolvedValue(snapshot(5, '/stale'));
    const client = resolveWorkspaceClient(sdk);
    const pending = client.switchWorkspace({ path: '/stale' });
    const delayed = client.getWorkspaceInfo();
    useWorkspaceStore.getState().retire();
    await expect(pending).rejects.toThrow('Workspace provider changed');
    await expect(delayed).rejects.toThrow('Workspace provider changed');
    expect(useWorkspaceStore.getState().workspaceInfo).toBeNull();
  });
});
