import { act, renderHook, waitFor } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { useChanges } from './useChanges';

it('waits for a workspace snapshot and retries only a conflicted read, never a revert', async () => {
  const conflict = Object.assign(new Error('Workspace busy'), { status: 409 });
  const fetch = vi.fn().mockRejectedValueOnce(conflict)
    .mockResolvedValueOnce([{ path: 'lib.rs', revision: 2, file_version: 'v2' }])
    .mockRejectedValue(conflict);
  const host = createTestUiSdk('agistack.deliverables', { fetch });
  const { result, unmount } = renderHook(() => useChanges(host.sdk));
  expect(result.current.inspection).toBe('unavailable');
  expect(fetch).not.toHaveBeenCalled();
  await act(async () => host.setScope({ workspaceRevision: 2, folderCount: 1 }));
  await waitFor(() => expect(result.current.inspection).toBe('ready'));
  await act(async () => {
    await expect(result.current.revert(result.current.changes[0])).rejects.toThrow('Workspace busy');
  });
  expect(fetch.mock.calls.map(([path]) => path)).toEqual(['/changes', '/changes', '/revert']);
  unmount();
});

it('rejects stale reviews after a workspace switch and preserves exact reviewed file identity', async () => {
  const requests: unknown[] = [];
  const entry = { path: 'README.md', folder_root: '/repo', revision: 3, file_version: 'token-1' };
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (path === '/changes') return [entry];
    requests.push(JSON.parse(String(init?.body)));
    return { reverted: true };
  });
  const host = createTestUiSdk('agistack.deliverables', { scope: { workspaceRevision: 3 }, fetch });
  const { result, unmount } = renderHook(() => useChanges(host.sdk));
  await waitFor(() => expect(result.current.changes).toHaveLength(1));
  const file = result.current.changes[0];
  const revert = result.current.revert;
  await act(async () => { await revert(file); });
  expect(requests).toEqual([entry]);
  await act(async () => host.setScope({ workspaceRevision: 4 }));
  await act(async () => {
    await expect(revert(file)).rejects.toThrow(/Workspace changed/);
    await expect(result.current.revert(file)).rejects.toThrow(/Workspace changed/);
  });
  expect(result.current.inspection).toBe('failed');
  expect(result.current.changes).toEqual([]);
  expect(requests).toEqual([entry]);
  unmount();
});
