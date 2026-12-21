import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, expect, it, vi } from 'vitest';
import { hostApiClient } from '@/services/hostApiClient';
import { PluginsPanel } from './PluginsPanel';
import { PluginTasksTab } from './PluginOpsTabs';
import { admin, mockPluginPanel, sampleOverview } from './PluginsPanel.fixtures';

beforeEach(mockPluginPanel);

it('rolls back the revision shown to the administrator even for two builds of the same version', async () => {
  const plugin = sampleOverview.plugins[1];
  const release = {
    revision: '9007199254740993', artifact: 'a'.repeat(64),
    previous_artifact: 'b'.repeat(64), unavailable_optional: ['demo.optional'],
  };
  vi.mocked(hostApiClient.getPluginsOverview).mockResolvedValue({
    ...sampleOverview, plugins: [{ ...plugin, release }], patchRevision: 6,
  });
  const rollback = vi.spyOn(hostApiClient, 'rollbackPlugin').mockResolvedValue(sampleOverview.tasks[0]);
  render(<PluginsPanel access={admin} />);
  fireEvent.click(await screen.findByTestId('details-' + plugin.id));
  expect(screen.getByText(/demo.optional/)).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: /Roll back to bbbbbbbbbbbb/ }));
  const dialog = screen.getByRole('dialog', { name: /Roll back/i });
  const confirmBtn = Array.from(dialog.querySelectorAll('button')).find(
    (b) => /Roll back to bbbbbbbbbbbb/.test(b.textContent ?? ''),
  )!;
  fireEvent.click(confirmBtn);
  await waitFor(() => expect(rollback).toHaveBeenCalledWith(plugin.id, release.revision));
});

it('explains why a prepared update is waiting without claiming activation', () => {
  const task = { ...sampleOverview.tasks[0], status: 'failed', stage: 'failed',
    error: 'plugin_manager/parallel_slots_busy: prepared', needs_reload: false };
  render(<PluginTasksTab tasks={[task]} pendingRestarts={[]} onCancelTask={vi.fn()} />);
  expect(screen.getByText(/previous version is still in use/i)).toBeInTheDocument();
  expect(screen.queryByText(/hot-applied/)).toBeNull();
});

it.each([
  ['parallel release requires additional permissions', /review the permission changes/i],
  ["parallel mount failed (rolled back): MCP sidecar 'demo' not ready (no_tools): replacement deferred", /previous version was restored/i],
])('explains an unsuccessful update and retains the diagnostic for %s', (error, hint) => {
  const task = { ...sampleOverview.tasks[0], kind: 'update', status: 'failed', stage: 'failed', error };
  render(<PluginTasksTab tasks={[task]} pendingRestarts={[]} onCancelTask={vi.fn()} />);
  expect(screen.getByText(hint)).toBeVisible();
  expect(screen.getByText(error)).toBeInTheDocument();
});
