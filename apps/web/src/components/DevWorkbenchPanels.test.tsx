import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import { createPluginUiSdk, packages, WorkspaceBindings } from '@/integration/packages';
import { PackageBindings } from '@/plugins/packages/composition';
import { WorkspaceBindings as LeasedWorkspace } from '@/integration/WorkspaceFixtures';
import { useWorkspaceStore } from '@agistack/dev-workspace-ui/testing';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ChangesDeliverablesPanel, DeliverablesProvider } from '@agistack/deliverables-ui';
import { TerminalWorkspacesPanel } from '@agistack/dev-workspace-ui/terminal';
import { useSessionStore } from '@agistack/agent-runtime-ui/testing';

function workspacePanel(workspace: PluginUiSdk) {
  const id = 'agistack.mcp';
  const lease = {
    plugin_id: id, lease_id: crypto.randomUUID(), generation: crypto.randomUUID(),
    graph: { plugins: [{ plugin_id: id }] },
  } as UiLeaseDto;
  const mcpSdk = createPluginUiSdk(id, {
    lease, generation: lease.generation, pageLease: true,
    getActivePlugins: () => [id, workspace.pluginId], getPrincipal: () => null,
    navigate: vi.fn(), notify: vi.fn(),
  });
  return <PackageBindings value={{ ...packages, mcpSdk, pages: new Map([[id, lease]]) }}>
    <LeasedWorkspace sdk={workspace}>
      <TerminalWorkspacesPanel />
    </LeasedWorkspace>
  </PackageBindings>;
}

function jsonRes(body: unknown, status = 200): Response {
  return {
    ok: status >= 200 && status < 300,
    status,
    statusText: 'OK',
    json: async () => body,
    text: async () => JSON.stringify(body),
  } as unknown as Response;
}

