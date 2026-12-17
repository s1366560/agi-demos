import { act, render, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { WorkspaceProvider, createWorkspaceClient, createWorkspaceStore } from './runtime';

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
  const useWorkspaceStore = createWorkspaceStore();
  afterEach(() => {
    vi.restoreAllMocks();
    useWorkspaceStore.getState().retire();
  });

  it('owns native commands without Agent and checks the active view and revision', async () => {
    const host = createHost();
    const { sdk } = createTestUiSdk('agistack.dev-workspace',{ui:{notify:vi.fn()}});
    const off = vi.fn();
    const picked = vi.fn((_cb: (path: string, selected?:string[]) => void) => off);
    const added = vi.fn((_cb: (paths: string[]) => void) => off);
    const desktop = { onWorkspacePicked: picked, onFoldersAdded: added };
    vi.spyOn(sdk.events, 'subscribe').mockReturnValue(off);
    const fetchRoute = vi.spyOn(sdk.routes, 'fetch')
      .mockResolvedValueOnce(snapshot(2))
      .mockResolvedValueOnce(snapshot(4));
    const state = useWorkspaceStore.getState;
    const { unmount } = render(
      <WorkspaceProvider sdk={sdk} hostRuntime={host} store={useWorkspaceStore} desktop={desktop}>
        {null}
      </WorkspaceProvider>,
    );
    await waitFor(() => expect(state().workspaceInfo?.revision).toEqual(2));
    host.isViewActive.mockReturnValue(false);
    picked.mock.calls[0]![0]('/other');
    added.mock.calls[0]![0](['/a', '/b']);
    expect(fetchRoute).toHaveBeenCalledTimes(1);
    host.isViewActive.mockReturnValue(true);
    act(() => added.mock.calls[0]![0](['/a', '/b']));
    await waitFor(() => expect(state().workspaceInfo?.revision).toEqual(4));
    const writes = fetchRoute.mock.calls.slice(1);
    expect(writes.map(([url]) => url)).toEqual(['/workspace/folders']);
    expect(writes.map(([, init]) => JSON.parse(String(init?.body)))).toEqual([
      { folders:['/project','/a','/b'], workspace_root:'/project', revision:2 },
    ]);
    state().setWorkspaceInfo(snapshot(3, '/old'));
    expect(state().workspaceInfo?.current_root).toBe('/project');
    fetchRoute.mockResolvedValueOnce(snapshot(5,'/docs'));
    act(()=>picked.mock.calls[0]![0]('/docs',['/docs','/src','/notes']));
    await waitFor(()=>expect(state().workspaceInfo?.current_root).toBe('/docs'));
    expect(fetchRoute).toHaveBeenLastCalledWith('/workspace/switch',{
      method:'POST',body:JSON.stringify({revision:4,path:'/docs',folders:['/docs','/src','/notes']}),
    });
    unmount();
    expect(state().workspaceInfo).toBeNull();
    expect(off).toHaveBeenCalledTimes(3);
  });

  it('rejects the wrong SDK and late mutation results after retirement', async () => {
    const { sdk: agent } = createTestUiSdk('other.plugin');
    expect(() => createWorkspaceClient(agent, useWorkspaceStore)).toThrow('Dev Workspace SDK required');
    const { sdk } = createTestUiSdk('agistack.dev-workspace');
    vi.spyOn(sdk.routes, 'fetch').mockResolvedValue(snapshot(5, '/stale'));
    const client = createWorkspaceClient(sdk, useWorkspaceStore);
    const pending = client.switchWorkspace({ path: '/stale' });
    const delayed = client.getWorkspaceInfo();
    useWorkspaceStore.getState().retire();
    await expect(pending).rejects.toThrow('Workspace provider changed');
    await expect(delayed).rejects.toThrow('Workspace provider changed');
    expect(useWorkspaceStore.getState().workspaceInfo).toBeNull();
  });

  it('keeps provider scopes separate and refreshes only the one receiving a switch event', async () => {
    const a = createWorkspaceStore();
    const b = createWorkspaceStore();
    let revision = 1;
    const first = createTestUiSdk('agistack.dev-workspace', {
      fetch: async () => snapshot(revision, '/a'),
    });
    const second = createTestUiSdk('agistack.dev-workspace', {
      fetch: async () => snapshot(3, '/b'),
    });
    const hostRuntime = createHost();
    const view = render(<>
      <WorkspaceProvider sdk={first.sdk} hostRuntime={hostRuntime} store={a}>{null}</WorkspaceProvider>
      <WorkspaceProvider sdk={second.sdk} hostRuntime={hostRuntime} store={b}>{null}</WorkspaceProvider>
    </>);
    await waitFor(() => expect(a.getState().workspaceInfo?.revision).toBe(1));
    expect(b.getState().workspaceInfo?.current_root).toBe('/b');
    revision = 2;
    act(() => first.emit('workspace.switched', {}));
    await waitFor(() => expect(a.getState().workspaceInfo?.revision).toBe(2));
    expect(b.getState().workspaceInfo?.revision).toBe(3);
    view.unmount();
    expect(first.topics).toEqual([]);
    expect(second.topics).toEqual([]);
  });

  it('resyncs stale writes and passes the latest revision when removing a folder', async () => {
    useWorkspaceStore.getState().setWorkspaceInfo(snapshot(7));
    const fetch = vi.fn()
      .mockRejectedValueOnce(new Error('stale'))
      .mockResolvedValueOnce(snapshot(8))
      .mockResolvedValueOnce(snapshot(9));
    const { sdk } = createTestUiSdk('agistack.dev-workspace', { fetch });
    const client = createWorkspaceClient(sdk, useWorkspaceStore);
    await expect(client.switchWorkspace({ path: '/other' })).rejects.toThrow('stale');
    expect(useWorkspaceStore.getState().workspaceInfo?.revision).toBe(8);
    await client.removeWorkspaceFolder('/abc', '/project');
    expect(fetch.mock.calls[2]).toEqual([
      '/workspace/folders?path=%2Fabc&workspace_root=%2Fproject&revision=8', { method: 'DELETE' },
    ]);
  });
});
