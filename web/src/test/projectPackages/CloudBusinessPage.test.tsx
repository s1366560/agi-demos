import { act, fireEvent, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';

import { CloudBusinessPage } from '@desktop/features/settings/CloudBusinessPage';
import { createMarketplaceClient } from '../../../../agi-stack/packages/plugin-marketplace-ui/src/client';

it('discards a pending document when the account, project or release changes', async () => {
  const bytes = new TextEncoder().encode(
    JSON.stringify({ schema: 'memstack.slot-ui/1', title: 'Settings' })
  );
  const hash = await crypto.subtle.digest('SHA-256', bytes);
  const resource = {
    module_ref: 'signed:notes/settings',
    source: 'bundle://notes/ui',
    bytes_base64: btoa(new TextDecoder().decode(bytes)),
    digest:
      'sha256:' + Array.from(new Uint8Array(hash), (b) => b.toString(16).padStart(2, '0')).join(''),
  };
  let finishFirst!: (value: typeof resource) => void;
  const first = new Promise<typeof resource>((resolve) => {
    finishFirst = resolve;
  });
  const transport = vi.fn().mockReturnValueOnce(first).mockResolvedValue(resource);
  const client = (project_id: string) =>
    createMarketplaceClient(transport, { tenant_id: 'tenant', project_id });
  const a = client('one');
  const page = (owner: ReturnType<typeof client>, digest: string) => (
    <CloudBusinessPage
      client={owner}
      item={{ plugin_id: 'notes', commands: [] }}
      digest={digest}
      label="Settings"
    />
  );
  const open = () => fireEvent.click(screen.getByRole('button', { name: 'Settings' }));
  const { rerender, unmount } = render(page(a, 'release-a'));
  open();
  const signal = transport.mock.calls[0]![1].signal;
  // A new authenticated client can select the same tenant, project and release.
  const b = client('one');
  rerender(page(b, 'release-a'));
  expect(signal.aborted).toBe(true);
  await act(async () => finishFirst(resource));
  expect(screen.queryByTitle('desktop-signed-business')).toBeNull();
  open();
  const frame = await screen.findByTitle('desktop-signed-business');
  const otherProject = client('two');
  rerender(page(otherProject, 'release-a'));
  expect(frame.isConnected).toBe(false);
  open();
  const next = await screen.findByTitle('desktop-signed-business');
  expect(transport.mock.calls.at(-1)![0]).toContain('project_id=two');
  rerender(page(otherProject, 'release-b'));
  expect(next.isConnected).toBe(false);
  open();
  expect(transport.mock.calls.at(-1)![0]).toContain('expected_digest=release-b');
  expect(await screen.findByTitle('desktop-signed-business')).toBeVisible();
  unmount();
});
