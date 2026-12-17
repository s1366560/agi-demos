import '@testing-library/jest-dom/vitest';
import { useState } from 'react';
import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import type { SessionSummaryDto } from '@agistack/plugin-contracts/generated/SessionSummaryDto';
import type { GitOptionsDto } from '@agistack/dev-workspace-contracts/generated/GitOptionsDto';
import type { WorkspaceInfoDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceInfoDto';
import { useWorkspaceStore } from './activeWorkspace';
import { draftWorkspace, type WorkspaceDraft } from './environment';
import { createFileClient } from './fileClient';
import { WorkspacePortsProvider } from './ports';
import { MountedWorkspaceProvider } from './WorkspaceProvider';
import WorkspaceSelector from './WorkspaceSelector';

const web = { name: 'web', path: '/src/web', git_branch: 'main', is_primary: true };
const api = { name: 'api', path: '/src/api', git_branch: 'develop', is_primary: false };
const docs = { name: 'docs', path: '/src/docs', is_primary: false };
const cli = { name: 'cli', path: '/src/cli', git_branch: 'main', is_primary: true };
const folders = [web, api, docs];
const info: WorkspaceInfoDto = {
  workspace_id: 'alpha', revision: 7, current_root: web.path, folders,
  recent_workspaces: [web.path, cli.path],
  workspaces: [
    { workspace_id: 'alpha', name: 'Alpha', primary_root: web.path, folders },
    { workspace_id: 'beta', name: 'Beta', primary_root: cli.path, folders: [cli, api] },
  ],
};
const detached = { path: '/trees/review', head: 'b'.repeat(40), branch: null, bare: false };
const checkedOut = { path: '/trees/fix', head: 'c'.repeat(40), branch: 'fix/ui', bare: false };
const webOptions: GitOptionsDto = {
  branches: ['main', 'fix/ui', 'feature/free'],
  remotes: ['origin/release/v2','origin/stable'], upstreams:{'fix/ui':'refs/remotes/origin/stable'},
  worktrees: [
    { path: web.path, head: 'a'.repeat(40), branch: 'main', bare: false },
    checkedOut, detached, { path: '/bare', head: '', branch: null, bare: true },
  ],
};
const session: SessionSummaryDto = {
  session_id: 'existing', title: 'Prior work', parent_session_id: null, agent_preset: null,
  workspace_root: checkedOut.path, pinned: false, archived: false, created_at_ms: 1, updated_at_ms: 1,
  workspace_binding: {
    workspace_id: 'alpha', revision: 3,
    folders: [{ source_root: web.path, path: checkedOut.path, head: checkedOut.head, branch: checkedOut.branch }],
  },
};
const host = {
  getPrincipal: () => null, notify: vi.fn(), navigate: vi.fn(),
  setRuntimeError: vi.fn(), setConnectionStatus: vi.fn(), setActiveScopeKey: vi.fn(),
};

function setup(options: {
  session?: SessionSummaryDto;
  git?: (query: URLSearchParams) => Promise<GitOptionsDto>;
} = {}) {
  useWorkspaceStore.getState().setWorkspaceInfo(info);
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (init?.method || !path.startsWith('/worktrees?')) throw new Error('Unexpected request ' + path);
    const query = new URLSearchParams(path.split('?')[1]);
    if (options.git) return options.git(query);
    if (query.get('folder_root') === web.path) return webOptions;
    return {
      branches: ['develop', 'server'], remotes: [],
      worktrees: [{ path: api.path, head: 'd'.repeat(40), branch: 'develop', bare: false }],
    };
  });
  const { sdk } = createTestUiSdk('agistack.dev-workspace', { fetch });
  const ports = { files: createFileClient(sdk), mcp: null, terminal: vi.fn(), openFolder: vi.fn() };
  const copy = vi.fn();
  const change = vi.fn<(draft: WorkspaceDraft) => void>();
  function Editor() {
    const [value, setValue] = useState(() => draftWorkspace(info));
    return <WorkspaceSelector value={value} onChange={next => { change(next); setValue(next); }}
      onCopy={copy} session={options.session ?? null} disabled={false} />;
  }
  render(<MountedWorkspaceProvider sdk={sdk} hostRuntime={host}>
    <WorkspacePortsProvider value={ports}><Editor /></WorkspacePortsProvider>
  </MountedWorkspaceProvider>);
  return { fetch, change, copy, latest: () => change.mock.calls.at(-1)![0] };
}

