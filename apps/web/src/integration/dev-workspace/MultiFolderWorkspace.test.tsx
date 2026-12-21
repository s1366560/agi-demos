import { render as renderHost, testSdk } from '@/integration/render';
import { createPluginUiSdk } from '@/integration/packages';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ChangesReviewTab } from '@agistack/deliverables-ui';
import { FilesExplorerTab } from '@agistack/dev-workspace-ui/files';
import { TerminalDockTab } from '@agistack/dev-workspace-ui/terminal';
import { MillerDirectoryModal } from '@agistack/dev-workspace-ui/picker';
import { WorkspaceTreeSidebar } from '@/integration/views';
import type { HostViewContext } from '../../host/PluginUiSdk';
import { localeRuntime } from '../../i18n/localeRuntime';
import { createFileClient, workspaceScope } from '@agistack/dev-workspace-ui/runtime';
import { WorkspaceBindings } from '@/integration/packages';
import { useWorkspaceStore } from '@agistack/dev-workspace-ui/testing';
import { useSessionStore } from '@agistack/agent-runtime-ui/testing';

import type { WorkspaceInfoDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceInfoDto';

const openResource = vi.fn();
const workspaceSdk = createPluginUiSdk('agistack.dev-workspace', {
  getPrincipal: () => null, notify: vi.fn(), navigate: vi.fn(),
  readNavigation: () => ({sessionId: 'sess-1', nav: {
    openResource, toggleRightbar: vi.fn(), toggleBottom: vi.fn(), moveTab: vi.fn(),
    openTab: vi.fn(), closeTab: vi.fn(), focusTab: vi.fn(),
  }}),
});
const workspaceClient = createFileClient(workspaceSdk);
const render = (view: React.ReactNode) => renderHost(view, {
  wrapper: ({ children }) => <WorkspaceBindings sdk={workspaceSdk} files={workspaceClient}>{children}</WorkspaceBindings>,
});

function makeHost(): HostViewContext {
  return {
    principal: null,
    sidebarOpen: true,
    rightbarOpen: false,
    onToggleSidebar: vi.fn(),
    onToggleRightbar: vi.fn(),
    onOpenFile: vi.fn(),
    onOpenChanges: vi.fn(),
    onOpenSettings: vi.fn(),
    onOpenCommandPalette: vi.fn(),
    onNavigateView: vi.fn(),
    onNotify: vi.fn(),
    onAssemblyChanged: vi.fn().mockResolvedValue(undefined),
  };
}

const multiWorkspaceInfo: WorkspaceInfoDto = {
  current_root: '/repos/agi-demos',
  folders: [
    {
      path: '/repos/agi-demos',
      name: 'agi-demos',
      is_primary: true,
      git_branch: 'main',
    },
    {
      path: '/repos/memory-cloud',
      name: 'memory-cloud',
      is_primary: false,
      git_branch: 'feat/graph',
    },
  ],
  recent_workspaces: ['/repos/agi-demos', '/repos/other'],
  workspaces: [
    {
      primary_root: '/repos/agi-demos',
      name: 'agi-demos',
      folders: [
        {
          path: '/repos/agi-demos',
          name: 'agi-demos',
          is_primary: true,
          git_branch: 'main',
        },
        {
          path: '/repos/memory-cloud',
          name: 'memory-cloud',
          is_primary: false,
          git_branch: 'feat/graph',
        },
      ],
    },
    {
      primary_root: '/repos/other',
      name: 'other',
      folders: [{ path: '/repos/other', name: 'other', is_primary: true }],
    },
  ],
};

describe('Multi-Folder Workspace Support (Quiet Studio v2)', () => {
  afterEach(() => {
    vi.restoreAllMocks();
    act(() => {
      localeRuntime.setLocale('en');
      useSessionStore.getState().reset();
      useWorkspaceStore.getState().setWorkspaceInfo(null);
      openResource.mockClear();
    });
  });

  it('WorkspaceTreeSidebar renders folder count, Git branch, mounted folders tray, set primary, and remove', async () => {
    act(() => {
      useWorkspaceStore.getState().setWorkspaceInfo({...multiWorkspaceInfo, revision:17});
      useSessionStore.getState().setActiveSession('sess-1');
    });

    const promotedFolders = [
      { path: '/repos/memory-cloud', name: 'memory-cloud', is_primary: true, git_branch: 'feat/graph' },
      { path: '/repos/agi-demos', name: 'agi-demos', is_primary: false, git_branch: 'main' },
    ];
    const updateFoldersSpy = vi.spyOn(workspaceClient, 'updateWorkspaceFolders').mockResolvedValue({
      revision: 18, current_root: '/repos/memory-cloud',
      folders: promotedFolders,
      recent_workspaces: ['/repos/memory-cloud', '/repos/other'],
      workspaces: [
        {
          primary_root: '/repos/memory-cloud',
          name: 'memory-cloud',
          folders: promotedFolders,
        },
      ],
    });
    const host = makeHost();
    render(<WorkspaceTreeSidebar sdk={testSdk('agent-runtime')} host={host} />);

    // Displays Git branch badge and 2-folder pill
    expect(screen.getByText('main')).toBeInTheDocument();
    expect(screen.getByTestId('ws-folder-count-agi-demos')).toHaveTextContent('2');
    expect(screen.getByTestId('ws-folders-tray-agi-demos')).toBeInTheDocument();
    expect(screen.getByTestId('ws-folder-row-agi-demos')).toBeInTheDocument();
    expect(screen.getByTestId('ws-folder-row-memory-cloud')).toBeInTheDocument();

    // Clicking secondary folder opens Right Sidebar Files tab scoped to that folderRoot
    const secRow = screen.getByTestId('ws-folder-row-memory-cloud');
    fireEvent.click(within(secRow).getByText('memory-cloud'));
    expect(openResource).toHaveBeenCalledWith(expect.objectContaining({
      entryId: 'agistack.dev-workspace:files', contentId: 'guide', params: { folderRoot: '/repos/memory-cloud' },
    }));

    fireEvent.click(screen.getByTestId('ws-folder-count-agi-demos'));
    expect(screen.queryByTestId('ws-folders-tray-agi-demos')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /Remove folder/ })).not.toBeInTheDocument();

    fireEvent.click(screen.getByTestId('ws-edit-agi-demos'));
    fireEvent.click(screen.getByRole('button', { name: 'Set as primary folder memory-cloud' }));
    expect(updateFoldersSpy).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId('workspace-save'));
    await waitFor(() => expect(screen.queryByTestId('workspace-editor')).not.toBeInTheDocument());
    expect(updateFoldersSpy).toHaveBeenCalledWith({
      revision: 17, workspace_root: '/repos/agi-demos',
      folders: ['/repos/memory-cloud', '/repos/agi-demos'],
    });

    fireEvent.click(screen.getByTestId('ws-edit-memory-cloud'));
    fireEvent.click(screen.getByRole('button', { name: 'Remove folder from workspace agi-demos' }));
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(updateFoldersSpy).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId('ws-folder-row-agi-demos')).toBeInTheDocument();
  });

  it('keeps workspace actions above the list and edits an inactive group without activating it', async () => {
    useWorkspaceStore.getState().setWorkspaceInfo({...multiWorkspaceInfo, revision:17});
    const update = vi.spyOn(workspaceClient, 'updateWorkspaceFolders').mockResolvedValue({
      ...multiWorkspaceInfo, revision: 18, workspaces: [
        multiWorkspaceInfo.workspaces[0], { ...multiWorkspaceInfo.workspaces[1], name: 'Billing' },
      ],
    });
    const switchWorkspace = vi.spyOn(workspaceClient, 'switchWorkspace');
    render(<WorkspaceTreeSidebar sdk={testSdk('agent-runtime')} host={makeHost()} />);
    const sidebar = screen.getByTestId('workspace-tree-sidebar');
    expect(sidebar.querySelector('.ws-sidebar-header')).toContainElement(screen.getByTestId('add-workspace-btn'));
    expect(sidebar.querySelector('.ws-add-footer')).toBeNull();
    fireEvent.click(screen.getByTestId('ws-filters'));
    fireEvent.click(screen.getByText('Flat'));
    expect(screen.queryByTestId('ws-group-other')).not.toBeInTheDocument();
    fireEvent.click(screen.getByTestId('ws-filters'));
    fireEvent.click(screen.getByText('Grouped'));
    fireEvent.click(screen.getByTestId('ws-edit-other'));
    fireEvent.change(screen.getByTestId('workspace-name-input'), {target: {value:'Unsaved'}});
    fireEvent.keyDown(screen.getByTestId('workspace-name-input'), { key: 'Escape' });
    expect(screen.queryByTestId('workspace-editor')).not.toBeInTheDocument();
    expect(update).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId('ws-edit-other'));
    expect(screen.getByTestId('workspace-name-input')).toHaveValue('other');
    fireEvent.change(screen.getByTestId('workspace-name-input'), {target: {value:'  Billing  '}});
    fireEvent.click(screen.getByTestId('workspace-save'));
    expect(await screen.findByTestId('ws-group-Billing')).toBeInTheDocument();
    expect(update).toHaveBeenCalledWith({
      revision: 17, workspace_root: '/repos/other', name: 'Billing', folders: ['/repos/other'],
    });
    expect(switchWorkspace).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId('ws-search'));
    const search = screen.getByRole('searchbox');
    fireEvent.change(search, {target: {value:'billing'}});
    expect(screen.getByTestId('ws-group-Billing')).toBeInTheDocument();
    expect(screen.queryByTestId('ws-group-agi-demos')).not.toBeInTheDocument();
    fireEvent.keyDown(search, {key:'Escape'});
    expect(screen.getByTestId('ws-group-agi-demos')).toBeInTheDocument();
  });

  it('MillerDirectoryModal stages multiple folders in workspace mode and adds folders in add-folder mode', async () => {
    vi.spyOn(workspaceClient, 'listDirectory').mockImplementation(async (path?: string) => {
      if (path === '/repos') {
        return {
          path: '/repos',
          parent_path: '/',
          home_path: '/home/user',
          entries: [
            { name: 'agi-demos', path: '/repos/agi-demos', is_dir: true, is_hidden: false, size_bytes: 0 },
            { name: 'memory-cloud', path: '/repos/memory-cloud', is_dir: true, is_hidden: false, size_bytes: 0 },
          ],
          metadata: { git_branch: null, skills_count: 0, rules_count: 0, detected_languages: [] },
        };
      }
      return {
        path: path ?? '/repos/agi-demos',
        parent_path: '/repos',
        home_path: '/home/user',
        entries: [
          { name: 'crates', path: `${path ?? '/repos/agi-demos'}/crates`, is_dir: true, is_hidden: false, size_bytes: 0 },
        ],
        metadata: {
          git_branch: 'main',
          skills_count: 2,
          rules_count: 1,
          detected_languages: ['Rust'],
        },
      };
    });

    const switchSpy = vi.spyOn(workspaceClient, 'switchWorkspace').mockResolvedValue({
      current_root: '/repos/agi-demos',
      folders: multiWorkspaceInfo.folders,
      recent_workspaces: multiWorkspaceInfo.recent_workspaces,
      workspaces: multiWorkspaceInfo.workspaces,
      skills_count: 2,
      workflows_count: 1,
      rules_count: 1,
      lsp_active: false,
      lsp_language: null,
    });
    const onSwitched = vi.fn();
    const onClose = vi.fn();

    const { rerender } = render(
      <MillerDirectoryModal
        open
        mode="workspace"
        initialPath="/repos/agi-demos"
        recentWorkspaces={[]}
        onClose={onClose}
        onSwitched={onSwitched}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Add to list agi-demos' })).toBeInTheDocument();
    });

    // Stage two folders and open as a multi-folder workspace
    fireEvent.click(screen.getByRole('button', { name: 'Add to list agi-demos' }));
    fireEvent.click(screen.getByRole('button', { name: 'Add to list memory-cloud' }));

    expect(screen.getByTestId('miller-staged-folders')).toBeInTheDocument();
    expect(screen.getByTestId('miller-confirm-btn')).toHaveTextContent('Open Workspace (2 folders)');

    fireEvent.click(screen.getByTestId('miller-confirm-btn'));
    await waitFor(() => {
      expect(switchSpy).toHaveBeenCalledWith({
        path: '/repos/agi-demos',
        folders: ['/repos/agi-demos', '/repos/memory-cloud'],
      });
      expect(onSwitched).toHaveBeenCalledTimes(1);
    });

    // Add-folder mode marks mounted folders and atomically updates workspace folders for new ones
    const addFolderSpy = vi.spyOn(workspaceClient, 'updateWorkspaceFolders').mockResolvedValue(multiWorkspaceInfo);
    const onWorkspaceUpdated = vi.fn();
    rerender(
      <MillerDirectoryModal
        open
        mode="add-folder"
        initialPath="/repos/agi-demos"
        targetWorkspaceRoot="/repos/agi-demos"
        mountedFolders={['/repos/agi-demos']}
        recentWorkspaces={[]}
        onClose={onClose}
        onWorkspaceUpdated={onWorkspaceUpdated}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByText('Mounted')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('button', { name: 'Add to list memory-cloud' }));
    fireEvent.click(screen.getByTestId('miller-confirm-btn'));
    await waitFor(() => {
      expect(addFolderSpy).toHaveBeenCalledWith({
        folders: ['/repos/agi-demos', '/repos/memory-cloud'],
        workspace_root: '/repos/agi-demos',
      });
      expect(onWorkspaceUpdated).toHaveBeenCalledTimes(1);
    });
  });

  it('FilesExplorerTab renders multi-root tree sections and previews files with explicit folderRoot', async () => {
    act(() => {
      useWorkspaceStore.getState().setWorkspaceInfo(multiWorkspaceInfo);
    });

    vi.spyOn(workspaceClient, 'listDirectory').mockImplementation(async (path?: string) => {
      if (path === '/repos/memory-cloud') {
        return {
          path: '/repos/memory-cloud',
          parent_path: '/repos',
          home_path: '/home/user',
          entries: [
            { name: 'graph.rs', path: '/repos/memory-cloud/graph.rs', is_dir: false, is_hidden: false, size_bytes: 14 },
          ],
          metadata: { git_branch: 'feat/graph', skills_count: 0, rules_count: 0, detected_languages: [] },
        };
      }
      return {
        path: '/repos/agi-demos',
        parent_path: '/repos',
        home_path: '/home/user',
        entries: [
          { name: 'Cargo.toml', path: '/repos/agi-demos/Cargo.toml', is_dir: false, is_hidden: false, size_bytes: 120 },
        ],
        metadata: { git_branch: 'main', skills_count: 0, rules_count: 0, detected_languages: [] },
      };
    });

    const readSpy = vi.spyOn(workspaceClient, 'readWorkspaceFileContent').mockResolvedValue({
      path: 'graph.rs',
      language: 'rust',
      size_bytes: 14,
      line_count: 1,
      truncated: false,
      is_binary: false,
      content: 'pub fn graph()',
      folder_name: 'memory-cloud',
      folder_root: '/repos/memory-cloud',
    });

    render(<FilesExplorerTab host={makeHost()} revision={1} sessionId="sess-open" />);

    await waitFor(() => {
      expect(screen.getByTestId('files-root-agi-demos')).toBeInTheDocument();
      expect(screen.getByTestId('files-root-memory-cloud')).toBeInTheDocument();
    });

    // Expand secondary root and click its file
    fireEvent.click(screen.getByRole('button', { name: 'memory-cloud' }));
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'graph.rs' })).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('button', { name: 'graph.rs' }));
    await waitFor(() => {
      expect(readSpy).toHaveBeenCalledWith('graph.rs', '/repos/memory-cloud', 'sess-open');
      expect(screen.getByText('pub fn graph()')).toBeInTheDocument();
    });
  });

  it('ChangesReviewTab passes folder_root when reverting and TerminalDockTab spawns PTY in selected folder', async () => {
    act(() => {
      useWorkspaceStore.getState().setWorkspaceInfo(multiWorkspaceInfo);
      useSessionStore.getState().setActiveSession('sess-1');
    });

    const changes = [
      {
        path: 'README.md', status: 'modified', added_lines: 1, removed_lines: 0,
        diff: '+first', folder_name: 'agi-demos', folder_root: '/repos/agi-demos', revision: 19,
      },
      {
        revision: 19, file_version: 'reviewed-hash',
        path: 'README.md',
        status: 'modified',
        added_lines: 2,
        removed_lines: 1,
        diff: '@@ -1 +1 @@\n-old\n+new',
        folder_name: 'memory-cloud',
        folder_root: '/repos/memory-cloud',
      },
    ];
    const revertSpy = vi.fn();
    const createTermSpy = vi.fn();
    // Check the folder at dispatch. Keep the response pending until the dock
    // closes so this routing test never loads the browser-only xterm canvas.
    let finishCreate!: () => void;
    const pendingCreate = new Promise<void>(resolve => { finishCreate = resolve; });
    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
      const url = String(input);
      if (url === '/api/v1/p/agistack.deliverables/changes?session_id=sess-1') return Response.json(changes);
      if (url === '/api/v1/p/agistack.deliverables/sessions/sess-1/deliverables?limit=32') {
        return Response.json([]);
      }
      if (url === '/api/v1/p/agistack.deliverables/revert?session_id=sess-1' && init?.method === 'POST') {
        revertSpy(JSON.parse(String(init.body)));
        return Response.json({ path: 'README.md', reverted: true });
      }
      if (url === '/api/v1/p/agistack.dev-workspace/terminals') {
        if (init?.method !== 'POST') return Response.json([]);
        const req = JSON.parse(String(init.body));
        createTermSpy(req);
        await pendingCreate;
        return Response.json({ ...req, cols: 132, terminal_id: 'term-sec-1', shell: '/bin/bash', alive: true });
      }
      throw new Error(`Unexpected request to ${url}`);
    });

    const sdk = createPluginUiSdk('agistack.deliverables', {
      getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn(),
    });
    render(<ChangesReviewTab sdk={sdk} host={makeHost()} revision={1}
      params={{ path: 'README.md', folderRoot: '/repos/memory-cloud' }} />);

    await waitFor(() => {
      expect(screen.getByText('memory-cloud')).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole('button', { name: /Revert/i }));
    const confirmDlg = screen.getByRole('dialog');
    const dlgBtns = Array.from(confirmDlg.querySelectorAll('button'));
    fireEvent.click(dlgBtns[dlgBtns.length - 1]);
    await waitFor(() => {
      expect(revertSpy).toHaveBeenCalledWith({
        revision: 19, file_version: 'reviewed-hash',
        path: 'README.md',
        folder_root: '/repos/memory-cloud',
      });
    });

    // Terminal folder selector spawns PTY inside chosen secondary folder
    const dock = render(<TerminalDockTab />);
    const selector = await screen.findByTestId('terminal-folder-select');
    fireEvent.change(selector, { target: { value: '/repos/memory-cloud' } });
    fireEvent.click(screen.getAllByRole('button', { name: /Terminal/i })[0]);

    await waitFor(() => {
      expect(createTermSpy).toHaveBeenCalledWith({
        cwd: '/repos/memory-cloud',
        cols: null,
        rows: 24,
      });
    });
    dock.unmount();
    await act(async () => { finishCreate(); });
  });
});

it('reuses a preview across links and tree clicks while separating roots and updating line targets', () => {
  useWorkspaceStore.getState().setWorkspaceInfo(multiWorkspaceInfo);
  const fromChat = workspaceScope.fileResource('@./src/main.rs', 4);
  const fromTree = workspaceScope.fileResource('src/main.rs', 8, '/repos/agi-demos');
  expect(fromChat.contentId).toBe(fromTree.contentId);
  expect(fromTree.params).toEqual({ path: 'src/main.rs', line: 8, folderRoot: '/repos/agi-demos' });
  const secondary = workspaceScope.fileResource('/repos/memory-cloud/src/main.rs');
  expect(secondary.contentId).not.toBe(fromTree.contentId);
  expect(secondary.params).toMatchObject({ path: 'src/main.rs', folderRoot: '/repos/memory-cloud' });
  expect(workspaceScope.fileResource('/repos/memory-cloud-alt/x').params?.path).toBe('/repos/memory-cloud-alt/x');
});
