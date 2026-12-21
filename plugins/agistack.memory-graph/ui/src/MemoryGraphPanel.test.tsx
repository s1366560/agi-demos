import '@testing-library/jest-dom/vitest';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryGraphPanel } from './MemoryGraphPanel';

afterEach(cleanup);

it('uses the current session for distillation and disables it again after leaving the session', async () => {
  const fetch = vi.fn(async (path: string) => {
    if (path.startsWith('/graph')) return { project_id: '', nodes: [], edges: [] };
    if (path.startsWith('/distill/')) return { skipped: true, rationale: 'No new content' };
    return [];
  });
  const host = createTestUiSdk('agistack.memory-graph', { fetch });
  render(<MemoryGraphPanel sdk={host.sdk} />);
  expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled();
  const button = screen.getByRole('button', { name: 'Distill Active Session' });
  expect(button).toBeDisabled();
  act(() => host.setScope({ sessionId: 'a b' }));
  fireEvent.click(button);
  expect(await screen.findByText(/Distillation skipped/)).toBeInTheDocument();
  expect(fetch.mock.calls.map(([path]) => path)).toContain('/distill/a%20b');
  expect(fetch.mock.calls.some(([path]) => path.includes('project_id=default'))).toBe(false);
  await act(async () => host.setScope({ sessionId: null }));
  expect(button).toBeDisabled();
});

it('keeps the graph visible and explains a missing distillation provider without rendering raw HTTP data', async () => {
  const fetch = vi.fn(async (path: string) => {
    if (path.startsWith('/graph')) {
      return {
        project_id: 'acme',
        nodes: [
          { uuid: 'uuid-alpha', name: 'Alpha', entity_type: 'Project' },
          { uuid: 'uuid-beta', name: 'Beta', entity_type: 'Service' },
        ],
        edges: [
          {
            uuid: 'edge-1',
            source_uuid: 'uuid-alpha',
            target_uuid: 'uuid-beta',
            relation_type: 'DEPENDS_ON',
            fact: 'Alpha depends on Beta',
          },
        ],
      };
    }
    if (path.startsWith('/distill/')) {
      throw Object.assign(new Error('HTTP 503'), {
        status: 503,
        bodyText: JSON.stringify({ code: 'agent_unavailable', error: 'private details' }),
      });
    }
    return [];
  });
  const host = createTestUiSdk('agistack.memory-graph', { fetch });
  host.setScope({ sessionId: 'project-session' });
  render(<MemoryGraphPanel sdk={host.sdk} />);
  const alphaMatches = await screen.findAllByText('Alpha');
  expect(alphaMatches.length).toBeGreaterThanOrEqual(2);
  expect(screen.getByText(/Alpha depends on Beta/)).toBeInTheDocument();
  expect(screen.queryByText('uuid-alpha')).not.toBeInTheDocument();
  expect(screen.queryByText('uuid-beta')).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Distill Active Session' }));
  expect(await screen.findByRole('alert')).toHaveTextContent(/enable Agent Runtime/i);
  expect(screen.queryByText(/private details/)).not.toBeInTheDocument();
  expect(screen.getAllByText('Alpha').length).toBeGreaterThanOrEqual(2);
});

it('requires ConfirmDialog approval before deleting a memory', async () => {
  let deleted = false;
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (path.startsWith('/graph')) return { project_id: '', nodes: [], edges: [] };
    if (path === '/memories/m1' && init?.method === 'DELETE') {
      deleted = true;
      return { deleted: true };
    }
    return deleted
      ? []
      : [
          {
            id: 'm1',
            project_id: '',
            title: 'Release Note',
            content: 'Ship v2',
            tags: ['ops'],
            created_at_ms: 1,
          },
        ];
  });
  const host = createTestUiSdk('agistack.memory-graph', { fetch });
  render(<MemoryGraphPanel sdk={host.sdk} />);
  await screen.findByText('Release Note');
  fireEvent.click(screen.getByRole('button', { name: 'Delete memory Release Note' }));
  expect(fetch.mock.calls.some(([, init]) => init?.method === 'DELETE')).toBe(false);
  expect(screen.getByText('Delete memory?')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
  expect(fetch.mock.calls.some(([, init]) => init?.method === 'DELETE')).toBe(false);
  fireEvent.click(screen.getByRole('button', { name: 'Delete memory Release Note' }));
  fireEvent.click(screen.getByRole('button', { name: 'Delete Memory' }));
  expect(await screen.findByText('No memories recorded yet.')).toBeInTheDocument();
  expect(
    fetch.mock.calls.some(([p, init]) => p === '/memories/m1' && init?.method === 'DELETE'),
  ).toBe(true);
});

function fillDraft(zh = false) {
  fireEvent.change(screen.getByPlaceholderText(zh ? '标题' : 'Title'), {
    target: { value: 'draft' },
  });
  fireEvent.change(screen.getByPlaceholderText(zh ? '记忆内容...' : 'Memory content...'), {
    target: { value: 'private note' },
  });
  fireEvent.click(screen.getByRole('button', { name: zh ? '保存' : 'Save' }));
}

