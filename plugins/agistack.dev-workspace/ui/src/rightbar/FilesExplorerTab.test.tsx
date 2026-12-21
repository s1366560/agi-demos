import '@testing-library/jest-dom/vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { useWorkspaceStore } from '../activeWorkspace';
import { createFileClient } from '../fileClient';
import { WorkspacePortsProvider } from '../ports';
import { FilesExplorerTab } from './FilesExplorerTab';

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  useWorkspaceStore.getState().retire();
});

function setup(list?: () => unknown) {
  useWorkspaceStore.getState().setWorkspaceInfo({
    current_root: '/workspace', folders: [], recent_workspaces: [], workspaces: [], revision: 1,
  });
  const fetch = vi.fn(async (path: string) => {
    if (path.startsWith('/fs/list')) return list ? list() : { entries: [{ name: 'a.txt', path: '/workspace/a.txt', is_dir: false }] };
    if (path.startsWith('/files/content')) return { path: 'a.txt', content: 'Contents', is_binary: false };
    if (path.startsWith('/files?')) return [];
    throw new Error('Unexpected route');
  });
  const { sdk } = createTestUiSdk('agistack.dev-workspace', { fetch });
  const ports = { files: createFileClient(sdk), terminal: vi.fn(), openFolder: vi.fn(), mcp: null };
  render(<WorkspacePortsProvider value={ports}>
    <FilesExplorerTab host={{ onNotify: vi.fn() }} revision={1} />
  </WorkspacePortsProvider>);
  return fetch;
}

it('shows the tree or the preview at narrow pane widths, then both after widening', async () => {
  let resize!: (width: number) => void;
  vi.stubGlobal('ResizeObserver', class {
    constructor(callback: (entries: { contentRect: { width: number } }[]) => void) {
      resize = width => callback([{ contentRect: { width } }]);
    }
    observe() { resize(280); }
    disconnect() {}
  });
  const fetch = setup();
  fireEvent.click(await screen.findByRole('button', { name: 'a.txt' }));
  expect(await screen.findByText('Contents')).toBeVisible();
  expect(screen.queryByRole('button', { name: 'a.txt' })).toBeNull();
  const toggle = screen.getByLabelText('rightbar.files.navigatorToggle');
  fireEvent.click(toggle);
  expect(screen.getByRole('button', { name: 'a.txt' })).toBeVisible();
  expect(toggle).toHaveAttribute('aria-pressed', 'true');
  fireEvent.click(toggle);
  act(() => resize(600));
  expect(screen.getByRole('button', { name: 'a.txt' })).toBeVisible();
  expect(screen.getByText('Contents')).toBeVisible();
  expect(fetch.mock.calls.filter(([p]) => p.startsWith('/files/content'))).toHaveLength(1);
});

it('shows search feedback instead of a blank explorer and restores the tree on clear', async () => {
  setup();
  const filter = screen.getByLabelText('rightbar.files.filterPlaceholder');
  fireEvent.change(filter, { target: { value: 'not-found' } });
  expect(await screen.findByText('rightbar.files.noMatches')).toBeInTheDocument();
  fireEvent.change(filter, { target: { value: '' } });
  expect(await screen.findByText('a.txt')).toBeInTheDocument();
});

it('distinguishes an unreadable workspace from an empty folder and allows refresh', async () => {
  setup(vi.fn().mockRejectedValueOnce(new Error('unavailable')).mockResolvedValue({ entries: [] }));
  expect(await screen.findByRole('alert')).toHaveTextContent('rightbar.files.readFailed');
  fireEvent.click(screen.getByLabelText('common.refresh'));
  expect(await screen.findByText('rightbar.files.emptyFolder')).toBeInTheDocument();
  expect(screen.queryByRole('alert')).toBeNull();
});

it('ignores a stale listing rejection after the latest refresh succeeds', async () => {
  let reject!: (error: Error) => void;
  const pending = new Promise<unknown>((_, fail) => { reject = fail; });
  setup(vi.fn().mockReturnValueOnce(pending).mockResolvedValue({entries:[]}));
  fireEvent.click(screen.getByLabelText('common.refresh'));
  await screen.findByText('rightbar.files.emptyFolder');
  await act(async () => { reject(Error('late failure')); });
  expect(screen.queryByRole('alert')).toBeNull();
  expect(screen.getByText('rightbar.files.emptyFolder')).toBeVisible();
});
