import { act, renderHook, waitFor } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { useChanges } from './useChanges';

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
  await expect(revert(file)).rejects.toThrow(/Workspace changed/);
  await expect(result.current.revert(file)).rejects.toThrow(/Workspace changed/);
  expect(requests).toEqual([entry]);
  unmount();
});