it('keeps a partial save visible through a failed reload and retries only reads', async () => {
  const publishNotice = vi.fn();
  const withdrawNotice = vi.fn();
  let writes = 0;
  let offline = false;
  const host = createTestUiSdk('agistack.memory-graph', {
    ui: { publishNotice, withdrawNotice },
    fetch: async (path, init) => {
      if (init?.method === 'POST') {
        writes++;
        offline = true;
        return { index_status: 'embedding_failed' };
      }
      if (offline) throw new Error('sensitive diagnostics');
      return path.startsWith('/graph') ? { nodes: [], edges: [] } : [];
    },
  });
  render(<MemoryGraphPanel sdk={host.sdk} />);
  fillDraft();
  expect(
    await screen.findByText('Memory saved. The vector index could not be updated.'),
  ).toBeVisible();
  await waitFor(() =>
    expect(publishNotice).toHaveBeenCalledWith(
      expect.objectContaining({
        id: 'memory-load',
        viewId: 'agistack.memory-graph:memory',
        suppressWhenVisible: true,
      }),
    ),
  );
  expect(document.body).not.toHaveTextContent('sensitive');
  expect(JSON.stringify(publishNotice.mock.calls)).not.toMatch(/sensitive|private note/);
  offline = false;
  withdrawNotice.mockClear();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  await waitFor(() => expect(withdrawNotice).toHaveBeenCalledWith('memory-load', 'resolved'));
  expect(writes).toBe(1);
});

it('keeps an unconfirmed save local and clears the draft and outcome across sessions', async () => {
  const publishNotice = vi.fn();
  const host = createTestUiSdk('agistack.memory-graph', {
    scope: { sessionId: 'a', locale: 'zh-CN' },
    ui: { publishNotice },
    fetch: async (path, init) => {
      if (init?.method === 'POST') throw new Error('sensitive diagnostics');
      return path.startsWith('/graph') ? { nodes: [], edges: [] } : [];
    },
  });
  render(<MemoryGraphPanel sdk={host.sdk} />);
  fillDraft(true);
  expect(await screen.findByRole('alert')).toHaveTextContent(/未能确认.*保存/);
  expect(screen.getByPlaceholderText('标题')).toHaveValue('draft');
  expect(document.body).not.toHaveTextContent('sensitive');
  expect(publishNotice).not.toHaveBeenCalled();
  await act(async () => host.setScope({ sessionId: 'b' }));
  expect(screen.queryByRole('alert')).toBeNull();
  expect(screen.getByPlaceholderText('标题')).toHaveValue('');
});

it('does not show an old distillation error or skipped explanation in the next session', async () => {
  let fail!: (reason: Error) => void;
  const host = createTestUiSdk('agistack.memory-graph', {
    scope: { sessionId: 'a' },
    fetch: async (path) => {
      if (path === '/distill/a') return new Promise((_, reject) => {
        fail = reject;
      });
      if (path === '/distill/b') return { skipped: true, rationale: 'sensitive details' };
      return path.startsWith('/graph') ? { nodes: [], edges: [] } : [];
    },
  });
  render(<MemoryGraphPanel sdk={host.sdk} />);
  const button = screen.getByRole('button', { name: 'Distill Active Session' });
  fireEvent.click(button);
  await act(async () => host.setScope({ sessionId: 'b' }));
  await act(async () => fail(new Error('sensitive details')));
  expect(screen.queryByRole('alert')).toBeNull();
  fireEvent.click(button);
  await screen.findByText(/Distillation skipped/);
  expect(document.body).not.toHaveTextContent('sensitive');
});

it('never replays a delete and removes cached rows when a read is denied', async () => {
  const withdrawNotice = vi.fn();
  const publishNotice = vi.fn();
  let deletes = 0;
  const host = createTestUiSdk('agistack.memory-graph', {
    ui: { withdrawNotice, publishNotice },
    fetch: async (path, init) => {
      if (init?.method === 'DELETE') {
        deletes++;
        throw new Error('sensitive diagnostic');
      }
      if (deletes) throw Object.assign(new Error('sensitive permission'), { status: 403 });
      if (path.startsWith('/graph')) return { nodes: [], edges: [] };
      return [{ id: '1', title: 'Alpha', tags: [] }];
    },
  });
  render(<MemoryGraphPanel sdk={host.sdk} />);
  fireEvent.click(await screen.findByRole('button', { name: 'Delete memory Alpha' }));
  fireEvent.click(screen.getByRole('button', { name: 'Delete Memory' }));
  expect(await screen.findByRole('alert')).toHaveTextContent(/Deletion could not be confirmed/);
  expect(document.body).not.toHaveTextContent('sensitive');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  await waitFor(() => expect(withdrawNotice).toHaveBeenCalledWith('memory-load', 'removed'));
  expect(document.body).not.toHaveTextContent(/sensitive|Alpha/);
  expect(publishNotice).not.toHaveBeenCalled();
  expect(deletes).toBe(1);
});

it('requires a successful explicit refresh before another unconfirmed save', async () => {
  let writes = 0;
  let offline = false;
  const host = createTestUiSdk('agistack.memory-graph', {
    fetch: async (path, init) => {
      if (init?.method === 'POST') {
        writes++;
        offline = true;
      }
      if (offline) throw new Error('transport failure');
      return path.startsWith('/graph') ? { nodes: [], edges: [] } : [];
    },
  });
  render(<MemoryGraphPanel sdk={host.sdk} />);
  fillDraft();
  const save = screen.getByRole('button', { name: 'Save' });
  await screen.findByRole('alert');
  expect(save).toBeDisabled();
  fireEvent.click(save);
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  await screen.findByText(/could not be refreshed/);
  expect(save).toBeDisabled();
  offline = false;
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  await waitFor(() => expect(save).toBeEnabled());
  expect(screen.queryByRole('alert')).toBeNull();
  expect(writes).toBe(1);
});
