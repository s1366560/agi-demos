import '@testing-library/jest-dom/vitest';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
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
  const button = screen.getByRole('button', { name: 'Distill Active Session' });
  expect(button).toBeDisabled();
  act(() => host.setScope({ sessionId: 'a b' }));
  fireEvent.click(button);
  expect(await screen.findByText(/Distillation skipped/)).toBeInTheDocument();
  expect(fetch.mock.calls.map(([path]) => path)).toContain('/distill/a%20b');
  expect(fetch.mock.calls.some(([path]) => path.includes('project_id=default'))).toBe(false);
  act(() => host.setScope({ sessionId: null }));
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
    return deleted ? [] : [{ id: 'm1', project_id: '', title: 'Release Note', content: 'Ship v2', tags: ['ops'], created_at_ms: 1 }];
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
  expect(fetch.mock.calls.some(([p, init]) => p === '/memories/m1' && init?.method === 'DELETE')).toBe(true);
});