afterEach(() => {
  cleanup();
  useWorkspaceStore.getState().retire();
});

it('edits an ordered subset without changing mounts and keeps one primary folder', async () => {
  const { latest, fetch } = setup();
  const trigger = screen.getByTestId('environment-folders');
  fireEvent.click(trigger);
  await screen.findByLabelText('Worktree · web');
  expect(screen.queryByLabelText('Worktree · docs')).toBeNull();
  fireEvent.click(screen.getByRole('checkbox', { name: 'docs' }));
  fireEvent.click(screen.getByRole('button', { name: 'workspace.setPrimary · api' }));
  expect(latest().folders.map(f => f.path)).toEqual([api.path, web.path]);
  fireEvent.click(screen.getByRole('checkbox', { name: 'web' }));
  expect(screen.getByRole('checkbox', { name: 'api' })).toBeDisabled();
  fireEvent.click(screen.getByRole('checkbox', { name: 'docs' }));
  expect(latest().folders.map(f => f.path)).toEqual([api.path, docs.path]);
  expect(useWorkspaceStore.getState().workspaceInfo?.folders).toEqual(folders);
  expect(fetch.mock.calls.every(([path, init]) => !init?.method && path.startsWith('/worktrees?'))).toBe(true);
  fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(trigger).toHaveFocus();
});

it('selects existing, detached and pending trees independently for each repository', async () => {
  const { latest, fetch } = setup();
  fireEvent.click(screen.getByTestId('environment-git'));
  const branch = await screen.findByLabelText('workspace.branch · web');
  const tree = screen.getByLabelText('Worktree · web');
  const choose = (value: string) => fireEvent.change(branch, { target: { value } });
  expect(within(tree).queryByRole('option', { name: /bare/ })).toBeNull();
  choose('refs/heads/fix/ui');
  expect(tree).toHaveValue(checkedOut.path);
  expect(latest().folders[0]).toEqual(session.workspace_binding!.folders[0]);
  fireEvent.change(tree, { target: { value: detached.path } });
  expect(branch).toHaveValue('detached');
  expect(latest().folders[0]).toMatchObject({ branch: null, head: detached.head, path: detached.path });
  choose('refs/remotes/origin/stable');
  expect(tree).toHaveValue(checkedOut.path);
  choose('refs/heads/feature/free');
  expect(tree).toHaveValue('pending');
  expect(latest().folders[0]).toMatchObject({ branch: 'feature/free', mode: 'existing' });
  choose('refs/remotes/origin/release/v2');
  expect(latest().folders[0]).toMatchObject({
    mode: 'remote', branch: 'release/v2', base_ref: 'refs/remotes/origin/release/v2',
  });
  choose('new');
  const input = screen.getByRole('textbox', { name: 'workspace.newBranch' });
  const base = screen.getByLabelText('workspace.baseBranch');
  expect(base).toHaveValue('refs/remotes/origin/release/v2');
  fireEvent.change(input, { target: { value: 'main' } });
  expect(screen.getByRole('alert')).toHaveTextContent('workspace.branchConflict');
  fireEvent.change(input, { target: { value: 'feat/local' } });
  fireEvent.change(base, { target: { value: 'refs/heads/fix/ui' } });
  expect(screen.queryByRole('alert')).toBeNull();
  fireEvent.change(screen.getByLabelText('workspace.branch · api'), { target: { value: 'refs/heads/server' } });
  expect(latest().folders[0]).toMatchObject({
    source_root: web.path, mode: 'new', branch: 'feat/local', base_ref: 'refs/heads/fix/ui',
  });
  expect(latest().folders[1]).toMatchObject({ source_root: api.path, mode: 'existing', branch: 'server' });
  expect(fetch.mock.calls.map(([path, init]) => {
    expect(init?.method).toBeUndefined();
    const params = new URLSearchParams(path.split('?')[1]);
    expect(Object.fromEntries(params)).toMatchObject({ workspace_id: 'alpha', revision: '7', view: 'options' });
    return params.get('folder_root');
  })).toEqual([web.path, api.path]);
});

