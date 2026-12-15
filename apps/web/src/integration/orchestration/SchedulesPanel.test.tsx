import { render } from '@/integration/render';
import { fireEvent, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { SchedulesPanel } from '@/integration/views';

function jsonRes(body: unknown, status = 200): Response {
  return {
    ok: status >= 200 && status < 300,
    status,
    statusText: 'OK',
    json: async () => body,
    text: async () => JSON.stringify(body),
  } as unknown as Response;
}

describe('SchedulesPanel', () => {
  const origFetch = globalThis.fetch;

  afterEach(() => {
    globalThis.fetch = origFetch;
    vi.restoreAllMocks();
  });

  it('loads schedules & workflows via scoped routes and renders canonical HITL toggle switch', async () => {
    const registeredWorkflows: unknown[] = [];
    const createdSchedules: unknown[] = [];

    globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = (init?.method ?? 'GET').toUpperCase();
      if (url === '/api/v1/p/agistack.orchestration/schedules?scope=default' && method === 'GET') {
        return jsonRes([
          {
            id: 'sched-1',
            title: 'Nightly Bench',
            kind: 'every',
            active: true,
            next_fire_at_ms: 1_700_000_000_000,
          },
        ]);
      }
      if (url === '/api/v1/p/agistack.orchestration/schedules' && method === 'POST') {
        createdSchedules.push(JSON.parse(String(init?.body ?? '{}')));
        return jsonRes({
          id: 'sched-2',
          title: 'Hourly Sync',
          kind: 'every',
          active: true,
          next_fire_at_ms: 1_700_000_300_000,
        });
      }
      if (url === '/api/v1/p/agistack.workflows/workflows' && method === 'GET') {
        return jsonRes([]);
      }
      if (url === '/api/v1/p/agistack.workflows/workflows' && method === 'POST') {
        registeredWorkflows.push(JSON.parse(String(init?.body ?? '{}')));
        return jsonRes({
          id: 'wf-audit',
          name: 'Audit Pipeline',
          description: 'Run checks',
          step_count: 2,
        });
      }
      return jsonRes({}, 404);
    }) as unknown as typeof fetch;

    const { container } = render(<SchedulesPanel />);

    await waitFor(() => {
      expect(screen.getByText('Nightly Bench')).toBeInTheDocument();
    });

    // Verify canonical toggle-switch DOM structure (track + thumb)
    const toggleLabel = container.querySelector('label.toggle-switch.toggle-switch-labeled');
    expect(toggleLabel).not.toBeNull();
    expect(toggleLabel?.querySelector('.toggle-track .toggle-thumb')).not.toBeNull();

    // Register a workflow with HITL Approval Gate toggled on
    fireEvent.change(screen.getByLabelText('Workflow id'), { target: { value: 'wf-audit' } });
    fireEvent.change(screen.getByLabelText('Workflow name'), {
      target: { value: 'Audit Pipeline' },
    });
    fireEvent.change(screen.getByLabelText('Workflow prompt'), {
      target: { value: 'Run checks' },
    });
    const gateCheckbox = toggleLabel?.querySelector('input[type="checkbox"]') as HTMLInputElement;
    fireEvent.click(gateCheckbox);
    expect(gateCheckbox.checked).toBe(true);
    fireEvent.click(screen.getByRole('button', { name: /Register Workflow/i }));

    await waitFor(() => {
      expect(registeredWorkflows).toHaveLength(1);
    });
    expect(registeredWorkflows[0]).toMatchObject({
      id: 'wf-audit',
      name: 'Audit Pipeline',
      steps: [
        expect.objectContaining({ kind: 'agent_prompt' }),
        expect.objectContaining({ kind: 'approval_gate' }),
      ],
    });

    // Create a schedule via agistack.orchestration route
    fireEvent.change(screen.getByPlaceholderText(/Schedule title/i), {
      target: { value: 'Hourly Sync' },
    });
    fireEvent.click(screen.getByRole('button', { name: /Create/i }));
    await waitFor(() => {
      expect(createdSchedules).toHaveLength(1);
    });
  });
});
