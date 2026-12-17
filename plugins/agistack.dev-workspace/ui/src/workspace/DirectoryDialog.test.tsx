import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { useWorkspaceStore } from '../activeWorkspace';
import { createFileClient } from '../fileClient';
import { WorkspacePortsProvider } from '../ports';
import { MillerDirectoryModal } from './MillerDirectoryModal';

afterEach(() => {
  cleanup();
  useWorkspaceStore.getState().retire();
});

function picker() {
  const folders = [{ path: '/src', name: 'src', git_branch: 'main', is_primary: true }];
  useWorkspaceStore.getState().setWorkspaceInfo({
    workspace_id: 'project', revision: 3, current_root: '/src', folders,
    recent_workspaces: ['/docs'],
    workspaces: [{ workspace_id: 'project', primary_root: '/src', name: 'Project', folders }],
  });
  const fetch = vi.fn(async (url: string, init?: RequestInit) => {
    if (init?.method) throw new Error('Unexpected write');
    if (url.startsWith('/worktrees?')) return {
      worktrees: [{ path: '/review', branch: 'review', head: '', bare: false }],
      branches: ['main', 'review'], remotes: [],
    };
    const path = new URL(url, 'http://localhost').searchParams.get('path');
    return { path, parent_path: null, home_path: null, entries: [] };
  });
  const { sdk } = createTestUiSdk('agistack.dev-workspace', { fetch });
  const ports = { files: createFileClient(sdk), mcp: null, terminal: vi.fn(), openFolder: vi.fn() };
  const onPick = vi.fn();
  const onClose = vi.fn();
  render(
    <WorkspacePortsProvider value={ports}>
      <MillerDirectoryModal open initialPath="/src" recentWorkspaces={['/docs']}
        onPick={onPick} onClose={onClose} onNotify={vi.fn()} />
    </WorkspacePortsProvider>,
  );
  return { onPick, onClose, fetch };
}

it('returns ordered paths across directories without committing workspace changes', async () => {
  const { onPick, onClose, fetch } = picker();
  await screen.findByText('/src');
  expect(screen.queryByText('workspace.newFolder')).toBeNull();
  expect(screen.queryByLabelText('workspace.remove docs')).toBeNull();
  fireEvent.click(screen.getByTestId('miller-stage-current-btn'));
  fireEvent.click(screen.getByRole('button', { name: 'docs' }));
  await screen.findByText('/docs');
  fireEvent.click(screen.getByTestId('miller-stage-current-btn'));
  fireEvent.click(screen.getByTestId('miller-confirm-btn'));
  expect(onPick).toHaveBeenCalledWith(['/src', '/docs']);
  expect(onClose).toHaveBeenCalledTimes(1);
  expect(fetch.mock.calls.every(([url, init]) => url.startsWith('/fs/list?') && !init?.method)).toBe(true);
});

it('allows browsing existing trees and cancels without creating or adding folders', async () => {
  const { onPick, onClose, fetch } = picker();
  fireEvent.click(screen.getByRole('tab', { name: 'workspace.tabWorktree' }));
  await screen.findByText('/review');
  expect(screen.queryByText('common.create')).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'common.close' }));
  expect(onPick).not.toHaveBeenCalled();
  expect(onClose).toHaveBeenCalledTimes(1);
  expect(fetch.mock.calls.every(([, init]) => !init?.method)).toBe(true);
});
