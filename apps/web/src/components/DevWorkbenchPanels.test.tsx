import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ChangesDeliverablesPanel } from '@/components/ChangesDeliverablesPanel';
import { TerminalWorkspacesPanel } from '@/components/TerminalWorkspacesPanel';
import { apiClient } from '@/services/apiClient';
import { useSessionStore } from '@/stores/sessionStore';

describe('Phase 2 & 3 Local Dev Workbench Panels', () => {
  afterEach(() => {
    vi.restoreAllMocks();
    act(() => {
      useSessionStore.getState().reset();
    });
  });

  it('renders Git diff, reverts a file, and lists session deliverables', async () => {
    const store = useSessionStore.getState();
    store.setActiveSession('s-dev');

    vi.spyOn(apiClient, 'listWorkspaceChanges').mockResolvedValue([
      {
        path: 'src/lib.rs',
        status: 'modified',
        added_lines: 3,
        removed_lines: 1,
        diff: '@@ -1,2 +1,4 @@\n-old\n+new line',
      },
    ]);
    vi.spyOn(apiClient, 'listSessionDeliverables').mockResolvedValue([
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
    const revertSpy = vi
      .spyOn(apiClient, 'revertWorkspaceFile')
      .mockResolvedValue({ path: 'src/lib.rs', reverted: true });

    render(<ChangesDeliverablesPanel />);

    await waitFor(() => expect(screen.getAllByText('src/lib.rs').length).toBeGreaterThan(0));
    expect(screen.getByText('Latency Benchmark')).toBeInTheDocument();
    expect(screen.getByText('+new line')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /Revert/i }));
    await waitFor(() => expect(revertSpy).toHaveBeenCalledWith({ path: 'src/lib.rs' }));
  });

  it('spawns worktrees and mounts unified agistack-execd workspace', async () => {
    vi.spyOn(apiClient, 'listTerminals').mockResolvedValue([]);
    vi.spyOn(apiClient, 'listWorktrees').mockResolvedValue([
      {
        path: '/repo',
        head: 'abc123',
        branch: 'main',
        bare: false,
      },
    ]);
    const createWt = vi.spyOn(apiClient, 'createWorktree').mockResolvedValue({
      path: '/repo-wt',
      head: 'abc123',
      branch: 'feat/wt',
      bare: false,
    });
    const mountExecd = vi.spyOn(apiClient, 'connectExecdWorkspace').mockResolvedValue({
      name: 'local-execd',
      transport: 'execd:local',
      enabled: true,
      tool_count: 14,
      call_timeout_ms: 30000,
    });

    render(<TerminalWorkspacesPanel />);

    await waitFor(() => expect(screen.getByText('/repo')).toBeInTheDocument());

    fireEvent.change(screen.getByLabelText('Worktree branch'), {
      target: { value: 'feat/wt' },
    });
    fireEvent.change(screen.getByLabelText('Worktree directory'), {
      target: { value: 'wt-dir' },
    });
    fireEvent.click(screen.getByRole('button', { name: /Create/i }));
    await waitFor(() =>
      expect(createWt).toHaveBeenCalledWith({ branch: 'feat/wt', dir_name: 'wt-dir' }),
    );

    fireEvent.change(screen.getByLabelText('Mount name'), {
      target: { value: 'local-execd' },
    });
    fireEvent.change(screen.getByLabelText('Execd workspace root'), {
      target: { value: '/workspace' },
    });
    fireEvent.click(screen.getByRole('button', { name: /Mount/i }));
    await waitFor(() =>
      expect(mountExecd).toHaveBeenCalledWith({
        name: 'local-execd',
        mode: 'local',
        target: null,
        workspace_root: '/workspace',
        binary_path: null,
        call_timeout_ms: 30000,
      }),
    );
  });
});