describe('Phase 2 & 3 Local Dev Workbench Panels', () => {
  const origFetch = globalThis.fetch;

  afterEach(() => {
    globalThis.fetch = origFetch;
    vi.restoreAllMocks();
    act(() => {
      useSessionStore.getState().reset();
      useWorkspaceStore.getState().setWorkspaceInfo(null);
    });
  });

  it('renders Git diff, reverts a file, and lists session deliverables', async () => {
    const store = useSessionStore.getState();
    store.setActiveSession('s-dev');

    const revertBodies: unknown[] = [];
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = (init?.method ?? 'GET').toUpperCase();
      if (url === '/api/v1/p/agistack.deliverables/changes?session_id=s-dev' && method === 'GET') {
        return jsonRes([
          {
            folder_root: '/project/a', revision: 7, file_version: 'hash-a', folder_name: 'a',
            path: 'src/lib.rs', status: 'modified', added_lines: 1, removed_lines: 0,
            diff: '@@ -0,0 +1 @@\n+from project A',
          },
          {
            folder_name: 'b',
            folder_root: '/project/b',
            revision: 7, file_version: 'hash-b',
            path: 'src/lib.rs',
            status: 'modified',
            added_lines: 3,
            removed_lines: 1,
            diff: '@@ -1,2 +1,4 @@\n-old\n+new line',
          },
        ]);
      }
      if (url === '/api/v1/p/agistack.deliverables/sessions/s-dev/deliverables?limit=32' && method === 'GET') {
        return jsonRes([
          {
            id: 'deliv-1',
            session_id: 's-dev',
            title: 'Latency Benchmark',
            kind: 'markdown',
            content: '# p95 = 3ms',
            path: null,
            created_at_ms: 1700000000000,
          },
        ]);
      }
      if (url === '/api/v1/p/agistack.deliverables/revert?session_id=s-dev' && method === 'POST') {
        revertBodies.push(JSON.parse(String(init?.body ?? '{}')));
        return jsonRes({ path: 'src/lib.rs', reverted: true });
      }
      return jsonRes({}, 404);
    }) as unknown as typeof fetch;

    const sdk = createPluginUiSdk('agistack.deliverables', {
      getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn(),
    });
    render(<DeliverablesProvider sdk={sdk}><ChangesDeliverablesPanel sdk={sdk} /></DeliverablesProvider>);

    expect(await screen.findByText('Latency Benchmark')).toBeInTheDocument();
    expect(screen.queryByText(/Working tree is clean/)).not.toBeInTheDocument();
    expect(globalThis.fetch).not.toHaveBeenCalledWith('/api/v1/p/agistack.deliverables/changes?session_id=s-dev', expect.anything());
    act(() => useWorkspaceStore.getState().setWorkspaceInfo({
      current_root: '/project/a', revision: 7, recent_workspaces: [], workspaces: [],
      folders: [
        { name: 'a', path: '/project/a', is_primary: true },
        { name: 'b', path: '/project/b', is_primary: false },
      ],
    }));
    const second = await screen.findByRole('button', { name: /b\/src\/lib.rs/ });
    expect(screen.getByText('+from project A')).toBeInTheDocument();
    fireEvent.click(second);
    expect(screen.getByText('Latency Benchmark')).toBeInTheDocument();
    expect(screen.getByText('+new line')).toBeInTheDocument();

    fireEvent.click(screen.getAllByRole('button', { name: /Revert/i })[1]);
    const dialog = screen.getByRole('dialog');
    const dialogButtons = Array.from(dialog.querySelectorAll('button'));
    fireEvent.click(dialogButtons[dialogButtons.length - 1]);
    await waitFor(() => expect(revertBodies).toEqual([{ path: 'src/lib.rs', folder_root: '/project/b', revision: 7, file_version: 'hash-b' }]));
  });

  it('spawns worktrees and mounts unified agistack-execd workspace', async () => {
    const createWtBodies: unknown[] = [];
    const mountExecdBodies: unknown[] = [];

    globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = (init?.method ?? 'GET').toUpperCase();
      if (url === '/api/v1/p/agistack.dev-workspace/terminals' && method === 'GET') {
        return jsonRes([]);
      }
      if (url === '/api/v1/p/agistack.dev-workspace/worktrees?view=options&folder_root=%2Frepo&revision=3' && method === 'GET') {
        return jsonRes({ branches: ['main'], remotes: [], worktrees: [
          {
            path: '/repo',
            head: 'abc123',
            branch: 'main',
            bare: false,
          },
        ] });
      }
      if (url === '/api/v1/p/agistack.dev-workspace/worktrees' && method === 'POST') {
        createWtBodies.push(JSON.parse(String(init?.body ?? '{}')));
        return jsonRes({
          path: '/repo-wt',
          head: 'abc123',
          branch: 'feat/wt',
          bare: false,
        });
      }
      if (url === '/api/v1/p/agistack.mcp/capabilities') {
        return jsonRes({ can_manage: true, transports: [], execd_modes: ['local'] });
      }
      if (url === '/api/v1/p/agistack.mcp/execd/mount' && method === 'POST') {
        mountExecdBodies.push(JSON.parse(String(init?.body ?? '{}')));
        return jsonRes({
          name: 'local-execd',
          transport: 'execd:local',
          enabled: true,
          tool_count: 14,
          call_timeout_ms: 30000,
        });
      }
      return jsonRes({}, 404);
    }) as unknown as typeof fetch;

    const host = {
      getPrincipal: () => null, notify: vi.fn(), navigate: vi.fn(),
      setConnectionStatus: vi.fn(), setRuntimeError: vi.fn(), setActiveScopeKey: vi.fn(),
    };
    useWorkspaceStore.getState().setWorkspaceInfo({
      current_root: '/repo', revision: 3, recent_workspaces: [], folders: [], workspaces: [],
    });
    render(workspacePanel(createPluginUiSdk('agistack.dev-workspace', host)));

    await waitFor(() => expect(screen.getByText('/repo')).toBeInTheDocument());

    fireEvent.change(screen.getByLabelText('Worktree branch'), {
      target: { value: 'feat/wt' },
    });
    fireEvent.change(screen.getByLabelText('Worktree directory'), {
      target: { value: 'wt-dir' },
    });
    fireEvent.click(screen.getByRole('button', { name: /Create/i }));
    await waitFor(() =>
      expect(createWtBodies).toEqual([{ branch: 'feat/wt', dir_name: 'wt-dir', folder_root: '/repo',
        revision: 3, mode: 'new', base_ref: 'HEAD' }]),
    );

    expect(screen.getByLabelText('Execd transport mode').querySelectorAll('option')).toHaveLength(1);
    fireEvent.change(screen.getByLabelText('Mount name'), {
      target: { value: 'local-execd' },
    });
    fireEvent.change(screen.getByLabelText('Execd workspace root'), {
      target: { value: '/workspace' },
    });
    fireEvent.click(screen.getByRole('button', { name: /Mount/i }));
    await waitFor(() =>
      expect(mountExecdBodies).toEqual([
        {
          name: 'local-execd',
          mode: 'local',
          target: null,
          workspace_root: '/workspace',
          binary_path: null,
          call_timeout_ms: 30000,
        },
      ]),
    );
  });

  it('scopes Git choices to the selected repository and ignores a late result for another folder', async () => {
    const posts: unknown[] = [];
    let finish!: (response: Response) => void;
    const path = '/api/v1/p/agistack.dev-workspace/worktrees';
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === path + '?view=options&folder_root=%2Fclient&revision=8&workspace_id=group') {
        return new Promise<Response>(resolve => { finish = resolve; });
      }
      if (url === path + '?view=options&folder_root=%2Fserver&revision=8&workspace_id=group') {
        return jsonRes({branches:['main','release'], remotes:[], worktrees:[
          {path:'/server', branch:'main', head:'abcd1234', bare:false},
        ]});
      }
      if (url === path && init?.method === 'POST') {
        posts.push(JSON.parse(String(init.body)));
        return jsonRes({path:'/tree', branch:'feature/test', head:'abcd1234', bare:false});
      }
      return jsonRes([]);
    });
    const host = {
      getPrincipal: () => null, notify: vi.fn(), navigate: vi.fn(),
      setConnectionStatus: vi.fn(), setRuntimeError: vi.fn(), setActiveScopeKey: vi.fn(),
    };
    useWorkspaceStore.getState().setWorkspaceInfo({
      current_root: '/docs', revision: 8, workspace_id: 'group', recent_workspaces: [], workspaces: [],
      folders: [
        {path:'/docs', name:'docs', is_primary:true},
        {path:'/client', name:'client', is_primary:false, git_branch:'main'},
        {path:'/server', name:'server', is_primary:false, git_branch:'main'},
      ],
    });
    render(<WorkspaceBindings sdk={createPluginUiSdk('agistack.dev-workspace', host)}>
      <TerminalWorkspacesPanel />
    </WorkspaceBindings>);
    const select = await screen.findByRole('combobox', {name: /repository/i});
    expect(select).toHaveValue('/client');
    expect(select.querySelectorAll('option')).toHaveLength(2);
    fireEvent.change(select,{target:{value:'/server'}});
    expect(await screen.findByText('/server')).toBeInTheDocument();
    await act(async () => finish(jsonRes({branches:['main'], remotes:[], worktrees:[
      {path:'/client', branch:'main', head:'abcd1234', bare:false},
    ]})));
    expect(screen.queryByText('/client')).toBeNull();
    fireEvent.change(screen.getByLabelText(/base ?branch/i), {target:{value:'refs/heads/release'}});
    fireEvent.change(screen.getByLabelText('Worktree branch'), {target:{value:'feature/test'}});
    fireEvent.click(screen.getByRole('button',{name:/create/i}));
    await waitFor(() => expect(posts).toEqual([{
      mode:'new', workspace_id:'group', folder_root:'/server', revision:8,
      branch:'feature/test', base_ref:'refs/heads/release', dir_name:'',
    }]));
  });

  it('locks the pending execd mount and drops its draft when the MCP lease changes', async () => {
    let finish!: (response: Response) => void;
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
      const path = String(input);
      if (path.endsWith('/execd/mount')) return new Promise<Response>(resolve => { finish = resolve; });
      if (path.endsWith('/capabilities')) return jsonRes({ can_manage: true, transports: [], execd_modes: ['ssh'] });
      return jsonRes([]);
    });
    const host = {
      getPrincipal: () => null, notify: vi.fn(), navigate: vi.fn(),
      setConnectionStatus: vi.fn(), setRuntimeError: vi.fn(), setActiveScopeKey: vi.fn(),
    };
    const workspace = createPluginUiSdk('agistack.dev-workspace', host);
    const panel = () => workspacePanel(workspace);
    const { rerender } = render(panel());
    fireEvent.change(await screen.findByLabelText('Mount name'), {target: {value: 'old'}});
    fireEvent.change(screen.getByLabelText('Execd target'), {target: {value: 'first.example'}});
    fireEvent.click(screen.getByRole('button', {name: 'Mount'}));
    for (const field of ['Mount name', 'Execd transport mode', 'Execd target', 'Execd workspace root']) {
      expect(screen.getByLabelText(field)).toBeDisabled();
    }
    await waitFor(() => expect(finish).toBeTypeOf('function'));
    rerender(panel());
    expect(await screen.findByLabelText('Mount name')).toHaveValue('');
    expect(screen.getByLabelText('Execd target')).toHaveValue('');
    fireEvent.change(screen.getByLabelText('Mount name'), {target: {value: 'new'}});
    await act(async () => finish(jsonRes({ name: 'old', tool_count: 1 })));
    expect(screen.getByLabelText('Mount name')).toHaveValue('new');
    expect(screen.queryByText(/Mounted ssh/)).toBeNull();
  });

  it.each([
    { can_manage: false, execd_modes: ['local'] },
    { can_manage: true, execd_modes: ['docker', 'ssh'] },
    { can_manage: true, execd_modes: [] },
  ])('limits execd mounts by server capabilities $execd_modes', async caps => {
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) =>
      jsonRes(String(input).endsWith('/capabilities') ? { transports: [], ...caps } : []));
    const host = {
      getPrincipal: () => null, notify: vi.fn(), navigate: vi.fn(),
      setConnectionStatus: vi.fn(), setRuntimeError: vi.fn(), setActiveScopeKey: vi.fn(),
    };
    render(workspacePanel(createPluginUiSdk('agistack.dev-workspace', host)));
    if (caps.can_manage && caps.execd_modes.length) {
      const select = await screen.findByLabelText('Execd transport mode');
      expect(Array.from(select.querySelectorAll('option'), i => i.value)).toEqual(['docker', 'ssh']);
      expect(select).toHaveValue('docker');
    } else {
      await waitFor(() => expect(globalThis.fetch).toHaveBeenCalledWith(
        '/api/v1/p/agistack.mcp/capabilities', expect.anything()));
      expect(screen.queryByLabelText('Mount name')).toBeNull();
    }
  });
});
