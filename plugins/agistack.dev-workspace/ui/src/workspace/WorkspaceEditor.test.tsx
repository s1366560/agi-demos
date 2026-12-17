import '@testing-library/jest-dom/vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import type { WorkspaceProfileDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceProfileDto';
import type { WorkspaceInfoDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceInfoDto';
import { useWorkspaceStore } from '../activeWorkspace';
import { createFileClient } from '../fileClient';
import { WorkspacePortsProvider } from '../ports';
import { WorkspaceEditor } from './WorkspaceEditor';

const profile: WorkspaceProfileDto = {
  workspace_id: 'target', primary_root: '/src/web', name: 'Web',
  folders: [
    { name: 'web', path: '/src/web', git_branch: 'main', is_primary: true },
    { name: 'api', path: '/src/api', git_branch: 'develop', is_primary: false },
  ],
};
const active = {
  workspace_id: 'other', primary_root: '/other', name: 'Other',
  folders: [{ name: 'other', path: '/other', is_primary: true }],
};
const snapshot: WorkspaceInfoDto = {
  revision: 17, workspace_id: active.workspace_id, current_root: active.primary_root, folders: active.folders,
  recent_workspaces: [active.primary_root, profile.primary_root], workspaces: [active, profile],
};

afterEach(() => {
  cleanup();
  useWorkspaceStore.getState().retire();
});

function setup() {
  useWorkspaceStore.getState().setWorkspaceInfo(snapshot);
  const save = vi.fn<() => Promise<WorkspaceInfoDto>>();
  const fetch = vi.fn(async (url: string, init?: RequestInit) => {
    if (url === '/workspace/folders' && init?.method === 'PUT') return save();
    if (url === '/workspace' && !init?.method) return { ...snapshot, revision: 18 };
    throw new Error('Unexpected request ' + url);
  });
  const { sdk } = createTestUiSdk('agistack.dev-workspace', { fetch });
  const pickWorkspaceFolders = vi.fn(async () => ['/src/web', '/docs', '/cli', '/docs']);
  const ports = { files: createFileClient(sdk), mcp: null, terminal: vi.fn(), openFolder: vi.fn(), pickWorkspaceFolders };
  const close = vi.fn();
  render(
    <WorkspacePortsProvider value={ports}>
      <WorkspaceEditor profile={profile} revision={snapshot.revision} onClose={close} />
    </WorkspacePortsProvider>,
  );
  return { fetch, save, close, pickWorkspaceFolders };
}

it('stages deduplicated additions, reordering, a new primary and a rename in one versioned update', async () => {
  const { fetch, save, close, pickWorkspaceFolders } = setup();
  let finish!: (value: WorkspaceInfoDto) => void;
  save.mockImplementation(() => new Promise(resolve => { finish = resolve; }));
  const name = screen.getByTestId('workspace-name-input');
  expect(name).toHaveValue('Web');
  fireEvent.change(name, { target: { value: 'Team' } });
  fireEvent.click(screen.getByTestId('workspace-add-folders'));
  await screen.findByLabelText('workspace.removeFolder docs');
  expect(pickWorkspaceFolders).toHaveBeenCalledTimes(1);
  expect(screen.getByLabelText('workspace.removeFolder web')).toBeInTheDocument();
  fireEvent.click(screen.getByLabelText('workspace.moveDown api'));
  fireEvent.click(screen.getByLabelText('workspace.moveUp cli'));
  fireEvent.click(screen.getByLabelText('workspace.setPrimary docs'));
  expect(screen.getByLabelText('workspace.moveUp docs')).toBeDisabled();
  expect(fetch).not.toHaveBeenCalled();

  const button = screen.getByTestId('workspace-save');
  fireEvent.click(button);
  await waitFor(() => expect(button).toBeDisabled());
  fireEvent.click(button);
  expect(close).not.toHaveBeenCalled();
  expect(save).toHaveBeenCalledTimes(1);
  const [path, init] = fetch.mock.calls[0];
  expect([path, init?.method]).toEqual(['/workspace/folders', 'PUT']);
  const paths = ['/docs', '/src/web', '/cli', '/src/api'];
  expect(JSON.parse(String(init?.body))).toEqual({
    workspace_root: '/src/web', revision: 17, name: 'Team', folders: paths,
  });
  const updated = {
    ...profile, primary_root: paths[0], name: 'Team',
    folders: paths.map((path, i) => ({ path, name: path.split('/').at(-1)!, is_primary: !i })),
  };
  await act(async () => finish({ ...snapshot, revision: 18, workspaces: [active, updated] }));
  expect(close).toHaveBeenCalledTimes(1);
  expect(useWorkspaceStore.getState().workspaceInfo?.current_root).toBe(active.primary_root);
  expect(useWorkspaceStore.getState().workspaceInfo?.workspaces[1]).toEqual(updated);
});

it('prevents removing the last folder and keeps local edits visible after a rejected save', async () => {
  const { fetch, save, close } = setup();
  save.mockRejectedValueOnce(new Error('workspace revision changed'));
  const name = screen.getByTestId('workspace-name-input');
  fireEvent.change(name, { target: { value: 'Retry this name' } });
  fireEvent.click(screen.getByLabelText('workspace.removeFolder web'));
  const remaining = screen.getByLabelText('workspace.removeFolder api');
  expect(remaining).toBeDisabled();
  fireEvent.click(remaining);
  expect(fetch).not.toHaveBeenCalled();
  fireEvent.click(screen.getByTestId('workspace-save'));
  expect(await screen.findByRole('alert')).not.toBeEmptyDOMElement();
  expect(close).not.toHaveBeenCalled();
  expect(name).toHaveValue('Retry this name');
  expect(screen.getByLabelText('workspace.removeFolder api')).toBeDisabled();
  expect(screen.queryByLabelText('workspace.removeFolder web')).toBeNull();
  expect(save).toHaveBeenCalledTimes(1);
  expect(JSON.parse(String(fetch.mock.calls[0][1]?.body))).toEqual({
    workspace_root: '/src/web', revision: 17, name: 'Retry this name', folders: ['/src/api'],
  });
  expect(useWorkspaceStore.getState().workspaceInfo?.revision).toBe(18);
});

it('skips unchanged saves and allows clearing a custom name to follow the primary folder', async () => {
  const { save, fetch, close } = setup();
  save.mockResolvedValue({ ...snapshot, revision: 18 });
  const button = screen.getByTestId('workspace-save');
  expect(button).toBeDisabled();
  fireEvent.click(button);
  expect(fetch).not.toHaveBeenCalled();
  fireEvent.change(screen.getByTestId('workspace-name-input'), { target: { value: '   ' } });
  fireEvent.click(button);
  await waitFor(() => expect(close).toHaveBeenCalledOnce());
  expect(JSON.parse(String(fetch.mock.calls[0][1]?.body))).toEqual({
    workspace_root: '/src/web', revision: 17, name: '', folders: ['/src/web', '/src/api'],
  });
});