it('copies the exact old session binding at the current revision without editing it', () => {
  const { copy, change, fetch } = setup({ session });
  fireEvent.click(screen.getByTestId('environment-workspace'));
  expect(screen.getByText(checkedOut.path)).toBeInTheDocument();
  expect(screen.queryByRole('checkbox')).toBeNull();
  expect(screen.queryByRole('combobox')).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'workspace.copyEnvironment' }));
  expect(copy).toHaveBeenCalledWith({ ...session.workspace_binding, revision: info.revision });
  expect(session.workspace_binding?.revision).toBe(3);
  expect(change).not.toHaveBeenCalled();
  expect(fetch).not.toHaveBeenCalled();
  expect(screen.queryByRole('dialog')).toBeNull();
});

it('blocks copying when a source folder has been removed from the saved workspace', () => {
  const { copy } = setup({ session });
  act(() => useWorkspaceStore.getState().setWorkspaceInfo({
    ...info, revision: 8, folders: [docs],
    workspaces: [{ ...info.workspaces[0], primary_root: docs.path, folders: [docs] }],
  }));
  fireEvent.click(screen.getByTestId('environment-folders'));
  const button = screen.getByRole('button', { name: 'workspace.copyEnvironment' });
  expect(button).toBeDisabled();
  fireEvent.click(button);
  expect(copy).not.toHaveBeenCalled();
});

it('discards late Git options after switching to another workspace sharing a folder', async () => {
  let finish!: (options: GitOptionsDto) => void;
  const pending = new Promise<GitOptionsDto>(resolve => { finish = resolve; });
  const { latest } = setup({ git: async query => {
    if (query.get('folder_root') !== api.path) return webOptions;
    if (query.get('workspace_id') === 'alpha') return pending;
    return { branches: ['develop', 'beta-only'], remotes: [], upstreams:{}, worktrees: [] };
  } });
  fireEvent.click(screen.getByTestId('environment-git'));
  await screen.findByLabelText('Worktree · web');
  fireEvent.click(screen.getByTestId('environment-workspace'));
  fireEvent.click(screen.getByRole('button', { name: /Beta/ }));
  expect(latest().workspace_id).toBe('beta');
  expect(latest().folders.map(f => f.path)).toEqual([cli.path, api.path]);
  fireEvent.click(screen.getByTestId('environment-git'));
  const branch = await screen.findByLabelText('workspace.branch · api');
  await act(async () => finish({ branches: ['alpha-only'], remotes: [], upstreams:{}, worktrees: [] }));
  expect(within(branch).getByRole('option', { name: 'beta-only' })).toBeInTheDocument();
  expect(within(branch).queryByRole('option', { name: 'alpha-only' })).toBeNull();
  expect(useWorkspaceStore.getState().workspaceInfo?.workspace_id).toBe('alpha');
});

it.each([web, api])('never expands legacy single-root sessions when copying $name', folder => {
  const { copy } = setup({session:{...session,workspace_binding:undefined,workspace_root:folder.path}});
  fireEvent.click(screen.getByTestId('environment-folders'));
  fireEvent.click(screen.getByRole('button', { name: 'workspace.copyEnvironment' }));
  expect(copy.mock.calls[0][0].folders.map((f:{path:string})=>f.path)).toEqual([folder.path]);
});
