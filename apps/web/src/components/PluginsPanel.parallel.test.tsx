import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, expect, it, vi } from 'vitest';
import { hostApiClient } from '@/services/hostApiClient';
import { PluginsPanel } from './PluginsPanel';
import { PluginTasksTab } from './PluginOpsTabs';
import { admin, mockPluginPanel, sampleOverview } from './PluginsPanel.fixtures';

beforeEach(mockPluginPanel);

it.each([
  ['desktop', /Reload from the View menu/i],
  ['cloud', /reload this page/i],
])('keeps refresh guidance visible across %s tabs until the page matches the publication', async (profile, action) => {
  const id = sampleOverview.plugins[0].id;
  vi.mocked(hostApiClient.getPluginsOverview).mockResolvedValueOnce({ ...sampleOverview, tasks: [], patchRevision: 6 });
  vi.spyOn(hostApiClient, 'listPluginTasks').mockResolvedValue(sampleOverview.tasks);
  const panel = (updates: string[]) => <PluginsPanel access={admin} profile={profile} pageUpdates={updates} />;
  const { rerender } = render(panel([id]));
  await screen.findByTestId('details-' + id);
  const hint = () => screen.getByText(/save your drafts/i);
  expect(hint()).toHaveTextContent(id);
  expect(hint()).toHaveTextContent(action);
  fireEvent.click(screen.getByRole('tab', { name: /tasks/i }));
  await screen.findByTestId('plugin-task-' + sampleOverview.tasks[0].id);
  expect(screen.getByText(/UI refresh requested/i)).toBeVisible();
  expect(hint()).toBeVisible();
  expect(screen.queryByText(/hot-applied|UI slots refreshed/i)).toBeNull();
  rerender(panel([]));
  expect(screen.queryByText(/save your drafts/i)).toBeNull();
});

it.each([
  ['desktop', /update the desktop app/i],
  ['cloud', /administrator.*update the host/i],
])('suggests a host update for incompatible replacements on %s', (profile, hint) => {
  const error = 'cannot change session binding contract or stream interface during replacement';
  const task = { ...sampleOverview.tasks[0], kind: 'update', status: 'failed', stage: 'failed', error };
  render(<PluginTasksTab profile={profile} tasks={[task]} pendingRestarts={[]} onCancelTask={vi.fn()} />);
  expect(screen.getByText(hint)).toBeVisible();
  expect(screen.getByText(error)).toBeInTheDocument();
  expect(screen.queryByText(/hot-applied|UI slots refreshed|UI refresh requested/i)).toBeNull();
});

it('rolls back the revision shown to the administrator even for two builds of the same version', async () => {
  const plugin = sampleOverview.plugins[1];
  const release = {
    revision: '9007199254740993', artifact: 'a'.repeat(64),
    previous_artifact: 'b'.repeat(64), unavailable_optional: ['demo.optional'],
  };
  vi.mocked(hostApiClient.getPluginsOverview).mockResolvedValue({
    ...sampleOverview, plugins: [{ ...plugin, release }], patchRevision: 6,
  });
  const preview = vi.spyOn(hostApiClient, 'previewPluginRollback').mockResolvedValue(null);
  const rollback = vi.spyOn(hostApiClient, 'rollbackPlugin').mockResolvedValue(sampleOverview.tasks[0]);
  render(<PluginsPanel access={admin} />);
  fireEvent.click(await screen.findByTestId('details-' + plugin.id));
  expect(screen.getByText(/demo.optional/)).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: /Roll back to bbbbbbbbbbbb/ }));
  await waitFor(() => expect(rollback).toHaveBeenCalledExactlyOnceWith(plugin.id, release.revision));
  expect(preview).toHaveBeenCalledExactlyOnceWith(plugin.id, release.revision, expect.any(AbortSignal));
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

it('shows how to release a pinned workspace layout without discarding tabs', () => {
  const task = { ...sampleOverview.tasks[0], status: 'failed', stage: 'failed',
    error: 'plugin_manager/parallel_slots_busy: workspace layout', needs_reload: false };
  render(<PluginTasksTab tasks={[task]} pendingRestarts={[]} onCancelTask={vi.fn()} />);
  expect(screen.getByText(/Use published layout in this window/)).toBeVisible();
});
