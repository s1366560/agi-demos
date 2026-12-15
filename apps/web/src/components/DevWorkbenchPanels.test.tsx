import { WorkspaceBindings } from '@/plugins/packages/WorkspaceProvider';
import { createPluginUiSdk } from '@/host/PluginUiSdk';
import { McpProvider } from '@agistack/mcp-ui/provider';
import { useWorkspaceStore } from '@agistack/dev-workspace-ui/testing';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ChangesDeliverablesPanel, DeliverablesProvider } from '@agistack/deliverables-ui';
import { TerminalWorkspacesPanel } from '@agistack/dev-workspace-ui/terminal';
import { useSessionStore } from '@agistack/agent-runtime-ui/testing';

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
      if (url === '/api/v1/p/agistack.deliverables/changes' && method === 'GET') {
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
      if (url === '/api/v1/p/agistack.deliverables/sessions/s-dev/deliverables' && method === 'GET') {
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
      if (url === '/api/v1/p/agistack.deliverables/revert' && method === 'POST') {
        revertBodies.push(JSON.parse(String(init?.body ?? '{}')));
        return jsonRes({ path: 'src/lib.rs', reverted: true });
      }
      return jsonRes({}, 404);
    }) as unknown as typeof fetch;

    const sdk = createPluginUiSdk('agistack.deliverables', {
      getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn(),
    });
    render(<DeliverablesProvider sdk={sdk}><ChangesDeliverablesPanel sdk={sdk} /></DeliverablesProvider>);

    const second = await screen.findByRole('button', { name: /b\/src\/lib.rs/ });
    expect(screen.getByText('+from project A')).toBeInTheDocument();
    fireEvent.click(second);
    expect(screen.getByText('Latency Benchmark')).toBeInTheDocument();
    expect(screen.getByText('+new line')).toBeInTheDocument();

    fireEvent.click(screen.getAllByRole('button', { name: /Revert/i })[1]);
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
      if (url === '/api/v1/p/agistack.dev-workspace/worktrees' && method === 'GET') {
        return jsonRes([
          {
            path: '/repo',
            head: 'abc123',
            branch: 'main',
            bare: false,
          },
        ]);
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
    render(
      <McpProvider sdk={createPluginUiSdk('agistack.mcp', host)} hostRuntime={host}>
        <WorkspaceBindings sdk={createPluginUiSdk('agistack.dev-workspace', host)}>
          <TerminalWorkspacesPanel />
        </WorkspaceBindings>
      </McpProvider>,
    );

    await waitFor(() => expect(screen.getByText('/repo')).toBeInTheDocument());

    fireEvent.change(screen.getByLabelText('Worktree branch'), {
      target: { value: 'feat/wt' },
    });
    fireEvent.change(screen.getByLabelText('Worktree directory'), {
      target: { value: 'wt-dir' },
    });
    fireEvent.click(screen.getByRole('button', { name: /Create/i }));
    await waitFor(() =>
      expect(createWtBodies).toEqual([{ branch: 'feat/wt', dir_name: 'wt-dir', folder_root: '/repo', revision: 3 }]),
    );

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
});
